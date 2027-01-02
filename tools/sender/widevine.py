"""Opt-in Shaka public Widevine test. Only the player handles CDM keys."""

import argparse
import hashlib
import re
import threading
import time
import xml.etree.ElementTree as ET
from contextlib import ExitStack
from http.server import ThreadingHTTPServer
from pathlib import Path
from urllib.request import Request, urlopen

from fixture import Origin, start
from sender import IDS, MEDIA, launch, send, wait_for

BASE = "https://storage.googleapis.com/shaka-demo-assets/sintel-widevine/"
VIDEO = "v-0576p-1400k-libx264.mp4"
# Initialization, index and six complete four-second fragments.
SIZE = 4868775
SHA256 = "b5c0ea62b35c76bdf10f84bc0de23dc96b7947909fdf53a178afa4e40f70514d"


def assets():
    with urlopen(BASE + "dash.mpd", timeout=20) as response:
        mpd = ET.fromstring(response.read(256 * 1024))
    ET.register_namespace("", "urn:mpeg:dash:schema:mpd:2011")
    ET.register_namespace("cenc", "urn:mpeg:cenc:2013")
    period = mpd.find("{*}Period")
    for track in list(period):
        if track.get("id") != "15":
            period.remove(track)
            continue
        for rep in track.findall("{*}Representation"):
            if rep.get("id") != "24":
                track.remove(rep)
    url = period.find("{*}AdaptationSet/{*}Representation/{*}BaseURL")
    if url is None or url.text != VIDEO:
        raise RuntimeError("public demo representation changed")
    url.text = BASE + VIDEO
    request = Request(url.text, headers={"Range": f"bytes=0-{SIZE - 1}"})
    with urlopen(request, timeout=30) as response:
        video = response.read(SIZE)
    if hashlib.sha256(video).hexdigest() != SHA256:
        raise RuntimeError("public demo fragments changed")
    return ET.tostring(mpd), video


PAGE = b"""<script>
const c = cast.framework.CastReceiverContext.getInstance(), p = c.getPlayerManager();
const applicationManaged = APPLICATION_MANAGED;
const contentType = 'video/mp4; codecs="avc1.4d401f"';
const config = {
  licenseUrl: 'https://cwip-shaka-proxy.appspot.com/no_auth',
  protectionSystem: cast.framework.ContentProtection.WIDEVINE,
  licenseRequestHandler(info) { fetch('/challenge'); },
  licenseHandler(bytes) { fetch('/licensed'); return bytes; }
};
p.setMessageInterceptor('LOAD', r => {
  p.setPlaybackConfig(config);
  r.media.contentUrl = location.origin + '/test.mpd';
  return r;
});
async function acquire(keys, event) {
  const session = keys.createSession();
  // A CDM may need multiple exchanges before it reports a usable key.
  const usable = new Promise((resolve, reject) => {
    session.onkeystatuseschange = () => {
      if ([...session.keyStatuses.values()].includes("usable")) resolve();
    };
    session.onmessage = async request => {
      try {
        await fetch('/challenge');
        const response = await fetch(config.licenseUrl, {method:'POST', body:request.message});
        if (!response.ok) throw Error();
        await session.update(await response.arrayBuffer());
      } catch (error) { reject(error); }
    };
  });
  await session.generateRequest(event.initDataType, event.initData);
  await usable;
  await fetch('/usable');
}
c.addCustomMessageListener('urn:x-cast:test.wv', async () => {
  const v = document.createElement('video'), m = new MediaSource();
  let encrypted;
  if (applicationManaged) {
    const access = await navigator.requestMediaKeySystemAccess('com.widevine.alpha', [{
      initDataTypes:['cenc'], videoCapabilities:[{contentType, encryptionScheme:'cenc'}],
    }]);
    await v.setMediaKeys(await access.createMediaKeys());
    encrypted = new Promise(resolve => v.onencrypted = resolve);
  }
  const opened = new Promise(resolve => m.onsourceopen = resolve);
  v.src = URL.createObjectURL(m);
  await opened;
  const b = m.addSourceBuffer(contentType);
  const data = await (await fetch('/test.mp4')).arrayBuffer();
  await new Promise((resolve, reject) => {
    b.onupdateend = resolve;
    b.onerror = reject;
    b.appendBuffer(data);
  });
  m.endOfStream();
  if (applicationManaged) await acquire(v.mediaKeys, await encrypted);
  v.play();
});
c.start(applicationManaged ? {} : {playbackConfig:config});
</script>"""


def run(chrome, kodi, mode, manifest, video):
    print("testing", mode, flush=True)
    application = mode == "application"
    challenge, licensed, usable = threading.Event(), threading.Event(), threading.Event()

    class Handler(Origin):
        def do_GET(self):
            if match := re.fullmatch(r"/video/(\d+)/(\d+)/(\d+)", self.path):
                width, height, millis = map(int, match.groups())
                self.server.video = {"width": width, "height": height, "time": millis / 1000}
                self.send_response(204)
                self.end_headers()
                return
            if self.path == "/challenge":
                challenge.set()
            elif self.path == "/licensed":
                licensed.set()
            elif self.path == "/usable":
                usable.set()
            super().do_GET()

    with ExitStack() as stack:
        origin = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Handler))
        origin.page = "/wv"
        origin.video = {"time": 0}
        origin.root = f"http://127.0.0.1:{origin.server_port}"
        origin.live_receiver = origin.dash = False
        origin.gaps = None
        page = PAGE.replace(b"/no_auth", b"/header_auth") if mode == "reject" else PAGE
        page = page.replace(b"APPLICATION_MANAGED", b"true" if application else b"false")
        origin.meter = {
            "/wv": ("text/html", page),
            "/test.mpd": ("application/dash+xml", manifest),
            "/test.mp4": ("video/mp4", video),
            "/challenge": ("text/plain", b"ok"),
            "/licensed": ("text/plain", b"ok"),
            "/usable": ("text/plain", b"ok"),
        }
        threading.Thread(target=origin.serve_forever, daemon=True).start()
        stack.callback(origin.shutdown)
        probe = {}
        cast, _ = start(stack, origin, chrome, kodi, None, True, False, probe, "1920x1080")
        launch(cast, IDS["default"])
        if mode == "generated" or application:
            send(cast, "urn:x-cast:test.wv", {"type": "start"})
        else:
            send(cast, MEDIA, dict(type="LOAD", autoplay=True, media=dict(
                contentId="public-test", contentType="application/dash+xml", streamType="BUFFERED")))
        mc = cast.media_controller
        read = (lambda: origin.video) if kodi else probe["read"]
        wait_for("license request", challenge.is_set, 30)
        if mode == "reject":
            wait_for("license failure", lambda: mc.status.idle_reason == "ERROR"
                     and (not chrome or "6007" in read()["errors"]), 30)
            if licensed.is_set() or read()["time"] >= 12:
                raise RuntimeError("unexpected license response or protected playback")
            print("PASS rejected license and Cast ERROR")
            return
        if application:
            wait_for("usable session key", usable.is_set, 30)
            if licensed.is_set():
                raise RuntimeError("unexpected CAF license callback")
        else:
            wait_for("license response", licensed.is_set, 30)
        wait_for("clear lead", lambda: 0.1 < read()["time"] < 12)
        mc.seek(16)
        # Clear samples end at 12s. Observe the actual player after the seek.
        if kodi:
            def playing():
                info = read()
                return (info.get("width") == 1024 and info.get("height") == 436
                        and 16 <= info["time"] < 24 and mc.status.player_state == "PLAYING")

            wait_for("protected Kodi video", playing)
            start_time = read()["time"]
            wait_for("Kodi clock", lambda: playing() and read()["time"] >= start_time + 2)
            print("PASS", mode, "Kodi video clock", start_time, "to", read())
            return
        first = None
        for _ in range(60):
            info = read()
            if info["encrypted"] and info["time"] >= 16 and info["ready"] >= 3:
                frames = info["frames"] - info["dropped"]
                if first is None:
                    first = info["time"], frames
                if info["time"] - first[0] >= 2 and frames - first[1] >= 24:
                    print("PASS", mode, "protected playback", info, flush=True)
                    return
            time.sleep(0.5)
        raise TimeoutError(f"{mode} protected frames")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    player = parser.add_mutually_exclusive_group(required=True)
    player.add_argument("--chrome")
    player.add_argument("--kodi")
    parser.add_argument("--save-video", type=Path, help="Save public fragments for Rust tests")
    args = parser.parse_args()
    manifest, video = assets()
    if args.save_video:
        with args.save_video.open("xb") as file:
            file.write(video)
    modes = ["direct", "generated", "reject"]
    if args.chrome:
        modes.append("application")
    for mode in modes:
        run(args.chrome, args.kodi, mode, manifest, video)
