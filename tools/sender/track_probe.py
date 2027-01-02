"""Playback observations independent of receiver MEDIA_STATUS."""


import json
from pathlib import Path
from urllib.request import urlopen

from websockets.sync.client import connect


def chrome(profile, page):
    return evaluate(profile, page, """Array.from(document.querySelector("video").textTracks).some(t =>
      t.mode === "showing" && Array.from(t.activeCues || []).some(c => c.text === "Sender caption"))""")


def playback(profile, page):
    return evaluate(profile, page, """(() => {
      const v=document.querySelector("video");
      return {width:v.videoWidth,height:v.videoHeight,frames:v.getVideoPlaybackQuality().totalVideoFrames,
              audio:v.webkitAudioDecodedByteCount};
    })()""")


def evaluate(profile, page, expression):
    # Only inspect the fixture's own headless instance and its bridge page.
    port = int((Path(profile) / "DevToolsActivePort").read_text().splitlines()[0])
    with urlopen(f"http://127.0.0.1:{port}/json/list", timeout=2) as response:
        target = next(t for t in json.load(response) if t["url"] == page and t["type"] == "page")
    with connect(target["webSocketDebuggerUrl"], proxy=None) as ws:
        ws.send(json.dumps({"id": 1, "method": "Runtime.evaluate",
                            "params": {"expression": expression, "returnByValue": True}}))
        while True:
            result = json.loads(ws.recv(timeout=2))
            if result.get("id") == 1:
                return result["result"]["result"]["value"]


def kodi(addons, origin):
    # Poll the actual video player from the disposable portable copy.
    service = addons / "service.vibecast/service.py"
    observer = '''
class ObservedService(VibecastService):
    seen = False

    def _tick(self):
        super()._tick()
        if not self._player.isPlayingVideo():
            return
        props = self._execute_json_rpc("Player.GetProperties", {
            "playerid": 1, "properties": ["subtitleenabled", "currentsubtitle"],
        })
        if "subtitleenabled" not in props:
            return
        showing = bool(props["subtitleenabled"] and props.get("currentsubtitle"))
        if showing == self.seen:
            return
        self.seen = showing
        from urllib.request import urlopen
        urlopen(ORIGIN + ("/subtitle-on" if showing else "/subtitle-off"), timeout=2).close()

if __name__ == "__main__":
    ObservedService().run()
'''
    if getattr(origin, "switch", False) or origin.page == "/wv":
        origin.resolutions = []
        observer = '''
class ObservedService(VibecastService):
    seen = None

    def _tick(self):
        super()._tick()
        if not self._player.isPlayingVideo():
            return
        stream = self._execute_json_rpc("Player.GetProperties", {
            "playerid": 1, "properties": ["currentvideostream"],
        }).get("currentvideostream") or {}
        size = (stream.get("width", 0), stream.get("height", 0))
        if not all(size):
            return
        if OBSERVE_CLOCK:
            position = self._safe_player_time()
            if position is None:
                return
            sample = (size, int(position * 4))
            path = "/video/%d/%d/%d" % (*size, int(position * 1000))
        else:
            sample = size
            path = "/resolution/%d/%d" % size
        if sample != self.seen:
            self.seen = sample
            from urllib.request import urlopen
            urlopen(ORIGIN + path, timeout=2).close()

if __name__ == "__main__":
    ObservedService().run()
'''.replace("OBSERVE_CLOCK", repr(origin.page == "/wv"))
    service.write_text(service.read_text().split('if __name__ == "__main__":')[0]
                       + observer.replace("ORIGIN", repr(origin.root)))


def video_info(profile, page):
    return evaluate(profile, page, """(() => {
      const v = document.querySelector("video"), q = v.getVideoPlaybackQuality();
      // Observe from page startup across MPD refreshes, even if a reload
      // clears the video counters. Keep only a count, never signed URLs.
      if (!window.mediaProbe) {
        const stats = window.mediaProbe = {failedSegments:0};
        stats.observer = new PerformanceObserver(list => {
          for (const entry of list.getEntries()) {
            if (entry.responseStatus < 400 || !entry.responseStatus) continue;
            const url = new URL(entry.name);
            if (url.origin === location.origin && url.pathname.includes("/media/") &&
                (url.pathname.endsWith(".m4s") || url.pathname.endsWith(".webm"))) {
              stats.failedSegments++;
            }
          }
        });
        stats.observer.observe({type:"resource",buffered:true});
      }
      return {screen:screen.width+"x"+screen.height, width:v.videoWidth, height:v.videoHeight,
              failedSegments:window.mediaProbe.failedSegments,
              audioBytes:v.webkitAudioDecodedByteCount,
              frames:q.totalVideoFrames, dropped:q.droppedVideoFrames, encrypted:!!v.mediaKeys,
              mse:v.currentSrc.startsWith("blob:"), time:v.currentTime, ready:v.readyState,
              errors:(document.querySelector("#log").textContent.match(/(?:Shaka error|Load failed)[^0-9]{0,60}[0-9]{4}/g)||[]).map(s=>s.slice(-4))};
    })()""")
