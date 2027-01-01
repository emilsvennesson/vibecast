"""Measure post-decode audio gaps on a private browser fixture."""

import io
import math
import struct
import subprocess
import wave
from pathlib import Path
from urllib.request import urlopen

from sender import IDS, launch, wait_for


def tone(right):
    # Whole 375 Hz cycles start half a sample past zero. Each channel
    # identifies one item at the transition, even for a sub-quantum gap.
    output = io.BytesIO()
    cycle = bytearray()
    for i in range(128):
        value = round(4096 * math.sin(math.tau * (i + 0.5) / 128))
        cycle.extend(struct.pack("<hh", 0, value) if right else struct.pack("<hh", value, 0))
    with wave.open(output, "wb") as track:
        track.setparams((2, 2, 48000, 0, "NONE", ""))
        track.writeframes(cycle * 750)
    return output.getvalue()


def pages(bridge):
    # Load the actual embedded assets. Only point the socket back at the
    # fixture bridge and attach the meter before the player registers.
    root = f"http://127.0.0.1:{bridge}"
    with urlopen(root, timeout=5) as response:
        html = response.read()
    with urlopen(root + "/player.js", timeout=5) as response:
        script = response.read().replace(b"window.location.host", f'"127.0.0.1:{bridge}"'.encode())
    bootstrap = b"""<script type="module">
      const context = new AudioContext({sampleRate:48000});
      await context.audioWorklet.addModule('/meter.js');
      const meter = new AudioWorkletNode(context, 'meter');
      meter.port.onmessage = ({data}) => fetch('/measured/' + data.join('/'));
      context.createMediaElementSource(document.querySelector('video')).connect(meter);
      meter.connect(context.destination);
      await context.resume();
      await import('/player.js');
    </script>"""
    left = tone(False)
    flac = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", "pipe:0", "-f", "flac", "pipe:1"],
        input=left, capture_output=True, check=True,
    ).stdout
    return {
        "/meter": ("text/html", html.replace(b'<script defer src="/player.js"></script>', bootstrap)),
        "/player.js": ("text/javascript", script),
        "/meter.js": ("text/javascript", Path(__file__).with_name("meter.js").read_bytes()),
        "/left.wav": ("audio/wav", left),
        "/right.wav": ("audio/wav", tone(True)),
        "/left.flac": ("audio/flac", flac),
    }


def exercise(cast, origin, request):
    launch(cast, IDS["default"])
    items = [
        {"media": {"contentId": origin.root + path, "contentType": origin.meter[path][0]}}
        for path in ("/left.wav", "/right.wav", "/left.flac")
    ]
    request(cast, "QUEUE_LOAD", items=items)
    wait_for("decoded left, right and left channels", lambda: len(origin.gaps) == 2, 25)
    for i, label in enumerate(("PCM to PCM", "PCM to FLAC")):
        frames, samples = origin.gaps[i]
        assert 95000 <= samples <= 97000, (label, samples)
        print(
            f"{label} gap {frames} frames ({frames / 48:.2f} ms at 48 kHz), "
            f"{samples}/96000 signal frames in preceding clip"
        )
    wait_for("natural end of audio queue", lambda: cast.media_controller.status.player_state == "IDLE", 10)
