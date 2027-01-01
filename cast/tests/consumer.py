"""Run the same loopback Cast sender against the external Rust and installed Python examples."""
import json
import os
from pathlib import Path
import signal
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import unittest
from contextlib import contextmanager

from grpc_tools import protoc
from cast_receiver import Receiver, ReceiverError

CAST = Path(__file__).resolve().parents[1]
CONNECT = "urn:x-cast:com.google.cast.tp.connection"
RECEIVER = "urn:x-cast:com.google.cast.receiver"
MEDIA = "urn:x-cast:com.google.cast.media"
CUSTOM = "urn:x-cast:example.dashboard"


def setUpModule():
    global manifest, context, CastMessage
    tmp = tempfile.TemporaryDirectory()
    unittest.addModuleCleanup(tmp.cleanup)
    folder = Path(tmp.name)
    proto = CAST / "vibecast-proto/proto"
    assert protoc.main(["protoc", f"-I{proto}", f"--python_out={folder}",
                        str(proto / "cast_channel.proto")]) == 0
    sys.path.insert(0, tmp.name)
    from cast_channel_pb2 import CastMessage

    key, cert = folder / "test.key", folder / "test.pem"
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ec",
                    "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "1",
                    "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost",
                    "-keyout", key, "-out", cert], check=True)
    pem = cert.read_text()
    manifest = folder / "test.json"
    manifest.write_text(json.dumps(dict(cpu=pem, ica=pem, certs=[
        dict(pu=pem, pr=key.read_text(), sig_sha1="AA==", sig_sha256="AA==")])))
    context = ssl.create_default_context(cafile=str(cert))


@contextmanager
def example(language, media):
    if language == "python":
        cmd = [sys.executable, str(CAST / "examples/dashboard.py")]
        if media:
            cmd.append("--media")
    else:
        cmd = [os.environ["RUST_MEDIA" if media else "RUST_DASHBOARD"]]
    env = dict(os.environ, CERTS=str(manifest), DEVICE_ID="example", LOCAL_IP="127.0.0.1")
    with subprocess.Popen(cmd, stdout=subprocess.PIPE, env=env) as proc:
        try:
            yield int(proc.stdout.readline())
        finally:
            proc.send_signal(signal.SIGINT)
            try:
                assert proc.wait(timeout=10) == 0
            except subprocess.TimeoutExpired:
                proc.kill()
                raise


class Sender:
    def __init__(self, port, name):
        self.socket = context.wrap_socket(socket.create_connection(("127.0.0.1", port), timeout=5),
                                          server_hostname="localhost")
        self.name = name
        self.reader = self.socket.makefile("rb")
        self.send(CONNECT, "CONNECT")

    def close(self):
        self.reader.close()
        self.socket.close()

    def send(self, namespace, kind, dest="receiver-0", **fields):
        frame = CastMessage(protocol_version=0, source_id=self.name, destination_id=dest,
                            namespace=namespace, payload_type=0,
                            payload_utf8=json.dumps(dict(type=kind, **fields))).SerializeToString()
        self.socket.sendall(len(frame).to_bytes(4, "big") + frame)

    def recv(self):
        size = int.from_bytes(self.reader.read(4), "big")
        frame = CastMessage.FromString(self.reader.read(size))
        return json.loads(frame.payload_utf8)

    def launch(self, media=False):
        self.send(RECEIVER, "LAUNCH", requestId=1, appId="DASHBOARD")
        app = self.recv()["status"]["applications"][0]
        assert {ns["name"] for ns in app["namespaces"]} == ({CUSTOM, MEDIA} if media else {CUSTOM})
        self.send(CONNECT, "CONNECT", app["transportId"])
        return app["transportId"]


class Consumer(unittest.TestCase):
    def sender(self, port, name="sender-1"):
        s = Sender(port, name)
        self.addCleanup(s.close)
        return s

    def test_dashboard(self):
        for language in ("python", "rust"):
            with self.subTest(language=language), example(language, False) as port:
                s = self.sender(port)
                s.send(RECEIVER, "GET_APP_AVAILABILITY", requestId=2, appId=["DASHBOARD", "unknown"])
                self.assertEqual(s.recv()["availability"],
                                 {"DASHBOARD": "APP_AVAILABLE", "unknown": "APP_UNAVAILABLE"})
                s.send(RECEIVER, "LAUNCH", requestId=3, appId="unknown")
                self.assertEqual(s.recv()["type"], "LAUNCH_ERROR")
                session = s.launch()
                s.send(CUSTOM, "SHOW", session, slide=3)
                self.assertEqual(s.recv(), {"shown": 3})
                s.send(RECEIVER, "STOP", requestId=2, sessionId=session)
                self.assertFalse(s.recv()["status"]["applications"])

    def test_media(self):
        for language in ("python", "rust"):
            with self.subTest(language=language), example(language, True) as port:
                s = self.sender(port)
                session = s.launch(True)
                self.assertEqual(s.recv()["status"], [])
                s.send(MEDIA, "LOAD", session, requestId=2,
                       media=dict(contentId="demo", contentType="video/mp4"))
                self.assertEqual(s.recv()["status"][0]["extendedStatus"]["playerState"], "LOADING")
                playing = s.recv()["status"][0]
                self.assertEqual(playing["playerState"], "PLAYING")
                other = self.sender(port, "sender-2")
                other.send(CONNECT, "CONNECT", session)
                self.assertEqual(other.recv()["status"][0]["playerState"], "PLAYING")
                s.send(CUSTOM, "SHOW", session, slide=7)
                self.assertEqual(s.recv(), {"shown": 7})
                for rid, (cmd, state) in enumerate([("PAUSE", "PAUSED"), ("SEEK", "PAUSED"),
                                                   ("PLAY", "PLAYING"), ("STOP", "IDLE")], 3):
                    s.send(MEDIA, cmd, session, requestId=rid,
                           mediaSessionId=playing["mediaSessionId"], currentTime=15)
                    response = s.recv()
                    self.assertEqual(response, other.recv())
                    self.assertEqual(response["requestId"], rid)
                    self.assertEqual(response["status"][0]["playerState"], state)
                    if cmd == "SEEK":
                        self.assertEqual(response["status"][0]["currentTime"], 15)

    def test_superseded_load_and_local_completion(self):
        with Receiver("Test", certs=manifest, app_id="DASHBOARD", device_id="test",
                      local_ip="127.0.0.1", bind_host="127.0.0.1", namespaces=[CUSTOM],
                      media=True, advertise=False) as receiver:
            s = self.sender(receiver.port)
            session = s.launch(True)
            s.recv()
            events = receiver.events()
            self.assertEqual(next(events).kind, "launch")
            self.assertEqual(next(events).kind, "connected")

            def load(request):
                s.send(MEDIA, "LOAD", session, requestId=request,
                       media=dict(contentId=str(request), contentType="video/mp4"))
                self.assertEqual(s.recv()["requestId"], request)
                return next(events)

            previous = load(2)
            current = load(3)
            with self.assertRaises(ReceiverError.Closed):
                previous.report("PLAYING")
            current.report("IDLE", reason="ERROR")
            self.assertEqual(s.recv()["type"], "LOAD_FAILED")
            self.assertEqual(s.recv()["status"][0]["idleReason"], "ERROR")
            current = load(4)
            current.report("PLAYING", duration=60)
            self.assertEqual(s.recv()["status"][0]["media"]["duration"], 60)
            current.report("IDLE", reason="FINISHED", local=True)
            result = s.recv()
            self.assertEqual(result["requestId"], 0)
            self.assertEqual(result["status"][0]["idleReason"], "FINISHED")

    def test_lifecycle(self):
        args = dict(app_id="DASHBOARD", local_ip="127.0.0.1", bind_host="127.0.0.1",
                    advertise=False, device_id="test", namespaces=[CUSTOM])
        with self.assertRaises(ReceiverError.Certificate):
            with Receiver("Test", certs="missing", **args):
                self.fail()
        receiver = Receiver("Test", certs=manifest, **args)
        with receiver, Receiver("Second", certs=manifest, **args) as other:
            self.assertNotEqual(receiver.port, other.port)
            s = self.sender(receiver.port)
            session = s.launch()
            s.send(CUSTOM, "SHOW", session, slide=8)
            events = receiver.events()
            next(events)
            next(events)
            event = next(events)
            s.send(RECEIVER, "STOP", requestId=4, sessionId=session)
            s.recv()
            with self.assertRaises(ReceiverError.Closed):
                event.reply({})
        with receiver:
            waiting = threading.Event()

            def consume():
                for _ in receiver.events():
                    waiting.set()

            thread = threading.Thread(target=consume)
            thread.start()
            self.sender(receiver.port).launch()
            self.assertTrue(waiting.wait(3))
            receiver.stop()
            thread.join(2)
            self.assertFalse(thread.is_alive())


if __name__ == "__main__":
    unittest.main()
