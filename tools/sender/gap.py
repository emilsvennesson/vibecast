"""Measure decoded audio with FFmpeg or a private Chrome or Kodi fixture."""

import io
import json
import math
import shutil
import tempfile
import time
import uuid
import struct
import subprocess
import wave
from pathlib import Path
from urllib.request import urlopen

from sender import IDS, launch, wait_for


def tone(right, seconds):
    # Whole 375 Hz cycles start half a sample past zero. Each channel
    # identifies one item at the transition, even for a sub-quantum gap.
    output = io.BytesIO()
    cycle = bytearray()
    for i in range(128):
        value = round(4096 * math.sin(math.tau * (i + 0.5) / 128))
        cycle.extend(
            struct.pack("<hh", 0, value) if right else struct.pack("<hh", value, 0)
        )
    with wave.open(output, "wb") as track:
        track.setparams((2, 2, 48000, 0, "NONE", ""))
        track.writeframes(cycle * (375 * seconds))
    return output.getvalue()


def pages(bridge, seconds):
    # Load the actual embedded assets. Only point the socket back at the
    # fixture bridge and attach the meter before the player registers.
    root = f"http://127.0.0.1:{bridge}"
    with urlopen(root, timeout=5) as response:
        html = response.read()
    with urlopen(root + "/player.js", timeout=5) as response:
        script = response.read().replace(
            b"window.location.host", f'"127.0.0.1:{bridge}"'.encode()
        )
    bootstrap = b"""<script type="module">
      const context = new AudioContext({sampleRate:48000});
      await context.audioWorklet.addModule('/meter.js');
      const meter = new AudioWorkletNode(context, 'meter');
      meter.port.onmessage = ({data}) => fetch('/measured/' + data.join('/'));
      const video = document.querySelector('video');
      let source, element;
      video.addEventListener("loadedmetadata", () => {
        source?.disconnect();
        source = video.srcObject ? context.createMediaStreamSource(video.srcObject) :
          (element ??= context.createMediaElementSource(video));
        source.connect(meter);
      });
      meter.connect(context.destination);
      await context.resume();
      await import('/player.js');
    </script>"""
    return {
        "/meter": (
            "text/html",
            html.replace(b'<script defer src="/player.js"></script>', bootstrap),
        ),
        "/player.js": ("text/javascript", script),
        "/meter.js": (
            "text/javascript",
            Path(__file__).with_name("meter.js").read_bytes(),
        ),
        **clips(seconds),
    }


def clips(seconds):
    left = tone(False, seconds)
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "tone.flac"
        subprocess.run(
            ["ffmpeg", "-v", "error", "-i", "pipe:0", str(path)], input=left, check=True
        )
        flac = path.read_bytes()
    return {
        "/left.wav": ("audio/wav", left),
        "/right.wav": ("audio/wav", tone(True, seconds)),
        "/left.flac": ("audio/flac", flac),
    }


def decode(media, right, seconds):
    assert media["gapless"] and media["autoplay"] and media["startTime"] == 0
    with urlopen(media["streams"][0]["url"], timeout=5) as response:
        pcm = subprocess.check_output([
            "ffmpeg", "-v", "error", "-xerror", "-i", "pipe:0", "-f", "s16le", "pipe:1",
        ], input=response.read(), timeout=5)
    with wave.open(io.BytesIO(tone(right, seconds))) as reference:
        assert pcm == reference.readframes(reference.getnframes()), "decoded samples differ"


def headless(ws, seconds):
    # Keep one continuous clock. Waiting for a promotion must not extend
    # the next item's preparation window.
    def receive(until):
        while time.monotonic() < until:
            try:
                cmd = json.loads(ws.recv(timeout=max(0, until - time.monotonic())))
            except TimeoutError:
                return None
            if cmd["type"] in ("load", "preload", "stop"):
                return cmd
        return None

    for index in range(3):
        cmd = receive(time.monotonic() + 10)
        assert cmd and cmd["type"] == "load", "expected queue item"
        media = cmd["media"]
        assert media["autoplay"] and media["startTime"] == 0
        if index == 0:
            session = cmd["sessionId"]
            decode(media, False, seconds)
            start = time.monotonic()
        else:
            assert cmd["sessionId"] == session and media["preloadId"] == prepared["preloadId"]
            assert media["streams"] == prepared["media"]["streams"]
        deadline = start + (index + 1) * seconds
        report = dict(type="state", sessionId=session, loadId=media["loadId"], duration=seconds)
        ws.send(json.dumps(dict(report, playerState="PLAYING", currentTime=0)))
        if index < 2:
            assert media["gapless"]
            prepared = receive(deadline)
            assert prepared and prepared["type"] == "preload", "missing successor"
            assert prepared["sessionId"] == session and prepared.get("media")
            decode(prepared["media"], index == 0, seconds)
            margin = deadline - time.monotonic()
            assert margin > 0, "late decode"
            print(f"Item {index+2} decoded {margin:.3f}s before transition")
        assert receive(deadline) is None, "unexpected queue change before transition"
        ws.send(json.dumps(dict(report, playerState="IDLE", idleReason="FINISHED",
                                currentTime=seconds)))


def exercise(cast, origin, request):
    launch(cast, IDS["default"])
    items = [
        {
            "media": {
                "contentId": origin.root + path,
                "contentType": origin.meter[path][0],
            }
        }
        for path in ("/left.wav", "/right.wav", "/left.flac")
    ]
    request(cast, "QUEUE_LOAD", items=items)
    if hasattr(origin, "queue_socket"):
        headless(origin.queue_socket, origin.seconds)
        wait_for("end of audio queue", lambda: cast.media_controller.status.player_state == "IDLE"
                 and cast.media_controller.status.idle_reason == "FINISHED")
        print(f"PASS two prepared promotions, {3*origin.seconds*48000} exact stereo frames")
        return
    if hasattr(origin, "read_signal"):
        wait_for(
            "Kodi playback",
            lambda: cast.media_controller.status.player_state == "PLAYING",
            20,
        )
        # Queue promotion also reports IDLE with extendedStatus LOADING.
        # Reading the sink there truncates the recording during the next track.
        wait_for(
            "end of audio queue",
            lambda: (cast.media_controller.status.player_state == "IDLE"
                     and cast.media_controller.status.idle_reason == "FINISHED"),
            35,
        )
        time.sleep(2)
        origin.gaps = measure(origin.read_signal(), origin.seconds * 48000)
    else:
        wait_for(
            "decoded left, right and left channels", lambda: len(origin.gaps) == 3, 32
        )
        assert origin.gaps[2][1] == origin.seconds * 48000, origin.gaps
    for i, label in enumerate(("PCM to PCM", "PCM to FLAC")):
        frames, samples = origin.gaps[i]
        expected = origin.seconds * 48000
        assert samples == expected, (label, samples)
        print(
            f"{label} gap {frames} frames ({frames / 48:.2f} ms at 48 kHz), "
            f"{samples}/{expected} signal frames in preceding clip"
        )
    if origin.seconds == 7:
        assert all(origin.gaps[i][0] == 0 for i in range(2)), "gapless handoff required"
    wait_for(
        "natural end of audio queue",
        lambda: cast.media_controller.status.player_state == "IDLE",
        10,
    )


def measure(raw, expected):
    # Reject silence and low-level dither. Identify tracks by their active side.
    regions = []
    for frame, (left, right) in enumerate(struct.iter_unpack("<hh", raw)):
        if max(abs(left), abs(right)) < 32:
            continue
        side = int(abs(right) > abs(left))
        if not regions or regions[-1][0] != side:
            regions.append([side, frame, frame, 0])
        regions[-1][2] = frame
        regions[-1][3] += 1
    assert [r[0] for r in regions] == [0, 1, 0], regions[:6]
    assert regions[-1][3] == expected, regions[-1]
    return [(b[1] - a[2] - 1, a[3]) for a, b in zip(regions, regions[1:])]


def kodi(stack, origin, bridge, installed):
    root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
    addons = root / "addons"
    tools = Path(__file__).parent
    for name in ("script.module.websocket", "script.module.inputstreamhelper"):
        shutil.copytree(Path(installed) / name, addons / name)
    shutil.copytree(
        tools.parents[1] / "kodi/service.vibecast",
        addons / "service.vibecast",
        ignore=shutil.ignore_patterns("__pycache__", "tests"),
    )
    shutil.copy(tools / "kodi-gap.sh", root)
    name = "vibecast-gap-" + uuid.uuid4().hex
    if origin.measure_switch:
        import track_probe
        track_probe.kodi(addons, origin)
    else:
        origin.meter = clips(origin.seconds)
    origin.read_signal = lambda: subprocess.check_output(
        ["docker", "exec", name, "cat", "/output/audio.raw"], timeout=10
    )
    subprocess.run(
        [
            "docker",
            "run",
            "--init",
            "--rm",
            "-d",
            "--name",
            name,
            "-v",
            f"{root}:/fixture:ro",
            "--tmpfs", "/output:size=32m",
            "vibecast-kodi22",
            "sh",
            "/fixture/kodi-gap.sh",
            str(bridge),
            str(origin.server_port),
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    stack.callback(
        subprocess.run, ["docker", "rm", "-f", name], stdout=subprocess.DEVNULL
    )
