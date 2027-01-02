"""A receiver that fetches separate fragmented tracks, without a manifest URL."""
from pathlib import Path
import json
import subprocess
import tempfile
import time
from xml.etree import ElementTree
from urllib.parse import urljoin
from urllib.error import HTTPError
from urllib.request import urlopen

from fixture import expect_error, media_request
from sender import IDS, launch, send, wait_for


def generate(stack, origin, rolling, muxed, switch):
    signal = "sine=frequency=523:sample_rate=48000"
    if origin.measure_switch:
        import continuity
        signal = continuity.SIGNAL
    origin.switch = switch
    origin.muxed = muxed
    origin.rolling = rolling
    origin.player_seek = None
    # Constant bitrate exercises real decoder input and crosses 64 MiB after 22 s.
    rate = ["-b:v", "24M", "-maxrate", "24M", "-bufsize", "24M",
            "-x264-params", "nal-hrd=cbr"] if rolling else []
    root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
    output = (["-movflags", "+frag_keyframe+default_base_moof+delay_moov+skip_trailer",
               str(root / "mux.mp4")] if muxed else
              ["-f", "dash", "-seg_duration", "2", str(root / "media.mpd")])
    command = [
        "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24",
        "-f", "lavfi", "-i", signal,
        "-t", "40" if rolling else "12", "-c:v", "libx264", "-profile:v", "baseline",
        "-level", "4.1" if rolling else "3.0", *rate,
        "-g", "48", "-sc_threshold", "0", "-c:a", "aac",
    ]
    if origin.surround:
        command.extend(["-ac", "6"])
    if muxed:
        command[command.index("-t"):command.index("-t")] = [
            "-f", "lavfi", "-i", "sine=frequency=659:sample_rate=48000",
            "-f", "lavfi", "-i", "sine=frequency=784:sample_rate=48000",
            "-map", "0:v", "-map", "1:a", "-map", "2:a", "-map", "3:a",
            "-metadata:s:a:0", "language=eng", "-metadata:s:a:1", "language=swe",
            "-metadata:s:a:2", "language=fra",
        ]
    subprocess.run([*command, *output], check=True)
    if muxed:
        # Split the local FFmpeg output only at top-level movie fragments.
        data = (root / "mux.mp4").read_bytes()
        offsets = [0]
        pos = 0
        while pos < len(data):
            size = int.from_bytes(data[pos:pos+4], "big")
            assert 8 <= size <= len(data) - pos
            if data[pos+4:pos+8] == b"moof":
                offsets.append(pos)
            pos += size
        assert len(offsets) == 7
        origin.fragments = {f"mux-{i}.m4s": data[a:b] for i, (a, b) in
                            enumerate(zip(offsets, offsets[1:] + [len(data)]))}
        return
    origin.fragments = {p.name: p.read_bytes() for p in root.glob("*.m4s")}
    if not rolling:
        # Remux exactly 48 encoded packets, independent of encoder priming.
        audio = origin.fragments["init-stream1.m4s"] + origin.fragments["chunk-stream1-00001.m4s"]
        origin.fragments["audio.aac"] = subprocess.check_output([
            "ffmpeg", "-v", "error", "-f", "mov", "-i", "pipe:0",
            "-frames:a", "48", "-c:a", "copy", "-f", "adts", "pipe:1",
        ], input=audio, timeout=20)
        origin.fragments["audio.webm"] = subprocess.check_output([
            "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "sine=sample_rate=48000",
            "-ac", "8" if origin.surround else "1",
            "-t", "1.231", "-c:a", "libopus", "-cluster_time_limit", "143", "-f", "webm", "pipe:1",
        ], timeout=20)
        if origin.surround:
            tones = "|".join(f"0.1*sin(2*PI*{hz}*t)" for hz in (440, 523, 659, 80, 784, 880))
            for codec, encoder in [("ac-3", "ac3"), ("ec-3", "eac3")]:
                origin.fragments[codec + ".mp4"] = subprocess.check_output([
                    "ffmpeg", "-v", "error", "-f", "lavfi", "-i", f"aevalsrc={tones}:s=48000:c=5.1",
                    "-frames:a", "40", "-c:a", encoder, "-use_editlist", "0",
                    "-movflags", "+delay_moov+default_base_moof+frag_keyframe+skip_trailer",
                    "-frag_duration", "320000", "-f", "mp4", "pipe:1",
                ], timeout=20)
            # Exercise the same 7.1 stream via a WebCodecs configuration.
            webm = origin.fragments["audio.webm"]
            start = webm.index(b"OpusHead")
            origin.opus_head = list(webm[start:start + 29])
            assert origin.opus_head[9] == 8 and origin.opus_head[18] == 1
            origin.fragments["first.opus"] = subprocess.check_output([
                "ffmpeg", "-v", "error", "-f", "webm", "-i", "pipe:0",
                "-map", "0:a", "-frames:a", "1", "-c:a", "copy", "-f", "data", "pipe:1",
            ], input=webm, timeout=10)
        # Vary bitrate independently of the optional decoder changes.
        high = root / "high"
        high.mkdir()
        if switch:
            command = [arg.replace("320x180:rate=24", "640x360:rate=30") for arg in command]
            command[command.index("-g") + 1] = "60"
        if origin.rate_switch:
            command.extend(["-ar", "32000"])
            if origin.surround:
                command[command.index("-ac") + 1] = "8"
            else:
                command.extend(["-ac", "2"])
            origin.fragments["dual.mp4"] = subprocess.check_output([
                "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440",
                "-f", "lavfi", "-i", "sine=frequency=880", "-t", "1",
                "-map", "0:a", "-map", "1:a", "-c:a", "aac",
                "-metadata:s:a:0", "language=eng", "-metadata:s:a:1", "language=swe",
                "-movflags", "+empty_moov+default_base_moof+frag_keyframe+skip_trailer",
                "-frag_duration", "320000", "-f", "mp4", "pipe:1",
            ], timeout=20)
            origin.fragments["audio.flac.mp4"] = subprocess.check_output([
                "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "sine=sample_rate=44100",
                "-t", "1.25", "-ac", "2", "-c:a", "flac", "-strict", "experimental",
                "-movflags", "+empty_moov+default_base_moof+frag_keyframe+skip_trailer",
                "-frag_duration", "320000", "-f", "mp4", "pipe:1",
            ], timeout=20)
            origin.fragments["audio.mp3"] = subprocess.check_output([
                "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "sine=sample_rate=44100",
                "-frames:a", "40", "-c:a", "libmp3lame", "-q:a", "4", "-f", "mp3", "pipe:1",
            ], timeout=20)
        if origin.high_codec == "av1":
            command = command[:command.index("-c:v")] + [
                "-c:v", "libsvtav1", "-preset", "12", "-svtav1-params", "lp=2",
                "-pix_fmt", "yuv420p10le", "-g", "60", "-c:a", "aac", "-dash_segment_type", "mp4",
            ]
        if origin.high_codec == "hevc":
            command = command[:command.index("-c:v")] + [
                "-c:v", "libx265", "-preset", "ultrafast", "-pix_fmt", "yuv420p10le",
                "-x265-params", "log-level=error:pools=2:bframes=0:scenecut=0",
                "-tag:v", "hvc1", "-g", "60", "-c:a", "aac",
            ]
        if origin.high_codec == "vp9":
            command = command[:command.index("-c:v")] + [
                "-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8",
                "-lag-in-frames", "0", "-g", "60", "-c:a", "aac", "-dash_segment_type", "mp4",
            ]
            if origin.webm:
                mux_command = [
                    "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=128x72:rate=25",
                    "-f", "lavfi", "-i", "sine=sample_rate=48000", "-t", "1.24",
                    "-c:v", "libvpx-vp9", "-lag-in-frames", "0", "-g", "10",
                ]
                for name, audio in [
                    ("mux", ["-c:a", "libopus"]),
                    ("vorbis", ["-ac", "2", "-c:a", "vorbis", "-strict", "experimental"]),
                ]:
                    origin.fragments[name + ".webm"] = subprocess.check_output(
                        [*mux_command, *audio, "-f", "webm", "pipe:1"], timeout=20)
                # Avoid shifting WebM timestamps to accommodate AAC encoder delay.
                command = command[:command.index("-c:a")] + ["-an"]
        subprocess.run([*command, "-b:a", "160k", *output[:-1], str(high / "media.mpd")], check=True)
        for path in high.iterdir():
            if path.suffix in (".m4s", ".webm"):
                origin.fragments["high-" + path.name] = path.read_bytes()


def inspect_mpd(origin, end, closed, gaps=None, starts=None):
    with urlopen(origin.mpd_url, timeout=5) as reply:
        assert reply.headers.get_content_type() == "application/dash+xml"
        root = ElementTree.fromstring(reply.read())
    assert root.tag == "{urn:mpeg:dash:schema:mpd:2011}MPD"
    if closed:
        assert root.get("type") == "static"
        assert root.get("availabilityStartTime") == origin.availability_start
        assert root.find("{*}Period").get("duration") == root.get("mediaPresentationDuration")
        assert abs(float(root.attrib["mediaPresentationDuration"][2:-1]) - end) < 1e-6
    else:
        assert root.get("type") == "dynamic" and root.get("minimumUpdatePeriod")
        assert root.get("availabilityStartTime") and root.get("publishTime")
        origin.availability_start = root.attrib["availabilityStartTime"]
        assert "." not in origin.availability_start
    tracks = {}
    for rep in root.findall(".//{*}Representation"):
        kind = rep.attrib["id"]
        template = rep.find("{*}SegmentTemplate")
        scale = int(template.attrib["timescale"])
        number = int(template.attrib["startNumber"])
        segments = template.findall("{*}SegmentTimeline/{*}S")
        position = int(segments[0].attrib["t"])
        if starts:
            assert position == round(starts[kind] * scale), (kind, position, scale)
        else:
            assert abs(position / scale - 2 * number) < 0.1
        urls = [template.attrib["initialization"]]
        for segment in segments:
            if gaps and kind in gaps:
                left, right = gaps[kind]
                if position == round(left * scale):
                    position = round(right * scale)
            assert int(segment.attrib["t"]) == position
            position += int(segment.attrib["d"])
            urls.append(template.attrib["media"].replace("$Time$", segment.attrib["t"]))
        assert abs(position / scale - end) < 0.1
        tracks[kind] = number, urls
    assert set(tracks) == {"audio", "video"}
    return tracks


def probe(origin, url):
    origin.mpd_url = url
    assert url.endswith("index.mpd")
    inspect_mpd(origin, 6, False)


def exercise(cast, origin, player, recover):
    launch(cast, IDS["default"])
    tracks = [[f"init-stream{i}.m4s", *sorted(n for n in origin.fragments
               if n.startswith(f"chunk-stream{i}-"))] for i in [0, 1]]

    if origin.muxed:
        tracks = [list(origin.fragments)]

    clip_end = 11.5 if origin.muxed and player else None

    def feed(start, stop, last=False):
        request = {"duration": 40 if origin.rolling else None, "last": last, "tracks": [t[start:stop] for t in tracks]}
        # Replay the first three video fragments in sequence mode at 6s.
        # Audio continues on its original timeline.
        if not origin.rolling and not origin.muxed and last:
            request["tracks"][0] = tracks[0][1:4]
            request["sequence"] = True
        if last and not origin.rolling:
            request["refresh"] = True
            for i, track in enumerate(request["tracks"]):
                track.insert(0, tracks[i][0])
                if (i == 1 and not origin.webm) or (i == 0 and origin.switch):
                    request["tracks"][i] = ["high-" + name for name in track]
        if origin.rate_switch and not last:
            # The fourth segment holds the last AAC frame before the common boundary.
            request["tracks"][1].append(tracks[1][stop])
            request["audioEnd"] = 6.016
        if origin.webm and last:
            request["tracks"][0] = [n.replace(".m4s", ".webm") for n in request["tracks"][0]]
        request["webm"] = origin.webm
        request["highCodec"] = origin.high_codec
        if not player:
            request["checkCodecs"] = True
            request["extraAudio"] = origin.rate_switch
            request["supportsAc3AndEac3"] = origin.surround
            if origin.surround:
                request["opusHead"] = origin.opus_head
            if origin.rate_switch:
                # A flushed encoder can emit an additional packet.
                request["mp3Packets"] = int(subprocess.check_output([
                    "ffprobe", "-v", "error", "-f", "mp3", "-count_packets",
                    "-show_entries", "stream=nb_read_packets", "-of", "csv=p=0", "pipe:0",
                ], input=origin.fragments["audio.mp3"], timeout=10))
        request["managed"] = origin.rolling and not player and not recover
        request["replace"] = not origin.rolling and start == 0
        request["clipEnd"] = clip_end
        request["roundtrip"] = bool(player and not origin.rolling and not origin.muxed and start == 0)
        channel = send(cast, "urn:x-cast:test.fragments", request)
        try:
            wait_for("receiver append", lambda: bool(channel.received), 12)
            assert "ready" in channel.received, channel.received
            response = channel.received["ready"]
            if origin.switch:
                assert response["sizes"] == [[320, 180]], response
                assert response["initialSize"] == [320, 180], response
            assert response["state"] == ("ended" if last else "open")
            expected = clip_end if clip_end and last else (stop - 1) * 2
            assert abs(response["end"] - expected) < 0.1, response
            if request["managed"]:
                if start == 0:
                    assert response["streaming"] == [True], response
                if stop == 11:
                    assert response["streaming"] == [True, False], response
                if last:
                    assert response["evictions"] > 0, response
                    assert response["streaming"][-1] is False, response
            return response["start"]
        finally:
            cast.unregister_handler(channel)

    feed(0, 4)
    mc = cast.media_controller
    wait_for("initial playback", lambda: mc.status.player_state == "PLAYING", 18)
    if origin.switch and hasattr(origin, "playback_info"):
        initial = origin.playback_info()
        assert (initial["width"], initial["height"]) == (320, 180), initial

    def check_timeline(duration):
        current = media_request(cast, "GET_STATUS")["status"][0]
        assert "liveSeekableRange" not in current, current.get("liveSeekableRange")
        assert current["media"]["streamType"] == "BUFFERED"
        assert current["media"].get("duration") == duration, current["media"].get("duration")

    check_timeline(40 if origin.rolling else None)
    started = time.monotonic()
    if origin.rolling:
        assert sum(map(len, origin.fragments.values())) > 100 * 1024 * 1024
        for i in range(4, 11):
            assert feed(i, i + 1) == 0
        previous = 0
        for index, position in enumerate((10, 18, 26)):
            if not player:
                origin.player_seek = None
                mc.seek(position)
                wait_for("player seek", lambda: origin.player_seek is not None)
                expected = position - previous
                assert abs(origin.player_seek - expected) < 0.1, (origin.player_seek, expected)
                wait_for("decoder sample", lambda: abs(mc.status.current_time - position - 0.25) < 0.1)
            wait_for(f"presentation time {position}", lambda: mc.status.current_time >= position, 18)
            first = 11 + index * 4
            start = feed(first, first + 2, index == 2)
            assert previous < start < mc.status.current_time, (previous, start, mc.status.current_time)
            check_timeline(40)
            if index < 2:
                feed(first + 2, first + 4)
            previous = start
        if recover:
            before = media_request(cast, "GET_STATUS")["status"][0]
            channel = send(cast, "urn:x-cast:test.fragments", {"refill": [t[2:6] for t in tracks]})
            try:
                wait_for("receiver ready for seek", lambda: "armed" in channel.received)
                mc.seek(4)
                wait_for("seeking event for evicted media", lambda: "seeking" in channel.received, 5)
                assert channel.received["seeking"]["time"] == 4
                wait_for("refill and decoder restart", lambda: "seeked" in channel.received or
                         "failure" in channel.received, 24)
                assert "failure" not in channel.received, channel.received
                assert channel.received["seeked"]["events"] == ["seeking","waiting","seeked"]
                assert 3.8 <= channel.received["seeked"]["time"] < 6, channel.received["seeked"]
                if player:
                    wait_for("playback after refill", lambda: mc.status.player_state == "PLAYING"
                             and 7 < mc.status.current_time < 10, 15)
                else:
                    assert origin.reloaded.endswith("index.mpd")
                    with urlopen(origin.reloaded, timeout=5) as reply:
                        template = ElementTree.fromstring(reply.read()).find(
                            ".//{*}Representation[@id='video']/{*}SegmentTemplate")
                    stamp = template.findall("{*}SegmentTimeline/{*}S")[1].attrib["t"]
                    name = template.attrib["media"].replace("$Time$", stamp)
                    with urlopen(urljoin(origin.reloaded, name), timeout=5) as reply:
                        assert reply.read() == origin.fragments[tracks[0][3]]
                after = media_request(cast, "GET_STATUS")["status"][0]
                assert before["mediaSessionId"] == after["mediaSessionId"]
                assert before["media"]["contentId"] == after["media"]["contentId"]
                assert 3.9 <= after["currentTime"] < 10, after["currentTime"]
                check_timeline(40)
                if not player:
                    expect_error(origin.mpd_url, 404)
                    pending = media_request(cast, "SEEK", currentTime=1)["status"][0]
                    assert pending["playerState"] == "BUFFERING" and pending["currentTime"] == 1
                    previous_url = origin.reloaded
                    media_request(cast, "PAUSE")
                    media_request(cast, "SEEK", currentTime=4)
                    wait_for("replacement seek stays paused", lambda: origin.reloaded != previous_url
                             and mc.status.player_state == "PAUSED" and abs(mc.status.current_time - 4) < 0.1)
                    expect_error(previous_url, 404)
                mc.stop()
                print("PASS seek into evicted media, receiver refill and stable Cast session", player or "simulated")
                return
            finally:
                cast.unregister_handler(channel)
        if not player:
            inspect_window(origin)
            origin.player_seek = None
            mc.seek(30)
            wait_for("final player seek", lambda: origin.player_seek is not None)
            expected = 30 - previous
            assert abs(origin.player_seek - expected) < 0.1, (origin.player_seek, expected)
            wait_for("presentation clock", lambda: abs(mc.status.current_time - 30.25) < 0.1)
            mc.stop()
            print("PASS rolling MSE, stable URLs, evicted segments and retained playback")
            return
    else:
        if not player and not origin.switch:
            choices = [["video"], ["audio"], ["audio", "video"]]
            if origin.worker:
                choices.insert(0, [])
            for selection in choices:
                channel = send(cast, "urn:x-cast:test.fragments", {"selection": selection})
                try:
                    wait_for("receiver track selection", lambda: bool(channel.received))
                    result = channel.received["selection"]
                    assert result["active"] == (int(bool(selection)) if origin.muxed else len(selection))
                    assert result["selected"] == (0 if "video" in selection else -1)
                    if not selection:
                        continue
                    with urlopen(origin.mpd_url, timeout=5) as reply:
                        periods = ElementTree.fromstring(reply.read())
                    kinds = [t.attrib["contentType"] for t in periods.findall(".//{*}AdaptationSet")]
                    assert sorted(kinds) == selection, kinds
                finally:
                    cast.unregister_handler(channel)
        if not player and not origin.muxed:
            original = inspect_mpd(origin, 6, False)
            # Compare the actual compressed packets delivered over the bridge.
            _, urls = original["video"]
            data = bytearray()
            for name in urls:
                with urlopen(urljoin(origin.mpd_url, name), timeout=5) as reply:
                    data.extend(reply.read())
            packets = json.loads(subprocess.check_output([
                "ffprobe", "-v", "error", "-show_packets", "-show_data_hash", "sha256",
                "-show_entries", "packet=pts_time,data_hash", "-of", "json", "pipe:0",
            ], input=data, timeout=20))["packets"]
            assert len(packets) == 144
            for i, packet in enumerate(packets):
                assert abs(float(packet["pts_time"]) - i/24) < 1e-6
            hashes = [packet["data_hash"] for packet in packets]
            assert hashes[:48] == hashes[48:96] and hashes[96:] != hashes[:48]
            channel = send(cast, "urn:x-cast:test.fragments", {"remove": True})
            try:
                wait_for("receiver removal", lambda: bool(channel.received))
                assert "removed" in channel.received, channel.received
            finally:
                cast.unregister_handler(channel)
            gap = inspect_mpd(origin, 6, False, gaps={"video": (2, 4)})
            assert gap["audio"] == original["audio"]
            _, video = original["video"]
            assert gap["video"][1] == [video[0], video[1], video[3]]
            expect_error(urljoin(origin.mpd_url, video[2]), 404)
            with urlopen(urljoin(origin.mpd_url, video[3]), timeout=5) as reply:
                assert reply.read() == origin.fragments[tracks[0][3]]
            origin.report_position("BUFFERING", 2)
            wait_for("gap at playhead", lambda: mc.status.player_state == "BUFFERING")
            origin.report_position("BUFFERING", 2)
            channel = send(cast, "urn:x-cast:test.fragments", {"tracks": [[tracks[0][2]], []]})
            try:
                wait_for("receiver refill", lambda: bool(channel.received))
                assert "ready" in channel.received, channel.received
            finally:
                cast.unregister_handler(channel)
            assert inspect_mpd(origin, 6, False) == original
            origin.report_position("PLAYING", 2.25)
            wait_for("resume after gap", lambda: mc.status.player_state == "PLAYING")
            channel = send(cast, "urn:x-cast:test.fragments", {"transitions": True})
            try:
                wait_for("gap events", lambda: "transitions" in channel.received)
                events = channel.received["transitions"]["events"]
                assert events == [
                    ["timeupdate", 2, 2, False], ["waiting", 2, 2, False],
                    ["canplay", 3, 2, False], ["playing", 3, 2.25, False],
                ], events
            finally:
                cast.unregister_handler(channel)
        feed(4, 7, True)
        check_timeline(clip_end or 12)
        if not player and origin.muxed:
            check_languages(cast, origin)

    def check_sizes(expected):
        channel = send(cast, "urn:x-cast:test.fragments", {"sizes": True})
        try:
            wait_for("receiver dimensions", lambda: "sizes" in channel.received)
            actual = channel.received["sizes"]["sizes"]
            assert actual == expected, actual
        finally:
            cast.unregister_handler(channel)

    if player:
        if origin.rolling:
            wait_for("tail of final window", lambda: mc.status.current_time >= 36, 20)
            mc.seek(30)
            wait_for("seek inside final window", lambda: 29 <= mc.status.current_time <= 32)
            wait_for("replay through final window", lambda: mc.status.current_time > 37, 15)
        else:
            wait_for("playback across appended fragments", lambda: mc.status.current_time > 9, 20)
        if origin.switch:
            check_sizes([[320, 180], [640, 360]])
        if hasattr(origin, "playback_info"):
            decoded = origin.playback_info()
            if origin.switch:
                assert (decoded["width"], decoded["height"]) == (640, 360), decoded
            assert decoded["frames"] >= (850 if origin.rolling else 200) and decoded["audio"] > 0, decoded
        wait_for("natural end", lambda: mc.status.player_state == "IDLE"
                 and mc.status.idle_reason == "FINISHED", 15)
        if origin.measure_switch:
            import continuity
            continuity.check(origin)
        if origin.switch and hasattr(origin, "resolutions"):
            assert origin.resolutions == [(320, 180), (640, 360)], origin.resolutions
        if origin.rolling:
            assert time.monotonic() - started >= 42
    elif origin.rate_switch:
        inspect_rate_switch(origin)
        if origin.surround:
            check_splice(cast, origin, tracks[1][2], tracks[1][0])
            for codec in ("ac-3", "ec-3"):
                check_surround(cast, origin, codec)
        mc.stop()
    elif origin.switch:
        inspect_switch(origin)
        sizes = [[320, 180]]
        for time_s, size in [(8, [640, 360]), (2, [320, 180])]:
            sizes.append(size)
            mc.seek(time_s)
            wait_for("seek across periods", lambda: abs(mc.status.current_time - time_s) < 1)
            check_sizes(sizes)
            expected = dict(width=size[0], height=size[1], hdrType="sdr")
            wait_for("Cast video dimensions after seek", lambda:
                     media_request(cast, "GET_STATUS")["status"][0].get("videoInfo") == expected)
        reopen = origin.high_codec == "vp9"
        channel = send(cast, "urn:x-cast:test.fragments", {"decoderFailure": True, "reopen": reopen})
        try:
            wait_for("receiver ready for decoder error", lambda: bool(channel.received))
            assert "armed" in channel.received, channel.received
            origin.report_error()
            wait_for("receiver decoder error", lambda: "decoderError" in channel.received)
            result = channel.received["decoderError"]
            assert result.get("valid") and result.get("code") == 3, result
            assert result["events"] == (["sourceended", "error"] if reopen else ["error"]), result
            wait_for("failed Cast playback", lambda: mc.status.player_state == "IDLE"
                     and mc.status.idle_reason == "ERROR")
            expect_error(origin.mpd_url, 404)
        finally:
            cast.unregister_handler(channel)
        channel = send(cast, "urn:x-cast:test.fragments", {"direct": True})
        try:
            wait_for("direct video events", lambda: bool(channel.received))
            assert channel.received["paused"]["dimensions"] == [320, 180]
            origin.report_position("IDLE", 6, video_frames=origin.direct_frames)
            wait_for("final frame counters", lambda: "direct" in channel.received)
            result = channel.received["direct"]
            assert result["reset"] == [0, 0, 0]
            assert result["frames"] == [0, 1, origin.direct_frames, 0]
            assert result["session"] == [origin.decoded_frames, origin.decoded_frames + origin.direct_frames]
            events = result["events"]
            assert events == [[name, 320, 180, True] for name in ("resize", "loadedmetadata", "playing")], events
        finally:
            cast.unregister_handler(channel)
    else:
        complete = inspect_mpd(origin, 12, True)
        if not origin.muxed:
            # The decoder keeps the original initialization. Only the media
            # after the switch should come from the higher bitrate encode.
            _, urls = complete["audio"]
            assert len(urls) == len(tracks[1])
            for i, url in enumerate(urls):
                name = tracks[1][i]
                expected = origin.fragments[("high-" if i >= 4 else "") + name]
                if i >= 4:
                    assert expected != origin.fragments[name]
                with urlopen(urljoin(origin.mpd_url, url), timeout=5) as response:
                    assert response.read() == expected
        before = count_frames(origin, complete)
        assert before["video"] == 288 and before["audio"] >= 562, before
        # Removal after endOfStream reopens the source. A Cast seek into the
        # hole must request fresh data, even with later fragments present.
        channel = send(cast, "urn:x-cast:test.fragments", {"remove": True})
        try:
            wait_for("reopened source", lambda: bool(channel.received))
            assert "removed" in channel.received, channel.received
            gaps = {"video": (2.5, 4), "audio": (118*1024/48000, 141*1024/48000)}
            after = count_frames(origin, inspect_mpd(origin, 12, False, gaps))
            assert after == {"video": before["video"] - 36, "audio": before["audio"] - 23}, after
        finally:
            cast.unregister_handler(channel)
        if not origin.muxed:
            check_splice(cast, origin, tracks[1][2])
        window = send(cast, "urn:x-cast:test.fragments", {"clip": [t[2:6] for t in tracks]})
        try:
            wait_for("clipped frames", lambda: bool(window.received))
            assert "clipped" in window.received, window.received
            starts = {"video": 2, "audio": 118*1024/48000 - 2}
            clipped = inspect_mpd(origin, 5.5, True, starts=starts)
            count_frames(origin, clipped, starts)
        finally:
            cast.unregister_handler(window)
        channel = send(cast, "urn:x-cast:test.fragments", {"remove": True})
        try:
            wait_for("gap in clipped media", lambda: bool(channel.received))
            assert "removed" in channel.received, channel.received
            pending = media_request(cast, "SEEK", currentTime=3)["status"][0]
            assert pending["playerState"] == "BUFFERING" and pending["currentTime"] == 3
            wait_for("seek into gap", lambda: "seeking" in channel.received)
            assert channel.received["seeking"]["time"] == 3
        finally:
            cast.unregister_handler(channel)
        mc.stop()
    print("PASS", "multiplexed" if origin.muxed else "separate",
          "fragmented audio/video, growing DASH presentation and end of stream", player or "FFmpeg")


def check_languages(cast, origin):
    # Decode the selected DASH track and measure the generated tone.
    for index, frequency in [(1, 659), (2, 784), (0, 523)]:
        channel = send(cast, "urn:x-cast:test.fragments", {"language": index})
        try:
            wait_for("receiver language change", lambda: bool(channel.received))
            assert channel.received["languages"]["names"] == ["eng", "swe", "fra"]
            with urlopen(origin.mpd_url, timeout=5) as reply:
                root = ElementTree.fromstring(reply.read())
            adaptation, = root.findall(".//{*}AdaptationSet[@contentType='audio']")
            assert adaptation.get("lang") == ["eng", "swe", "fra"][index]
            audio, = adaptation.findall("{*}Representation")
            assert audio.get("id") == ("audio" if not index else f"audio{index + 1}")
            template = audio.find("{*}SegmentTemplate")
            start = template.findall(".//{*}S")[4].attrib["t"]
            media = template.attrib["media"].replace("$Time$", start)
            data = bytearray()
            for url in (template.attrib["initialization"], media):
                with urlopen(urljoin(origin.mpd_url, url), timeout=5) as reply:
                    data.extend(reply.read())
            pcm = subprocess.check_output([
                "ffmpeg", "-v", "error", "-xerror", "-f", "mov", "-i", "pipe:0",
                "-ss", "0.25", "-t", "1", "-ac", "1", "-ar", "48000", "-f", "u8", "pipe:1",
            ], input=data, timeout=10)
            assert len(pcm) == 48000
            measured = sum(a < 128 <= b for a, b in zip(pcm, pcm[1:]))
            assert abs(measured - frequency) <= 1, (frequency, measured)
            print("Decoded", adaptation.get("lang"), measured, "Hz")
        finally:
            cast.unregister_handler(channel)


def check_surround(cast, origin, codec):
    channel = send(cast, "urn:x-cast:test.fragments", {"surround": codec})
    try:
        wait_for(codec, lambda: bool(channel.received))
        assert channel.received["surround"]["end"] == 1.28, channel.received
    finally:
        cast.unregister_handler(channel)
    with urlopen(origin.mpd_url, timeout=5) as reply:
        root = ElementTree.fromstring(reply.read())
    rep, = root.findall(".//{*}Representation[@id='audio']")
    assert rep.attrib["codecs"] == codec, rep.attrib
    layout = rep.find("{*}AudioChannelConfiguration")
    assert layout.attrib["schemeIdUri"] == "urn:mpeg:dash:23003:3:audio_channel_configuration:2011"
    assert layout.attrib["value"] == "6"
    data = bytearray()
    for url in segment_urls(rep.find("{*}SegmentTemplate")):
        with urlopen(urljoin(origin.mpd_url, url), timeout=5) as reply:
            data.extend(reply.read())
    decode = ["ffmpeg", "-v", "error", "-xerror", "-i", "pipe:0", "-f", "s16le", "-"]
    pcm = subprocess.check_output(decode, input=data, timeout=10)
    assert len(pcm) == 40 * 1536 * 6 * 2 and any(pcm), (codec, len(pcm))
    assert pcm == subprocess.check_output(decode, input=origin.fragments[codec + ".mp4"], timeout=10)
    print("Decoded", codec, "5.1 from generated DASH")


def check_splice(cast, origin, chunk, init=None):
    channel = send(cast, "urn:x-cast:test.fragments", {"splice": chunk, "init": init})
    try:
        wait_for("audio splice", lambda: bool(channel.received))
        assert "spliced" in channel.received, channel.received
    finally:
        cast.unregister_handler(channel)
    with urlopen(origin.mpd_url, timeout=5) as response:
        root = ElementTree.fromstring(response.read())
    templates = root.findall(".//{*}Representation[@id='audio']/{*}SegmentTemplate")
    template = templates[0]
    prefix, silence = template.findall("{*}SegmentTimeline/{*}S")[:2]
    start = int(silence.attrib["t"])
    duration = int(silence.attrib["d"])
    assert start == int(prefix.attrib["d"]) and start % 1024 == 0
    assert duration == 1024 - (72000 % 1024)
    if init:
        # Reinitializing the earlier layout creates a new period. Its
        # presentation offset accounts for the AAC priming packet.
        period = root.findall("{*}Period")[1]
        assert float(period.attrib["start"][2:-1]) == (start + duration) / 48000
        replacement = templates[1].find("{*}SegmentTimeline/{*}S")
        assert replacement.attrib["t"] == templates[1].attrib["presentationTimeOffset"]
    else:
        replacement = template.findall("{*}SegmentTimeline/{*}S")[2]
        assert start + duration == int(replacement.attrib["t"])
    # Decode only the filler with the original config. Skip the edit list
    # because the encoder priming packet is absent from this isolated input.
    data = bytearray()
    for name in [template.attrib["initialization"], template.attrib["media"].replace("$Time$", str(start))]:
        with urlopen(urljoin(origin.mpd_url, name), timeout=5) as reply:
            data.extend(reply.read())
    pcm = subprocess.check_output([
        "ffmpeg", "-v", "error", "-xerror", "-ignore_editlist", "1", "-i", "pipe:0", "-f", "s16le", "-",
    ], input=data, timeout=10)
    assert len(pcm) == 2048 * (6 if origin.surround else 1) and not any(pcm), (len(pcm), sum(pcm))


def inspect_rate_switch(origin):
    with urlopen(origin.mpd_url, timeout=5) as response:
        periods = ElementTree.fromstring(response.read()).findall("{*}Period")
    # Both AAC clocks have a frame boundary at 6.016 seconds.
    assert len(periods) == 2, len(periods)
    video = []
    for period, start, end, rate, channels in [
        (periods[0], 0, 6.016, 48000, 6 if origin.surround else 1),
        (periods[1], 6.016, 12, 32000, 8 if origin.surround else 2),
    ]:
        assert float(period.attrib["start"][2:-1]) == start
        assert abs(float(period.attrib["duration"][2:-1]) - (end-start)) < 1e-6
        reps = {r.attrib["id"]: r for r in period.findall(".//{*}Representation")}
        assert set(reps) == {"audio", "video"}
        for kind, rep in reps.items():
            template = rep.find("{*}SegmentTemplate")
            scale = int(template.attrib["timescale"])
            priming = 1024 if kind == "audio" and start else 0
            assert int(template.attrib["presentationTimeOffset"]) == round(start*scale) + priming
            data = bytearray()
            for name in segment_urls(template):
                with urlopen(urljoin(origin.mpd_url, name), timeout=5) as response:
                    data.extend(response.read())
            decoded = json.loads(subprocess.check_output([
                "ffprobe", "-v", "error", "-show_frames", "-show_entries",
                "frame=pts,channels:stream=sample_rate", "-of", "json", "pipe:0",
            ], input=data, timeout=20))
            frames = decoded["frames"]
            if kind == "audio":
                layout = rep.find("{*}AudioChannelConfiguration")
                assert layout.attrib["schemeIdUri"] == "urn:mpeg:dash:23003:3:audio_channel_configuration:2011"
                assert int(layout.attrib["value"]) == (7 if channels == 8 else channels)
                assert int(decoded["streams"][0]["sample_rate"]) == scale == rate
                assert all(f["channels"] == channels for f in frames)
                assert [f["pts"] - priming for f in frames] == list(range(round(start*rate), round(end*rate), 1024))
            else:
                # Decode the crossing GOP in both periods, present each frame once.
                video.extend(f["pts"]/scale for f in frames if start <= f["pts"]/scale < end)
    assert video == [i/24 for i in range(288)]


def segment_urls(template):
    yield template.attrib["initialization"]
    for segment in template.findall("{*}SegmentTimeline/{*}S"):
        yield template.attrib["media"].replace("$Time$", segment.attrib["t"])


def inspect_switch(origin):
    with urlopen(origin.mpd_url, timeout=5) as response:
        root = ElementTree.fromstring(response.read())
    assert root.attrib["type"] == "static"
    periods = root.findall("{*}Period")
    assert len(periods) == 2
    configs = []
    clocks = []
    audio = []
    audio_stream = bytearray()
    origin.video_periods = []
    origin.decoded_frames = 0
    for i, period in enumerate(periods):
        start = i * 6
        assert float(period.attrib["start"][2:-1]) == start
        assert float(period.attrib["duration"][2:-1]) == 6
        reps = {r.attrib["id"]: r for r in period.findall(".//{*}Representation")}
        assert set(reps) == {"audio", "video"}
        for kind, rep in reps.items():
            template = rep.find("{*}SegmentTemplate")
            scale = int(template.attrib["timescale"])
            priming = 1024 if kind == "audio" and i else 0
            assert int(template.attrib["presentationTimeOffset"]) == start * scale + priming
            segments = template.findall("{*}SegmentTimeline/{*}S")
            first = int(segments[0].attrib["t"]) - priming
            assert first == (282 * 1024 if kind == "audio" and i else start * scale)
            assert int(segments[-1].attrib["t"]) + int(segments[-1].attrib["d"]) - priming >= (start + 6) * scale
            urls = list(segment_urls(template))
            data = bytearray()
            for name in urls:
                with urlopen(urljoin(origin.mpd_url, name), timeout=5) as response:
                    fragment = response.read()
                    data.extend(fragment)
                    # Preserve decoder state across periods with compatible AAC.
                    if origin.measure_switch and kind == "audio" and (not i or name != urls[0]):
                        audio_stream.extend(fragment)
            if kind == "audio":
                packets = json.loads(subprocess.check_output([
                    "ffprobe", "-v", "error", "-show_packets", "-show_entries",
                    "packet=pts,duration", "-of", "json", "pipe:0",
                ], input=data, timeout=20))["packets"]
                audio.append([p["pts"] - priming for p in packets])
                continue
            if origin.high_codec == "av1" and i:
                assert rep.attrib["codecs"].startswith("av01.0."), rep.attrib
                assert rep.attrib["codecs"].split(".")[3] == "10", rep.attrib
            if origin.high_codec == "hevc" and i:
                assert rep.attrib["codecs"].startswith("hvc1.2.4.L"), rep.attrib
            if origin.high_codec == "vp9" and i:
                assert rep.attrib["codecs"].startswith("vp09.00."), rep.attrib
                assert rep.attrib["codecs"].endswith(".08"), rep.attrib
            configs.append(urls[0])
            clocks.append(scale)
            decoded = json.loads(subprocess.check_output([
                "ffprobe", "-v", "error", "-show_frames", "-show_entries",
                "frame=width,height,pts_time:stream=codec_name,pix_fmt", "-of", "json", "pipe:0",
            ], input=data, timeout=20))
            assert decoded["streams"][0]["codec_name"] == (origin.high_codec if i else "h264")
            if origin.high_codec in ("hevc", "av1") and i:
                assert decoded["streams"][0]["pix_fmt"] == "yuv420p10le"
            frames = decoded["frames"]
            fps = (24, 30)[i]
            assert len(frames) == 6 * fps
            origin.decoded_frames += len(frames)
            if i == 0:
                origin.direct_frames = len(frames)
                origin.meter["/sample.mp4"] = ("video/mp4", bytes(data))
            first = frames[0]
            origin.video_periods.append((float(first["pts_time"]), {
                "width": first["width"], "height": first["height"], "hdrType": "sdr",
            }))
            for n, frame in enumerate(frames):
                assert (frame["width"], frame["height"]) == (320*(i+1), 180*(i+1))
                expected = start + (round(n * scale / fps) / scale if origin.webm and i else n / fps)
                assert abs(float(frame["pts_time"]) - expected) < 1e-6
    assert configs[0] != configs[1]
    assert clocks[0] != clocks[1], clocks
    # The AAC frame straddling six seconds must be decoded exactly once.
    assert audio[0][-1] == 281 * 1024
    assert audio[0] + audio[1] == list(range(-1024, 12 * 48000, 1024))
    if origin.measure_switch:
        import continuity
        continuity.check_fragments(audio_stream)


def count_frames(origin, mpd, starts=None):
    # ffprobe builds without libxml2 lack the DASH demuxer. Feed each
    # track using the initialization and media URLs from the MPD.
    counts = {}
    for kind, (sequence, urls) in mpd.items():
        if starts is None:
            assert sequence == 0
        data = bytearray()
        for name in urls:
            with urlopen(urljoin(origin.mpd_url, name), timeout=5) as response:
                data.extend(response.read())
        decoded = subprocess.check_output([
            "ffprobe", "-v", "error", "-count_frames", "-show_packets", "-show_entries",
            "stream=codec_type,nb_read_frames:packet=pts_time:packet_side_data=skip_samples", "-of", "json", "pipe:0",
        ], input=data, timeout=20)
        probe = json.loads(decoded)
        stream, = probe["streams"]
        assert stream["codec_type"] == kind
        counts[kind] = int(stream["nb_read_frames"])
        if starts:
            packets = probe["packets"]
            assert len(packets) == (84 if kind == "video" else 234), (kind, len(packets))
            step = 1/24 if kind == "video" else 1024/48000
            for i, packet in enumerate(packets):
                assert abs(float(packet["pts_time"]) - starts[kind] - i*step) < 1e-6
            # AAC priming can suppress one decoded frame even on a clipped input.
            skip = sum(d.get("skip_samples", 0) for d in packets[0].get("side_data_list", []))
            assert skip == 0 or (kind == "audio" and skip == 1024)
            assert counts[kind] == len(packets) - skip//1024
    return counts


def inspect_window(origin):
    def read(name):
        with urlopen(urljoin(origin.mpd_url, name), timeout=5) as reply:
            return reply.read()

    mpd = inspect_mpd(origin, 40, True)
    for i, track in enumerate(("video", "audio")):
        sequence, lines = mpd[track]
        assert 10 <= sequence <= 12, sequence
        try:
            read(f"{track}-0.m4s")
            raise AssertionError("evicted URL still resolves")
        except HTTPError as error:
            error.close()
            assert error.code == 404
        assert read(lines[1 + 15 - sequence]) == origin.fragments[f"chunk-stream{i}-00016.m4s"]
        assert read(f"{track}.mp4") == origin.fragments[f"init-stream{i}.m4s"]


def chunk_inputs(origin):
    """Provide five seconds of independently encoded VP9 and Opus packets."""
    import base64
    import hashlib
    origin.packet_hashes = {}
    tracks = {}
    for kind, signal, options, count in [
        ("video", "testsrc2=size=160x90:rate=10", ["-c:v", "libvpx-vp9", "-g", "10"], 50),
        ("audio", "sine=frequency=523:sample_rate=48000", ["-c:a", "libopus", "-ac", "2"], 250),
    ]:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "input.mp4"
            subprocess.run(["ffmpeg", "-v", "error", "-f", "lavfi", "-i", signal, "-t", "5",
                            *options, str(path)], check=True, timeout=15)
            packets = json.loads(subprocess.check_output([
                "ffprobe", "-v", "error", "-show_packets", "-show_entries", "packet=pos,size,flags",
                "-of", "json", str(path)], timeout=5))["packets"]
            data = path.read_bytes()
        # Omit the final partial Opus packet that carries discard padding.
        assert len(packets) >= count
        frames = []
        origin.packet_hashes[kind] = []
        for packet in packets[:count]:
            start = int(packet["pos"])
            payload = data[start:start + int(packet["size"])]
            origin.packet_hashes[kind].append("SHA256:" + hashlib.sha256(payload).hexdigest())
            frames.append(["key" if "K" in packet["flags"] else "delta", base64.b64encode(payload).decode()])
        tracks[kind] = json.dumps(frames).encode()
    return tracks


def encrypted_clips():
    import os
    if not os.getenv("WPT_ROOT"):
        raise SystemExit("Set WPT_ROOT to the checkout prepared by tools/wpt/mse.py")
    clips = Path(os.environ["WPT_ROOT"]) / "encrypted-media/content"
    return {"video": (clips / "video_512x288_h264-360k_enc_dashinit.mp4").read_bytes(),
            "audio": (clips / "audio_aac-lc_128k_enc_dashinit.mp4").read_bytes()}


def encrypted_surround(encoder):
    """Reuse the pinned WPT mp4-av-multikey public audio test vector."""
    import shutil
    if not shutil.which("packager"):
        raise SystemExit("Install Shaka Packager on PATH for encrypted surround fixtures")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        subprocess.run([
            "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "sine=sample_rate=48000",
            "-ac", "6", "-frames:a", "160", "-c:a", encoder,
            "-use_editlist", "0", "tone.mp4",
        ], cwd=root, check=True, timeout=15)
        # Keep key material out of process arguments and diagnostics.
        (root / "flags").write_text(
            "--keys=label=:key_id=558ee541b90ab2f3950d00ade3760d45:key=91039263016da635770d57db92f98bd0\n"
        )
        subprocess.run([
            "packager", "in=tone.mp4,stream=audio,output=audio.mp4",
            "--enable_raw_key_encryption", "--flagfile=flags", "--clear_lead=0", "--segment_duration=1",
        ], cwd=root, check=True, capture_output=True, timeout=15)
        return (root / "audio.mp4").read_bytes()


def cbcs_inputs(origin):
    """Package fresh synthetic test tracks with independent CBCS keys."""
    import secrets
    import shutil
    if not shutil.which("packager"):
        raise SystemExit("Install Shaka Packager on PATH for mse-cbcs")
    tracks = {}
    keys = []
    origin.packet_hashes = {}
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for kind, signal, options in [
            ("video", "testsrc2=size=128x96:rate=24",
             ["-c:v", "libx264", "-profile:v", "main", "-level", "3.0", "-bf", "0", "-g", "48"]),
            ("audio", "sine=sample_rate=48000", ["-c:a", "aac"]),
        ]:
            subprocess.run([
                "ffmpeg", "-v", "error", "-f", "lavfi", "-i", signal, "-t", "5",
                *options, "-use_editlist", "0", "-y", "clear.mp4",
            ], cwd=root, check=True, timeout=15)
            packets = subprocess.check_output([
                "ffprobe", "-v", "error", "-show_packets", "-show_data_hash", "sha256",
                "-show_entries", "packet=data_hash", "-of", "json", "clear.mp4",
            ], cwd=root, timeout=10)
            origin.packet_hashes[kind] = [p["data_hash"] for p in json.loads(packets)["packets"]]
            kid, key = secrets.token_bytes(16), secrets.token_bytes(16)
            keys.append(dict(kid=list(kid), key=list(key)))
            (root / "flags").write_text(f"--keys=label=:key_id={kid.hex()}:key={key.hex()}\n")
            subprocess.run([
                "packager", f"in=clear.mp4,stream={kind},output={kind}.mp4",
                "--enable_raw_key_encryption", "--protection_scheme=cbcs", "--flagfile=flags",
                "--clear_lead=0", "--segment_duration=2",
            ], cwd=root, check=True, capture_output=True, timeout=15)
            tracks[kind] = (root / (kind + ".mp4")).read_bytes()
    # A full-sample constant-IV fragment needs no auxiliary records.
    # Omit the first count-only senc while retaining later boxes and offsets.
    empty = b"\0\0\0\x10senc" + bytes(4)
    assert tracks["audio"].count(empty) >= 2
    tracks["audio"] = tracks["audio"].replace(empty, empty.replace(b"senc", b"free"), 1)
    tracks["test-keys"] = json.dumps(keys).encode()
    return tracks


def encrypted_tracks(origin, stream):
    with urlopen(stream["url"], timeout=5) as response:
        mpd = ElementTree.fromstring(response.read())

    if origin.rotation:
        periods = mpd.findall("{*}Period")
        assert [p.attrib["start"] for p in periods] == ["PT0S", "PT2S", "PT4S"]
        for period, length in zip(periods, [2, 2, 1]):
            assert float(period.attrib["duration"][2:-1]) == length
            tracks = period.findall("{*}AdaptationSet")
            assert sorted(t.attrib["contentType"] for t in tracks) == ["audio", "video"]
            for track in tracks:
                template = track.find(".//{*}SegmentTemplate")
                start = int(period.attrib["start"][2:-1]) * int(template.attrib["timescale"])
                assert int(template.attrib["presentationTimeOffset"]) == start
                assert int(template.find("{*}SegmentTimeline/{*}S").attrib["t"]) == start
    for track in mpd.findall(".//{*}AdaptationSet"):
        kind = track.attrib["contentType"]
        assert track.find("{*}ContentProtection").attrib["value"] == ("cbcs" if origin.cbcs else "cenc")
        data = bytearray()
        for path in segment_urls(track.find(".//{*}SegmentTemplate")):
            with urlopen(urljoin(stream["url"], path), timeout=5) as response:
                data.extend(response.read())
        if origin.encoded_chunks:
            assert b"tenc" in data and b"senc" in data
        elif data != origin.fragments[kind]:
            raise AssertionError(f"encrypted {kind} changed in transit")
        yield kind, track, data


def check_browser_keys(cast, channel, read):
    """Sample both decoder counters across the two- and four-second keyframes."""
    def play_through(audio=0, frames=0):
        for position in (1.3, 3.3, 4.4):
            wait_for(f"encrypted playback at {position}s", lambda: read()["time"] >= position)
            info = read()
            assert info["encrypted"] and info["mse"] and info["ready"] >= 3, info
            assert not info["failedSegments"] and not info["errors"], info
            assert info["audioBytes"] > audio and info["frames"] - info["dropped"] > frames, info
            audio, frames = info["audioBytes"], info["frames"] - info["dropped"]
        print("decoded audio bytes and video frames", audio, frames, flush=True)
        return audio, frames

    before = play_through()
    session = cast.media_controller.status.media_session_id
    media_request(cast, "SEEK", currentTime=0.5)
    wait_for("backward seek", lambda: 0.4 <= read()["time"] < 1.3)
    play_through(*before)
    assert session is not None and session == cast.media_controller.status.media_session_id
    channel.send_message({"type": "close"}, inc_session_id=True)
    wait_for("browser session closure", lambda: "closed" in channel.received)
    media_request(cast, "STOP")
    print("PASS Chrome Clear Key rejection, recovery, audio and video, backward seek and closure")


def exercise_cenc(cast, origin):
    """Check encrypted delivery through the player bridge."""
    from urllib.request import Request
    launch(cast, IDS["default"])
    direct = bool(getattr(origin, "eme_profiles", None))
    clear_key = hasattr(origin, "wpt_scripts")
    channel = send(cast, "urn:x-cast:test.fragments", {
        "chunks": origin.encoded_chunks, "rotation": origin.rotation, "surroundCodec": origin.surround_codec,
        "sampleGroups": origin.sample_groups, "cbcs": origin.cbcs, "browser": bool(origin.browser_probe),
        "type": "start", "direct": direct, "late": getattr(origin, "late", False), "clearKey": clear_key,
    })
    try:
        wait_for("initialization data", lambda: bool(channel.received))
        assert "encrypted" in channel.received, "missing or incorrect encrypted events"
        config = getattr(origin, "profile_config", {}).get("cast", {}).get("device_capabilities", {})
        expected = config.get("is_cbcs_supported", True if origin.cbcs or origin.browser_probe else None)
        assert origin.cbcs_header is expected, "CBCS device header"
        assert channel.received["encrypted"].get("cbcs") is expected, "CBCS Cast capability"
        if origin.browser_probe:
            return check_browser_keys(cast, channel, origin.browser_probe["read"])
        wait_for("encrypted load", lambda: hasattr(origin, "stream"))
        stream = origin.stream
        if not clear_key:
            assert {kind for kind, _, _ in encrypted_tracks(origin, stream)} == {"video", "audio"}
        if direct:
            assert not origin.premature, "load sent before the player accepted MediaKeys"
            assert stream["eme"] == origin.attachment and "drm" not in stream
            if clear_key:
                wait_for("decoded playback", lambda: "played" in channel.received)
                status = media_request(cast, "GET_STATUS")["status"][0]
                assert status["playerState"] == "PLAYING" and status["currentTime"] >= 4
                channel_session = status["mediaSessionId"]
                media_request(cast, "SEEK", currentTime=2)
                wait_for("encrypted seek and closure", lambda: "closed" in channel.received or "invalidSeek" in channel.received)
                assert "closed" in channel.received
                status = media_request(cast, "GET_STATUS")["status"][0]
                assert status["mediaSessionId"] == channel_session and 2 <= status["currentTime"] < 2.5
                media_request(cast, "STOP")
                expect_error(stream["url"], 404)
                if origin.rotation:
                    print("PASS two Clear Key sessions, three DASH periods, 300 decoded frames and backward seek")
                elif origin.sample_groups:
                    print("PASS two Clear Key sessions, rotation every ten samples, 120 matching frames and seek")
                elif origin.surround_codec:
                    print("PASS Clear Key", origin.surround_codec, "5.1, 160 decoded frames, seek and closure")
                else:
                    print("PASS Clear Key license, decoded audio and video, backward seek and closure")
                return
            wait_for("player waiting for key", lambda: "waitingForKey" in channel.received or "invalidWait" in channel.received)
            assert "invalidWait" not in channel.received
            media_request(cast, "STOP")
            expect_error(stream["url"], 404)
            print("PASS encrypted DASH bound to the acknowledged MediaKeys attachment")
            return
        assert "eme" not in stream
        drm = stream.get("drm")
        assert drm and drm["system"] == "com.widevine.alpha", "missing MSE license configuration"
        assert drm["licenseUrl"].startswith("http://127.0.0.1:")
        expect_error(Request(drm["licenseUrl"], data=bytes([0, 255])), 502)
        wait_for("challenge hook", lambda: "challenge" in channel.received)
        media_request(cast, "STOP")
        expect_error(stream["url"], 404)
        expect_error(Request(drm["licenseUrl"], data=bytes([0, 255])), 404)
    finally:
        cast.unregister_handler(channel)
    print("PASS encrypted DASH delivery and synthetic license rejection (no CDM)")
