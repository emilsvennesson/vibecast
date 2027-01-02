"""Build the native library and package only matching bindings and wrapper files."""
import argparse
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import tomllib

root = Path(__file__).resolve().parents[2]
parser = argparse.ArgumentParser()
parser.add_argument("--debug", action="store_true")
args = parser.parse_args()
profile = "debug" if args.debug else "release"
version = tomllib.loads((root / "cast/cast-receiver-ffi/Cargo.toml").read_text())["package"]["version"]
target = root / "target"
out = target / "wheels"
out.mkdir(parents=True, exist_ok=True)
if sys.platform == "darwin" and platform.machine() == "arm64":
    suffix, tag = "dylib", "macosx_11_0_arm64"
elif sys.platform == "linux" and platform.machine() == "x86_64":
    suffix, tag = "so", "linux_x86_64"
else:
    raise SystemExit("Supported builds: Apple Silicon and x86_64 Linux")


def run(*cmd):
    subprocess.run(cmd, check=True, cwd=root)


run("cargo", "build", "--locked", "-p", "cast-receiver-ffi", *([] if args.debug else ["--release"]))
run("cargo", "build", "--locked", "-p", "uniffi-bindgen")
lib = target / profile / f"libcast_receiver_ffi.{suffix}"
with tempfile.TemporaryDirectory() as tmp:
    package = Path(tmp) / "cast_receiver"
    package.mkdir()
    for path in (root / "cast/python/cast_receiver").glob("*.py"):
        shutil.copy(path, package)
    run(target / "debug/uniffi-bindgen", "generate", "--library", lib,
        "--language", "python", "--out-dir", package)
    shutil.copy(lib, package)
    info = Path(tmp) / f"cast_receiver-{version}.dist-info"
    info.mkdir()
    license_id = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["package"]["license"]
    licenses = info / "licenses"
    licenses.mkdir()
    for name in ("LICENSE", "NOTICE"):
        shutil.copy(root / name, licenses)
    (info / "METADATA").write_text(
        f"Metadata-Version: 2.4\nName: cast-receiver\nVersion: {version}\nRequires-Python: >=3.11\n"
        f"License-Expression: {license_id}\nLicense-File: LICENSE\nLicense-File: NOTICE\n")
    (info / "WHEEL").write_text(
        f"Wheel-Version: 1.0\nGenerator: cast-receiver\nRoot-Is-Purelib: false\nTag: py3-none-{tag}\n")
    run(sys.executable, "-m", "wheel", "pack", tmp, "-d", out)
