"""Measure a decoded or rendered MSE transition against deterministic 48 kHz noise."""
import subprocess
import time

import numpy as np

SIGNAL = "anoisesrc=sample_rate=48000:seed=412:amplitude=0.1"


def check(origin):
    # The disposable container's private PulseAudio sink has two channels.
    time.sleep(1)
    samples = np.frombuffer(origin.read_signal(), "<i2")[::2]
    assert np.any(samples), "No audio from the Docker test player"
    compare(samples, "Rendered")


def check_fragments(data):
    pcm = subprocess.check_output([
        "ffmpeg", "-v", "error", "-xerror", "-f", "mov", "-i", "pipe:0",
        "-map", "0:a:0", "-f", "s16le", "-",
    ], input=data, timeout=20)
    compare(np.frombuffer(pcm, "<i2"), "Decoded")


def compare(samples, label):
    reference = subprocess.check_output([
        "ffmpeg", "-v", "error", "-f", "lavfi", "-i", SIGNAL, "-t", "12", "-f", "s16le", "-",
    ])
    measure(samples.astype(np.float32), np.frombuffer(reference, "<i2").astype(np.float32), label)


def measure(samples, reference, label="Rendered"):
    offsets = []
    # Match short windows 100 ms before and 50 ms after the six-second cut.
    before, after = 6 * 48000 - 4800, 6 * 48000 + 2400
    for pos in (before, after):
        probe = reference[pos:pos+2048]
        match = np.correlate(samples, probe, mode="valid")
        index = int(np.argmax(match))
        captured = samples[index:index+len(probe)]
        assert np.any(captured), "Missing signal"
        score = match[index] / (np.linalg.norm(probe) * np.linalg.norm(captured))
        assert score > 0.3, (pos, score)
        offsets.append(index - pos)
    delta = offsets[1] - offsets[0]
    region = samples[offsets[0]+before:offsets[1]+after]
    active = np.flatnonzero(np.abs(region) > 32)
    assert len(active) > 1, "Missing switch audio"
    silence = int(np.diff(active).max()) - 1
    print(f"{label} switch at 48 kHz: {delta:+d} frames ({delta/48:+.3f} ms), longest quiet run {silence}")
    assert delta == 0, "Audio was repeated or dropped at the switch"
    assert silence < 48, "At least one millisecond of silence at the switch"
