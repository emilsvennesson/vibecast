"""Run upstream Media Source HTML tests in Vibecast's QuickJS runtime."""
import argparse
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from html import escape
import json
import os
from pathlib import Path
import shutil
import subprocess
import threading
import tempfile

ROOT = Path(__file__).resolve().parents[2]
REVISION = "2aa891eb3024f058cba64dd21b947b49320ecafd"


def checkout(path):
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=path.parent) as tmp:
            repo = Path(tmp) / "wpt"
            subprocess.run(["git", "clone", "--depth=1", "--filter=blob:none", "--no-checkout",
                            "https://github.com/web-platform-tests/wpt.git", str(repo)], check=True)
            subprocess.run(["git", "sparse-checkout", "set", "media-source", "resources"], cwd=repo, check=True)
            subprocess.run(["git", "fetch", "--depth=1", "origin", REVISION], cwd=repo, check=True)
            subprocess.run(["git", "checkout", "--detach", REVISION], cwd=repo, check=True)
            repo.rename(path)
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=path, text=True).strip()
    if head != REVISION:
        raise SystemExit(f"Expected WPT {REVISION}, found {head}")
    dependencies = ["interfaces", "service-workers/service-worker/resources", "encrypted-media/util"]
    if any(not (path / dep).exists() for dep in dependencies):
        subprocess.run(["git", "sparse-checkout", "add", *dependencies], cwd=path, check=True)
    # A few tests use shared clips outside media-source. Avoid downloading
    # the entire WPT media collection for those three resources.
    clips = ["media/white.mp4", "media/white.webm", "media/iamf_alternating_sine_waves_stereo.mp4"]
    missing = [clip for clip in clips if not (path / clip).exists()]
    if missing:
        subprocess.run(["git", "checkout-index", "--ignore-skip-worktree-bits", "--", *missing],
                       cwd=path, check=True)


class Fixture(SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        # Match the rewrite in upstream tools/serve/serve.py.
        if self.path == "/resources/WebIDLParser.js":
            self.path = "/resources/webidl2/lib/webidl2.js"
        if self.path in self.server.wrappers:
            body = self.server.wrappers[self.path]
        elif self.path == "/resources/testharness.js":
            # Use WPT's JS shell environment, which needs no browser window
            # hierarchy. Restore the receiver document before running tests.
            body = (b"globalThis.wptDoc = document; delete globalThis.document;\n"
                    + (Path(self.directory) / "resources/testharness.js").read_bytes()
                    + b"\nglobalThis.document = globalThis.wptDoc; delete globalThis.wptDoc;")
        elif self.path == "/resources/testharnessreport.js":
            body = Path(__file__).with_name("report.js").read_bytes()
            if self.server.serial:
                body += b"\n" + Path(__file__).with_name("serial.js").read_bytes()
        else:
            return super().do_GET()
        self.send_response(200)
        self.send_header("Content-Type", "text/html" if self.path.endswith(".html") else "text/javascript")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", action="store_true", help="Run callback-style async tests one at a time")
    parser.add_argument("--checkout", type=Path, default=ROOT / "target/wpt" / REVISION)
    parser.add_argument("pages", nargs="*", help="HTML filenames under media-source (default all)")
    parser.add_argument("--decode", action=argparse.BooleanOptionalAction, default=True,
                        help="decode DASH tracks with ffprobe (default on)")
    args = parser.parse_args()
    if args.decode and not shutil.which("ffprobe"):
        parser.error("install ffprobe or use --no-decode for startup checks")
    checkout(args.checkout)
    root = args.checkout / "media-source"
    pages = [p.relative_to(root).as_posix() for p in root.rglob("*.html")
             if "testharness.js" in p.read_text()]
    wrappers = {}
    for script in [*root.rglob("*.window.js"), *root.rglob("*.any.js")]:
        sources = ["/resources/testharness.js", "/resources/testharnessreport.js"]
        sources.extend(line.split("=", 1)[1] for line in script.read_text().splitlines()
                       if line.startswith("// META: script="))
        sources.append(script.name)
        name = script.relative_to(root).with_suffix(".html").as_posix()
        tags = "".join(f'<script src="{escape(s)}"></script>' for s in sources)
        if script.name.endswith(".any.js"):
            # Match WPT's AnyHtmlHandler for the window variant.
            tags = ("<script>self.GLOBAL = {isWindow:()=>true, isWorker:()=>false, "
                    "isShadowRealm:()=>false};</script>" + tags)
        wrappers["/media-source/" + name] = f"<!DOCTYPE html><body>{tags}</body>".encode()
        pages.append(name)
    pages.sort()
    if not pages or set(args.pages) - set(pages):
        parser.error("Missing checkout or unknown HTML page")
    selected = args.pages or pages
    with ThreadingHTTPServer(("127.0.0.1", 0), partial(Fixture, directory=args.checkout)) as server:
        server.wrappers = wrappers
        server.serial = args.serial
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = dict(os.environ, WPT_PORT=str(server.server_port),
                   WPT_DECODE=str(int(args.decode)), WPT_PAGES="\n".join(selected))
        run = subprocess.run(["cargo", "test", "--locked", "-p", "vibecast-runtime", "--lib",
                              "worker::wpt::media_source", "--", "--ignored", "--exact", "--nocapture"],
                             cwd=ROOT, env=env, text=True, stdout=subprocess.PIPE)
        server.shutdown()
    reports = {}
    for line in run.stdout.splitlines():
        if line.startswith("WPT "):
            _, name, result = line.split(" ", 2)
            reports[name] = json.loads(result)
            print(line)
    if len(reports) != len(selected):
        raise SystemExit("Missing WPT results\n" + run.stdout)
    completed = sum(bool(r and r.get("complete")) for r in reports.values())
    passed = sum(bool(r and r.get("ok")) for r in reports.values())
    print(f"{passed}/{len(selected)} pages passed, {completed - passed} failed, "
          f"{len(selected) - completed} incomplete or unable to start")
    raise SystemExit(run.returncode)


if __name__ == "__main__":
    main()
