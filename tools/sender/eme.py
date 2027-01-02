"""A direct-session protocol fixture. No license service or real CDM."""
import json

from sender import IDS, launch, send, wait_for

PROFILE = {
    "keySystem": "example.fixture",
    "configuration": {
        "initDataTypes": ["cenc"],
        "videoCapabilities": [{"contentType": "video/mp4;codecs=avc1.4d401e", "encryptionScheme": "cenc"}],
        "persistentState": "not-allowed",
        "distinctiveIdentifier": "not-allowed",
    },
}


def respond(ws, origin):
    document = certificate = keys = None
    for frame in ws:
        cmd = json.loads(frame)
        if cmd["type"] == "emeRelease":
            assert cmd["documentId"] == document
            origin.released = True
            return
        if cmd["type"] != "eme":
            continue
        document = document or cmd["documentId"]
        assert cmd["documentId"] == document and cmd["origin"] == origin.root
        op = cmd["operation"]

        def reply(kind, value=None, request=cmd["requestId"], target=document):
            result = {"type": kind}
            if value is not None:
                result["value"] = value
            ws.send(json.dumps({"type": "emeReply", "documentId": target,
                                "reply": {"requestId": request, "result": result}}))

        if op["name"] == "createMediaKeys":
            assert op["keySystem"] == PROFILE["keySystem"]
            assert len(op["configuration"]["videoCapabilities"]) == 1
            keys = keys or op["keysId"]
            reply("error", "AbortError", target="wrong-document")
            reply("done")
            reply("error", "AbortError")
        elif op["name"] == "setServerCertificate":
            assert op["keysId"] == keys and op["certificate"] == "AQL/"
            certificate = cmd["requestId"]
        elif op["name"] == "getStatusForPolicy":
            assert certificate and op["keysId"] == keys and op["minHdcpVersion"] == "2.2"
            reply("policy", "output-restricted")
            reply("certificate", False, certificate)
        elif op["name"] == "setMediaKeys":
            if op["keysId"] in (None, keys):
                reply("done")
            else:
                reply("error", "NotSupportedError")
        else:
            raise AssertionError("unexpected EME operation")


def exercise(cast, origin):
    launch(cast, IDS["default"])
    channel = send(cast, "urn:x-cast:test.eme", {"type": "start"})
    try:
        wait_for("EME acknowledgments", lambda: bool(channel.received))
        assert "verified" in channel.received
    finally:
        cast.unregister_handler(channel)
    cast.quit_app()
    wait_for("CDM document teardown", lambda: getattr(origin, "released", False))
    print("PASS EME launch, out-of-order replies, policy, attachment rollback and release")
