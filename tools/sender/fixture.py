"""Loopback-only integration scenarios. Never load a user's Cast certificates."""

import io
import json
import os
import re
import select
import shutil
import subprocess
import tempfile
import threading
import time
import tomllib
import wave
from contextlib import ExitStack, contextmanager, suppress
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from pychromecast.controllers import BaseController
from pychromecast.error import RequestFailed
from pychromecast.socket_client import NS_CONNECTION
from websockets.exceptions import ConnectionClosed
from websockets.sync.client import connect as websocket
from websockets.sync.server import serve

from sender import CENC_SCENARIOS, IDS, MEDIA, MSE_SCENARIOS, VIAPLAY, connect, launch, send, wait_for


def silence(seconds=60):
    out = io.BytesIO()
    with wave.open(out, "wb") as track:
        track.setparams((1, 2, 8000, 0, "NONE", ""))
        track.writeframes(bytes(8000 * 2 * seconds))
    return out.getvalue()


class Origin(BaseHTTPRequestHandler):
    audio = silence()

    def log_message(self, *_):
        pass

    def do_HEAD(self):
        self.do_GET()

    def do_POST(self):
        if self.server.page != "/eme" or self.path != "/eme-license" or self.headers.get("Content-Length") != "1":
            return self.send_error(400)
        challenge = self.rfile.read(1)
        if challenge not in (b"A", b"B", b"C"):
            return self.send_error(400)
        self.send_response(200)
        self.send_header("Content-Length", "1")
        self.end_headers()
        self.wfile.write(challenge.lower())

    def do_GET(self):
        root = self.server.root
        mime = "application/json"
        status = 200
        if self.path in self.server.meter:
            mime, body = self.server.meter[self.path]
        elif self.server.meter and re.fullmatch(r"/measured/[012]/[0-9]+/[0-9]+", self.path):
            index, frames, count = map(int, self.path.split("/")[2:])
            self.server.gaps[index] = (frames, count)
            body = b"{}"
        elif self.path.startswith("/registry?"):
            from urllib.parse import parse_qs, urlsplit

            app = parse_qs(urlsplit(self.path).query)["a"][0]
            body = json.dumps(
                {
                    "app_id": app,
                    "display_name": "Dynamic fixture",
                    "url": root
                    + ("/broken" if app == "DEADBEEF" else self.server.page),
                }
            ).encode()
        elif self.path == "/page":
            self.server.waiting_page.set()
            self.server.release_page.wait(8)
            body = b"[110,130]"
        elif self.path.startswith("/track/"):
            self.server.beacons.append(self.path)
            body = b"{}"
        elif self.path == "/schedule.xml":
            def spot(title, sequence=""):
                return f"""<Ad {sequence}><InLine><AdTitle>{title}</AdTitle>
                  <Impression>{root}/track/{title}</Impression>
                  <Creatives><Creative><Linear skipoffset="0%"><Duration>00:01:00</Duration>
                    <MediaFiles><MediaFile type="audio/wav">{root}/second.wav</MediaFile></MediaFiles>
                  </Linear></Creative></Creatives></InLine></Ad>"""

            def creative(n):
                return f"""<Creative sequence="{n}" id="part-{n}" adId="campaign-{n}">
                  <Linear skipoffset="0%"><Duration>00:00:0{n}</Duration>
                    <TrackingEvents><Tracking event="start">{root}/track/part-{n}</Tracking></TrackingEvents>
                    <MediaFiles><MediaFile type="audio/wav">{root}/second.wav</MediaFile></MediaFiles>
                  </Linear></Creative>"""

            mime = "application/xml"
            body = f"""<v:VMAP xmlns:v="http://www.iab.net/videosuite/vmap">
              <v:AdBreak timeOffset="start" breakId="intro" breakType="linear">
                <v:AdSource><v:AdTagURI><![CDATA[{root}/wrapper.xml]]></v:AdTagURI></v:AdSource>
              </v:AdBreak>
              <v:AdBreak timeOffset="20%" repeatAfter="00:00:24" breakId="middle" breakType="linear">
                <v:AdSource><v:VASTAdData><VAST><Ad><InLine><Error>{root}/track/unexpected-[ERRORCODE]</Error><Creatives><Creative><Linear>
                  <Duration>00:00:02</Duration><MediaFiles>
                    <MediaFile type="audio/wav" bitrate="320">{root}/ad-error.wav</MediaFile>
                    <MediaFile type="audio/wav" bitrate="160">{root}/short-ad.wav</MediaFile>
                  </MediaFiles>
                  <TrackingEvents>
                    <Tracking event="firstQuartile">{root}/track/25</Tracking>
                    <Tracking event="midpoint">{root}/track/50</Tracking>
                    <Tracking event="progress" offset="00:00:00.500">{root}/track/half-second</Tracking>
                    <Tracking event="progress" offset="90%">{root}/track/90</Tracking>
                    <Tracking event="progress" offset="00:00:03">{root}/track/unexpected</Tracking>
                    <Tracking event="thirdQuartile">{root}/track/75</Tracking>
                    <Tracking event="complete">{root}/track/end-[ADPLAYHEAD]-[CONTENTPLAYHEAD]</Tracking>
                    <Tracking event="skip">{root}/track/unexpected</Tracking>
                  </TrackingEvents>
                </Linear></Creative></Creatives></InLine></Ad></VAST></v:VASTAdData></v:AdSource>
              </v:AdBreak>
              <v:AdBreak timeOffset="00:00:45" breakId="pod" breakType="linear">
                <v:AdSource><v:VASTAdData><VAST>
                  <Ad sequence="4"><InLine><AdTitle>last</AdTitle>
                    <Impression>{root}/track/last</Impression>
                    <Creatives>{creative(2)}{creative(1)}</Creatives>
                  </InLine></Ad>
                  {spot("replacement")}
                  <Ad><Wrapper><VASTAdTagURI>{root}/reserve.xml?at=[CONTENTPLAYHEAD]</VASTAdTagURI></Wrapper></Ad>
                  <Ad sequence="3"><InLine><Error>{root}/track/pod-failure-[ERRORCODE]</Error>
                    <Creatives><Creative><Linear><Duration>00:00:02</Duration><MediaFiles>
                      <MediaFile type="video/mp4" codec="avc1.64002A" bitrate="6000">{root}/terminal-error.wav</MediaFile>
                      <MediaFile type="video/mp4" codec="hev1.1.6.L123.B0" bitrate="7000">{root}/terminal-error.wav</MediaFile>
                      <MediaFile type="video/mp4" codec="vp09.00.50.08" bitrate="9000">{root}/terminal-error.wav</MediaFile>
                      <MediaFile type="video/mp4" codec="av01.0.12M.08" bitrate="10000">{root}/terminal-error.wav</MediaFile>
                      <MediaFile type="video/mp4" codec="avc1.640033" bitrate="8000">{root}/terminal-error.wav</MediaFile>
                      <MediaFile type="audio/wav" bitrate="320">{root}/ad-error.wav</MediaFile>
                      <MediaFile type="audio/wav" bitrate="160">{root}/terminal-error.wav</MediaFile>
                    </MediaFiles></Linear></Creative></Creatives>
                  </InLine></Ad>
                  <Ad sequence="2"><Wrapper fallbackOnNoAd="true">
                    <Error>{root}/track/wrapper-empty-[ERRORCODE]</Error>
                    <VASTAdTagURI>{root}/empty.xml</VASTAdTagURI>
                  </Wrapper></Ad>
                  <Ad sequence="1"><Wrapper>
                    <Impression>{root}/track/first-wrapper</Impression>
                    <VASTAdTagURI>{root}/spot.xml</VASTAdTagURI>
                  </Wrapper></Ad>
                </VAST></v:VASTAdData></v:AdSource>
              </v:AdBreak>
              <v:AdBreak timeOffset="00:00:50" breakId="failed" breakType="linear">
                <v:AdSource><v:VASTAdData><VAST><Ad><Wrapper>
                  <Error>{root}/track/wrapper-failed-[ERRORCODE]</Error>
                  <VASTAdTagURI>{root}/failed.xml</VASTAdTagURI>
                </Wrapper></Ad></VAST></v:VASTAdData></v:AdSource>
              </v:AdBreak>
              <v:AdBreak timeOffset="00:00:55" breakId="unplayable" breakType="linear">
                <v:AdSource><v:VASTAdData><VAST><Ad><InLine><Creatives/></InLine></Ad></VAST></v:VASTAdData></v:AdSource>
              </v:AdBreak></v:VMAP>""".encode()
        elif self.path == "/reserve.xml?at=00%3A00%3A45.000":
            self.server.reserve_requests += 1
            mime = "application/xml"
            body = f"""<VAST><Ad><InLine><AdTitle>reserve</AdTitle>
              <Impression>{root}/track/reserve</Impression>
              <Creatives><Creative><Linear skipoffset="0%"><Duration>00:01:00</Duration>
                <MediaFiles><MediaFile type="audio/wav">{root}/second.wav</MediaFile></MediaFiles>
              </Linear></Creative></Creatives></InLine></Ad></VAST>""".encode()
        elif self.path == "/empty.xml":
            mime = "application/xml"
            body = f"<VAST><Error>{root}/track/empty-[ERRORCODE]-[CONTENTPLAYHEAD]</Error></VAST>".encode()
        elif self.path == "/failed.xml":
            mime = "application/xml"
            body = f"""<VAST><Ad><InLine><Error>{root}/track/failed-[ERRORCODE]</Error>
              <Creatives><Creative><Linear><Duration>00:00:02</Duration><MediaFiles>
                <MediaFile type="audio/wav">{root}/terminal-error.wav</MediaFile>
              </MediaFiles></Linear></Creative></Creatives></InLine></Ad></VAST>""".encode()
        elif self.path == "/wrapper.xml":
            mime = "application/xml"
            body = f"""<VAST><Ad><Wrapper><Impression>{root}/track/wrapper</Impression><VASTAdTagURI>{root}/spot.xml</VASTAdTagURI>
                     <Creatives><Creative><Linear><TrackingEvents>
                       <Tracking event="progress" offset="0%">{root}/track/wrapper-start</Tracking>
                     </TrackingEvents></Linear></Creative></Creatives>
                     </Wrapper></Ad></VAST>""".encode()
        elif self.path == "/spot.xml":
            mime = "application/xml"
            body = f"""<VAST version="3.0"><Ad><InLine><AdTitle>Sample</AdTitle>
              <Impression>{root}/track/inline</Impression>
              <Creatives><Creative id="creative1" adId="campaign1"><Linear skipoffset="0%">
                <TrackingEvents>
                  <Tracking event="start">{root}/track/start</Tracking>
                  <Tracking event="pause">{root}/track/pause</Tracking>
                  <Tracking event="resume">{root}/track/resume</Tracking>
                  <Tracking event="skip">{root}/track/skip</Tracking>
                  <Tracking event="complete">{root}/track/complete</Tracking>
                </TrackingEvents>
                <Duration>00:01:00</Duration><MediaFiles>
                  <MediaFile type="audio/wav"><![CDATA[{root}/second.wav]]></MediaFile>
                </MediaFiles>
              </Linear></Creative></Creatives></InLine></Ad></VAST>""".encode()
        elif self.path.startswith("/route/") and self.path[7:] in getattr(self.server, "fragments", {}):
            self.send_response(307)
            self.send_header("Location", "../" + self.path[7:])
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        elif self.path[1:] in getattr(self.server, "fragments", {}):
            mime, body = "application/octet-stream", self.server.fragments[self.path[1:]]
        elif self.path == "/mse-worker.js":
            mime, body = "application/javascript", Path(__file__).with_name("mse-worker.js").read_bytes()
        elif self.path == "/mse" and self.server.worker:
            mime, body = "text/html", b'<script src="/mse-worker.js"></script>'
        elif self.path == "/direct":
            mime = "text/html"
            body = b"<script>cast.framework.CastReceiverContext.getInstance().start()</script>"
        elif self.path in ("/load", "/cloud", "/transfer", "/ads", "/vast", "/tracks", "/live", "/stitched", "/blob", "/mse", "/mse-cenc", "/eme", "/eme?enabled"):
            mime = "text/html"
            script = self.path[1:].split("?", 1)[0]
            body = b"<script>" + Path(__file__).with_name(script + ".js").read_bytes() + b"</script>"
            if self.path == "/mse-cenc":
                flags = json.loads(self.headers["cast-device-capabilities"])
                self.server.cbcs_header = flags.get("is_cbcs_supported")
                body = getattr(self.server, "wpt_scripts", b"") + body
        elif self.path == "/eme-frame":
            mime = "text/html"
            body = b"""<script>
              setTimeout(async () => {
                try {
                  const access = await navigator.requestMediaKeySystemAccess("example.fixture", [{
                    videoCapabilities:[{contentType:'video/mp4; codecs="avc1.4d401e"'}]
                  }]);
                  const keys = await access.createMediaKeys();
                  try {
                    await document.createElement("video").setMediaKeys(keys);
                    throw Error("unexpected attachment");
                  } catch (e) {
                    if (e.name !== "NotSupportedError") throw e;
                  }
                  const session = keys.createSession();
                  const challenge = new Promise(resolve => session.addEventListener("message",resolve));
                  await session.generateRequest("cenc",Uint8Array.of(1));
                  if (new Uint8Array((await challenge).message)[0] !== 65) throw Error();
                  await session.update(Uint8Array.of(2));
                  parent.postMessage(session.sessionId, "*");
                } catch (error) {
                  parent.postMessage(error.name, "*");
                }
              }, 15);
            </script>"""
        elif self.path == "/broken":
            mime = "text/html"
            body = b"<script>throw Error('fixture');</script>"
        elif self.path == "/index.html":
            mime = "text/html"
            body = (
                (self.server.reference / "receiver.html").read_bytes()
                if self.server.reference
                else b'<script type="module" src="/receiver.js"></script>'
            )
        elif (
            self.server.reference
            and self.path.startswith("/js/")
            and self.path.endswith(".js")
        ):
            page = (self.server.reference / self.path[1:]).resolve()
            if (
                not page.is_relative_to(self.server.reference / "js")
                or not page.is_file()
            ):
                self.send_error(404)
                return
            body = page.read_bytes()
        elif self.path == "/receiver.js":
            body = Path(__file__).with_name("receiver.js").read_bytes()
        elif self.path == "/catalog.js":
            body = (
                b"export async function lookup(url){return (await fetch(url)).json()}"
            )
        elif self.path.startswith("/chromecast"):
            body = b'{"user":{"userId":"test","firstName":"Test","lastName":"User"}}'
        elif self.path.startswith("/play/"):
            body = json.dumps(
                {
                    "duration": 60,
                    "contentUrl": root + self.server.media,
                    "contentType": self.server.mime,
                }
            ).encode()
        elif getattr(self.server, "switch", False) and re.fullmatch(r"/resolution/\d+/\d+", self.path):
            self.server.resolutions.append(tuple(map(int, self.path.split("/")[2:])))
            body = b"{}"
        elif self.path in ("/subtitle-on", "/subtitle-off"):
            self.server.visibility.append(self.path)
            body = b"{}"
        elif self.path == "/captions.vtt":
            if self.server.page == "/load" and self.headers.get("X-Caption") != "fixture":
                self.send_error(403)
                return
            self.server.captions.set()
            mime = "text/vtt"
            body = b"WEBVTT\n\n00:00:00.000 --> 00:00:50.000\nSender caption\n"
        elif self.path == "/window.m3u8":
            mime = "application/vnd.apple.mpegurl"
            start = self.server.window_start
            body = (f"#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:2\n"
                    f"#EXT-X-MEDIA-SEQUENCE:{500 + start}\n" +
                    "".join(f"#EXTINF:2,\nvideo0-{i}.ts\n" for i in range(start, start + 30))).encode()
        elif self.path in ("/event.m3u8", "/video0.m3u8", "/video1.m3u8"):
            mime = "application/vnd.apple.mpegurl"
            body = (self.server.event / self.path[1:]).read_bytes()
            if self.path != "/event.m3u8":
                body = b"#EXTINF:".join(body.split(b"#EXTINF:")[:19])
                if self.server.ended:
                    body += b"#EXT-X-ENDLIST\n"
        elif re.fullmatch(r"/video[01]-[0-9]+[.]ts", self.path):
            mime = "video/mp2t"
            body = (self.server.event / self.path[1:]).read_bytes()
            if self.path.endswith("-4.ts"):
                self.server.window_segment.set()
            if self.path.endswith("-17.ts"):
                self.server.final_segment.set()
            self.server.reads.set()
        elif self.path == "/unresolved.mpd":
            self.send_error(404)
            return
        elif self.path == "/intercepted.mpd" and self.server.dash:
            if self.headers.get("X-Playback") != "first":
                self.send_error(403)
                return
            self.server.manifest_hook.set()
            mime = "application/dash+xml"
            body = b"fixture-prefix" + (self.server.dash / "media.mpd").read_bytes()
        elif self.server.dash and re.fullmatch(r"/(master|media_\d+)\.m3u8", self.path):
            mime = "application/vnd.apple.mpegurl"
            if self.path == "/master.m3u8":
                self.server.hls_manifests += 1
            body = (self.server.dash / self.path[1:]).read_bytes()
            body = body.replace(b"chunk-", b"hls-chunk-").replace(b"init-", b"hls-init-")
        elif self.server.dash and re.fullmatch(
            r"/[a-zA-Z0-9._-]+\.(mpd|m4s)", self.path
        ):
            manifest = self.path.endswith(".mpd")
            video = "stream0" in self.path
            mime = (
                "application/dash+xml"
                if manifest
                else "video/mp4"
                if video
                else "audio/mp4"
            )
            if not manifest:
                if self.path.startswith("/chunk-"):
                    (self.server.video if video else self.server.audio).set()
                    if not video:
                        self.server.audio_reads.add(self.path.split("-")[1])
                self.server.reads.set()
                if (
                    self.headers.get("Origin")
                    or "kodi" in self.headers.get("User-Agent", "").lower()
                ):
                    self.server.direct.set()
                else:
                    self.server.relay.set()
            filename = self.path[1:]
            if filename == "next.mpd":
                self.server.next_manifests += 1
                body = (self.server.dash / "media.mpd").read_bytes()
                body = body.replace(b'="chunk-', b'="next-chunk-').replace(b'="init-', b'="next-init-')
            elif filename.startswith(("next-", "hls-")):
                prefix, filename = filename.split("-", 1)
                if filename.startswith("chunk-"):
                    event = self.server.hls_segment if prefix == "hls" else self.server.next_segment
                    event.set()
                body = (self.server.dash / filename).read_bytes()
            elif filename.startswith("hook-"):
                if self.headers.get("X-Segment") != "transform":
                    self.send_error(403)
                    return
                self.server.segment_hook.set()
                filename = filename.removeprefix("hook-")
                raw = (self.server.dash / filename).read_bytes()
                body = bytes([raw[0] ^ 255]) + raw[1:]
            else:
                body = (self.server.dash / filename).read_bytes()
        elif self.path == "/ad-error.wav":
            self.server.failed_ad.set()
            self.send_error(404)
            return
        elif self.path == "/short-ad.wav":
            self.server.short_ad.set()
            mime, body = "audio/wav", silence(2)
        elif self.path in ("/audio.wav", "/second.wav", "/third.wav"):
            self.server.reads.set()
            mime = "audio/wav"
            body = silence(24) if self.path == "/third.wav" else self.audio
        else:
            self.send_error(404)
            return
        if mime in ("audio/wav", "audio/flac"):
            size = len(body)
            match = re.fullmatch(r"bytes=(\d+)-(\d*)", self.headers.get("Range", ""))
            if match:
                status = 206
                start = int(match[1])
                end = min(int(match[2] or len(body) - 1), len(body) - 1)
                body = body[start : end + 1]
        self.send_response(status)
        if self.path == "/eme":
            self.send_header("Permissions-Policy", "encrypted-media=()")
        elif self.path == "/eme?enabled":
            self.send_header("Permissions-Policy", "encrypted-media=(self)")
        if self.path.startswith("/hook-"):
            self.send_header("X-Encoded", "1")
        if self.path == "/intercepted.mpd":
            self.send_header("X-Strip", "fixture-prefix")
        if status == 206:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        if not self.server.dash:
            self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command == "HEAD":
            return
        with suppress(BrokenPipeError, ConnectionResetError):
            self.wfile.write(body)


@contextmanager
def process(*args, env=None):
    with subprocess.Popen(
        args,
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    ) as proc:
        try:
            yield proc
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.terminate()
                try:
                    proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    proc.kill()


def port(receiver, label):
    if not select.select([receiver.stdout], [], [], 20)[0]:
        raise TimeoutError(label)
    kind, number = receiver.stdout.readline().decode().split()
    if kind != label:
        raise RuntimeError("unexpected fixture output")
    return int(number)


def simulate(ws, origin):
    with suppress(ConnectionClosed):
        respond(ws, origin)


def respond(ws, origin):
    if getattr(origin, "eme_profiles", None):
        import eme
        return eme.respond(ws, origin)
    root = origin.root
    position = 0
    window = None
    state = "IDLE"
    for frame in ws:
        cmd = json.loads(frame)
        action = cmd["type"]
        if origin.page == "/mse-cenc":
            if action == "load":
                origin.stream = cmd["media"]["streams"][0]
            continue
        if action == "load":
            url = cmd["media"]["streams"][0]["url"]
            if hasattr(origin, "pod_attempts") and url in (root + "/ad-error.wav", root + "/terminal-error.wav"):
                origin.pod_attempts.append(url.rsplit("/", 1)[-1])
            if url == root + "/terminal-error.wav":
                report = {"type": "error", "sessionId": cmd["sessionId"],
                          "loadId": cmd["media"]["loadId"], "code": "DECODE", "message": "Fixture failure"}
                for _ in range(2):
                    ws.send(json.dumps(report))
                continue
            if url == root + "/ad-error.wav":
                # A failed open can produce a zero-time start and premature EOF.
                report = {"type": "state", "sessionId": cmd["sessionId"],
                          "loadId": cmd["media"]["loadId"], "currentTime": 0}
                ws.send(json.dumps(dict(report, playerState="PLAYING")))
                for _ in range(2):
                    ws.send(json.dumps(dict(report, playerState="IDLE", idleReason="FINISHED")))
                continue
            direct_video = origin.page == "/mse" and url == root + "/sample.mp4"
            if origin.page == "/mse" and not direct_video:
                import mse
                assert cmd["media"]["streams"][0]["contentType"] == "application/dash+xml"
                assert cmd["media"]["streams"][0]["receiverBuffered"] is True
                if hasattr(origin, "mpd_url"):
                    assert origin.mpd_url != url
                    assert media["loadId"] != cmd["media"]["loadId"]
                    assert abs(cmd["media"]["startTime"] - 2) < 0.1, cmd["media"]["startTime"]
                    origin.reloaded = url
                else:
                    mse.probe(origin, url)
            elif origin.page == "/blob":
                assert re.fullmatch(r"http://127[.]0[.]0[.]1:[0-9]+/manifest/[^/]+/media/[a-f0-9]{32}",url)
                origin.blob_url = url
                with urlopen(Request(url, method="HEAD"), timeout=5) as reply:
                    assert int(reply.headers["Content-Length"]) == len(Origin.audio)
                    assert reply.headers["Accept-Ranges"] == "bytes"
                for spec in ("8-11", "-4", "12-"):
                    with urlopen(Request(url, headers={"Range":"bytes="+spec}), timeout=5) as reply:
                        assert reply.status == 206
                        assert reply.read() == {"8-11":b"WAVE", "-4":Origin.audio[-4:], "12-":Origin.audio[12:]}[spec]
                expect_error(Request(url, headers={"Range":"bytes=99999999-"}), 416)
            elif not direct_video and url not in (root + "/audio.wav", root + "/second.wav", root + "/short-ad.wav"):
                raise ValueError("unexpected audio route")
            with urlopen(url, timeout=5) as response:
                if direct_video:
                    assert response.read() == origin.meter["/sample.mp4"][1]
                elif origin.page != "/mse":
                    audio = response.read()
                    if audio[:4] != b"RIFF":
                        raise ValueError("not audio")
                    if origin.live_receiver:
                        pcm = subprocess.run(
                            ["ffmpeg", "-v", "error", "-xerror", "-f", "wav", "-i", "pipe:0",
                             "-f", "s16le", "pipe:1"],
                            input=audio, capture_output=True, timeout=10, check=True,
                        ).stdout
                        if pcm != bytes(60 * 8000 * 2):
                            raise ValueError("unexpected decoded fixture audio")
            media = cmd["media"]
            if url == root + "/short-ad.wav":
                report = {"type": "state", "sessionId": cmd["sessionId"],
                          "loadId": media["loadId"], "duration": 2}
                ws.send(json.dumps(dict(report, playerState="PLAYING", currentTime=1)))
                ws.send(json.dumps(dict(report, playerState="IDLE", currentTime=2, idleReason="FINISHED")))
                continue
            if hasattr(origin, "forced_commands"):
                media["tracks"] = [
                    {"type": "AUDIO", "trackId": 10, "language": "sv-SE"},
                    {"type": "AUDIO", "trackId": 11, "language": "en"},
                    {"type": "TEXT", "trackId": -20, "language": "sv", "roles": ["forced-subtitle"]},
                    {"type": "TEXT", "trackId": -21, "language": "en-GB", "roles": ["forced-subtitle"]},
                    {"type": "TEXT", "trackId": 22, "language": "en"},
                ]
                ws.send(json.dumps(dict(type="tracks", sessionId=cmd["sessionId"],
                                        loadId=media["loadId"], tracks=media["tracks"], activeTrackIds=[10])))
            for track in media.get("tracks", []):
                if track["type"] == "TEXT" and track.get("trackContentId"):
                    with urlopen(track["trackContentId"], timeout=5) as response:
                        assert response.read().startswith(b"WEBVTT")
            window = None
            position = media.get("startTime", 0)
            if media.get("streamType") == "LIVE":
                window = dict(start=0, end=120, isMovingWindow=False, isLiveDone=False)
                if hasattr(origin, "transfer_window"):
                    window.update(origin.transfer_window)
                elif url == root + "/second.wav":
                    window["start"] = window["end"]
                if media.get("startAtLiveEdge"):
                    position = window["end"]
                    if getattr(origin, "relative_clock", False):
                        position -= window["start"]
            state = "PLAYING" if cmd["media"]["autoplay"] else "PAUSED"
            if not window and position > 0 and state == "PLAYING":
                # Kodi starts decoding before its asynchronous resume seek lands.
                ws.send(json.dumps({
                    "type": "state", "sessionId": cmd["sessionId"], "loadId": media["loadId"],
                    "playerState": state, "currentTime": 0, "duration": 60,
                }))
        elif action == "volume" and hasattr(origin, "volume_commands"):
            origin.volume_commands.append([cmd["level"], cmd["muted"]])
        elif action == "tracks":
            if hasattr(origin, "forced_commands"):
                origin.forced_commands.append(cmd["activeTrackIds"])
            for track in cmd.get("addedTracks", []):
                assert not track["trackContentId"].startswith(root)
                with urlopen(track["trackContentId"], timeout=5) as response:
                    assert response.read().startswith(b"WEBVTT")
                media.setdefault("tracks", []).append(track)
            ws.send(
                json.dumps(
                    {
                        "type": "tracks",
                        "sessionId": cmd["sessionId"],
                        "loadId": media["loadId"],
                        "tracks": media["tracks"],
                        "activeTrackIds": cmd["activeTrackIds"],
                    }
                )
            )
            continue
        elif action == "seek":
            position = cmd["position"]
            if hasattr(origin, "transfer_seeks"):
                origin.transfer_seeks.append(position)
            if origin.page == "/mse":
                origin.player_seek = position
                # Distinguish the decoder report from the optimistic SEEK reply.
                position += 0.25
            if window and position == 150:
                window["isLiveDone"] = True
            if not window and position >= 60:
                state = "IDLE"
        elif action in ("play", "pause", "stop"):
            if action == "stop" and hasattr(origin, "stopped_sessions"):
                origin.stopped_sessions.append(cmd["sessionId"])
            if window and action == "pause":
                window.update(start=100, end=150, isMovingWindow=True)
            state = {"play": "PLAYING", "pause": "PAUSED", "stop": "IDLE"}[action]
        else:
            continue
        report = {
            "type": "state",
            "sessionId": cmd["sessionId"],
            "loadId": media["loadId"],
            "windowRelative": origin.page == "/mse" or getattr(origin, "relative_clock", False),
            **({"liveSeekableRange": window} if window else {"bufferedUntil": 60, "duration": 60}),
        }
        if origin.page == "/load" and action == "play":
            report["metrics"] = dict(estimatedBandwidth=5000000)
        if origin.page == "/load" and action == "pause":
            report["metrics"] = dict(estimatedBandwidth=4000000, streamBandwidth=1250000,
                                     loadLatency=0.25, privateField="private", switchHistory=[
                                         dict(timestamp=100.25, type="variant", fromAdaptation=True,
                                              bandwidth=1250000, privateField="private"),
                                         dict(timestamp=102, type="text", fromAdaptation=False, bandwidth=None),
                                     ])
        if hasattr(origin, "video_periods"):
            count = 1 if direct_video else origin.decoded_frames
            report["videoQuality"] = dict(totalVideoFrames=count, droppedVideoFrames=0)
            report["videoInfo"] = next(info for start, info in reversed(origin.video_periods) if start <= position)
        if window and window["start"] != window["end"] and origin.page == "/live":
            report["videoInfo"] = (dict(width=3840, height=2160, hdrType="dv") if window["isLiveDone"]
                                   else dict(width=1920, height=1080, hdrType="hdr") if window["isMovingWindow"]
                                   else dict(width=1280, height=720, hdrType="sdr"))
        if origin.page in ("/mse", "/load") or hasattr(origin, "report_position"):
            def report_position(status, time, base=report, *, video_frames=None):
                data = dict(base, playerState=status, currentTime=time)
                if video_frames is not None:
                    data["videoQuality"] = dict(totalVideoFrames=video_frames, droppedVideoFrames=0)
                if status == "IDLE":
                    data["idleReason"] = "FINISHED"
                ws.send(json.dumps(data))
            def report_error(base=report):
                ws.send(json.dumps({
                    "type": "error", "sessionId": base["sessionId"], "loadId": base["loadId"],
                    "code": "DECODE", "message": "Fixture playback failed",
                }))
            origin.report_position = report_position
            origin.report_error = report_error
        if state == "IDLE" and position >= 60:
            report["idleReason"] = "FINISHED"
        ws.send(json.dumps(dict(report, playerState=state, currentTime=position)))


def live(
    app,
    content,
    chrome,
    kodi,
    android,
    setup,
    controller=None,
    duration=None,
    expected_title=None,
    screen=None,
    min_video_size=None,
    sustain_seconds=5,
):
    with ExitStack() as stack:
        probe = {} if screen or min_video_size else None
        cast, cast_port = start(stack, None, chrome, kodi, android, True, False, probe, screen)
        if probe is not None:
            size = probe["read"]()["screen"]
            print("Chrome display", size, flush=True)
            if screen and size != screen:
                raise RuntimeError("unexpected headless display size")
        launch(cast, app)
        print("launched remote receiver", app, flush=True)
        if setup:
            namespace, message, expected = setup
            channel = send(cast, namespace, message)
            wait_for("receiver setup", lambda: expected in channel.received, 25)
            print("received expected setup response", flush=True)
        if content is None:
            return
        mc = cast.media_controller
        transport = cast.status.transport_id
        if controller:
            from pychromecast.quick_play import quick_play

            quick_play(cast, controller, {"media_id": content})
        else:
            send(
                cast,
                MEDIA,
                {
                    "type": "LOAD",
                    "autoplay": True,
                    "media": {"contentId": content, "streamType": "BUFFERED"},
                },
            )
        # A controller can queue more than one item. Wait for the requested
        # clip before operating any controls on it.
        wait_for(
            "matching playback" if duration is not None else "PLAYING",
            lambda: (
                mc.status.player_state == "PLAYING"
                and (
                    duration is None
                    or (
                        mc.status.duration is not None
                        and abs(mc.status.duration - duration) <= 1
                    )
                )
            ),
            60,
        )
        wait_for("player clock", lambda: mc.status.current_time > 1)
        if cast.app_id != app or cast.status.transport_id != transport:
            raise RuntimeError("sender changed receiver session")
        if not controller and mc.status.content_id != content:
            raise RuntimeError("unexpected content ID")
        if expected_title is not None:
            wait_for("media title", lambda: mc.status.title == expected_title)
            print("media title matched", flush=True)
        print("player clock advancing", flush=True)
        if probe is not None:
            width, height = min_video_size or (1, 1)
            baseline = previous = None

            def checked_video_info():
                info = probe["read"]()
                if info["failedSegments"]:
                    print("failed receiver segment requests", info["failedSegments"], flush=True)
                    raise RuntimeError("generated media segment unavailable")
                return info

            def ready():
                nonlocal baseline, previous
                info = checked_video_info()
                size = info["width"], info["height"]
                frames = info["frames"] - info["dropped"]
                now = time.monotonic()
                if previous and size == previous[0] and size[0] >= width and size[1] >= height:
                    advance = info["time"] - previous[1]
                    if advance < -0.5 or advance > now - previous[2] + 1:
                        raise RuntimeError(f"playback clock jumped by {advance:.2f}s")
                if previous and previous[3] >= 3 and info["ready"] < 3:
                    print("playback waiting for data", info, flush=True)
                previous = size, info["time"], now, info["ready"]
                if (baseline is None or size != baseline[0] or info["time"] < baseline[1]
                        or frames < baseline[2] or info["ready"] < 3):
                    if baseline is None or size != baseline[0]:
                        print("playback", info, flush=True)
                    baseline = size, info["time"], frames, now
                if (info["width"] >= width and info["height"] >= height
                        and now >= baseline[3] + sustain_seconds
                        and info["time"] >= baseline[1] + sustain_seconds
                        and frames >= baseline[2] + 24):
                    print("sustained playback", info, flush=True)
                    return True
                time.sleep(0.25)
                return False

            wait_for("sustained decoded video size", ready, 65 + sustain_seconds)
            if android:
                android_memory(probe["folder"], "during playback")
        controls(cast, app, cast_port, True, False)
        if probe is not None:
            def decoded_after_seek():
                info = checked_video_info()
                return info["ready"] >= 3 and 15.5 < info["time"] < 30 and info["frames"] > info["dropped"]

            wait_for("decoded video after seek", decoded_after_seek)
        mc.stop()
        wait_for("stop", lambda: mc.status.player_state == "IDLE")
        print("PASS join, pause, seek, resume, stop", "Kodi" if kodi else "Shaka")


def controls(cast, app, cast_port, player, dynamic):
    mc = cast.media_controller
    transport = cast.status.transport_id
    if dynamic:
        try:
            cast.start_app("DEADBEEF", timeout=5)
        except RequestFailed:
            pass
        else:
            raise RuntimeError("broken receiver accepted")
    with connect("127.0.0.1", cast_port) as second:
        second.start_app(app, force_launch=True)
        wait_for(
            "second sender joining", lambda: second.status.transport_id == transport
        )
        second.media_controller.block_until_active(timeout=5)
        wait_for(
            "second sender status",
            lambda: second.media_controller.status.player_state == "PLAYING",
        )
    if cast.status.transport_id != transport:
        raise RuntimeError("lost running session")
    mc.pause()
    wait_for("pause", lambda: mc.status.player_state == "PAUSED")
    mc.seek(15)
    wait_for("seek", lambda: abs(mc.status.current_time - 15) <= 1)
    mc.play()
    wait_for("resume", lambda: mc.status.player_state == "PLAYING")
    if player:
        wait_for("clock after seek", lambda: mc.status.current_time > 15.5)


def command(client, kind, error=None, **fields):
    payload = {"type": kind, **fields}
    channel = send(client, "urn:x-cast:com.google.cast.cac", payload)
    try:
        wait_for(kind, lambda: channel.replies)
    finally:
        client.unregister_handler(channel)
    expected = {"type": "SUCCESS", "requestId": payload["requestId"]}
    if error:
        expected.update(type="ERROR", code=error)
    assert channel.replies == {expected["type"]: expected}


def media_request(cast, kind, expect="MEDIA_STATUS", **fields):
    """Match the solicited reply, ignoring periodic status broadcasts."""
    request = {"type": kind, **fields}
    if kind not in ("QUEUE_LOAD", "LOAD", "PLAY_AGAIN", "RESUME_SESSION"):
        request.setdefault(
            "mediaSessionId", cast.media_controller.status.media_session_id
        )
    channel = send(cast, MEDIA, request)
    try:
        wait_for(
            kind + " reply",
            lambda: any(
                data.get("requestId") == request.get("requestId")
                for name, data in channel.replies.items()
                if name in (expect, "INVALID_REQUEST", "LOAD_FAILED")
            ),
        )
        if expect not in channel.replies:
            raise RuntimeError(kind + " rejected")
        return channel.replies[expect]
    finally:
        cast.unregister_handler(channel)


def expect_error(request, status):
    try:
        with urlopen(request, timeout=5):
            raise AssertionError(f"expected HTTP {status}")
    except HTTPError as error:
        error.close()
        assert error.code == status


def exercise_blob(cast, origin):
    launch(cast, IDS["default"])
    media = dict(contentId="recording", contentType="audio/wav")
    media_request(cast, "LOAD", media=media)

    def playing():
        status = media_request(cast, "GET_STATUS")["status"][0]
        assert "blob:" not in json.dumps(status)
        assert status["media"]["contentId"] == "recording"
        return status["playerState"] == "PLAYING"

    wait_for("object URL playback", playing, 15)
    media_request(cast, "SEEK", currentTime=15)
    wait_for("seek after revocation", lambda: playing() and cast.media_controller.status.current_time >= 14)
    media_request(cast, "STOP")
    if hasattr(origin, "blob_url"):
        expect_error(origin.blob_url, 404)
    media_request(cast, "LOAD", "LOAD_FAILED", media=media)
    print("PASS receiver Blob playback, private URL, seek and revocation")


def exercise_live(cast, origin, dynamic, cast_port, player):
    launch(cast, IDS["default"])
    media = dict(contentId="event", contentUrl=origin.root + origin.media, contentType=origin.mime,
                 streamType="LIVE", startAbsoluteTime=1700000000)

    if origin.media == "/event.m3u8":
        def status():
            return media_request(cast, "GET_STATUS")["status"][0]

        def playing(low, high):
            current = status()
            return (current["playerState"] == "PLAYING" and origin.reads.is_set()
                    and low < current["currentTime"] < high)

        origin.window_start = 0
        media_request(cast, "LOAD", media=dict(media, contentUrl=origin.root + "/window.m3u8"),
                      currentTime=0)
        wait_for("sliding DVR playback", lambda: playing(0.1, 7), 20)
        media_request(cast, "PAUSE")
        wait_for("sliding DVR pause", lambda: status()["playerState"] == "PAUSED")
        origin.window_start = 4
        wait_for("expired DVR position", lambda: status().get("liveSeekableRange", {}).get("start", 0) >= 8)
        current = status()
        assert current["liveSeekableRange"]["isMovingWindow"]
        assert current["playerState"] == "PAUSED"
        assert current["currentTime"] < current["liveSeekableRange"]["start"]
        origin.window_segment.clear()
        media_request(cast, "PLAY")
        wait_for("resume within DVR window", lambda: playing(10, 18))
        if player == "Kodi":
            assert origin.window_segment.is_set(), "Kodi did not request the first available segment"
        reply = media_request(cast, "SEEK", currentTime=0)["status"][0]
        assert reply["currentTime"] >= 8
        origin.reads.clear()

        # Exercise the direct media playlist first, then let the player choose
        # a variant via the master for the complete event-to-replay transition.
        media_request(cast, "LOAD", media=dict(media, contentUrl=origin.root + "/video0.m3u8"))
        wait_for("event live edge", lambda: playing(16, 36), 20)
        assert status()["liveSeekableRange"]["isLiveDone"] is False
        origin.reads.clear()
        origin.final_segment.clear()
        media_request(cast, "LOAD", media=media, currentTime=0)
        wait_for("event DVR start", lambda: playing(0.1, 8), 20)
        media_request(cast, "SEEK", currentTime=12)
        wait_for("event seek", lambda: playing(12.5, 16))
        assert status()["liveSeekableRange"]["isLiveDone"] is False
        media_request(cast, "PAUSE")
        wait_for("event pause", lambda: status()["playerState"] == "PAUSED")
        origin.ended = True
        wait_for("event completion", lambda: status().get("liveSeekableRange", {}).get("isLiveDone"))
        final = status()
        assert final["liveSeekableRange"]["end"] == 36
        if dynamic:
            assert final["customData"].count("LIVE_ENDED") == 1
        assert final["playerState"] == "PAUSED"
        media_request(cast, "SEEK", currentTime=24, resumeState="PLAYBACK_START")
        wait_for("replay after event", lambda: playing(24.4, 30))
        wait_for("final segment", origin.final_segment.is_set)
        wait_for("replay completion", lambda: status().get("idleReason") == "FINISHED", 18)
        print("PASS sliding DVR resume, HLS live edge, explicit zero, seek, paused event completion and replay")
        return

    def at(position, start, done=False):
        def matches():
            current = media_request(cast, "GET_STATUS")["status"][0]
            window = current.get("liveSeekableRange", {})
            return (window.get("start") == start and window.get("isLiveDone") == done
                    and current["currentTime"] == position)
        wait_for(f"live position {position} in window starting at {start}", matches)

    first = dict(media, customData={"probeHdr": True}) if dynamic else media
    media_request(cast, "LOAD", media=first)
    at(120, 0)
    initial = media_request(cast, "GET_STATUS", options=3)["status"][0]
    assert initial["videoInfo"] == dict(width=1280, height=720, hdrType="sdr")
    if dynamic:
        info = media_request(cast, "GET_STATUS")["status"][0]["media"]
        assert info["metadata"]["title"] == "hvc1.2.4.L120 pq, vp09.02.40.10 hlg"
    media_request(cast, "LOAD", media=media, currentTime=0)
    at(0, 0)
    media_request(cast, "PAUSE")
    at(0, 100)
    with connect("127.0.0.1", cast_port) as peer:
        peer.media_controller.block_until_active(timeout=5)
        paused = media_request(peer, "GET_STATUS")["status"][0]
        assert paused["liveSeekableRange"]["start"] == 100
        assert paused["videoInfo"] == dict(width=1920, height=1080, hdrType="hdr")
        assert paused["playerState"] == "PAUSED"
        media_request(peer, "PLAY")
    at(100, 100)
    media_request(cast, "SEEK", currentTime=500)
    at(150, 100, True)
    media_request(cast, "SEEK", currentTime=5)
    at(100, 100, True)
    final = media_request(cast, "GET_STATUS")["status"][0]
    assert final["videoInfo"] == dict(width=3840, height=2160, hdrType="dv")
    if dynamic:
        status = media_request(cast, "GET_STATUS")["status"][0]
        assert status["customData"] == ["LIVE_IS_MOVING_WINDOW_CHANGED", "LIVE_ENDED"]
    media_request(cast, "LOAD", media=dict(media, contentUrl=origin.root + "/second.wav"))
    at(120, 120)
    assert "videoInfo" not in media_request(cast, "GET_STATUS")["status"][0]
    assert not media_request(cast, "GET_STATUS")["status"][0]["supportedMediaCommands"] & 2
    media_request(cast, "SEEK", "INVALID_REQUEST", currentTime=15)
    media_request(cast, "QUEUE_LOAD", items=[
        {"media": media, "startTime": 15}, {"media": media}, {"media": media, "startTime": 0},
    ])
    at(15, 0)
    media_request(cast, "QUEUE_UPDATE", jump=1)
    at(120, 0)
    media_request(cast, "QUEUE_UPDATE", jump=1)
    at(0, 0)
    for override in (False, True):
        media_request(cast, "QUEUE_LOAD", items=[
            {"media": dict(media, contentId="intro", streamType="BUFFERED", duration=60)},
            {"media": media, "preloadTime": 65},
        ])
        wait_for("preloaded live item", lambda: media_request(
            cast, "GET_STATUS")["status"][0].get("preloadedItemId"))
        if override:
            media_request(cast, "QUEUE_UPDATE", jump=1, currentTime=0)
            at(0, 0)
        else:
            media_request(cast, "SEEK", currentTime=60)
            at(120, 0)
    print("PASS live edge, explicit zero, expired pause, DVR bounds, live end and queue starts")


def exercise_vast(cast, origin, player, cast_port, dynamic):
    origin.reserve_requests = 0
    origin.pod_attempts = []
    launch(cast, IDS["default"])
    media = {"contentId": "main", "contentType": origin.mime, "contentUrl": origin.root + origin.media}
    if not dynamic:
        media["vmapAdsRequest"] = {"adTagUrl": origin.root + "/schedule.xml"}
    media_request(cast, "LOAD", autoplay=True, media=media)

    def status(sender):
        return media_request(sender, "GET_STATUS")["status"][0]

    def playing(clip):
        current = status(cast)
        ad = current.get("breakStatus", {})
        clock = ad.get("currentBreakClipTime", current["currentTime"])
        return (current["playerState"] == "PLAYING" and ad.get("breakClipId") == clip
                and (not player or clock > 0.3))

    wait_for("VMAP pre-roll", lambda: playing("GENERATED:0"))
    with connect("127.0.0.1", cast_port) as peer:
        peer.media_controller.block_until_active(timeout=5)
        entry = status(peer)
        assert entry["breakStatus"]["breakId"] == "intro"
        assert entry["media"]["breaks"][0]["breakClipIds"] == ["GENERATED:0"]
        clip = entry["media"]["breakClips"][-1]
        assert clip["title"] == "Sample" and clip["duration"] == 60 and clip["whenSkippable"] == 0
        assert "/wrapper.xml" not in json.dumps(entry) and "/second.wav" not in json.dumps(entry)
        if dynamic:
            assert entry["customData"] == {"title": "Sample", "creative": "creative1", "ad": "campaign1"}
        assert "/track/" not in json.dumps(entry)
        media_request(peer, "PAUSE")
        wait_for("paused VAST pre-roll", lambda: status(cast)["playerState"] == "PAUSED")
        media_request(cast, "PLAY")
        wait_for("resumed VAST pre-roll", lambda: playing("GENERATED:0"))
        media_request(peer, "SKIP_AD")
        wait_for("programme after VAST", lambda: playing(None))
        assert status(peer)["mediaSessionId"] == entry["mediaSessionId"]
        expected = ["inline", "start", "wrapper-start", "pause", "resume", "skip"] + ([] if dynamic else ["wrapper"])
        schedule = status(peer)["media"]["breaks"]
        assert [br["position"] for br in schedule] == [0, 12, 36, 45, 50, 55], schedule
        assert schedule[0]["isWatched"] and schedule[1]["id"] == "middle"
        assert len({br["id"] for br in schedule}) == 6
        for index, target in enumerate((15, 40), 1):
            origin.short_ad.clear()
            origin.failed_ad.clear()
            media_request(cast, "SEEK", currentTime=target)
            if player:
                wait_for("inline VAST", lambda: playing(f"GENERATED:{index}"))
                assert status(peer)["breakStatus"]["breakId"] == schedule[index]["id"]
                assert origin.failed_ad.is_set()
            wait_for("programme after mid-roll", lambda: playing(None) and
                     target + (0.3 if player else 0) <= status(peer)["currentTime"] < target + 5)
            assert origin.short_ad.is_set()
            breaks = status(peer)["media"]["breaks"]
            assert breaks[index]["isWatched"]
            assert breaks[index]["breakClipIds"] == [f"GENERATED:{index}"]
            if index == 1:
                assert not breaks[2]["isWatched"]
            insertion = 12 if index == 1 else 36
            expected.extend(["25", "50", "75", "half-second", "90",
                             f"end-00%3A00%3A02.000-00%3A00%3A{insertion}.000"])
        session_id = entry["mediaSessionId"]
        origin.pod_attempts.clear()
        media_request(peer, "SEEK", currentTime=47)
        pod = [f"GENERATED:{i}" for i in range(3, 8)]
        for index, title in enumerate(["Sample", "replacement", "reserve", "last", "last"]):
            if index == 2:
                pod[index] = "GENERATED:8"
            clip_id = pod[index]
            wait_for("mixed VAST pod", lambda: playing(clip_id))
            entry = status(peer)
            assert entry["mediaSessionId"] == session_id == status(cast)["mediaSessionId"]
            assert entry["breakStatus"]["breakId"] == "pod"
            assert origin.reserve_requests == int(index >= 2)
            if dynamic:
                # The earlier rendition retry and wrapper fallback recovered.
                expected_errors = [[100, 1, True]] if index >= 2 else []
                assert entry["customData"].get("failures", []) == expected_errors
            if index == 2 and not player:
                assert origin.pod_attempts == ["ad-error.wav", "terminal-error.wav"]
            assert entry["media"]["breaks"][3]["breakClipIds"] == pod
            clips = {clip["id"]: clip for clip in entry["media"]["breakClips"]}
            assert clips[clip_id]["title"] == title
            if index >= 3:
                part = index - 2
                assert clips[clip_id]["duration"] == part
                if dynamic:
                    assert entry["customData"] == {
                        "title": title, "creative": f"part-{part}", "ad": f"campaign-{part}",
                        "failures": expected_errors,
                    }
            assert "/track/" not in json.dumps(entry)
            media_request(peer, "SKIP_AD")
        wait_for("programme after mixed pod", lambda: playing(None) and
                 47 <= status(cast)["currentTime"] < 50)
        expected.extend(["empty-303-00%3A00%3A45.000", "wrapper-empty-303", "first-wrapper", "inline", "start",
                         "skip", "replacement", "pod-failure-405", "reserve", "last", "part-1", "part-2"])
        media_request(peer, "SEEK", currentTime=52)
        wait_for("programme after failed ad", lambda: playing(None) and
                 52 <= status(cast)["currentTime"] < 56)
        assert "/track/" not in json.dumps(status(peer))
        expected.extend(["failed-405", "wrapper-failed-405"])
        if dynamic:
            # One failed clip can send multiple beacons and duplicate player reports.
            assert status(peer)["customData"]["failures"] == [[100, 1, True]] * 2
        media_request(peer, "SEEK", currentTime=56)
        wait_for("programme after unresolved VAST", lambda: playing(None) and
                 56 <= status(cast)["currentTime"] < 60)
        if dynamic:
            # A failed VAST request without any Error URL still reaches the app.
            assert status(peer)["customData"]["failures"] == [[100, 1, True]] * 2 + [[901, 1, True]]
        urls = sorted("/track/" + key + ("?ok" if dynamic else "") for key in expected)
        wait_for("VAST tracking", lambda: len(origin.beacons) >= len(urls))
        assert sorted(origin.beacons) == urls, origin.beacons
        media_request(cast, "STOP")
    print("PASS VMAP, VAST wrapper, generated clip, skip and resume", player or "simulated")


def exercise_stitched(cast, origin, player, cast_port, dynamic):
    extra = [
        {"id": "missing", "contentId": origin.root + "/ad-error.wav", "contentType": "audio/wav"},
        {"id": "short", "contentId": origin.root + "/short-ad.wav", "contentType": "audio/wav"},
    ] if player else []
    if dynamic:
        extra[:0] = [
            {"id": key, "contentId": origin.root + "/third.wav", "contentType": "audio/wav"}
            for key in ("omit", "rejected")
        ]
    launch(cast, IDS["default"])
    mc = cast.media_controller
    media_request(
        cast, "LOAD", autoplay=True,
        media={
            "contentId": "main",
            "contentUrl": origin.root + origin.media,
            "contentType": origin.mime,
            "metadata": {"title": "Programme"},
            "breaks": [
                {"id": "pre", "position": 0, "isWatched": dynamic, "breakClipIds": [c["id"] for c in extra] + ["first"]},
                {"id": "mid", "position": 8, "breakClipIds": ["second"]},
                {"id": "post", "position": -1, "breakClipIds": ["last"]},
            ],
            "breakClips": [
                {"id": name, "contentId": "opaque" if dynamic else origin.root + "/second.wav",
                 "contentType": "" if dynamic else "audio/wav", "title": name,
                 "whenSkippable": 2 if player and name == "second" else 0}
                for name in ("first", "second", "last")
            ] + extra,
        },
    )
    def status(sender):
        return media_request(sender, "GET_STATUS")["status"][0]

    def playing(sender, clip):
        current = status(sender)
        ad = current.get("breakStatus", {})
        return (current["playerState"] == "PLAYING" and ad.get("breakClipId") == clip
                and (not player or ad.get("currentBreakClipTime", 0) > 0.3))

    wait_for("pre-roll", lambda: playing(cast, "first"), 20)
    initial = status(cast)
    if dynamic:
        pre = ["pre/" + c["id"] for c in extra] + ["pre/first"]
        assert initial["customData"]["resolved"] == pre
        assert "/second.wav" not in json.dumps(initial)
        events = initial["customData"]["events"]
        assert [e for e in events if isinstance(e, list)] == [[901, 1]]
        assert "private clip diagnostic" not in json.dumps(initial)
        assert "BREAK_CLIP_LOADING/omit" not in events
        assert "BREAK_CLIP_LOADING/rejected" not in events
        assert events[-2:] == ["BREAK_CLIP_LOADING/first", "BREAK_CLIP_STARTED/first"]
    if player:
        assert origin.failed_ad.is_set() and origin.short_ad.is_set()
        assert initial["breakStatus"]["currentBreakTime"] >= 2
    assert initial["currentTime"] == 0 and initial["media"]["contentId"] == "main"
    with connect("127.0.0.1", cast_port) as peer:
        peer.media_controller.block_until_active(timeout=5)
        assert playing(peer, "first")
        media_request(peer, "SKIP_AD")
        wait_for("main content", lambda: playing(cast, None) if not player else
                 mc.status.current_time > 0.5 and "breakStatus" not in status(cast))
        if dynamic:
            assert status(peer)["customData"]["resolved"] == pre + ["mid/second"]
        media_request(cast, "SEEK", currentTime=15)
        wait_for("mid-roll", lambda: playing(peer, "second"))
        mid = status(peer)
        assert mid["currentTime"] == 8 and mid["mediaSessionId"] == initial["mediaSessionId"]
        if player:
            assert not mid["supportedMediaCommands"] & 512
            media_request(peer, "SKIP_AD", "INVALID_REQUEST")
            wait_for("mid-roll skippable", lambda: status(cast)["supportedMediaCommands"] & 512)
        media_request(cast, "SKIP_AD")
        wait_for("main restored", lambda: 15 <= mc.status.current_time < 19 and
                 "breakStatus" not in status(peer))
        if player:
            wait_for("main advancing", lambda: 15.5 < mc.status.current_time < 19)
        if dynamic:
            media_request(peer, "SEEK", currentTime=4)
            wait_for("watched mid-roll replay", lambda: playing(cast, "second"))
            wait_for("replay skippable", lambda: status(cast)["supportedMediaCommands"] & 512)
            media_request(cast, "SKIP_AD")
            wait_for("rewind restored", lambda: 4 <= mc.status.current_time < 8 and
                     "breakStatus" not in status(peer))
            if player:
                wait_for("rewind advancing", lambda: 4.5 < mc.status.current_time < 8)
            media_request(peer, "SEEK", currentTime=15)
            wait_for("replay disabled", lambda: 15 <= mc.status.current_time < 19 and
                     "breakStatus" not in status(peer))
        media_request(peer, "SEEK", currentTime=58 if player else 60)
        wait_for("post-roll", lambda: playing(cast, "last"))
        assert status(peer)["mediaSessionId"] == initial["mediaSessionId"]
        if dynamic:
            assert status(peer)["customData"]["resolved"] == pre + ["mid/second", "post/last", "mid/second"]
        media_request(cast, "SKIP_AD")
        wait_for("end after post-roll", lambda: mc.status.player_state == "IDLE")

        if not player:
            # One player sample can cross several programme positions. Only
            # an explicit seek should apply the closest-break policy.
            for action, expected in (("seek", ["late"]), ("progress", ["early", "late"]),
                                     ("end", ["early", "late", "outro"])):
                origin.report_position = None
                slots = [("late", 12), ("outro", -1), ("early", 10)]
                media_request(cast, "LOAD", autoplay=True, media={
                    "contentId": "sparse", "contentUrl": origin.root + origin.media,
                    "contentType": origin.mime,
                    "breaks": [{"id": key, "position": pos, "breakClipIds": [key]} for key, pos in slots],
                    "breakClips": [{"id": key, "contentId": origin.root + "/second.wav",
                                    "contentType": "audio/wav", "duration": 8, "whenSkippable": 0}
                                   for key, _ in slots],
                })
                wait_for("sparse programme", lambda: origin.report_position and playing(peer, None))
                if action == "seek":
                    media_request(peer, "SEEK", currentTime=15)
                elif action == "progress":
                    origin.report_position("PLAYING", 15)
                else:
                    origin.report_position("IDLE", 60)
                for key in expected:
                    wait_for(f"{action} break {key}", lambda: playing(peer, key))
                    assert status(cast)["currentTime"] == {"early": 10, "late": 12, "outro": 60}[key]
                    media_request(cast, "SKIP_AD")
                if action == "end":
                    wait_for("finished after final breaks", lambda: mc.status.player_state == "IDLE")
                else:
                    wait_for("restored programme", lambda: playing(peer, None) and status(peer)["currentTime"] == 15)
                    watched = {b["id"] for b in status(peer)["media"]["breaks"] if b.get("isWatched")}
                    assert watched == set(expected)
    print("PASS stitched pre-, mid- and post-roll with two senders", player or "simulated")


def exercise_ads(cast, origin, player, cast_port):
    launch(cast, IDS["default"])
    media_request(
        cast, "LOAD", autoplay=True,
        media={
            "contentUrl": origin.root + origin.media,
            "contentType": origin.mime,
            "breaks": [
                {"id": "early", "isEmbedded": True, "position": 10,
                 "breakClipIds": ["a"], "isWatched": True},
                {"id": "late", "isEmbedded": True, "position": 20, "breakClipIds": ["b"]},
            ],
            "breakClips": [
                {"id": "a", "duration": 6, "whenSkippable": 0},
                {"id": "b", "duration": 6, "whenSkippable": 0},
            ],
        },
    )
    mc = cast.media_controller
    wait_for("playing with ad policy", lambda: mc.status.player_state == "PLAYING", 30)

    with connect("127.0.0.1", cast_port) as peer:
        peer.media_controller.block_until_active(timeout=5)

        def clip(sender, expected):
            status = media_request(sender, "GET_STATUS")["status"][0]
            ad = status.get("breakStatus", {})
            return ad.get("breakClipId") == expected and (
                not player or ad["currentBreakClipTime"] > 0.3
            )

        start = media_request(peer, "SEEK", currentTime=35)["status"][0]
        assert start["currentTime"] == 10 and start["customData"]["decisions"] == 1
        wait_for("watched clip explicitly selected", lambda: clip(cast, "a"))
        media_request(cast, "SKIP_AD")
        wait_for("second receiver-selected clip", lambda: clip(peer, "b"))
        end = media_request(peer, "SKIP_AD")["status"][0]
        assert end["currentTime"] == 35 and "breakStatus" not in end
        if player:
            wait_for("resumed at destination", lambda: 35.5 < mc.status.current_time < 39)
        back = media_request(cast, "SEEK", currentTime=3)["status"][0]
        assert back["currentTime"] == 3 and back["customData"]["decisions"] == 2
        if player:
            wait_for("backward seek settled", lambda: 3.5 < mc.status.current_time < 7)
        selected = media_request(peer, "SEEK", currentTime=36)["status"][0]
        assert selected["currentTime"] == 10 and selected["customData"]["decisions"] == 3
        wait_for("selected subset", lambda: clip(cast, "a"))
        end = media_request(cast, "SKIP_AD")["status"][0]
        assert end["currentTime"] == 37 and "breakStatus" not in end
        if player:
            wait_for("changed destination", lambda: 37.5 < mc.status.current_time < 41)
        assert end["customData"]["failures"] == []
        failed = media_request(peer, "SEEK", currentTime=2)["status"][0]
        assert failed["currentTime"] == 2 and "breakStatus" not in failed
        assert failed["customData"]["failures"] == [902]
        wait_for("recovered seek", lambda: 2 <= mc.status.current_time < 8)
        media_request(peer, "GET_STATUS", customData={"scriptSeek": True})
        wait_for("asynchronous player seek", lambda: 39 <= mc.status.current_time < 45)
        final = media_request(cast, "GET_STATUS")["status"][0]
        assert final["customData"] == {"decisions": 5, "failures": [902]}
    mc.stop()
    wait_for("stop", lambda: mc.status.player_state == "IDLE")
    print("PASS receiver-selected breaks, watched replay, seek override and two senders", player or "simulated")


def exercise_tracks(cast, origin, cast_port, player):
    launch(cast, IDS["default"])
    media_request(cast, "LOAD", autoplay=True, media={
        "contentId": "tracks", "contentUrl": origin.root + origin.media, "contentType": origin.mime,
        **({} if player else {"tracks": [
            {"type": "TEXT", "trackId": 81, "language": "en", "subtype": "SUBTITLES",
             "trackContentId": origin.root + "/captions.vtt", "trackContentType": "text/vtt"},
        ]}),
    })
    wait_for("receiver-added captions", origin.captions.is_set, 20)

    def status(sender):
        return media_request(sender, "GET_STATUS")["status"][0]

    with connect("127.0.0.1", cast_port) as peer:
        peer.media_controller.block_until_active(timeout=5)
        wait_for("manager selection", lambda: status(peer)["customData"].get("scale") == 1.25)
        current = status(peer)
        report = current["customData"]
        caption = report["caption"]
        assert report["text"] == [caption] and caption in current["activeTrackIds"]
        assert report["changes"] >= 1
        assert current["media"]["textTrackStyle"]["fontScale"] == 1.25
        track = next(t for t in current["media"]["tracks"] if t["trackId"] == caption)
        assert track["trackContentId"] == origin.root + "/captions.vtt"
        if origin.dash:
            wait_for("receiver selected alternate audio", lambda: len(origin.audio_reads) == 2)
            assert report["initialAudio"] != report["audio"] and report["audio"] in current["activeTrackIds"]
        if player:
            wait_for("player showing subtitles", origin.subtitle_visible)
        media_request(peer, "EDIT_TRACKS_INFO", enableTextTracks=False)
        if player:
            wait_for("player hiding subtitles", lambda: not origin.subtitle_visible())
        wait_for("text manager follows sender", lambda: status(cast)["customData"]["text"] == [])
        if not player:
            media_request(cast, "EDIT_TRACKS_INFO", enableTextTracks=True)
            wait_for("previous receiver caption", lambda: status(peer)["customData"]["text"] == [caption])
            media_request(peer, "EDIT_TRACKS_INFO", activeTrackIds=[81], enableTextTracks=False)
            wait_for("IDs override toggle", lambda: status(cast)["customData"]["text"] == [81])
            media_request(cast, "EDIT_TRACKS_INFO", language="sv", activeTrackIds=[81], enableTextTracks=False)
            wait_for("language overrides IDs", lambda: status(peer)["customData"]["text"] == [caption])
        media_request(cast, "STOP")
    print("PASS receiver track managers, dynamic captions and sender edits", player or "simulated")


def exercise_controls(cast, origin, player, cast_port):
    launch(cast, IDS["default"])
    mc = cast.media_controller
    track = {
        "trackId": 17,
        "type": "TEXT",
        "subtype": "SUBTITLES",
        "language": "en",
        "name": "English",
        "trackContentId": origin.root + "/captions.vtt",
        "trackContentType": "text/vtt",
    }
    media_request(
        cast,
        "LOAD",
        media={
            "contentUrl": origin.root + origin.media,
            "contentType": origin.mime,
            "tracks": [track],
            "metadata": {"title": "Controls"},
            "breaks": [{
                "id": "mid", "isEmbedded": True, "expanded": True,
                "position": 32, "breakClipIds": ["spot"],
            }],
            "breakClips": [{"id": "spot", "duration": 16, "whenSkippable": 8}],
        },
        activeTrackIds=[17],
        playbackRate=1.0 if player == "Kodi" else 1.25,
        autoplay=True,
    )
    wait_for("playing controls", lambda: mc.status.player_state == "PLAYING", 30)
    wait_for("external captions", origin.captions.is_set)

    def status():
        return media_request(cast, "GET_STATUS")["status"][0]

    snapshot = status()
    assert snapshot["items"][0]["itemId"] == snapshot["currentItemId"]
    flags = snapshot["supportedMediaCommands"]
    assert flags & 4096 and 17 in snapshot["activeTrackIds"]
    assert any(
        t.get("trackContentId") == track["trackContentId"] and t["trackId"] == 17
        for t in snapshot["media"]["tracks"]
    )
    if origin.dash:
        assert origin.video.is_set() and origin.audio.is_set()
        if player == "Shaka":
            assert origin.relay.is_set() and origin.direct.is_set()
        audio = [
            t["trackId"] for t in snapshot["media"]["tracks"] if t["type"] == "AUDIO"
        ]
        assert len(audio) == 2
        other = next(i for i in audio if i not in snapshot["activeTrackIds"])
        language = next(t["language"] for t in snapshot["media"]["tracks"] if t["trackId"] == other)
        media_request(cast, "EDIT_AUDIO_TRACKS", language="zz", expect="INVALID_REQUEST")
        media_request(cast, "EDIT_AUDIO_TRACKS", language=language.upper())
        wait_for("second audio stream", lambda: len(origin.audio_reads) == 2)
        assert set(status()["activeTrackIds"]) == {other, 17}
        media_request(cast, "EDIT_TRACKS_INFO", activeTrackIds=[other, 17])
    if flags & 8192:
        assert snapshot["playbackRate"] == (1 if player == "Kodi" else 1.25)
        media_request(cast, "SET_PLAYBACK_RATE", playbackRate=1.5)
        rejected = media_request(cast, "SET_PLAYBACK_RATE", "INVALID_REQUEST", playbackRate=80)
        assert rejected["reason"] == "INVALID_PARAMS"
        assert status()["playbackRate"] == 1.5
        if player:
            wait_for("clock at new rate", lambda: mc.status.current_time > 1)
            start = time.monotonic()
            pos = status()["currentTime"]
            time.sleep(4)
            speed = (status()["currentTime"] - pos) / (time.monotonic() - start)
            assert 1.15 < speed < 1.85, speed
        media_request(cast, "SET_PLAYBACK_RATE", relativePlaybackRate=2 / 3)
        assert status()["playbackRate"] == 1
    else:
        assert player == "Kodi"
        media_request(cast, "SET_PLAYBACK_RATE", "INVALID_REQUEST", playbackRate=1.25)
    media_request(cast, "EDIT_TRACKS_INFO", "INVALID_REQUEST", activeTrackIds=[999])
    media_request(cast, "EDIT_TRACKS_INFO", activeTrackIds=[])
    assert 17 not in status()["activeTrackIds"]
    media_request(
        cast,
        "EDIT_TRACKS_INFO",
        enableTextTracks=True,
        language="en",
        textTrackStyle={"fontScale": 1.25},
    )
    assert 17 in status()["activeTrackIds"]
    media_request(cast, "SEEK", currentTime=15, resumeState="PLAYBACK_PAUSE")
    wait_for(
        "paused seek",
        lambda: (
            mc.status.player_state == "PAUSED" and 14 <= mc.status.current_time < 17
        ),
    )
    media_request(
        cast, "SEEK", currentTime=2, relativeTime=10, resumeState="PLAYBACK_START"
    )
    wait_for(
        "relative seek",
        lambda: (
            mc.status.player_state == "PLAYING" and 24 <= mc.status.current_time < 30
        ),
    )
    if player:
        wait_for(
            "player clock after relative seek",
            lambda: 26.5 < mc.status.current_time < 31,
        )
    media_request(cast, "SEEK", currentTime=35, resumeState="PLAYBACK_PAUSE")
    wait_for("paused in break", lambda: mc.status.player_state == "PAUSED" and 34 <= mc.status.current_time < 39)
    if player:
        time.sleep(1)  # Allow deferred player seeks to settle after the Cast reply.
    early = status()
    assert early["breakStatus"]["breakClipId"] == "spot"
    assert not early["supportedMediaCommands"] & 512
    media_request(cast, "SKIP_AD", "INVALID_REQUEST")
    media_request(cast, "SEEK", currentTime=43, resumeState="PLAYBACK_PAUSE")
    wait_for("skippable clip", lambda: status()["supportedMediaCommands"] & 512)
    if player:
        time.sleep(1)
    skipped = media_request(cast, "SKIP_AD")["status"][0]
    assert skipped["currentTime"] == 48 and "breakStatus" not in skipped
    assert not skipped["supportedMediaCommands"] & 512
    if player:
        time.sleep(1)
        settled = status()
        assert abs(settled["currentTime"] - 48) < 0.5
        assert "breakStatus" not in settled
        mc.play()
        wait_for("playback after skip", lambda: 48.5 <= mc.status.current_time < 52)
    assert "breakStatus" not in status()
    media_request(cast, "SKIP_AD", "INVALID_REQUEST")
    # Four seconds of pre-roll put the mid-roll at raw time 12. Both
    # clips share content time 8 and the 60-second stream has 45s of content.
    media_request(
        cast, "LOAD", currentTime=8, autoplay=True,
        media={
            "contentUrl": origin.root + origin.media,
            "contentType": origin.mime,
            "metadata": {"title": "Embedded timeline"},
            "breaks": [
                {"id": "pre", "isEmbedded": True, "position": 0, "breakClipIds": ["intro"]},
                {"id": "mid", "isEmbedded": True, "position": 8, "breakClipIds": ["one", "two"]},
            ],
            "breakClips": [
                {"id": "intro", "duration": 4},
                {"id": "one", "duration": 6, "whenSkippable": 0},
                {"id": "two", "duration": 5, "whenSkippable": 0},
            ],
        },
    )
    def in_clip(name):
        snapshot = status()
        ad = snapshot.get("breakStatus", {})
        return (
            snapshot["playerState"] == "PLAYING"
            and ad.get("breakClipId") == name
            and (not player or ad["currentBreakClipTime"] > 0.3)
        )
    wait_for("first unexpanded ad", lambda: in_clip("one"), 30)
    first = status()
    assert first["currentTime"] == 8
    assert abs(first["media"]["duration"] - 45) < 0.5
    assert first["media"]["breaks"][1]["isWatched"]
    media_request(cast, "SKIP_AD")
    wait_for("second unexpanded ad", lambda: in_clip("two"))
    second = status()
    assert second["currentTime"] == 8
    ad = second["breakStatus"]
    assert abs(ad["currentBreakTime"] - ad["currentBreakClipTime"] - 6) < 0.001
    resumed = media_request(cast, "SKIP_AD")["status"][0]
    assert resumed["currentTime"] == 8 and "breakStatus" not in resumed
    if player:
        wait_for("content clock resumes", lambda: 8.5 < mc.status.current_time < 12)
    media_request(cast, "SEEK", currentTime=21, resumeState="PLAYBACK_PAUSE")
    if player:
        time.sleep(1)
    wait_for("seek beyond both breaks", lambda: abs(status()["currentTime"] - 21) < 0.5)
    relative = media_request(cast, "SEEK", relativeTime=-16)["status"][0]
    assert abs(relative["currentTime"] - 5) < 0.5
    assert "breakStatus" not in relative
    # A seek over two unwatched breaks must enter the one nearest the
    # destination. Skipping it resumes the original seek.
    media_request(
        cast, "LOAD", autoplay=True,
        media={
            "contentUrl": origin.root + origin.media,
            "contentType": origin.mime,
            "metadata": {"title": "Seek breaks"},
            "breaks": [
                {"id": "early", "isEmbedded": True, "position": 10, "breakClipIds": ["a"]},
                {"id": "late", "isEmbedded": True, "position": 20, "breakClipIds": ["b"]},
            ],
            "breakClips": [
                {"id": "a", "duration": 4, "whenSkippable": 0},
                {"id": "b", "duration": 6, "whenSkippable": 0},
            ],
        },
    )
    wait_for("seek test playing", lambda: mc.status.title == "Seek breaks" and mc.status.player_state == "PLAYING", 30)
    destination = media_request(cast, "SEEK", currentTime=35)["status"][0]
    assert destination["currentTime"] == 20
    assert destination["breakStatus"]["breakClipId"] == "b"
    wait_for("closest unwatched break", lambda: in_clip("b"))
    assert status()["media"]["breaks"][1]["isWatched"]
    returned = media_request(cast, "SKIP_AD")["status"][0]
    assert returned["currentTime"] == 35 and "breakStatus" not in returned
    if player:
        wait_for("post-ad seek settled", lambda: 35.5 < mc.status.current_time < 39)
    replay = media_request(cast, "SEEK", currentTime=16)["status"][0]
    assert replay["currentTime"] == 16 and "breakStatus" not in replay
    if player:
        wait_for("replay passes watched ad", lambda: 20.5 < mc.status.current_time < 23, 8)
    if not player:
        media_request(cast, "SET_VOLUME", volume={"level": 0.4, "muted": True})
        media_request(cast, "SET_VOLUME", volume={"muted": False})
        volume = status()["volume"]
        assert volume["level"] == 0.4 and not volume["muted"]
    media_request(cast, "SET_VOLUME", "INVALID_REQUEST", volume={"level": 2})
    if not player:
        origin.forced_commands = []
        media_request(cast, "LOAD", autoplay=True, media={
            "contentUrl": origin.root + origin.media, "contentType": origin.mime,
            "metadata": {"title": "Forced subtitles"},
        })

        with connect("127.0.0.1", cast_port) as peer:
            peer.media_controller.block_until_active(timeout=5)

            def selected(audio, subtitle):
                wait_for(
                    "player subtitle selection",
                    lambda: origin.forced_commands
                    and set(origin.forced_commands[-1]) == {audio, subtitle},
                )
                expected = {audio, 22} if subtitle == 22 else {audio}
                for current in (status(), media_request(peer, "GET_STATUS")["status"][0]):
                    assert {t["trackId"] for t in current["media"]["tracks"]} == {10, 11, 22}
                    assert set(current["activeTrackIds"]) == expected

            selected(10, -20)
            media_request(cast, "EDIT_TRACKS_INFO", "INVALID_REQUEST", activeTrackIds=[10, -20])
            media_request(cast, "EDIT_AUDIO_TRACKS", language="EN")
            selected(11, -21)
            media_request(peer, "EDIT_TRACKS_INFO", enableTextTracks=True)
            selected(11, 22)
            media_request(cast, "EDIT_AUDIO_TRACKS", language="sv")
            selected(10, 22)
            media_request(peer, "EDIT_TRACKS_INFO", enableTextTracks=False)
            selected(10, -20)
        assert len(origin.forced_commands) == 5
    mc.stop()
    wait_for("stop", lambda: mc.status.player_state == "IDLE")
    print(
        "PASS controls, captions, rate, seeks, embedded ad skip, invalid commands and stop",
        player or "simulated",
    )


def exercise_queue(cast, origin, player, cast_port):
    app = IDS["default"]
    launch(cast, app)
    mc = cast.media_controller

    def item(title, **options):
        return {
            "media": {
                "contentUrl": origin.root + origin.media,
                "contentType": origin.mime,
                "metadata": {"title": title},
            },
            **options,
        }

    def playing(title):
        wait_for(
            title,
            lambda: mc.status.title == title and mc.status.player_state == "PLAYING",
            30,
        )

    def ids():
        return media_request(cast, "QUEUE_GET_ITEM_IDS", "QUEUE_ITEM_IDS")["itemIds"]

    if not player:
        # The loading response repeats the active media in extendedStatus.
        title = "å" * 17000
        loading = []

        class LoadingObserver(BaseController):
            def receive_message(self, message, data):
                for status in data.get("status", []):
                    if status.get("loadingItemId"):
                        loading.append(status)
                return False

        observer = LoadingObserver(MEDIA)
        cast.register_handler(observer)
        try:
            media_request(cast, "QUEUE_LOAD", items=[item(title)])
            wait_for("large title playing", lambda: mc.status.title == title and mc.status.player_state == "PLAYING")
            assert loading and loading[0]["extendedStatus"]["playerState"] == "LOADING"
            assert loading[0]["media"]["metadata"]["title"] == title
            assert loading[0]["extendedStatus"]["mediaSessionId"] == mc.status.media_session_id
        finally:
            cast.unregister_handler(observer)

    if not origin.dash and player:
        second = item("Old successor", preloadTime=65)
        second["media"]["contentUrl"] = origin.root + "/second.wav"
        media_request(cast, "QUEUE_LOAD", items=[item("First song"), second])
        playing("First song")
        first_id, next_id = ids()

        def ready():
            return media_request(cast, "GET_STATUS")["status"][0].get("preloadedItemId")

        wait_for("prepared song", lambda: ready() == next_id)
        mc.pause()
        wait_for("paused queue", lambda: mc.status.player_state == "PAUSED")
        media_request(cast, "SEEK", currentTime=56, resumeState="PLAYBACK_PAUSE")
        wait_for("paused seek", lambda: mc.status.current_time >= 55)
        replacement = item("Replacement", preloadTime=65)
        replacement["media"]["contentUrl"] = origin.root + "/third.wav"
        media_request(cast, "QUEUE_UPDATE", items=[{"itemId": next_id, **replacement}])
        assert ids() == [first_id, next_id]
        mc.play()
        playing("First song")
        wait_for("replacement prepared", lambda: ready() == next_id)
        playing("Replacement")
        # Distinguish the decoded replacement from the original 60-second song.
        wait_for("replacement duration", lambda: mc.status.duration == 24)
        wait_for("new song clock", lambda: 0 < mc.status.current_time < 10)
        mc.stop()
        wait_for("audio queue stop", lambda: mc.status.player_state == "IDLE")

    if origin.dash and player == "Shaka":
        upcoming = item("Prepared DASH", preloadTime=30)
        upcoming["media"]["contentUrl"] = origin.root + "/next.mpd"
        hls = item("Prepared HLS", preloadTime=65)
        hls["media"].update(contentUrl=origin.root + "/master.m3u8", contentType="application/vnd.apple.mpegurl")
        media_request(cast, "QUEUE_LOAD", items=[
            item("Initial DASH", playbackDuration=30), upcoming, hls
        ])
        playing("Initial DASH")
        wait_for("next DASH media before handoff", origin.next_segment.is_set, 12)
        assert mc.status.title == "Initial DASH" and mc.status.player_state == "PLAYING"
        mc.queue_next()
        playing("Prepared DASH")
        wait_for("playback after handoff", lambda: mc.status.current_time > 1)
        assert origin.next_manifests == 1, origin.next_manifests
        wait_for("HLS media before handoff", origin.hls_segment.is_set, 12)
        assert mc.status.title == "Prepared DASH" and mc.status.player_state == "PLAYING"
        mc.queue_next()
        playing("Prepared HLS")
        wait_for("HLS playback after handoff", lambda: mc.status.current_time > 1)
        assert origin.hls_manifests == 1, origin.hls_manifests

    media_request(
        cast,
        "QUEUE_LOAD",
        startIndex=1,
        id="playlist",
        queueType="PLAYLIST",
        name="Fixture",
        containerMetadata={"title": "Collection"},
        items=[item("One"), item("Two", preloadTime=0), item("Three", preloadTime=-1)],
    )
    playing("Two")
    session = mc.status.media_session_id
    first, second, third = ids()
    assert len({first, second, third}) == 3
    for flags in (1, 2, 3, 0):
        status = media_request(cast, "GET_STATUS", options=flags)["status"][0]
        assert ("media" in status) == ("queueData" in status) == (not flags & 1)
        assert ("items" in status) == (not flags & 2)
        if "items" in status:
            assert [i["itemId"] for i in status["items"]] == [first, second, third]
            assert all(("media" in i) == (not flags & 1) for i in status["items"])
    assert status["queueData"]["containerMetadata"]["title"] == "Collection"
    assert [i.get("preloadTime") for i in status["items"]] == [None, 0, -1]
    assert "preloadedItemId" not in status
    assert status["queueData"]["id"] == "playlist"
    shuffled = media_request(cast, "QUEUE_UPDATE", shuffle=True)["status"][0]
    assert shuffled["queueData"]["shuffle"] and shuffled["currentItemId"] == second
    assert ids()[0] == second
    restored = media_request(cast, "QUEUE_UPDATE", shuffle=False)["status"][0]
    assert not restored["queueData"]["shuffle"] and ids() == [first, second, third]
    with connect("127.0.0.1", cast_port) as peer:
        peer.media_controller.block_until_active(timeout=5)
        wait_for(
            "second sender in queue",
            lambda: peer.media_controller.status.title == "Two",
        )
        result = media_request(
            peer, "QUEUE_GET_ITEMS", "QUEUE_ITEMS", itemIds=[third, first]
        )
        assert [x["media"]["metadata"]["title"] for x in result["items"]] == [
            "Three",
            "One",
        ]
        media_request(peer, "QUEUE_UPDATE", jump=1)
        playing("Three")
    assert mc.status.media_session_id == session
    media_request(cast, "QUEUE_INSERT", items=[item("Four")], insertBefore=second)
    fourth = ids()[1]
    media_request(cast, "QUEUE_REORDER", itemIds=[fourth], insertBefore=first)
    assert ids() == [fourth, first, second, third]
    media_request(cast, "QUEUE_REMOVE", itemIds=[third], currentItemId=first)
    playing("One")
    media_request(cast, "QUEUE_UPDATE", repeatMode="REPEAT_ALL", currentItemId=second)
    playing("Two")
    mc.queue_next()
    playing("Four")
    mc.queue_prev()
    playing("Two")
    media_request(cast, "QUEUE_UPDATE", "INVALID_REQUEST", sequenceNumber=999, jump=1)
    media_request(cast, "QUEUE_REMOVE", "INVALID_REQUEST", itemIds=[first, 999])
    media_request(cast, "STOP", "INVALID_REQUEST", mediaSessionId=session + 1)
    assert ids() == [fourth, first, second]
    if not player:
        def preloaded():
            return media_request(cast, "GET_STATUS")["status"][0].get("preloadedItemId")

        media_request(cast, "QUEUE_UPDATE", items=[{"itemId":fourth, "preloadTime":10}])
        mc.seek(45)
        wait_for("early seek", lambda: mc.status.current_time == 45)
        assert preloaded() is None
        mc.seek(52)
        wait_for("scheduled preload", lambda: preloaded() == fourth)
        mc.seek(20)
        wait_for("cancel preload on seek", lambda: preloaded() is None)
        mc.seek(53)
        wait_for("second preload", lambda: preloaded() == fourth)
        media_request(cast, "QUEUE_UPDATE", items=[{"itemId":fourth, "preloadTime":-1}])
        assert preloaded() is None
    # Two individually valid metadata entries exceed a single Cast frame together.
    large = ["A" * 34000, "B" * 34000]
    for title in large:
        media_request(cast, "QUEUE_INSERT", items=[item(title)])
    oversized = ids()[-2:]
    snapshot = media_request(cast, "GET_STATUS")["status"][0]
    assert snapshot["currentItemId"] == second and "items" not in snapshot
    media_request(cast, "QUEUE_GET_ITEMS", "INVALID_REQUEST", itemIds=oversized)
    for item_id, title in zip(oversized, large):
        page = media_request(cast, "QUEUE_GET_ITEMS", "QUEUE_ITEMS", itemIds=[item_id])
        assert page["items"][0]["media"]["metadata"]["title"] == title
    media_request(cast, "QUEUE_REMOVE", itemIds=oversized)
    assert ids() == [fourth, first, second]
    media_request(
        cast,
        "LOAD",
        queueData={
            "items": [item("Short", playbackDuration=1), item("Last", autoplay=False)]
        },
    )
    playing("Short")
    if not player:
        mc.seek(2)
    wait_for(
        "paused at next item",
        lambda: mc.status.title == "Last" and mc.status.player_state == "PAUSED",
        25,
    )
    if not player:
        session_id = mc.status.media_session_id
        media_request(cast, "SEEK", currentTime=15, resumeState="PLAYBACK_PAUSE")
        media_request(cast, "PLAY_AGAIN", "INVALID_REQUEST", mediaSessionId=session_id + 1)
        restarted = media_request(cast, "PLAY_AGAIN", mediaSessionId=session_id)["status"][0]
        assert restarted["mediaSessionId"] == session_id and restarted["currentTime"] == 0
        assert restarted["playerState"] == "PLAYING"
        mc.seek(60)
        wait_for("finished last item", lambda: mc.status.idle_reason == "FINISHED")
        assert ids() == []
        media_request(cast, "PLAY_AGAIN")
        playing("Last")
        assert mc.status.media_session_id != session_id
        assert mc.status.current_time == 0
    else:
        mc.play()
        playing("Last")
    mc.stop()
    wait_for("stop", lambda: mc.status.player_state == "IDLE")
    assert ids() == []
    media_request(cast, "PLAY_AGAIN", "INVALID_REQUEST")
    print(
        "PASS queue, two senders, edits, repeat, invalid commands, auto-advance and stop",
        player or "simulated",
    )


def exercise_delivery(cast, peer):
    observed = []

    class Observer(BaseController):
        def receive_message(self, message, data):
            for entry in data.get("status", [data]):
                if delivery := (entry.get("customData") or {}).get("delivery"):
                    observed.append(delivery)
            return False

    observer = Observer(MEDIA)
    cast.register_handler(observer)
    try:
        private = media_request(peer, "GET_STATUS", customData={"delivery": "target"})["status"][0]
        assert "media" not in private and "media" not in private["items"][0]
        assert private["customData"]["delivery"] == "target"
        wait_for("oversized status fallback", lambda: cast.status.status_text ==
                 peer.status.status_text == cast.status.display_name, 4)
        error = media_request(peer, "GET_STATUS", "INVALID_REQUEST", customData={"delivery": "error"})
        assert error["reason"] == "APP_ERROR" and error["customData"]["delivery"] == "error"
        public = media_request(peer, "GET_STATUS", customData={"delivery": "all"})["status"][0]
        assert "items" not in public and "media" in public
        wait_for("receiver broadcast", lambda: "all" in observed)
        wait_for("status recovery", lambda: cast.status.status_text == peer.status.status_text == "Active")
        assert observed == ["all"]
    finally:
        cast.unregister_handler(observer)


def exercise_load(cast, origin, cast_port, player):
    if not player:
        def display(active, standby):
            origin.player_socket.send(json.dumps({
                "type": "display", "activeInput": active, "standby": standby,
            }))

        display(False, False)
        wait_for("inactive display before launch", lambda: cast.status.is_active_input is False, 4)
        origin.volume_commands = []
        cast.set_volume(0.75)
    launch(cast, IDS["default"])
    wait_for("ready status text", lambda: cast.status.status_text == "Waiting for media")
    app_name = cast.status.display_name
    def check_error(reply):
        assert reply["reason"] == "NOT_AVAILABLE_IN_REGION"
        assert reply["severity"] == 1 and reply["detailedErrorCode"] == 322
        assert reply["playerErrorCode"] == 42 and reply["itemId"] == 7
        assert reply["customData"] == {"fixture": True}
        assert "privateField" not in reply

    check_error(media_request(cast, "LOAD", "LOAD_FAILED", media={
        "contentId": "rejected", "contentType": origin.mime,
    }))
    def stats(sender):
        return media_request(sender, "GET_STATUS")["status"][0]["customData"]["stats"]

    for item in ("first", "second"):
        media = {
            "contentId": item,
            "contentType": origin.mime,
            "metadata": {"studio": "Fixture"},
            "customData": {"source": "media"},
            "tracks": [{"trackId": 5, "type": "AUDIO", "isInband": True}],
            "breaks": [{"id": "example", "position": 60, "isEmbedded": True, "breakClipIds": []}],
            "hlsSegmentFormat": "FMP4",
            "extension": {"value": 42},
        }
        request = {
            "credentials": "fixture-secret",
            "credentialsType": "fixture",
            "customData": {
                "source": "request",
                "url": origin.root + (
                    "/unresolved.mpd" if origin.dash and item == "first" else origin.media
                ),
                "session": cast.status.transport_id,
            },
            "loadOptions": {"fixture": True},
            "sequenceNumber": 0,
            "mediaSessionId": 0,
        }
        if item == "first":
            request["media"] = media
            if origin.dash:
                media["tracks"].append({
                    "trackId": 17, "type": "TEXT", "subtype": "SUBTITLES",
                    "language": "en", "trackContentId": origin.root + "/pending.vtt",
                    "trackContentType": "text/vtt",
                })
                request["activeTrackIds"] = [17]
        else:
            request.update(
                queueData={
                    "id": "playlist",
                    "items": [{"media": media, "customData": {"source": "item"}}],
                },
                currentTime=0,
            )
            media_request(
                cast, "LOAD", "INVALID_REQUEST", **{**request, "sequenceNumber": 999}
            )
        media_request(cast, "LOAD", **request)
        mc = cast.media_controller
        wait_for(
            "intercepted " + item,
            lambda: mc.status.title == "Playing " + item
            and mc.status.player_state == "PLAYING",
            20,
        )
        if origin.dash and item == "first":
            assert origin.manifest_hook.is_set()
            wait_for("transformed segments", origin.segment_hook.is_set)
            wait_for("intercepted subtitles", origin.captions.is_set)
            wait_for("decoded media", lambda: mc.status.current_time > 1)
        with connect("127.0.0.1", cast_port) as peer:
            peer.media_controller.block_until_active(timeout=5)
            # An unknown connection extension must not unsubscribe this sender.
            peer.socket_client.send_message(
                peer.status.transport_id, NS_CONNECTION, {"type": "FIXTURE_EXTENSION"},
                no_add_request_id=True,
            )
            status = media_request(peer, "GET_STATUS")
            current = status["status"][0]
            if getattr(origin, "profile_config", None):
                profile = current["customData"]["profile"]
                device = origin.profile_config.get("device", {})
                for field in ("model", "manufacturer"):
                    if field in device:
                        assert profile[field] == device[field]
                config = origin.profile_config.get("cast", {})
                if "receiver_resolution" in config:
                    assert profile["resolution"] == config["receiver_resolution"]
                for key, value in config.get("device_capabilities", {}).items():
                    assert profile["capabilities"][key] == value
            assert current["media"]["contentId"] == item
            assert cast.status.status_text == peer.status.status_text == "Opening " + item
            assert cast.status.display_name == peer.status.display_name == app_name
            assert current["customData"]["senderCount"] == 2
            assert current["customData"]["disconnected"] == int(item == "second")
            if item == "first":
                if not player:
                    assert current["customData"]["initialDisplay"] == ["NOT_VISIBLE", "NOT_STANDBY", True]
                    for active, standby in [(True, False), (True, False), (True, True), (True, None)]:
                        display(active, standby)
                        wait_for("display broadcast", lambda: all(
                            c.status.is_active_input == (active and not standby)
                            and c.status.is_stand_by == bool(standby) for c in (cast, peer)
                        ))
                    expected = [
                        ["visible", True, "VISIBLE", False],
                        ["standby", True, "STANDBY"],
                        ["visible", False, "NOT_VISIBLE", True],
                        ["standby", False, "UNKNOWN"],
                        ["visible", True, "VISIBLE", False],
                    ]
                    report = media_request(peer, "GET_STATUS")["status"][0]["customData"]
                    assert report["displayEvents"] == expected
                    assert report["visibility"] == ["visible", "hidden", "visible"]
                    assert current["customData"]["initialVolume"] == 0.75
                    assert current["volume"]["level"] == 1
                    peer.set_volume(0.5)
                    peer.set_volume(0.5)
                    cast.set_volume_muted(True)
                    peer.set_volume_muted(False)
                    changes = [[0.5, False], [0.5, True], [0.5, False]]
                    status = media_request(cast, "GET_STATUS")["status"][0]
                    assert status["customData"]["volumes"] == changes
                    wait_for("receiver volume", lambda: len(origin.volume_commands) >= 4)
                    assert origin.volume_commands == [[0.75, False], *changes]
                exercise_delivery(cast, peer)
                assert current["customData"]["beforeStart"] == 0
                assert current["customData"]["current"] == current["supportedMediaCommands"] == 1
                assert current["customData"]["configured"] == 1
                denied = media_request(peer, "SEEK", "INVALID_REQUEST", currentTime=30)
                assert denied["reason"] == "NOT_SUPPORTED"
                assert current["customData"]["seeks"] == 0
                media_request(peer, "PAUSE")
                wait_for("default status text", lambda: cast.status.status_text == peer.status.status_text == app_name)
                wait_for("updated sender commands", lambda: mc.status.supported_media_commands == 3)
                if not player:
                    wait_for("receiver pause", lambda: stats(peer)["stateHistory"][-1]["state"] == "paused")
                    paused = stats(peer)
                    assert [entry["state"] for entry in paused["stateHistory"]] == ["buffering", "playing", "paused"]
                    assert abs(paused["stateHistory"][-1]["timestamp"] - time.time()) < 5
                changed = media_request(peer, "SEEK", currentTime=30)["status"][0]
                assert changed["currentTime"] == 12 and changed["customData"]["seeks"] == 1
                assert changed["breakStatus"]["breakClipId"] == "promo"
                assert changed["items"][0]["media"]["breakClips"][0]["id"] == "promo"
                assert changed["customData"]["clipTime"] == 2
                assert changed["customData"]["clipDuration"] == 8
                assert changed["customData"]["transitions"] == ["BREAK_STARTED", "BREAK_CLIP_STARTED"]
                suppressed = send(peer, MEDIA, {
                    "type": "SEEK", "mediaSessionId": current["mediaSessionId"], "currentTime": 40
                })
                after = media_request(peer, "GET_STATUS")["status"][0]
                assert after["customData"]["seeks"] == 2 and after["currentTime"] < 20
                assert not suppressed.replies
                peer.unregister_handler(suppressed)
                check_error(media_request(peer, "SEEK", "INVALID_REQUEST", currentTime=44))
                media_request(peer, "SEEK", "INVALID_REQUEST", currentTime=45)
                if not player:
                    sought = stats(cast)
                    assert sought["estimatedBandwidth"] == 4000000
                    assert sought["streamBandwidth"] == 1250000 and sought["loadLatency"] == 0.25
                    assert "privateField" not in sought
                    assert sought["switchHistory"] == paused["switchHistory"] == [
                        dict(timestamp=100.25, type="variant", fromAdaptation=True, bandwidth=1250000),
                        dict(timestamp=102, type="text", fromAdaptation=False, bandwidth=None),
                    ]
                    assert sought["absolutePlayTime"] == paused["absolutePlayTime"]
                    assert sought["pauseTime"] > paused["pauseTime"]
                    assert len(sought["stateHistory"]) == 3
                    assert abs(sought["playTime"] - sought["absolutePlayTime"] - sought["pauseTime"]) < 1e-6
                media_request(peer, "PLAY")
                wait_for("legacy status text", lambda: cast.status.status_text == peer.status.status_text == "Resumed")
                cleared = media_request(cast, "GET_STATUS")["status"][0]
                if not player:
                    playing = stats(cast)
                    assert playing["estimatedBandwidth"] == 5000000
                    assert playing["switchHistory"] == sought["switchHistory"]
                assert cleared["supportedMediaCommands"] == 1
                assert "breakStatus" not in cleared and not cleared["customData"]["promo"]
                assert cleared["customData"]["clipTime"] is None
                assert not cleared["items"][0]["media"].get("breakClips")
                assert cleared["customData"]["transitions"] == [
                    "BREAK_STARTED", "BREAK_CLIP_STARTED", "BREAK_CLIP_ENDED", "BREAK_ENDED"
                ]
            assert current["media"]["metadata"]["studio"] == "Updated"
            if item == "second":
                if not player:
                    resumed = stats(peer)
                    assert "estimatedBandwidth" not in resumed and "loadLatency" not in resumed
                    assert "switchHistory" not in resumed
                    assert resumed["playTime"] >= sought["playTime"]
                    assert resumed["bufferingTime"] >= sought["bufferingTime"]
                    assert [entry["state"] for entry in resumed["stateHistory"]][-3:] == ["playing","buffering","playing"]
                assert current["items"][0]["media"]["metadata"] == current["media"]["metadata"]
                queued = media_request(
                    peer, "QUEUE_GET_ITEMS", "QUEUE_ITEMS", itemIds=[current["currentItemId"]]
                )
                assert queued["items"][0]["media"]["metadata"] == current["media"]["metadata"]
            assert "fixture-secret" not in json.dumps(status)
            assert origin.root + origin.media not in json.dumps(status)
    if not player:
        with connect("127.0.0.1", cast_port) as silent:
            silent.media_controller.block_until_active(timeout=5)
            silent.unregister_handler(silent.socket_client.heartbeat_controller)
            started = time.monotonic()
            media_request(cast, "GET_STATUS", customData={"delivery": "heartbeat"})
            wait_for("silent sender timeout", lambda: cast.status.status_text == "Sender timed out", 8)
            assert time.monotonic() - started >= 4.9
            assert media_request(cast, "GET_STATUS")["status"][0]["playerState"] == "PLAYING"
        origin.report_error()
        wait_for("receiver playback error", lambda: cast.status.status_text == "Playback failed")
    else:
        mc.stop()
    wait_for("idle after playback", lambda: mc.status.player_state == "IDLE")
    print("PASS load fields, queue context, dynamic breaks, two senders, seek and status interception")


def exercise_transfer(cast, cast_port, origin):
    launch(cast, IDS["default"])
    items = []
    for name in ("One", "Two", "Three"):
        media = {"contentId": name, "contentType": "audio/wav", "metadata": {"title": name}}
        if origin.live_receiver:
            media["contentUrl"] = origin.root + "/audio.wav"
        items.append({"media": media})
    media_request(cast, "LOAD", queueData={"items": items, "startIndex": 1},
                  credentials="fixture-only", playbackRate=1.25)
    mc = cast.media_controller
    wait_for("source playback", lambda: mc.status.title == "Two" and mc.status.player_state == "PLAYING")
    media_request(cast, "SEEK", currentTime=17, resumeState="PLAYBACK_PAUSE")
    wait_for("source pause", lambda: mc.status.player_state == "PAUSED" and mc.status.current_time == 17)
    with connect("127.0.0.1", cast_port) as peer:
        peer.media_controller.block_until_active(timeout=5)
        wait_for("peer join", lambda: peer.media_controller.status.title == "Two")
        assert media_request(cast, "GET_STATUS")["status"][0]["supportedMediaCommands"] & 262144
        media_request(peer, "STORE_SESSION", "INVALID_REQUEST")
        media_request(cast, "STORE_SESSION", "INVALID_REQUEST", mediaSessionId=mc.status.media_session_id+1)
        if not origin.live_receiver:
            media_request(cast, "STORE_SESSION", "INVALID_REQUEST", customData={"large": True})
        snapshot = media_request(cast, "STORE_SESSION", "SESSION_STATE")["sessionState"]
        assert "fixture-only" not in json.dumps(snapshot)
        load = snapshot["loadRequestData"]
        assert load["currentTime"] == 17 and not load["autoplay"] and load["playbackRate"] == 1.25
        assert load["queueData"]["startIndex"] == 1 and len(load["queueData"]["items"]) == 3
        if not origin.live_receiver:
            assert origin.root not in json.dumps(snapshot)
            assert load["customData"] == {"source": "snapshot"}
        # A new owner disconnects while the original sender stays joined.
        media_request(peer, "LOAD", media=items[0]["media"])
        wait_for("peer load", lambda: mc.status.title == "One" and mc.status.player_state == "PLAYING")
        media_request(cast, "STORE_SESSION", "INVALID_REQUEST")
        media_request(peer, "STORE_SESSION", "SESSION_STATE")
    with connect("127.0.0.1", cast_port) as replacement:
        replacement.media_controller.block_until_active(timeout=5)
        wait_for("new connection", lambda: replacement.media_controller.status.title == "One")
        media_request(replacement, "STORE_SESSION", "INVALID_REQUEST")
    mc.stop()
    wait_for("source stop", lambda: mc.status.player_state == "IDLE")

    with ExitStack() as stack:
        target, _ = start(stack, origin, None, None, None, True, False)
        launch(target, IDS["default"])
        media_request(target, "RESUME_SESSION", "INVALID_REQUEST", sessionState={})
        media_request(target, "RESUME_SESSION", sessionState=snapshot)
        dest = target.media_controller
        wait_for("resumed pause", lambda: dest.status.title == "Two" and dest.status.player_state == "PAUSED")
        state = media_request(target, "GET_STATUS")["status"][0]
        assert state["currentTime"] == 17 and len(state["items"]) == 3
        media_request(target, "PLAY")
        wait_for("resumed playback", lambda: dest.status.player_state == "PLAYING")
        assert media_request(target, "GET_STATUS")["status"][0]["playbackRate"] == 1.25
        media_request(target, "QUEUE_NEXT")
        wait_for("resumed queue", lambda: dest.status.title == "Three")

        live = dict(items[0]["media"], streamType="LIVE", metadata={"title": "Live"})
        media_request(cast, "LOAD", queueData={"items": [{"media": live, "startTime": 12}, items[2]]},
                      currentTime=95, autoplay=False)
        wait_for("source DVR", lambda: mc.status.title == "Live" and mc.status.current_time == 95
                 and mc.status.player_state == "PAUSED")
        snapshot = media_request(cast, "STORE_SESSION", "SESSION_STATE")["sessionState"]
        load = snapshot["loadRequestData"]
        assert load["currentTime"] == load["queueData"]["startTime"] == -25
        media_request(target, "LOAD", "INVALID_REQUEST", media=live, currentTime=-25)

        def resume_live(start, expected, seeks, relative=False, state="PAUSED"):
            origin.transfer_window = dict(start=start, end=280)
            origin.relative_clock = relative
            origin.transfer_seeks = []
            previous = dest.status.media_session_id
            media_request(target, "RESUME_SESSION", sessionState=snapshot)
            wait_for("destination DVR", lambda: dest.status.media_session_id != previous
                     and dest.status.player_state == state and dest.status.current_time == expected)
            assert origin.transfer_seeks == seeks

        resume_live(200, 255, [255])
        resume_live(200, 255, [55], relative=True)
        resume_live(270, 270, [270])
        resume_live(280, 280, [])
        del origin.transfer_window
        media_request(cast, "LOAD", media=live)
        wait_for("playing at edge", lambda: mc.status.current_time == 120
                 and mc.status.player_state == "PLAYING")
        snapshot = media_request(cast, "STORE_SESSION", "SESSION_STATE")["sessionState"]
        assert snapshot["loadRequestData"]["currentTime"] == 0
        resume_live(200, 280, [], state="PLAYING")
        media_request(target, "SEEK", currentTime=221)
        wait_for("manual DVR seek", lambda: dest.status.current_time == 221)
        assert origin.transfer_seeks == [221]
    print("PASS isolated transfer, private snapshot, paused playlist and live DVR offsets")


def exercise_cloud(cast, cast_port, origin, player):
    launch(cast, IDS["default"])
    media_request(cast, "LOAD", queueData={"id": "collection"})

    def check(client, order, current, loads):
        mc = client.media_controller
        wait_for("receiver queue playback", lambda: mc.status.title == f"Episode {current}"
                 and mc.status.player_state == "PLAYING", 30)
        status = media_request(client, "GET_STATUS")["status"][0]
        assert status["queueData"]["id"] == "collection"
        assert status["currentItemId"] == current
        status["customData"].pop("changes")
        assert status["customData"] == {
            "current": current, "active": current, "index": order.index(current),
            "order": order, "title": "Season", "loads": loads,
        }
        assert media_request(client,"QUEUE_GET_ITEM_IDS","QUEUE_ITEM_IDS")["itemIds"] == order
        return status["queueData"]["sequenceNumber"]

    check(cast, [30, 50], 50, 1)
    with connect("127.0.0.1", cast_port) as peer:
        peer.media_controller.block_until_active(timeout=5)
        media_request(peer,"QUEUE_NEXT")
        check(cast, [30,50,70,90],70,2)
        media_request(peer,"QUEUE_UPDATE",currentItemId=30)
        check(peer, [30,50,70,90],30,3)
        media_request(peer,"QUEUE_PREV")
        order=[10,20,30,50,70,90]
        assert check(cast,order,20,4) == check(peer,order,20,4)
        media_request(peer,"QUEUE_UPDATE",currentItemId=90)
        check(peer,order,90,5)
        pending = send(peer, MEDIA, {
            "type":"QUEUE_NEXT", "mediaSessionId":peer.media_controller.status.media_session_id,
        })
        wait_for("receiver waiting for a page", origin.waiting_page.is_set)
        request_id = pending.request["requestId"]
        replacement = {"type":"LOAD", "queueData":{"id":"collection"}, "requestId":request_id}
        pending.send_message(dict(replacement), inc_session_id=True, no_add_request_id=True)
        wait_for("duplicate rejection", lambda: "INVALID_REQUEST" in pending.replies)
        assert pending.replies.pop("INVALID_REQUEST")["reason"] == "DUPLICATE_REQUESTID"
        # Another sender can replace the queue with the same numeric ID.
        other = send(cast, MEDIA, replacement, preserve_id=True)
        # A second rejection proves that the replacement reached the receiver
        # while the original page was still outstanding.
        other.send_message(dict(replacement), inc_session_id=True, no_add_request_id=True)
        wait_for("other sender duplicate", lambda: "INVALID_REQUEST" in other.replies)
        assert other.replies.pop("INVALID_REQUEST")["reason"] == "DUPLICATE_REQUESTID"
        origin.release_page.set()
        wait_for("replacement accepted", lambda: "MEDIA_STATUS" in other.replies)
        cast.unregister_handler(other)
        check(cast, [30,50], 50, 6)
        check(peer, [30,50], 50, 6)
        assert pending.replies["INVALID_REQUEST"]["reason"] == "INVALID_MEDIA_SESSION_ID"
        pending.replies.clear()
        pending.send_message({"type":"GET_STATUS", "requestId":request_id},
                             inc_session_id=True, no_add_request_id=True)
        wait_for("ID reuse after cancellation", lambda: "MEDIA_STATUS" in pending.replies)
        peer.unregister_handler(pending)

        def edit(action):
            media_request(peer, "GET_STATUS", customData={"edit": action})
            return media_request(cast, "GET_STATUS")["status"][0]

        inserted = edit("insert")
        assert inserted["customData"]["order"] == [30, 40, 50]
        updated = edit("update")
        assert updated["items"][1]["autoplay"] is False
        assert updated["queueData"]["containerMetadata"]["title"] == "Edited"
        media_request(peer, "QUEUE_REORDER", itemIds=[40], insertBefore=30)
        removed = edit("remove")
        assert removed["customData"]["order"] == [30, 50]
        assert removed["customData"]["changes"][-3:] == [
            ["insert", [40], 50], ["reorder", [40], 30], ["remove", [40]],
        ]
        assert removed["customData"]["loads"] == 6
        for anchor, fields, expected in [(50, {"nextCount": 2}, [60, 80]), (30, {"prevCount": 1}, [25])]:
            result = media_request(peer, "QUEUE_GET_ITEM_RANGE", "QUEUE_ITEM_IDS",
                                   itemId=anchor, **fields)
            assert result["itemIds"] == expected
        ordered = [15, 25, 30, 50, 60, 80, 95]
        window = media_request(peer, "QUEUE_GET_ITEM_RANGE", "QUEUE_ITEM_IDS",
                               itemId=50, prevCount=3, nextCount=3)
        assert window["itemIds"] == ordered
        for enabled, expected in [(True, ordered[::-1]), (False, ordered)]:
            reply = media_request(cast, "QUEUE_UPDATE", shuffle=enabled)["status"][0]
            assert reply["queueData"]["shuffle"] == enabled
            assert reply["currentItemId"] == 50
            other = media_request(peer, "GET_STATUS")["status"][0]
            assert other["customData"]["order"] == expected
            assert other["customData"]["loads"] == 6
            assert other["queueData"]["sequenceNumber"] == reply["queueData"]["sequenceNumber"]

        media_request(cast, "LOAD", queueData={"id": "long"})
        wait_for("large playlist", lambda: cast.media_controller.status.title == "Episode 216")
        order = list(range(200, 228))
        data = media_request(peer, "GET_STATUS")["status"][0]
        assert "items" not in data and data["customData"]["order"] == order
        limited = edit("limit")
        assert len(limited["items"]) == 1 and limited["customData"]["index"] == 16
        media_request(peer, "QUEUE_REMOVE", itemIds=[201])
        order.remove(201)
        after = media_request(cast, "GET_STATUS", options=3)["status"][0]
        assert "items" not in after and after["customData"]["order"] == order
        assert after["customData"]["index"] == 15
        media_request(peer, "QUEUE_NEXT")
        wait_for("large queue advance", lambda: cast.media_controller.status.title == "Episode 217")

        media_request(cast, "LOAD", queueData={"id": "preparation"})
        def prepared():
            status = media_request(peer, "GET_STATUS")["status"][0]
            return status.get("preloadedItemId") == 402 and status["playerState"] == "PLAYING"
        wait_for("receiver preload", prepared, 20)
        active = media_request(cast, "GET_STATUS")["status"][0]
        assert active["currentItemId"] == 401
        assert active["customData"]["trace"] == ["REQUEST_PRELOAD", "PRELOAD", "PLAYER_PRELOADING"], active["customData"]["trace"]
        assert active["customData"]["visible"] == "episode-401"
        assert origin.root not in json.dumps(active)
        if not player:
            cast.media_controller.seek(60)
        wait_for("prepared transition", lambda: cast.media_controller.status.title == "Prepared 402", 20)
        advanced = media_request(peer, "GET_STATUS")["status"][0]
        assert advanced["customData"]["visible"] == "episode-402"
        assert advanced["customData"]["loads"] == active["customData"]["loads"]
        assert "preloadedItemId" not in advanced

        if not player:
            media_request(cast, "LOAD", queueData={"id": "preparation"})
            wait_for("second receiver preload", prepared)
            media_request(peer, "QUEUE_UPDATE", items=[
                {"itemId": 402, "customData": {"rejectPreload": True}}
            ])
            def rejected():
                status = media_request(cast, "GET_STATUS")["status"][0]
                return status["customData"]["trace"][-3:] == [
                    "PLAYER_PRELOADING_CANCELLED", "REQUEST_PRELOAD", "PRELOAD"
                ]
            wait_for("cancellation and rejected preload", rejected)
            retained = media_request(peer, "GET_STATUS")["status"][0]
            assert retained["playerState"] == "PLAYING" and retained["currentItemId"] == 401
            assert "preloadedItemId" not in retained
            cast.media_controller.seek(60)
            wait_for("ordinary load after preload failure",
                     lambda: cast.media_controller.status.title == "Episode 402")
            fallback = media_request(peer, "GET_STATUS")["status"][0]
            assert fallback["customData"]["loads"] == retained["customData"]["loads"] + 1

        media_request(cast, "LOAD", queueData={"id": "boundary"})
        mc = cast.media_controller
        wait_for("last known item", lambda: mc.status.title == "Episode 501"
                 and mc.status.player_state == "PLAYING", 30)
        session_id = mc.status.media_session_id
        if not player:
            mc.seek(60)
        wait_for("next cloud page", lambda: mc.status.title == "Episode 502"
                 and mc.status.player_state == "PAUSED", 25 if player else 4)
        boundary = media_request(peer, "GET_STATUS")["status"][0]
        assert boundary["mediaSessionId"] == session_id
        assert boundary["currentItemId"] == 502
        assert boundary["customData"]["order"] == [501, 502]
        if not player:
            mc.seek(60)
            wait_for("exhausted cloud queue", lambda: mc.status.player_state == "IDLE"
                     and mc.status.idle_reason == "FINISHED")
        else:
            mc.stop()
            wait_for("stop", lambda: mc.status.player_state == "IDLE")

        command(cast, "LOAD_BY_ENTITY", "INVALID_REQUEST", entity="")
        command(cast, "LOAD_BY_ENTITY", "NOT_AUTHORIZED", entity="blocked")
        command(cast, "SET_CREDENTIALS", credentials="fixture-only")
        command(cast, "SET_CREDENTIALS", "APP_ERROR", credentials="reject")
        command(cast, "LOAD_BY_ENTITY", entity="member", shuffle=True,
                loadOptions={"contentFilteringMode": "FILTER_EXPLICIT"})
        wait_for("entity playback", lambda: mc.status.title == "resolved-member"
                 and mc.status.player_state == "PLAYING")
        public = json.dumps(media_request(peer, "GET_STATUS"))
        assert "fixture-only" not in public and "/audio.wav" not in public
        command(peer, "LOAD_BY_ENTITY", entity="guest")
        wait_for("independent peer", lambda: mc.status.title == "resolved-guest")
        command(cast, "SET_CREDENTIALS", credentials="")
        command(cast, "LOAD_BY_ENTITY", entity="cleared")
        wait_for("cleared credentials", lambda: mc.status.title == "resolved-cleared")
        from_session = mc.status.media_session_id
        command(cast, "LOAD_BY_ENTITY", entity="playlist")
        wait_for("entity playlist", lambda: mc.status.title == "Episode 602"
                 and mc.status.player_state == "PLAYING")
        playlist = media_request(peer, "GET_STATUS")["status"][0]
        assert playlist["currentItemId"] == 602 and playlist["currentTime"] >= 5
        assert playlist["queueData"]["id"] == "catalogue"
        command(cast, "DISPLAY_STATUS")
        command(peer, "CUSTOM_COMMAND", "INVALID_REQUEST", data={"count": 0})
        command(peer, "CUSTOM_COMMAND", "APP_ERROR", data='{"count":3}')
        command(peer, "USER_ACTION", "INVALID_REQUEST", userAction="UNKNOWN")
        like = {"userAction": "LIKE", "userActionContext": "EPISODE"}
        assert not playlist["supportedMediaCommands"] & 16384
        assert media_request(cast, "GET_STATUS")["status"][0]["supportedMediaCommands"] & 16384
        media_request(peer, "USER_ACTION", "INVALID_REQUEST", mediaSessionId=from_session, **like)
        command(peer, "CUSTOM_COMMAND", data='{"count":0}')
        command(peer, "USER_ACTION", **like)
        liked = media_request(cast, "GET_STATUS")["status"][0]["media"]
        assert liked["userActionStates"] == [{"userAction": "LIKE", "customData": {"count": 1}}]
        cleared = media_request(cast, "USER_ACTION", clear=True, **like)["status"][0]
        assert cleared["media"]["userActionStates"] == []
        command(peer, "CUSTOM_COMMAND", data='{"count":2}')
        command(cast, "LOAD_BY_ENTITY", "APP_ERROR", entity="invalid")
        items = media_request(peer, "QUEUE_GET_ITEMS", "QUEUE_ITEMS", itemIds=[601,602,603])
        assert [item["itemId"] for item in items["items"]] == [601,602,603]
        assert "/audio.wav" not in json.dumps(items)
        media_request(peer, "QUEUE_NEXT")
        wait_for("next entity item", lambda: mc.status.title == "Episode 603")
        assert mc.status.media_session_id == playlist["mediaSessionId"]
        assert "userActionStates" not in media_request(peer, "GET_STATUS")["status"][0]["media"]
        if not player:
            before = media_request(peer, "GET_STATUS")["status"][0]["customData"]["loads"]
            mc.seek(60)
            wait_for("finished receiver playlist", lambda: mc.status.idle_reason == "FINISHED")
            media_request(peer, "PLAY_AGAIN")
            wait_for("resolved replay", lambda: mc.status.title == "Episode 603"
                     and mc.status.player_state == "PLAYING")
            replay = media_request(cast, "GET_STATUS")["status"][0]
            assert replay["customData"]["loads"] == before + 1
            assert replay["customData"]["replayed"] and "/audio.wav" not in json.dumps(replay)

        # Block a second page fetch. A different sender reuses the same request
        # ID for invalid controls without cancelling or receiving the page.
        origin.waiting_page.clear()
        origin.release_page.clear()
        media_request(cast, "LOAD", queueData={"id": "collection"})
        wait_for("fresh collection", lambda: mc.status.title == "Episode 50")
        media_request(cast, "QUEUE_NEXT")
        media_request(cast, "QUEUE_UPDATE", currentItemId=90)
        wait_for("last episode", lambda: mc.status.title == "Episode 90")
        current = mc.status.media_session_id
        pending = send(cast, MEDIA, {"type": "QUEUE_NEXT", "mediaSessionId": current})
        try:
            wait_for("blocked second page", origin.waiting_page.is_set)
            for fields, reason in [({}, "INVALID_PARAMS"),
                                   ({"mediaSessionId": current - 1}, "INVALID_MEDIA_SESSION_ID")]:
                stop = send(peer, MEDIA, {
                    "type": "STOP", "requestId": pending.request["requestId"], **fields,
                }, preserve_id=True)
                try:
                    wait_for("invalid STOP during paging", lambda: "INVALID_REQUEST" in stop.replies, 3)
                    assert stop.replies["INVALID_REQUEST"]["reason"] == reason
                finally:
                    peer.unregister_handler(stop)
            origin.release_page.set()
            wait_for("original page accepted", lambda: "MEDIA_STATUS" in pending.replies)
            assert "INVALID_REQUEST" not in pending.replies
            wait_for("continued playback", lambda: mc.status.title == "Episode 110"
                     and mc.status.player_state == "PLAYING")
            assert mc.status.media_session_id == current
        finally:
            origin.release_page.set()
            cast.unregister_handler(pending)
    print("PASS receiver queue, asynchronous pages, entity loads and isolated senders")


def exercise(cast, name, origin, player, cast_port, dynamic):
    if name in ("gap", "gapless"):
        import gap

        return gap.exercise(cast, origin, media_request)
    if name == "eme":
        import eme
        return eme.exercise(cast, origin)
    if name == "transfer":
        return exercise_transfer(cast, cast_port, origin)
    if name == "cloud":
        return exercise_cloud(cast, cast_port, origin, player)
    if name == "load":
        return exercise_load(cast, origin, cast_port, player)
    if name in MSE_SCENARIOS:
        import mse
        if name in CENC_SCENARIOS:
            return mse.exercise_cenc(cast, origin)
        return mse.exercise(cast, origin, player, name == "mse-seek")
    if name == "blob":
        return exercise_blob(cast, origin)
    if name == "live":
        return exercise_live(cast, origin, dynamic, cast_port, player)
    if name == "tracks":
        return exercise_tracks(cast, origin, cast_port, player)
    if name == "vast":
        return exercise_vast(cast, origin, player, cast_port, dynamic)
    if name == "stitched":
        return exercise_stitched(cast, origin, player, cast_port, dynamic)
    if name == "ads":
        return exercise_ads(cast, origin, player, cast_port)
    if name == "controls":
        return exercise_controls(cast, origin, player, cast_port)
    if name == "queue":
        return exercise_queue(cast, origin, player, cast_port)
    app = IDS.get(name, "FACECAFE")
    started = time.monotonic()
    launch(cast, app)
    print("launched", app, f"in {time.monotonic() - started:.2f}s", flush=True)
    media = {
        "contentId": origin.root + origin.media,
        "contentType": origin.mime,
        "streamType": "BUFFERED",
    }
    load = {"type": "LOAD", "media": media, "autoplay": True, "currentTime": 0}
    if name == "default" and (dynamic or origin.live_receiver):
        # Some senders provide only a playable URL and no logical content ID.
        media["contentUrl"] = media.pop("contentId")
    if name in ("viaplay", "custom"):
        channel = send(
            cast,
            VIAPLAY,
            {
                "type": "SETUP_INFO",
                "contentRoot": origin.root,
                "countryCode": "se",
                "userId": "test",
                "profileId": "fixture",
            },
        )
        wait_for("SESSION_OK", lambda: "SESSION_OK" in channel.received)
        load["customData"] = {"playUrl": origin.root + "/play/1"}
        media["contentId"] = "fixture"
    if name == "custom":
        channel.send_message({"type": "START", "url": origin.root + "/play/1"})
    else:
        send(cast, MEDIA, load)
    mc = cast.media_controller
    wait_for("media transfer", origin.reads.is_set)
    wait_for("PLAYING", lambda: mc.status.player_state == "PLAYING", 40)
    if "contentId" not in media and (
        not mc.status.content_id or mc.status.content_id == media["contentUrl"]
    ):
        raise RuntimeError("expected an opaque media ID for a URL-only load")
    if player:
        wait_for("player clock", lambda: mc.status.current_time > 1)
    controls(cast, app, cast_port, player, dynamic and not origin.live_receiver)
    if origin.live_receiver and not player:
        initial = mc.status.media_session_id
        origin.reads.clear()
        command(cast, "LOAD_BY_ENTITY", entity=origin.root + "/second.wav")
        wait_for("receiver entity transfer", origin.reads.is_set)
        wait_for("receiver entity playback", lambda: mc.status.media_session_id != initial
                 and mc.status.player_state == "PLAYING")
        assert origin.root not in json.dumps(media_request(cast, "GET_STATUS"))
    if name in ("viaplay", "custom"):
        wait_for(
            "Viaplay feedback",
            lambda: (
                "RECEIVER_STATE" in channel.received
                and channel.received.get("POSDUR", {}).get("position", 0) >= 14
            ),
        )
    if cast.app_id != app:
        raise RuntimeError("application switched")
    if origin.dash and not (origin.video.is_set() and origin.audio.is_set()):
        raise RuntimeError("expected both audio and video segments")
    if (
        origin.dash
        and player == "Shaka"
        and not (origin.direct.is_set() and origin.relay.is_set())
    ):
        raise RuntimeError("expected both direct and relayed segment transfers")
    if name == "custom" and dynamic and not player and not origin.live_receiver:
        # PyChromecast sends JSON. A STRING namespace must preserve it verbatim.
        class Text(BaseController):
            def receive_message(self, message, data):
                received.append(message.payload_utf8)
                return True

        received = []
        text = Text("urn:x-cast:test.text")
        cast.register_handler(text)
        try:
            payload = {"type": "echo", "value": "☀"}
            text.send_message(payload)
            wait_for("raw reply and broadcast", lambda: len(received) >= 2, 5)
            raw = json.dumps(payload, ensure_ascii=False)
            assert received == ["raw|" + raw, "all|" + raw], received
        finally:
            cast.unregister_handler(text)
        origin.stopped_sessions = []
        transport = cast.status.transport_id
        channel.send_message({"type": "EXIT"})
        wait_for("receiver exit", lambda: not cast.app_id, 5)
        assert origin.beacons == ["/track/shutdown"]
        wait_for("active player stop", lambda: origin.stopped_sessions == [transport])
        cast.unregister_handler(channel)
        launch(cast, app)
        legacy = send(cast, VIAPLAY, {"type": "LEGACY_EXIT"})
        wait_for("legacy exit", lambda: not cast.app_id, 5)
        cast.unregister_handler(legacy)
        launch(cast, app)
        launch(cast, IDS["default"])
        assert origin.beacons == ["/track/shutdown"] * 3
        cast.quit_app()
        wait_for("sender exit", lambda: not cast.app_id)
        assert origin.beacons == ["/track/shutdown"] * 4
        assert origin.stopped_sessions == [transport]
    else:
        mc.stop()
        wait_for("stop", lambda: mc.status.player_state == "IDLE")
    if origin.dash and player == "Kodi":
        if (
            origin.force_relay != origin.relay.is_set()
            or origin.force_relay == origin.direct.is_set()
        ):
            raise RuntimeError("unexpected Kodi segment path")
        print("Kodi segments", "direct" if origin.direct.is_set() else "relayed")
    print("PASS", name, player or "simulated player")


def adb(*args):
    return subprocess.check_output(["adb", *args], text=True, timeout=30).strip()


def android_host(stack, origin, executable):
    """Use only the selected ADB device, a temporary directory and ephemeral ports."""
    folder = adb("shell", "mktemp", "-d", "/data/local/tmp/vibecast.XXXXXXXX")
    if not re.fullmatch(r"/data/local/tmp/vibecast[.][a-zA-Z0-9]+", folder):
        raise RuntimeError("unexpected device directory")
    stack.callback(adb, "shell", "rm", "-rf", folder)
    binary = folder + "/receiver"
    adb("push", executable, binary)
    adb("shell", "chmod", "700", binary)
    if origin:
        server = f"tcp:{origin.server_port}"
        adb("reverse", "--no-rebind", server, server)
        stack.callback(adb, "reverse", "--remove", server)
    # exec preserves the shell PID. Multiple fixtures can run concurrently
    # and installed receivers must never contribute to the measurement.
    command = ["adb", "shell", "-T", f"echo $$ > {folder}/pid; exec env TMPDIR={folder}", binary]
    return command, folder


def android_memory(folder, phase):
    """Report kernel RSS counters for this test receiver only, in KiB."""
    try:
        pid = adb("shell", "cat", folder + "/pid")
        if not re.fullmatch(r"[1-9][0-9]*", pid):
            return
        status = adb(
            "shell",
            f'test "$(readlink /proc/{pid}/exe)" = "{folder}/receiver" && '
            f"grep -E '^(VmRSS|VmHWM):' /proc/{pid}/status",
        )
        values = dict(re.findall(r"^(VmRSS|VmHWM):\s+(\d+) kB$", status, re.M))
        print(f"Android receiver {phase} RSS {values['VmRSS']} KiB, "
              f"peak {values['VmHWM']} KiB", flush=True)
    except (subprocess.SubprocessError, KeyError):
        print(f"Android receiver {phase} memory unavailable", flush=True)


def forward(stack, number, *, mirror=False):
    if mirror:
        # All players, including FFprobe, follow absolute bridge URLs from the TV.
        adb("forward", "--no-rebind", f"tcp:{number}", f"tcp:{number}")
        local = number
    else:
        local = int(adb("forward", "tcp:0", f"tcp:{number}"))
    stack.callback(adb, "forward", "--remove", f"tcp:{local}")
    return local


def relay_bridge(stack, bridge):
    """Test both paths without changing the add-on or the platform policy."""

    def forward_reports(player, receiver):
        with suppress(ConnectionClosed):
            for report in player:
                receiver.send(report)
        receiver.close()

    def connect_player(player):
        with (
            suppress(ConnectionClosed),
            websocket(f"ws://127.0.0.1:{bridge}/player", proxy=None) as receiver,
        ):
            threading.Thread(
                target=forward_reports, args=(player, receiver), daemon=True
            ).start()
            for command in receiver:
                payload = json.loads(command)
                if payload["type"] == "load":
                    for stream in payload["media"]["streams"]:
                        stream["url"] = stream.pop("relayUrl")
                    command = json.dumps(payload)
                player.send(command)

    server = stack.enter_context(serve(connect_player, "127.0.0.1", 0))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server.socket.getsockname()[1]


def kodi_player(stack, bundle, bridge, origin):
    """Use a private macOS portable tree with the repository add-on."""
    home = Path(stack.enter_context(tempfile.TemporaryDirectory()))
    app = Path(bundle).resolve() / "Contents"
    resources = home / "resources"
    shutil.copytree(app / "Resources/Kodi", resources, symlinks=True)
    addons = resources / "addons"
    installed = Path.home() / "Library/Application Support/Kodi/addons"
    extra = ["script.module.websocket", "script.module.inputstreamhelper"]
    for name in [*extra, "inputstream.adaptive"]:
        if not (addons / name).exists():
            shutil.copytree(installed / name, addons / name, symlinks=True)
    shutil.copytree(
        Path(__file__).resolve().parents[2] / "kodi/service.vibecast",
        addons / "service.vibecast",
        ignore=shutil.ignore_patterns("__pycache__", "tests"),
    )
    if origin and (origin.page in ("/tracks", "/wv") or getattr(origin, "switch", False)):
        import track_probe
        track_probe.kodi(addons, origin)
    manifest = resources / "system/addon-manifest.xml"
    entries = "".join(f"<addon>{name}</addon>" for name in [*extra, "service.vibecast"])
    manifest.write_text(
        manifest.read_text().replace("</addons>", entries + "</addons>")
    )
    userdata = resources / "portable_data/userdata"
    if origin and origin.page == "/wv":
        cdm = userdata.parent / "cdm"
        cdm.mkdir(parents=True)
        for name in ("libwidevinecdm.dylib", "manifest.json", "LICENSE"):
            shutil.copy2(installed.parent / "cdm" / name, cdm)
        # Keep the installed version under test. Avoid interactive update
        # prompts in this disposable profile only.
        helper = userdata / "addon_data/script.module.inputstreamhelper/settings.xml"
        helper.parent.mkdir(parents=True)
        helper.write_text(
            f'<settings version="2"><setting id="update_declined_at">{int(time.time())}</setting></settings>'
        )
    settings = userdata / "addon_data/service.vibecast/settings.xml"
    settings.parent.mkdir(parents=True)
    options = {"server_port": bridge}
    if origin and origin.page == "/mse":
        # The secondary SourceBuffer test appends Opus even for AVC/AAC.
        options["audio_opus"] = "true"
        if origin.high_codec in ("vp9", "av1"):
            options["video_" + origin.high_codec] = "true"
        if origin.webm:
            options["audio_vorbis"] = "true"
    entries = "".join(f'<setting id="{k}">{v}</setting>' for k, v in options.items())
    settings.write_text(f'<settings version="2">{entries}</settings>')
    (userdata / "advancedsettings.xml").write_text(
        "<advancedsettings><fullscreen>false</fullscreen><services><zeroconf>false</zeroconf>"
        "<upnp>false</upnp></services></advancedsettings>"
    )
    (userdata / "guisettings.xml").write_text(
        '<settings version="2"><setting id="videoscreen.screenmode">WINDOW</setting><audio><mute>true</mute></audio></settings>'
    )
    env = {**os.environ, "HOME": str(home), "KODI_HOME": str(resources)}
    stack.enter_context(process(app / "MacOS/Kodi", "-p", env=env))


def run(
    name,
    chrome,
    dynamic=False,
    cors=False,
    reference=None,
    android=None,
    kodi=None,
    force_relay=False,
    live_receiver=False,
):
    if name == "transfer" and (chrome or kodi or android):
        raise SystemExit("transfer requires two headless desktop receivers")
    if live_receiver and not (chrome or kodi) and not shutil.which("ffmpeg"):
        raise SystemExit("Headless --live-receiver requires ffmpeg")
    with ExitStack() as stack:
        origin = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Origin))
        origin.reference = Path(reference).resolve() if name == "reference" else None
        origin.live_receiver = live_receiver
        origin.page = (
            "/direct" if name in ("default", "queue", "controls", "stitched", "gap", "gapless") else "/index.html"
        )
        if name in ("load","cloud","transfer","ads","vast","tracks","live","stitched","blob","mse"):
            origin.page = "/" + name
        origin.visibility = []
        origin.subtitle_visible = lambda: origin.visibility[-1:] == ["/subtitle-on"]
        origin.beacons = []
        origin.meter = {}
        origin.measure_switch = name == "mse-audio"
        origin.surround = name == "mse-surround"
        origin.rate_switch = name == "mse-rate" or origin.surround
        origin.worker = name == "mse-worker"
        origin.webm = name == "mse-webm"
        origin.high_codec = {
            "mse-av1": "av1", "mse-hevc": "hevc", "mse-vp9": "vp9", "mse-cenc-chunks": "vp9",
            "mse-cenc-rotation": "vp9", "mse-webm": "vp9",
        }.get(name, "h264")
        origin.gaps = {} if name in ("gap", "gapless", "mse-audio") else None
        origin.seconds = 7 if name == "gapless" else 2
        origin.root = f"http://127.0.0.1:{origin.server_port}"
        origin.reads = threading.Event()
        origin.failed_ad = threading.Event()
        origin.short_ad = threading.Event()
        origin.waiting_page = threading.Event()
        origin.release_page = threading.Event()
        origin.manifest_hook = threading.Event()
        origin.segment_hook = threading.Event()
        origin.captions = threading.Event()
        origin.hls_manifests = 0
        origin.hls_segment = threading.Event()
        origin.next_manifests = 0
        origin.next_segment = threading.Event()
        origin.dash = None
        origin.force_relay = force_relay
        origin.media, origin.mime = "/audio.wav", "audio/wav"
        if name == "eme":
            if chrome or kodi or android:
                raise SystemExit("eme requires the headless test player")
            import eme
            origin.page = "/eme"
            origin.eme_profiles = [eme.PROFILE, eme.SECURE, eme.PERSISTENT]
        elif name in CENC_SCENARIOS:
            browser_supported = name in ("mse-cbcs", "mse-cenc-chunks", "mse-cenc-rotation")
            if (chrome and not browser_supported) or kodi or android:
                raise SystemExit(f"{name} requires the headless test player")
            import mse
            origin.page = "/mse-cenc"
            origin.surround_encoder = name.removeprefix("mse-clearkey-") if name.startswith("mse-clearkey-") else None
            origin.surround_codec = {"ac3": "ac-3", "eac3": "ec-3"}.get(origin.surround_encoder)
            origin.cbcs = name == "mse-cbcs"
            origin.sample_groups = name == "mse-cenc-groups"
            origin.rotation = name == "mse-cenc-rotation"
            origin.encoded_chunks = origin.rotation or name == "mse-cenc-chunks"
            if origin.cbcs:
                origin.fragments = mse.cbcs_inputs(origin)
            else:
                origin.fragments = mse.chunk_inputs(origin) if origin.encoded_chunks else mse.encrypted_clips()
            if name != "mse-cenc":
                origin.late = name == "mse-eme-late"
                import eme
                origin.eme_profiles = [eme.PROFILE]
                if name == "mse-clearkey" or origin.encoded_chunks or origin.surround_codec or origin.sample_groups or origin.cbcs:
                    origin.eme_profiles = [eme.CHUNK_KEYS if origin.encoded_chunks else eme.CLEAR_KEY]
                    if origin.cbcs:
                        config = dict(eme.CLEAR_KEY["configuration"])
                        for field in ("audioCapabilities", "videoCapabilities"):
                            config[field] = [{**config[field][0], "encryptionScheme": "cbcs"}]
                        origin.eme_profiles = [{**eme.CLEAR_KEY, "configuration": config}]
                    if origin.surround_codec:
                        codec = origin.surround_codec
                        origin.fragments["audio"] = mse.encrypted_surround(origin.surround_encoder)
                        config = {**eme.CLEAR_KEY["configuration"], "audioCapabilities": [
                            {"contentType": f"audio/mp4;codecs={codec}", "encryptionScheme": "cenc"},
                        ]}
                        origin.eme_profiles = [{**eme.CLEAR_KEY, "configuration": config}]
                    origin.wpt_scripts = eme.wpt_scripts()
                    if origin.sample_groups:
                        import sample_groups
                        sample_groups.generate(origin)
        elif name in MSE_SCENARIOS:
            import mse
            origin.page = "/mse"
            mse.generate(stack, origin, name in ("mse-window", "mse-seek"),
                         name in ("mse-worker", "mse-mux"), origin.high_codec != "h264" or name in ("mse-switch", "mse-audio"))
        elif name == "live" and (chrome or kodi):
            origin.event = Path(stack.enter_context(tempfile.TemporaryDirectory()))
            origin.media, origin.mime = "/event.m3u8", "application/vnd.apple.mpegurl"
            origin.ended = False
            origin.final_segment = threading.Event()
            origin.window_segment = threading.Event()
            subprocess.run([
                "ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24",
                "-t", "72", "-c:v", "libx264", "-preset", "veryfast", "-g", "48",
                "-f", "hls", "-hls_time", "2", "-hls_playlist_type", "event",
                "-map", "0:v", "-map", "0:v", "-s:v:1", "160x90",
                "-b:v:0", "500k", "-b:v:1", "150k", "-var_stream_map", "v:0 v:1",
                "-master_pl_name", "event.m3u8", "-hls_segment_filename",
                str(origin.event / "video%v-%d.ts"), str(origin.event / "video%v.m3u8"),
            ], check=True)
        elif cors or (kodi and name in ("controls","tracks")):
            origin.direct, origin.relay = threading.Event(), threading.Event()
            origin.video, origin.audio = threading.Event(), threading.Event()
            origin.audio_reads = set()
            alternate_audio = (
                [
                    "-map",
                    "1:a",
                    "-metadata:s:a:0",
                    "language=eng",
                    "-metadata:s:a:1",
                    "language=swe",
                ]
                if name in ("controls","tracks")
                else []
            )
            origin.dash = Path(stack.enter_context(tempfile.TemporaryDirectory()))
            origin.media, origin.mime = "/media.mpd", "application/dash+xml"
            subprocess.run(
                [
                    "ffmpeg",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=320x180:rate=24",
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc",
                    "-t",
                    "60",
                    "-map",
                    "0:v",
                    "-map",
                    "1:a",
                    *alternate_audio,
                    "-c:v",
                    "libx264",
                    "-preset",
                    "veryfast",
                    "-g",
                    "96",
                    "-c:a",
                    "aac",
                    "-f",
                    "dash",
                    *(["-hls_playlist", "1"] if name == "queue" and chrome else []),
                    "-seg_duration",
                    "4",
                    str(origin.dash / "media.mpd"),
                ],
                check=True,
            )
        threading.Thread(target=origin.serve_forever, daemon=True).start()
        stack.callback(origin.shutdown)
        origin.browser_probe = {} if chrome and name in CENC_SCENARIOS else None
        cast, cast_port = start(
            stack,
            origin,
            chrome,
            kodi,
            android,
            dynamic or live_receiver,
            force_relay,
            probe=origin.browser_probe,
        )
        print(
            "live receiver"
            if live_receiver
            else "dynamic fixture"
            if dynamic
            else "built-in",
            flush=True,
        )
        exercise(
            cast,
            name,
            origin,
            "Kodi" if kodi else "Shaka" if chrome else None,
            cast_port,
            dynamic,
        )


def start(stack, origin, chrome, kodi, android, dynamic, force_relay, probe=None, screen=None):
    if android:
        command, folder = android_host(stack, origin, android)
    else:
        command = [Path(__file__).resolve().parents[2] / "target/debug/examples/sender_fixture"]
    if dynamic:
        command.append("--live" if origin is None or origin.live_receiver else str(origin.server_port))
    if not android and origin and origin.page in ("/load", "/mse-cenc") and not origin.live_receiver:
        directory = os.getenv("VIBECAST_FIXTURE_CONFIG_DIR")
        if directory and (path := Path(directory) / "config.toml").is_file():
            origin.profile_config = tomllib.loads(path.read_text())
    receiver = stack.enter_context(process(*command))
    bridge = port(receiver, "player")
    if android:
        if probe is not None:
            probe["folder"] = folder
        android_memory(folder, "startup")
        stack.callback(android_memory, folder, "before shutdown")
        bridge = forward(stack, bridge, mirror=True)
    if kodi and origin and origin.gaps is not None:
        import gap

        gap.kodi(stack, origin, bridge, kodi)
    elif kodi:
        if force_relay:
            bridge = relay_bridge(stack, bridge)
        kodi_player(stack, kodi, bridge, origin)
    elif chrome:
        page = f"http://127.0.0.1:{bridge}/"
        if origin and origin.gaps is not None:
            import gap

            origin.meter = gap.pages(bridge, origin.seconds)
            page = origin.root + "/meter"
        profile = stack.enter_context(tempfile.TemporaryDirectory())
        options = []
        if probe is not None or (origin and origin.page in ("/tracks","/mse")):
            import track_probe
            options = ["--remote-debugging-port=0", "--remote-debugging-address=127.0.0.1"]
            if probe is not None:
                probe["read"] = lambda: track_probe.video_info(profile, page)
            if screen:
                options.append("--screen-info={" + screen + "}")
        if origin and origin.page in ("/tracks","/mse"):
            origin.subtitle_visible = lambda: track_probe.chrome(profile, page)
            origin.playback_info = lambda: track_probe.playback(profile,page)
        stack.enter_context(
            process(
                chrome,
                "--headless",
                "--mute-audio",
                "--autoplay-policy=no-user-gesture-required",
                f"--user-data-dir={profile}",
                *options,
                page,
            )
        )
    else:
        ws = stack.enter_context(
            websocket(f"ws://127.0.0.1:{bridge}/player", proxy=None)
        )
        queue_audio = origin and origin.gaps is not None and not origin.measure_switch
        if queue_audio:
            import gap
            origin.meter = gap.clips(origin.seconds)
            origin.queue_socket = ws
        video = ["h264"]
        if origin and origin.high_codec != "h264":
            video.append(origin.high_codec)
            if origin.high_codec == "hevc":
                video.extend(["hevc-main", "hevc-main10"])
        codecs = ["aac", "opus"]
        if origin and origin.webm:
            codecs.append("vorbis")
        if getattr(origin, "surround_encoder", None):
            codecs.append(origin.surround_encoder)
        if origin and origin.surround:
            codecs.extend(["ac3", "eac3"])
        if origin and origin.rate_switch:
            codecs.extend(["mp3", "heaac", "aac-mpeg2", "flac"])
        ws.send(
            json.dumps(
                {
                    "type": "register",
                    "player": {
                        "playerId": "loopback",
                        "name": "Fixture",
                        "capabilities": {
                            "platform": "android",
                            "emeProfiles": getattr(origin, "eme_profiles", []),
                            **({"audioCodecs": codecs} if origin and hasattr(origin, "fragments") else {}),
                            **({"videoCodecs": video} if origin and hasattr(origin, "fragments") else {}),
                            **({"gaplessAudio": True, "preload": True} if queue_audio else {}),
                            **({"videoCodecs": ["h264", "hevc", "vp9", "av1"],
                                "maxAvcLevelIdc": 41, "maxHevcLevelIdc": 120,
                                "maxVp9Level": 41, "maxAv1LevelIdx": 9}
                               if origin and origin.page == "/vast" else {}),
                            **({"videoCodecs": ["h264", "hevc", "vp9", "av1"],
                                "hdrFormats": ["hdr10", "hlg"],
                                "hdrVideoCodecs": {"hdr10": ["hvc1"], "hlg": ["vp09"]},
                                "maxResolution": {"width": 3840, "height": 2160},
                                "videoDecoding": [
                                    dict(codec=codec, width=width, height=height, framerate=fps,
                                         bitrate=bitrate, supported=supported, smooth=smooth, powerEfficient=smooth)
                                    for codec, width, height, fps, bitrate, supported, smooth in [
                                        ("avc1.64002a", 1920, 1080, 60, 8000000, True, True),
                                        ("avc1.640033", 3840, 2160, 30, 20000000, True, False),
                                        ("avc1.640034", 3840, 2160, 60, 35000000, False, False),
                                    ]
                                ]}
                               if origin and origin.page == "/live" else {}),
                            **({"videoCodecs": ["h264", "vp9", "av1"], "hdrFormats": ["hdr10"],
                                "hdrVideoCodecs": {"hdr10": ["vp09", "av01"]}}
                               if origin and origin.page == "/eme" else {}),
                            "trackControl": True,
                            "playbackRateRange": [50, 200],
                        },
                    },
                }
            )
        )
        if not queue_audio:
            origin.player_socket = ws
            threading.Thread(target=simulate, args=(ws, origin), daemon=True).start()
    cast_port = port(receiver, "cast")
    if android:
        cast_port = forward(stack, cast_port)
    return stack.enter_context(connect("127.0.0.1", cast_port)), cast_port
