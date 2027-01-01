"""Embedded Cast receiver. Each context owns one device and its native runtime."""

import json
from . import cast_receiver_ffi as native
from .media import MediaEvent

ReceiverError = native.ReceiverError


class Event:
    def __init__(self, handle, record):
        self._handle = handle
        self.kind = record["kind"]
        self.session = record["session"]
        self.sender = record.get("sender")
        self.namespace = record.get("namespace")
        self.data = record.get("data")
        self.app = record.get("app")
        self._connection = record.get("connection")

    def reply(self, data):
        if self.kind != "message":
            raise ValueError("reply requires a custom message")
        self._handle.send(self.session, self._connection, self.sender,
                          self.namespace, json.dumps(data, allow_nan=False))

    def broadcast(self, namespace, data):
        self._handle.send(self.session, None, "", namespace, json.dumps(data, allow_nan=False))


class Receiver:
    def __init__(self, name, *, device_id, certs, local_ip, app_id, namespaces=(),
                 media=False, advertise=True, bind_host="0.0.0.0"):
        self._config = native.Config(name=name, device_id=device_id, certs=str(certs),
                                     local_ip=local_ip, app_id=app_id, namespaces=list(namespaces),
                                     media=media, advertise=advertise, bind_host=bind_host)
        self._handle = None

    def __enter__(self):
        if self._handle is not None:
            raise RuntimeError("receiver already running")
        self._handle = native.Receiver.start(self._config)
        return self

    @property
    def port(self):
        return self._handle.port()

    def events(self):
        """Iterate until stop. Slow consumers receive ReceiverError.Overflow."""
        handle = self._handle
        if handle is None:
            raise RuntimeError("start the receiver first")
        while handle is self._handle:
            try:
                raw = handle.poll()
            except ReceiverError.Closed:
                return
            if raw is not None:
                record = json.loads(raw)
                if record["kind"] == "media":
                    yield MediaEvent(handle, record)
                else:
                    yield Event(handle, record)

    def stop(self):
        handle, self._handle = self._handle, None
        if handle is not None:
            handle.stop()

    def __exit__(self, *exc):
        self.stop()
