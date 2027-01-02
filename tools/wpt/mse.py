"""Run upstream Media Source and Encrypted Media HTML tests in Vibecast's QuickJS runtime."""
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


def checkout(path, suite):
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
    if suite == "media-capabilities":
        dependencies.append(suite)
    if suite == "encrypted-media":
        dependencies += ["encrypted-media/scripts", "encrypted-media/resources", "encrypted-media/polyfill"]
    if any(not (path / dep).exists() for dep in dependencies):
        subprocess.run(["git", "sparse-checkout", "add", *dependencies], cwd=path, check=True)
    # A few tests use shared clips outside media-source. Avoid downloading
    # the entire WPT media collection.
    clips = ["media/white.mp4", "media/white.webm", "media/iamf_alternating_sine_waves_stereo.mp4"]
    clips += ["encrypted-media/content/audio_aac-lc_128k_enc_dashinit.mp4",
              "encrypted-media/content/video_512x288_h264-360k_enc_dashinit.mp4",
              "encrypted-media/content/video_512x288_h264-360k_enc_2keys_2sess.mp4"]
    if suite == "encrypted-media":
        clips += ["permissions-policy/resources/permissions-policy.js",
                  "encrypted-media/content/content-metadata.js",
                  "encrypted-media/content/audio_aac-lc_128k_dashinit.mp4",
                  "encrypted-media/content/audio_aac-lc_128k_2keys_2sess.mp4",
                  "encrypted-media/content/video_512x288_h264-360k_multikey_dashinit.mp4",
                  "encrypted-media/content/video_512x288_h264-360k_clear_dashinit.mp4",
                  "encrypted-media/content/video_512x288_h264-360k_clear_enc_dashinit.mp4",
                  "encrypted-media/content/video_512x288_h264-360k_enc_clear_dashinit.mp4"]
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
        path = self.path.partition("?")[0]
        if path in self.server.wrappers:
            body = self.server.wrappers[path]
        elif path.endswith(".sub.html") and Path(self.translate_path(path)).is_file():
            # Use two distinct trustworthy loopback origins for WPT's hosts.
            body = Path(self.translate_path(path)).read_bytes().replace(
                b"https://{{domains[www]}}:{{ports[https][0]}}",
                f"http://localhost:{self.server.server_port}".encode(),
            )
        elif self.path == "/resources/testdriver-vendor.js":
            # The shell has no viewport or hit testing. Dispatch a click on
            # the connected element and let WPT's bless() run the action.
            body = b"""
                test_driver.click = async element => {
                    if (!document.contains(element)) throw Error("Detached click target");
                    element.dispatchEvent(new Event("click", {bubbles:true, cancelable:true}));
                };
            """
        elif self.path == "/resources/testharness.js":
            # Use WPT's JS shell environment, which needs no browser window
            # hierarchy. Restore the receiver document before running tests.
            body = (b"if ('document' in globalThis) {globalThis.wptDoc = document; delete globalThis.document;}\n"
                    + (Path(self.directory) / "resources/testharness.js").read_bytes()
                    + b"\nif ('wptDoc' in globalThis) {globalThis.document = globalThis.wptDoc; delete globalThis.wptDoc;}")
        elif self.path == "/resources/testharnessreport.js":
            body = Path(__file__).with_name("report.js").read_bytes()
            body += b"\n" + Path(__file__).with_name("memory.js").read_bytes()
            if self.server.readback:
                body += b"\n" + Path(__file__).with_name("frames.js").read_bytes()
            if self.server.batch:
                body += f"\nglobalThis.wptBatch = {json.dumps(self.server.batch)};".encode()
            if self.server.serial:
                body += b"\n" + Path(__file__).with_name("serial.js").read_bytes()
        else:
            return super().do_GET()
        self.send_response(200)
        self.send_header("Content-Type", "text/html" if path.endswith(".html") else "text/javascript")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def run_batches(server, command, env, size):
    # Keep quotas intact. Each batch starts a fresh receiver realm.
    names = None
    start = 0
    while names is None or start < len(names):
        server.batch = dict(start=start, end=start + size)
        run = subprocess.run(command, cwd=ROOT, env=env, text=True, stdout=subprocess.PIPE)
        rows = [line for line in run.stdout.splitlines() if line.startswith("WPT ")]
        if len(rows) != 1:
            raise SystemExit("Missing WPT batch result\n" + run.stdout)
        report = json.loads(rows[0].split(" ", 2)[2])
        if not report or run.returncode or not report.get("ok"):
            raise SystemExit(f"Batch starting at {start} failed: {rows[0]}")
        if names is None:
            names = report["registered"]
            if not names or None in names or len(set(names)) != len(names):
                raise SystemExit("Batches require uniquely named callback tests")
        expected = names[start:start + size]
        if report["registered"] != names or report["executed"] != expected:
            raise SystemExit("Batch registration changed or page mixes test styles")
        start += len(expected)
        print(f"Passed {start}/{len(names)} callback tests in isolated batches")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", action="store_true", help="Run callback-style async tests one at a time")
    parser.add_argument("--batch-size", type=int, help="Isolate groups of named callback tests on one serial page")
    parser.add_argument("--checkout", type=Path, default=ROOT / "target/wpt" / REVISION)
    parser.add_argument("--workers", action="store_true",
                        help="Also run default dedicated worker variants of .any.js pages")
    parser.add_argument("--suite", choices=["media-source", "encrypted-media", "media-capabilities"], default="media-source")
    parser.add_argument("pages", nargs="*", help="HTML filenames under the selected suite (default all)")
    parser.add_argument("--decode", action=argparse.BooleanOptionalAction, default=True,
                        help="decode DASH tracks with ffprobe (default on)")
    args = parser.parse_args()
    if args.batch_size is not None and (args.batch_size < 1 or not args.serial or len(args.pages) != 1):
        parser.error("--batch-size requires a positive size, --serial and one page")
    if args.decode and not shutil.which("ffprobe"):
        parser.error("install ffprobe or use --no-decode for startup checks")
    checkout(args.checkout, args.suite)
    root = args.checkout / args.suite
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
            # Dedicated worker variants use the upstream worker environment.
            # Only the parent window installs the result reporter.
            globals_meta = next((line.split("=", 1)[1] for line in script.read_text().splitlines()
                                 if line.startswith("// META: global=")), "")
            if "dedicatedworker" in globals_meta.split(",") or (args.workers and not globals_meta):
                worker = script.with_suffix(".worker.js").name
                imports = ", ".join(json.dumps(src) for src in [sources[0], *sources[2:]])
                code = ("self.GLOBAL = {isWindow:()=>false, isWorker:()=>true, "
                        "isShadowRealm:()=>false};\n"
                        f"importScripts({imports});\ndone();")
                path = script.relative_to(root).with_suffix(".worker.js")
                wrappers[f"/{args.suite}/" + path.as_posix()] = code.encode()
                parent = path.with_suffix(".html").as_posix()
                wrappers[f"/{args.suite}/" + parent] = (
                    '<!DOCTYPE html><body><script src="/resources/testharness.js"></script>'
                    '<script src="/resources/testharnessreport.js"></script>'
                    f'<script>fetch_tests_from_worker(new Worker({json.dumps(worker)}));</script>'
                ).encode()
                pages.append(parent)
        wrappers[f"/{args.suite}/" + name] = f"<!DOCTYPE html><body>{tags}</body>".encode()
        pages.append(name)
    pages.sort()
    if not pages or set(args.pages) - set(pages):
        parser.error("Missing checkout or unknown HTML page")
    selected = args.pages or pages
    with ThreadingHTTPServer(("127.0.0.1", 0), partial(Fixture, directory=args.checkout)) as server:
        server.wrappers = wrappers
        server.readback = args.decode and args.suite == "media-source" and bool(shutil.which("ffmpeg"))
        server.serial = args.serial
        server.batch = None
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = dict(os.environ, WPT_SUITE=args.suite, WPT_PORT=str(server.server_port),
                   WPT_DECODE=str(int(args.decode)), WPT_PAGES="\n".join(selected))
        command = ["cargo", "test", "--locked", "-p", "vibecast-runtime", "--lib",
                   "worker::wpt::media_source", "--", "--ignored", "--exact", "--nocapture"]
        try:
            if args.batch_size:
                return run_batches(server, command, env, args.batch_size)
            run = subprocess.run(command, cwd=ROOT, env=env, text=True, stdout=subprocess.PIPE)
        finally:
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
