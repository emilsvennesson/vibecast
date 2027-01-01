"""A receiver that fetches separate fragmented tracks, without a manifest URL."""
from pathlib import Path
import json
import subprocess
import tempfile
from urllib.request import urlopen

from sender import IDS, launch, send, wait_for


def generate(stack, origin):
    root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
    subprocess.run([
        "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24",
        "-f", "lavfi", "-i", "sine=frequency=523:sample_rate=48000",
        "-t", "12", "-c:v", "libx264", "-profile:v", "baseline", "-level", "3.0",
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

    def feed(last):
        request = {"last": last, "tracks": [t[4:] if last else t[:4] for t in tracks]}
        channel = send(cast, "urn:x-cast:test.fragments", request)
        try:
            wait_for("receiver append", lambda: bool(channel.received), 12)
            assert "ready" in channel.received, channel.received
            response = channel.received["ready"]
            assert response["state"] == ("ended" if last else "open")
            assert abs(response["end"] - (12 if last else 6)) < 0.1
        finally:
            cast.unregister_handler(channel)

    feed(False)
    mc = cast.media_controller
    wait_for("initial playback", lambda: mc.status.player_state == "PLAYING", 18)
    feed(True)
    if player:
        wait_for("playback across appended fragments", lambda: mc.status.current_time > 9, 20)
        if hasattr(origin, "playback_info"):
            decoded = origin.playback_info()
            assert decoded["frames"] >= 200 and decoded["audio"] > 0, decoded
        wait_for("natural end", lambda: mc.status.player_state == "IDLE"
                 and mc.status.idle_reason == "FINISHED", 15)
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
