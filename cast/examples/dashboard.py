"""Run with CERTS, DEVICE_ID and LOCAL_IP set. Add --media for simulated playback."""
import os
import sys
from cast_receiver import Receiver

DASHBOARD = "urn:x-cast:example.dashboard"


def serve(receiver):
    playing = "IDLE"
    for event in receiver.events():
        if event.kind == "message":
            event.reply({"shown": event.data["slide"]})
        elif event.kind == "media":
            if event.command == "LOAD":
                playing = "PLAYING" if event.data.get("autoplay", True) else "PAUSED"
                event.report(playing, position=event.data.get("currentTime", 0))
            elif event.command == "STOP":
                playing = "IDLE"
                event.report(playing, position=0, reason="CANCELLED")
            else:
                playing = {"PLAY": "PLAYING", "PAUSE": "PAUSED"}.get(event.command, playing)
                event.report(playing, position=event.data.get("currentTime"))


if __name__ == "__main__":
    ip = os.environ["LOCAL_IP"]
    with Receiver("Dashboard", app_id="DASHBOARD", namespaces=[DASHBOARD],
                  device_id=os.environ["DEVICE_ID"], certs=os.environ["CERTS"],
                  local_ip=ip, bind_host=ip, advertise=ip != "127.0.0.1",
                  media="--media" in sys.argv) as receiver:
        print(receiver.port, flush=True)
        try:
            serve(receiver)
        except KeyboardInterrupt:
            pass
