"""A receiver that fetches separate fragmented tracks, without a manifest URL."""
from pathlib import Path
import json
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import urlopen

from sender import IDS, launch, send, wait_for


def generate(stack, origin, rolling):
    origin.rolling = rolling
    # Constant bitrate exercises real decoder input and crosses 64 MiB after 22 s.
    rate = ["-b:v", "24M", "-maxrate", "24M", "-bufsize", "24M",
            "-x264-params", "nal-hrd=cbr"] if rolling else []
    root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
    subprocess.run([
        "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24",
        "-f", "lavfi", "-i", "sine=frequency=523:sample_rate=48000",
        "-t", "24" if rolling else "12", "-c:v", "libx264", "-profile:v", "baseline",
        "-level", "4.1" if rolling else "3.0", *rate,
        "-g", "48", "-sc_threshold", "0", "-c:a", "aac", "-f", "dash", "-seg_duration", "2",
        str(root / "media.mpd"),
    ], check=True)
    origin.fragments = {p.name: p.read_bytes() for p in root.glob("*.m4s")}


def probe(origin, url):
    origin.playlist = url
    with urlopen(url, timeout=5) as reply:
        assert b'audio.m3u8' in reply.read()
    with urlopen(url.replace("index.m3u8","video.m3u8"), timeout=5) as reply:
        initial = reply.read()
        assert initial.count(b"#EXTINF") == 3 and b"#EXT-X-ENDLIST" not in initial


def exercise(cast, origin, player):
    launch(cast, IDS["default"])
    tracks = [[f"init-stream{i}.m4s", *sorted(n for n in origin.fragments
               if n.startswith(f"chunk-stream{i}-"))] for i in [0, 1]]

    def feed(start, stop, last=False):
        request = {"last": last, "tracks": [t[start:stop] for t in tracks]}
        channel = send(cast, "urn:x-cast:test.fragments", request)
        try:
            wait_for("receiver append", lambda: bool(channel.received), 12)
            assert "ready" in channel.received, channel.received
            response = channel.received["ready"]
            assert response["state"] == ("ended" if last else "open")
            assert abs(response["end"] - (stop - 1) * 2) < 0.1, response
            return response["start"]
        finally:
            cast.unregister_handler(channel)

    feed(0, 4)
    mc = cast.media_controller
    wait_for("initial playback", lambda: mc.status.player_state == "PLAYING", 18)
    started = time.monotonic()
    if origin.rolling:
        assert sum(map(len, origin.fragments.values())) > 64 * 1024 * 1024
        for i in range(4, 11):
            assert feed(i, i + 1) == 0
        if not player:
            mc.seek(10)
        wait_for("playback before eviction", lambda: mc.status.current_time >= 10, 20)
        start = feed(11, 13, True)
        assert 0 < start < mc.status.current_time, start
        if not player:
            inspect_window(origin)
            mc.stop()
            print("PASS rolling MSE, stable URLs, evicted segments and retained playback")
            return
    else:
        feed(4, 7, True)
    if player:
        if origin.rolling:
            # Some players rebase their clock to the first retained fragment.
            # Require both a matching window length and a full playback run.
            def tail():
                status = mc.status
                if status.current_time > 21:
                    return "absolute"
                if (status.duration and abs(status.duration + start - 24) < 0.1
                        and status.current_time + start > 21 and time.monotonic() - started > 21):
                    return "window-relative"
                return None

            wait_for("playback across eviction", tail, 24)
            print(f"{player} clock {tail()}, retained from {start:.3f}s")
        else:
            wait_for("playback across appended fragments", lambda: mc.status.current_time > 9, 20)
        if hasattr(origin, "playback_info"):
            decoded = origin.playback_info()
            assert decoded["frames"] >= (480 if origin.rolling else 200) and decoded["audio"] > 0, decoded
        wait_for("natural end", lambda: mc.status.player_state == "IDLE"
                 and mc.status.idle_reason == "FINISHED", 15)
        if origin.rolling:
            assert time.monotonic() - started >= 22
    else:
        for track in ("audio", "video"):
            with urlopen(origin.playlist.replace("index.m3u8", track + ".m3u8"), timeout=5) as reply:
                playlist = reply.read().decode().splitlines()
            assert playlist[-1] == "#EXT-X-ENDLIST"
            duration = sum(float(line[8:-1]) for line in playlist if line.startswith("#EXTINF:"))
            assert abs(duration - 12) < 0.00001, duration
        decoded = subprocess.check_output([
            "ffprobe", "-v", "error", "-count_frames", "-show_entries",
            "stream=codec_type,nb_read_frames", "-of", "json", origin.playlist,
        ], timeout=20)
        counts = {s["codec_type"]: int(s["nb_read_frames"]) for s in json.loads(decoded)["streams"]}
        assert counts["video"] == 288 and counts["audio"] >= 562, counts
        mc.stop()
    print("PASS separate fragmented audio/video, growing playlist and end of stream", player or "FFmpeg")


def inspect_window(origin):
    def read(name):
        with urlopen(origin.playlist.replace("index.m3u8", name), timeout=5) as reply:
            return reply.read()

    for i, track in enumerate(("video", "audio")):
        lines = read(track + ".m3u8").decode().splitlines()
        assert lines[-1] == "#EXT-X-ENDLIST"
        sequence = next(int(line.split(":")[1]) for line in lines if line.startswith("#EXT-X-MEDIA-SEQUENCE:"))
        assert 0 < sequence < 5
        assert f"{track}-{sequence}.m4s" in lines
        try:
            read(f"{track}-0.m4s")
            raise AssertionError("evicted URL still resolves")
        except HTTPError as error:
            error.close()
            assert error.code == 404
        assert read(f"{track}-5.m4s") == origin.fragments[f"chunk-stream{i}-00006.m4s"]
        assert read(f"{track}.mp4") == origin.fragments[f"init-stream{i}.m4s"]
