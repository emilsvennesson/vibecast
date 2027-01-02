"""Generate and verify one synthetic Clear Key video with intra-fragment rotation."""
import json
from pathlib import Path
import secrets
import shutil
import subprocess
import tempfile
from xml.etree import ElementTree


def run(root, *args):
    return subprocess.run(args, cwd=root, capture_output=True, timeout=15, check=True).stdout


def config(root, keys):
    entries = "".join(f'<key KID="0x{kid.hex()}" value="0x{key.hex()}"/>' for kid, key in keys.items())
    (root / "test.xml").write_text(
        '<GPACDRM type="CENC AES-CTR"><CrypTrack trackID="1" IsEncrypted="1" IV_size="16" '
        f'first_IV="0x{secrets.token_hex(16)}" keyRoll="roll=10">{entries}</CrypTrack></GPACDRM>'
    )


def frames(root, name):
    return run(root, "ffmpeg", "-v", "error", "-xerror", "-i", name,
               "-fps_mode", "passthrough", "-f", "framehash", "-")


def generate(origin):
    if not shutil.which("MP4Box"):
        raise SystemExit("Install GPAC MP4Box on PATH for mse-cenc-groups")
    keys = {secrets.token_bytes(16): secrets.token_bytes(16) for _ in range(2)}
    origin.video_ids = list(keys)
    origin.fragments["test-keys"] = json.dumps([
        dict(kid=list(kid), key=list(key)) for kid, key in keys.items()
    ]).encode()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        config(root, keys)
        run(root, "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=128x96:rate=24",
            "-frames:v", "120", "-c:v", "libx264", "-profile:v", "main", "-level", "3.0",
            "-bf", "0", "-g", "48", "-sc_threshold", "0", "clear.mp4")
        origin.reference_frames = frames(root, "clear.mp4")
        run(root, "MP4Box", "-crypt", "test.xml", "clear.mp4", "-out", "crypt.mp4")
        run(root, "MP4Box", "-dash", "2000", "-frag", "2000", "-profile", "live",
            "-out", "manifest.mpd", "crypt.mp4")
        init = (root / "crypt_dashinit.mp4").read_bytes()
        segments = [(root / f"crypt_dash{i}.m4s").read_bytes() for i in range(1, 4)]
        origin.fragments["video"] = init + b"".join(segments)


def verify(origin, data, installed):
    # Only the locally generated fixture, using keys from the two live sessions.
    assert data == origin.fragments["video"]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        config(root, {kid: installed[kid] for kid in origin.video_ids})
        (root / "track.mp4").write_bytes(data)
        boxes = ElementTree.fromstring(run(root, "MP4Box", "-diso", "-std", "track.mp4"))
        groups = boxes.findall(".//{*}SampleGroupBox[@grouping_type='seig']")
        assert len(groups) == 3
        indices = []
        for group in groups:
            assert len(group) > 1
            for entry in group:
                indices.extend([int(entry.attrib["group_description_index"])] * int(entry.attrib["sample_count"]))
        assert indices == [i // 10 % 2 for i in range(120)]
        run(root, "MP4Box", "-decrypt", "test.xml", "track.mp4", "-out", "decoded.mp4")
        assert frames(root, "decoded.mp4") == origin.reference_frames
        report = run(root, "ffprobe", "-v", "error", "-show_frames", "-show_entries",
                     "frame=pts_time", "-of", "json", "decoded.mp4")
        times = [float(f["pts_time"]) for f in json.loads(report)["frames"]]
        assert len(times) == 120 and all(abs(t - i / 24) < 1e-6 for i, t in enumerate(times))
        return times
