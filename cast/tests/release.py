"""Verify artifacts from both runners before allowing a Cast draft to go live."""
from email.parser import BytesParser
import hashlib
from pathlib import Path
import sys
import zipfile


def verify(tag, directory):
    version = tag.removeprefix("cast-v")
    expected = {f"cast_receiver-{version}-py3-none-{platform}.whl"
                for platform in ("linux_x86_64", "macosx_11_0_arm64")}
    wheels = sorted(directory.glob("*/*.whl"))
    if not tag.startswith("cast-v") or sorted(expected) != sorted(w.name for w in wheels):
        raise ValueError(f"Expected one wheel for each supported platform at {tag}")
    checksums = []
    for path in wheels:
        with zipfile.ZipFile(path) as wheel:
            meta = BytesParser().parsebytes(wheel.read(f"cast_receiver-{version}.dist-info/METADATA"))
            if meta["Version"] != version or meta["Name"] != "cast-receiver":
                raise ValueError(f"Wrong package metadata in {path.name}")
            suffix = "so" if "linux" in path.name else "dylib"
            wheel.getinfo(f"cast_receiver/libcast_receiver_ffi.{suffix}")
            wheel.getinfo("cast_receiver/cast_receiver_ffi.py")
        with path.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        checksums.append(f"{digest}  {path.name}\n")
    (directory / "SHA256SUMS").write_text("".join(checksums))


if __name__ == "__main__":
    verify(sys.argv[1], Path(sys.argv[2]))
