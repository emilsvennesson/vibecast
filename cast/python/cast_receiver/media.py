"""Opt-in playback commands. The host owns the actual player."""
import json


class MediaEvent:
    kind = "media"

    def __init__(self, handle, record):
        self._handle = handle
        self.session = record["session"]
        self.sender = record["sender"]
        self.namespace = record["namespace"]
        self.data = record["data"]
        self.command = self.data["type"]
        self._event = json.dumps(record)

    def report(self, state, *, position=None, duration=None, reason=None, local=False):
        """Report player state. Use local=True for updates unrelated to the request."""
        update = dict(state=state, position=position, duration=duration, reason=reason, local=local)
        self._handle.report(self._event, json.dumps(update, allow_nan=False))
