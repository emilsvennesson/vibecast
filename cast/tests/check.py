"""Check package version alignment, release routing and README examples without publishing."""
import json
import os
from pathlib import Path
import re
import tempfile
import tomllib
import zipfile

from release import verify

packages = json.loads(Path("release-please-config.json").read_text())["packages"]
manifest = json.loads(Path(".release-please-manifest.json").read_text())
version = manifest["cast"]
assert tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"] == manifest["."]
if os.environ.get("TAG"):
    assert os.environ["TAG"] == f"cast-v{version}"
updated = {Path("cast") / entry["path"] for entry in packages["cast"]["extra-files"]}
assert updated == set(Path("cast").glob("*/Cargo.toml")) - {Path("cast/examples/Cargo.toml")}
for path in updated:
    assert tomllib.loads(path.read_text())["package"]["version"] == version, path
assert packages["cast"]["include-component-in-tag"]
assert packages["cast"]["component"] == "cast"
excluded = packages["."]["exclude-paths"]
for path, app, library in [
    ("crates/vibecast-apps-svtplay/src/lib.rs", True, False),
    ("cast/python/cast_receiver/media.py", False, True),
    ("cast/cast-receiver/src/router.rs", True, True),
]:
    assert path.startswith("cast/") == library
    assert (not any(path.startswith(prefix + "/") for prefix in excluded)) == app

readme = Path("README.md").read_text()
for link in re.findall(r"\]\(([^)]+)\)", readme):
    if "://" in link:
        continue
    file, _, anchor = link.partition("#")
    source = Path(file or "README.md")
    assert source.exists(), link
    if anchor:
        headings = re.findall(r"^#+ (.+)$", source.read_text(), re.M)
        assert anchor in {re.sub(r"[^\w -]", "", h.lower()).replace(" ", "-") for h in headings}, link
for language, path in [("rust", "src/main.rs"), ("python", "dashboard.py")]:
    snippet = Path("cast/README.md").read_text().split("```" + language + "\n", 1)[1].split("```", 1)[0]
    normalize = lambda text: " ".join(text.split())
    assert normalize(snippet) in normalize((Path("cast/examples") / path).read_text()), language

# Exercise the exact publication gate with synthetic archives, never uploaded.
with tempfile.TemporaryDirectory() as tmp:
    folder = Path(tmp)
    for platform, suffix in (("linux_x86_64", "so"), ("macosx_11_0_arm64", "dylib")):
        (folder / platform).mkdir()
        path = folder / platform / f"cast_receiver-{version}-py3-none-{platform}.whl"
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr(f"cast_receiver-{version}.dist-info/METADATA",
                             f"Name: cast-receiver\nVersion: {version}\n")
            archive.writestr(f"cast_receiver/libcast_receiver_ffi.{suffix}", b"")
            archive.writestr("cast_receiver/cast_receiver_ffi.py", b"")
        if suffix == "so":
            try:
                verify(f"cast-v{version}", folder)
            except ValueError:
                pass
            else:
                raise AssertionError("a missing wheel should block promotion")
    verify(f"cast-v{version}", folder)
    assert len((folder / "SHA256SUMS").read_text().splitlines()) == 2
