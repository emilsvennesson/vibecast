"""Simulated player for direct CDM operations with a loopback license fixture."""
import base64
import json
import os
from pathlib import Path
import subprocess
import tempfile
from uuid import UUID

from sender import IDS, launch, send, wait_for

PROFILE = {
    "keySystem": "example.fixture",
    "configuration": {
        "initDataTypes": ["cenc"],
        "audioCapabilities": [{"contentType": "audio/mp4;codecs=mp4a.40.2", "encryptionScheme": "cenc"}],
        "videoCapabilities": [{"contentType": "video/mp4;codecs=avc1.4d401e", "encryptionScheme": "cenc"}],
        "persistentState": "not-allowed",
        "distinctiveIdentifier": "not-allowed",
    },
}

SECURE = {
    **PROFILE,
    "configuration": {
        **PROFILE["configuration"],
        "videoCapabilities": [
            {**PROFILE["configuration"]["videoCapabilities"][0], "robustness": "HW_SECURE_DECODE"},
            {"contentType": "video/mp4;codecs=vp09.02.40.10", "encryptionScheme": "cenc",
             "robustness": "HW_SECURE_DECODE"},
        ],
        "audioCapabilities": [{**PROFILE["configuration"]["audioCapabilities"][0],
                               "robustness": "SW_SECURE_CRYPTO"}],
    },
}

PERSISTENT = {
    **PROFILE,
    "configuration": {**PROFILE["configuration"], "persistentState": "required",
                      "sessionTypes": ["persistent-license"]},
}


CLEAR_KEY = {
    "keySystem": "org.w3.clearkey",
    "configuration": {**PROFILE["configuration"], "initDataTypes": ["keyids"]},
}


CHUNK_KEYS = {
    **CLEAR_KEY,
    "configuration": {**CLEAR_KEY["configuration"],
                      "videoCapabilities": [{"contentType": "video/mp4;codecs=vp09.00.20.08", "encryptionScheme": "cenc"}],
                      "audioCapabilities": [{"contentType": "audio/mp4;codecs=opus", "encryptionScheme": "cenc"}]},
}


def wpt_scripts():
    root = Path(os.environ["WPT_ROOT"]) / "encrypted-media"
    paths = ["util/utils.js", "util/utf8.js", "content/content-metadata.js", "util/clearkey-messagehandler.js"]
    return b"".join(b"<script>" + (root / path).read_bytes() + b"</script>" for path in paths)


def decode_tracks(origin, stream, keys):
    from mse import encrypted_tracks
    positions = {"video": [], "audio": []}
    periods = {"video": [], "audio": []}
    used = set()
    for kind, track, data in encrypted_tracks(origin, stream):
        kid = UUID(track.find("{*}ContentProtection").attrib["{urn:mpeg:cenc:2013}default_KID"]).bytes
        used.add(kid)
        periods[kind].append(kid)
        first = len(positions[kind])
        if origin.sample_groups and kind == "video":
            import sample_groups
            assert kid == origin.video_ids[0]
            positions[kind] = sample_groups.verify(origin, data, keys)
            used.update(origin.video_ids)
            continue
        # Keep test keys off argv and never relay FFprobe diagnostics.
        with tempfile.NamedTemporaryFile() as option, tempfile.TemporaryFile() as media:
            option.write(keys[kid].hex().encode())
            option.flush()
            media.write(data)
            media.seek(0)
            probe = ["ffprobe", "-v", "error", "-/decryption_key", option.name,
                     "-protocol_whitelist", "fd", "-f", "mov", "-of", "json"]
            if origin.encoded_chunks or origin.cbcs:
                packets = subprocess.run([*probe, "-show_packets", "-show_data_hash", "sha256",
                                          "-show_entries", "packet=data_hash", "fd:"],
                                         stdin=media, capture_output=True, timeout=5)
                if packets.returncode or packets.stderr:
                    raise AssertionError(f"encrypted {kind} packet inspection failed")
                hashes = [p["data_hash"] for p in json.loads(packets.stdout)["packets"]]
                assert hashes == origin.packet_hashes[kind][first:first + len(hashes)], f"{kind} packet mismatch"
                media.seek(0)
            result = subprocess.run([*probe, "-show_frames", "-show_entries",
                                     "frame=pts_time,duration_time:stream=codec_type,codec_name,channels,sample_rate", "fd:"],
                                    stdin=media, capture_output=True, timeout=5)
        if result.returncode or result.stderr:
            raise AssertionError(f"encrypted {kind} decode failed")
        output = json.loads(result.stdout)
        assert output["streams"][0]["codec_type"] == kind
        times = [float(frame["pts_time"]) for frame in output["frames"]]
        assert times
        if kind == "audio" and origin.surround_codec:
            rep = track.find("{*}Representation")
            assert rep.attrib["codecs"] == origin.surround_codec
            assert rep.find("{*}AudioChannelConfiguration").attrib["value"] == "6"
            audio = output["streams"][0]
            assert audio["codec_name"] == origin.surround_encoder
            assert audio["channels"] == 6 and int(audio["sample_rate"]) == 48000
            assert times == [i * 1536 / 48000 for i in range(160)]
        if origin.encoded_chunks or origin.cbcs:
            assert len(times) == len(hashes)
            # Decoders may omit duration_time. Check every presentation timestamp
            # against the synthetic input clock, including the final frame.
            rate = 10 if kind == "video" else 50
            if origin.cbcs:
                rate = 24 if kind == "video" else 48000 / 1024
            assert times == [round(i / rate, 6) for i in range(first, first + len(times))], kind
        else:
            for frame, start, end in zip(output["frames"], times, times[1:]):
                assert end > start and abs(end - start - float(frame["duration_time"])) < 0.00001
        positions[kind].extend(times)
    assert used == keys.keys()
    for kind, times in positions.items():
        assert times[0] == 0 and times[-1] > 4
        if origin.encoded_chunks or origin.cbcs:
            assert len(times) == len(origin.packet_hashes[kind])
    if origin.rotation:
        first_key, second_key, last_key = periods["video"]
        assert first_key == last_key and first_key != second_key
        assert len(set(periods["audio"])) == 1
    return positions


def respond(ws, origin):
    children = set()
    released = set()
    document = certificate = keys = None
    persistent = delayed = None
    pending = {}
    sessions = {}
    clear_key = hasattr(origin, "wpt_scripts")
    installed = {}
    expected_keys = 3 if clear_key and (origin.rotation or origin.sample_groups) else 2
    decoded = report = None
    for frame in ws:
        cmd = json.loads(frame)
        if cmd["type"] == "emeRelease":
            if cmd["documentId"] in children:
                assert cmd["documentId"] not in released
                released.add(cmd["documentId"])
                continue
            assert cmd["documentId"] == document
            assert children == released
            origin.frame_releases = len(released)
            assert not sessions
            origin.released = True
            return
        if clear_key and cmd["type"] == "seek":
            assert report and cmd["sessionId"] == report["sessionId"] and len(installed) == expected_keys
            # Reposition within the two already decoded tracks. Report only
            # once both tracks have data at or after the requested time.
            position = max(next(t for t in times if t >= cmd["position"]) for times in decoded.values())
            ws.send(json.dumps(dict(report, currentTime=position)))
            continue
        if cmd["type"] == "load":
            origin.premature = getattr(origin, "premature", False) or not hasattr(origin, "attachment")
            origin.stream = cmd["media"]["streams"][0]
            if clear_key:
                assert origin.stream["eme"] == origin.attachment and len(installed) == expected_keys
                assert sorted(map(len, sessions.values())) == ([1, 2] if expected_keys == 3 else [2])
                decoded = decode_tracks(origin, origin.stream, installed)
                report = {"type": "state", "sessionId": cmd["sessionId"],
                          "loadId": cmd["media"]["loadId"], "playerState": "PLAYING"}
                ws.send(json.dumps(dict(report, currentTime=min(t[-1] for t in decoded.values()))))
                continue
            if origin.late:
                continue
            attached = origin.attachment
            for key in (attached["keysId"] + 1, attached["keysId"]):
                ws.send(json.dumps({"type": "emeReply", "documentId": document,
                    "reply": {"requestId": 0, "result": {"type": "event", "value": {
                        "name": "waitingForKey", "elementId": attached["elementId"],
                        "keysId": key, "hasCurrentData": key != attached["keysId"],
                    }}}}))
            continue
        if cmd["type"] != "eme":
            continue
        document = document or cmd["documentId"]
        assert cmd["origin"] == origin.root
        op = cmd["operation"]

        def reply(kind, value=None, request=cmd["requestId"], target=cmd["documentId"]):
            result = {"type": kind}
            if value is not None:
                result["value"] = value
            ws.send(json.dumps({"type": "emeReply", "documentId": target,
                                "reply": {"requestId": request, "result": result}}))

        handle = op.get("handle")

        def event(name, target=handle, **data):
            reply("event", {"name": name, "handle": target, **data}, request=0)

        child = cmd["documentId"]
        if child != document:
            assert not clear_key and child not in released
            if op["name"] == "createMediaKeys":
                assert children == released
                children.add(child)
                for stale in released:
                    reply("error", "AbortError", target=stale)
                reply("done")
            elif op["name"] == "generateRequest":
                assert child in children and op["initData"] == "AQ=="
                reply("session", f"child{len(children)}")
                event("message", messageType="license-request", message="QQ==")
            else:
                assert op["name"] == "update" and op["response"] == "Ag=="
                reply("done")
            continue

        if clear_key and op["name"] == "generateRequest":
            assert op["keysId"] == keys and op["initDataType"] == "keyids"
            request = json.loads(base64.b64decode(op["initData"]))
            request["type"] = "temporary"
            assert handle not in sessions
            sessions[handle] = set(request["kids"])
            reply("session", f"fixture-{handle}")
            event("message", messageType="license-request", message=base64.b64encode(json.dumps(request).encode()).decode())
        elif clear_key and op["name"] == "update":
            license_data = json.loads(base64.b64decode(op["response"]))
            assert {entry["kid"] for entry in license_data["keys"]} == sessions[handle]
            statuses = []
            for entry in license_data["keys"]:
                assert entry["kty"] == "oct"
                kid, key = (base64.urlsafe_b64decode(entry[field] + "==") for field in ("kid", "k"))
                assert len(kid) == len(key) == 16
                assert kid not in installed
                installed[kid] = key
                statuses.append([base64.b64encode(kid).decode(), "usable"])
            event("statuses", entries=statuses)
            reply("done")
        elif clear_key and op["name"] == "close":
            for kid in sessions.pop(handle):
                del installed[base64.urlsafe_b64decode(kid + "==")]
            assert bool(installed) == bool(sessions)
            event("closed", reason="closed-by-application")
            reply("done")
        elif op["name"] == "generateRequest":
            assert op["keysId"] == keys and op["sessionType"] == "temporary"
            assert op["initDataType"] == "cenc" and op["initData"] in ("AQ==", "Ag==")
            pending[op["initData"]] = (handle, cmd["requestId"])
            if len(pending) == 2:
                for init, name, challenge in [("Ag==", "second", "Qg=="), ("AQ==", "first", "QQ==")]:
                    target, request = pending[init]
                    sessions[target] = name
                    reply("session", name, request)
                    event("message", target, messageType="license-request", message=challenge)
        elif op["name"] == "load":
            assert persistent and op["keysId"] == persistent
            name = op["sessionId"]
            if name == "pending":
                delayed = (handle, cmd["requestId"])
                continue
            if name == "missing":
                reply("loaded", False)
                continue
            assert name in ("saved", "sibling", "recovered")
            sessions[handle] = name
            reply("loaded", True)
            if name == "sibling":
                event("statuses", entries=[["AQ==", "usable"]])
            if name == "recovered":
                event("closed", delayed[0], reason="internal-error")
        elif op["name"] == "update":
            if sessions[handle] == "saved":
                assert delayed and set(sessions.values()) == {"first", "saved", "sibling"}
                event("closed", reason="hardware-context-reset")
                reply("done")  # Late completions cannot revive these sessions.
                reply("loaded", True, delayed[1])
                sessions = {h: name for h, name in sessions.items() if name == "first"}
            elif sessions[handle] == "recovered":
                event("closed", reason="internal-error")
                reply("done")
                del sessions[handle]
            elif sessions[handle] == "second":
                assert op["response"] == "Yg=="
                reply("error", "TypeError")
            elif op["response"] == "YQ==":
                reply("done")
                event("expiration", expiration=1234567890000)
                event("statuses", entries=[["AQ==", "usable"]])
                event("message", messageType="license-renewal", message="Qw==")
            else:
                assert op["response"] == "Yw=="
                reply("done")
                event("expiration", expiration=None)
                event("statuses", entries=[["Ag==", "usable"]])
        elif op["name"] in ("close", "remove"):
            closing = op["name"] == "close"
            assert sessions.pop(handle) == ("first" if closing else "second")
            if closing:
                event("closed", reason="closed-by-application")
            reply("done")
            if not closing:
                event("closed", reason="resource-evicted")
            event("statuses", entries=[["AQ==", "usable"]])
        elif op["name"] == "createMediaKeys":
            assert op["keySystem"] == origin.eme_profiles[0]["keySystem"]
            assert len(op["configuration"]["videoCapabilities"]) == 1
            if getattr(origin, "surround_codec", None):
                capability, = op["configuration"]["audioCapabilities"]
                assert capability["contentType"] == f'audio/mp4; codecs="{origin.surround_codec}"'
                assert capability["encryptionScheme"] == "cenc"
            if op["configuration"]["sessionTypes"] == ["persistent-license"]:
                assert op["configuration"]["persistentState"] == "required"
                persistent = op["keysId"]
            elif SECURE in origin.eme_profiles:
                config = op["configuration"]
                assert config["videoCapabilities"][0]["robustness"] == "HW_SECURE_DECODE"
                assert [c["robustness"] for c in config["audioCapabilities"]] == ["SW_SECURE_CRYPTO"]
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
                origin.attachment = {"documentId": document, "elementId": op["elementId"], "keysId": op["keysId"]}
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
    assert origin.frame_releases == 2
    print("PASS EME frame sessions and navigation, joint robustness, launch, out-of-order replies, license rejection, renewal, rotation, reset isolation, recovery and release")
