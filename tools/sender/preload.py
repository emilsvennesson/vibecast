"""Measure queue timing on an explicitly selected idle receiver."""

import socket
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from fixture import media_request, silence
from sender import IDS, launch


def probe(cast):
    if not cast.is_idle:
        raise RuntimeError("receiver in use")
    target = cast.cast_info.host
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
        route.connect((target, cast.cast_info.port))
        host = route.getsockname()[0]
        target = route.getpeername()[0]

    audio = silence(24)
    paths = {}

    class Source(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            if self.client_address[0] != target or self.path not in paths:
                return self.send_error(404)
            print(self.command, self.path, round(time.monotonic() - paths[self.path], 2), flush=True)
            self.send_response(200)
            self.send_header("Content-Type", "audio/wav")
            self.send_header("Content-Length", str(len(audio)))
            self.send_header("Access-Control-Allow-Origin", "*")
            self.end_headers()
            if self.command == "GET":
                self.wfile.write(audio)

        do_HEAD = do_GET

    with ThreadingHTTPServer((host, 0), Source) as server:
        launch(cast, IDS["default"])
        session = cast.status.transport_id
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for hint in (10, -1, 0, None):
                if cast.status.transport_id != session:
                    raise RuntimeError("session changed")
                started = time.monotonic()
                items = []
                for number in (1, 2):
                    path = f"/{hint}-{number}.wav"
                    paths[path] = started
                    media = {
                        "contentId": f"http://{host}:{server.server_port}{path}",
                        "contentType": "audio/wav",
                        "streamType": "BUFFERED",
                        "duration": 24,
                    }
                    items.append({"media": media, "autoplay": number == 1})
                if hint is not None:
                    items[1]["preloadTime"] = hint
                print("preloadTime", hint, flush=True)
                media_request(cast, "QUEUE_LOAD", items=items)
                previous = None
                while time.monotonic() - started < 35:
                    if cast.status.transport_id != session:
                        raise RuntimeError("session changed")
                    status = media_request(cast, "GET_STATUS")["status"][0]
                    state = tuple(status.get(k) for k in (
                        "playerState", "currentItemId", "preloadedItemId"
                    ))
                    if state != previous:
                        print(round(time.monotonic() - started, 2), state,
                              status.get("currentTime"), flush=True)
                        previous = state
                    if state[0] == "PAUSED":
                        break
                    time.sleep(0.5)
                else:
                    raise TimeoutError("second item")
        finally:
            server.shutdown()
            if cast.status.transport_id == session:
                cast.quit_app()
