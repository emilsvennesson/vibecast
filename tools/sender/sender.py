"""Drive a running receiver or the isolated vibecast test fixture."""

import argparse
import json
import logging
import re
import sys
import time
from contextlib import contextmanager
from uuid import UUID

import pychromecast
from pychromecast.controllers import BaseController

MEDIA = "urn:x-cast:com.google.cast.media"
VIAPLAY = "urn:x-cast:tv.viaplay.chromecast"
IDS = {"viaplay": "6313CF39", "default": "CC1AD845"}


CENC_SCENARIOS = (
    "mse-cenc", "mse-cbcs", "mse-clearkey", "mse-clearkey-ac3", "mse-clearkey-eac3",
    "mse-cenc-chunks", "mse-cenc-rotation", "mse-cenc-groups", "mse-eme", "mse-eme-late",
)
MSE_SCENARIOS = (
    "mse", *CENC_SCENARIOS, "mse-switch", "mse-hevc", "mse-av1", "mse-vp9", "mse-webm",
    "mse-audio", "mse-rate", "mse-surround", "mse-mux", "mse-worker", "mse-window", "mse-seek",
)


def wait_for(label, check, timeout=12):
    until = time.monotonic() + timeout
    while time.monotonic() < until:
        if check():
            return
        time.sleep(0.05)
    raise TimeoutError(label)


class Messages(BaseController):
    def __init__(self, namespace, transport, request):
        super().__init__(namespace)
        self.transport = transport
        self.request = request
        self.received = {}
        self.replies = {}

    def receive_message(self, message, data):
        if message.source_id != self.transport or not isinstance(data, dict):
            return False
        # PyChromecast fills requestId when it writes the outgoing payload.
        # Custom protocols also send broadcasts with no request ID or zero.
        if data.get("requestId") not in (None, 0, self.request.get("requestId")):
            return False
        if data.get("requestId"):
            self.replies[data.get("type")] = data
        self.received[data.get("type")] = data
        return True


@contextmanager
def connect(host, port, device=None):
    if host:
        cast = pychromecast.get_chromecast_from_host(
            (host, port, UUID(int=0), "Chromecast", "vibecast"), tries=1, timeout=5
        )
    else:
        casts, browser = pychromecast.get_chromecasts(timeout=5)
        try:
            cast = next((c for c in casts if c.uuid == device), None)
            if not cast:
                raise ValueError("device not found")
        finally:
            browser.stop_discovery()
    try:
        cast.wait(timeout=8)
        yield cast
    finally:
        cast.disconnect()


def launch(cast, app):
    cast.start_app(app)
    wait_for("receiver launch", lambda: cast.app_id == app)


def send(cast, namespace, payload, *, preserve_id=False):
    if namespace not in cast.status.namespaces:
        raise ValueError("namespace not advertised")
    channel = Messages(namespace, cast.status.transport_id, payload)
    cast.register_handler(channel)
    channel.send_message(payload, inc_session_id=True, no_add_request_id=preserve_id)
    return channel


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    targets = parser.add_mutually_exclusive_group()
    targets.add_argument("--host")
    targets.add_argument("--device", type=UUID)
    parser.add_argument("--port", type=int)
    sub = parser.add_subparsers(dest="action", required=True)
    for name in ("discover", "status", "play", "pause", "stop"):
        sub.add_parser(name)
    sub.add_parser("probe-preload", help="Measure an idle receiver with silent queue items")
    sub.add_parser("launch").add_argument("app")
    sub.add_parser("seek").add_argument("seconds", type=float)
    message = sub.add_parser("send")
    message.add_argument("namespace")
    message.add_argument("--expect")
    test = sub.add_parser("test")
    test.add_argument(
        "scenario",
        choices=[*IDS, "custom", "reference", "queue", "controls", "vast", "live", "stitched", "tracks", "load", "cloud", "transfer", "ads", "blob", "eme", *MSE_SCENARIOS, "gap", "gapless"],
        nargs="?",
    )
    test.add_argument(
        "--live-receiver",
        action="store_true",
        help="Download Google's Default Media Receiver for this loopback test",
    )
    test.add_argument(
        "--reference", type=str, help="Local Google CastReceiver checkout"
    )
    test.add_argument(
        "--cors",
        action="store_true",
        help="test a DASH origin without CORS (requires ffmpeg)",
    )
    test.add_argument(
        "--dynamic",
        action="store_true",
        help="omit bundled providers and use a local JS receiver",
    )
    test.add_argument(
        "--android",
        help="ARM64 or x86_64 fixture executable for the selected ADB device",
    )
    test.add_argument("--all", action="store_true")
    test.add_argument(
        "--force-relay",
        action="store_true",
        help="select the supplied relay URL for Kodi comparisons",
    )
    players = test.add_mutually_exclusive_group()
    players.add_argument("--kodi-gap",dest="kodi_gap",help="Kodi add-ons folder for Docker audio test")
    players.add_argument("--kodi", help="Path to Kodi.app for a macOS portable player")
    players.add_argument("--chrome", help="Path to Chrome for a real browser player")
    remote = sub.add_parser(
        "live", help="Run a registry receiver without native providers"
    )
    remote.add_argument("app")
    remote.add_argument("content", nargs="?", help="Opaque ID of public seekable media")
    remote.add_argument("--android")
    remote.add_argument(
        "--setup", metavar="NAMESPACE", help="Send JSON from stdin before LOAD"
    )
    remote.add_argument("--expect", metavar="REPLY_TYPE")
    remote.add_argument(
        "--controller",
        help="Use a PyChromecast quick_play controller for the content ID",
    )
    remote.add_argument(
        "--expect-duration", type=float, help="Check clip duration within one second"
    )
    remote.add_argument(
        "--expect-title", help="Check the title reported in Cast media status"
    )
    remote.add_argument("--screen", choices=["1920x1080", "3840x2160"], help="Headless Chrome display size")
    remote.add_argument("--min-video-size", metavar="WIDTHxHEIGHT",
                        help="Require sustained decoded video at least this large before controls")
    remote.add_argument("--sustain-seconds", type=int,
                        help="Seconds of stable decoded video before controls (default 5)")
    players = remote.add_mutually_exclusive_group(required=True)
    players.add_argument("--chrome")
    players.add_argument("--kodi")
    args = parser.parse_args()
    if args.action == "live":
        if args.host or args.device or args.port:
            parser.error("live requires loopback and a Web Receiver")
        from fixture import live

        if (args.screen or args.min_video_size is not None) and not (args.chrome and args.content):
            parser.error("--screen and --min-video-size require --chrome and a content ID")
        if args.sustain_seconds is not None and (args.sustain_seconds < 1 or not args.min_video_size):
            parser.error("--sustain-seconds requires a positive duration and --min-video-size")
        if args.min_video_size is not None:
            if not re.fullmatch(r"[1-9][0-9]{0,4}x[1-9][0-9]{0,4}", args.min_video_size):
                parser.error("--min-video-size requires positive WIDTHxHEIGHT")
            args.min_video_size = tuple(map(int, args.min_video_size.split("x")))

        if bool(args.setup) != bool(args.expect):
            parser.error("--setup and --expect must be used together")
        if (
            args.controller or args.expect_duration is not None or args.expect_title
        ) and not args.content:
            parser.error(
                "--controller, --expect-duration and --expect-title need a content ID"
            )
        setup = (args.setup, json.load(sys.stdin), args.expect) if args.setup else None
        live(
            args.app,
            args.content,
            args.chrome,
            args.kodi,
            args.android,
            setup,
            args.controller,
            args.expect_duration,
            args.expect_title,
            args.screen,
            args.min_video_size,
            args.sustain_seconds or 5,
        )
        return
    if args.action == "test":
        if args.host or args.device or args.port or bool(args.scenario) == args.all:
            parser.error("test uses loopback only. Specify one scenario or --all")
        if args.kodi_gap:
            if args.scenario not in ("gap", "gapless", "mse-audio"):
                parser.error("--kodi-gap requires gap, gapless or mse-audio")
            args.kodi = args.kodi_gap
        if args.scenario in ("gap", "gapless") and ((args.kodi and not args.kodi_gap) or args.cors or args.android):
            parser.error("gap supports headless FFmpeg, --chrome or --kodi-gap")
        if args.scenario == "mse-audio" and (args.chrome or (args.kodi and not args.kodi_gap) or args.cors or args.android):
            parser.error("mse-audio supports headless FFmpeg or --kodi-gap")
        if args.cors and not (args.chrome or args.kodi):
            parser.error("--cors requires --chrome or --kodi")
        if args.force_relay and not args.kodi:
            parser.error("--force-relay needs --kodi")
        from fixture import run

        if args.scenario == "reference" and not args.reference:
            parser.error("reference needs --reference CHECKOUT")
        if args.live_receiver and (
            args.scenario not in ("default", "queue", "controls", "transfer") or args.android
        ):
            parser.error(
                "--live-receiver requires default, queue, controls or transfer on desktop"
            )
        scenarios = [*IDS, "queue", "controls", "vast", "live", "stitched"]
        if args.dynamic:
            scenarios.extend(["custom", "tracks", "load", "cloud", "ads", "blob"])
            if not (args.chrome or args.kodi or args.android):
                scenarios.append("transfer")
        for name in scenarios if args.all else [args.scenario]:
            run(
                name,
                args.chrome,
                args.dynamic or name in ("custom", "reference", "tracks", "load", "cloud", "transfer", "ads", "blob", "eme", *MSE_SCENARIOS),
                args.cors,
                args.reference,
                args.android,
                args.kodi,
                args.force_relay,
                args.live_receiver,
            )
        return
    if args.action == "discover":
        devices, browser = pychromecast.get_chromecasts(timeout=5)
        try:
            for c in devices:
                print(c.uuid, c.name, c.cast_info.host, c.cast_info.port)
        finally:
            browser.stop_discovery()
        return
    if not (args.device or (args.host and args.port)):
        parser.error("select --device UUID or --host HOST --port PORT")
    with connect(args.host, args.port, args.device) as cast:
        media = cast.media_controller
        if args.action == "probe-preload":
            from preload import probe

            return probe(cast)
        if args.action == "launch":
            launch(cast, IDS.get(args.app, args.app))
        elif args.action == "send":
            channel = send(cast, args.namespace, json.load(sys.stdin))
            if args.expect:
                wait_for("expected response", lambda: args.expect in channel.received)
        elif args.action == "status":
            if MEDIA in cast.status.namespaces:
                replies = []
                media.update_status(callback_function=lambda ok, _: replies.append(ok))
                wait_for("media status", lambda: bool(replies))
                if not replies[0]:
                    raise RuntimeError("status request failed")
        else:
            media.block_until_active(timeout=5)
            if args.action == "seek":
                media.seek(args.seconds)
            else:
                getattr(media, args.action)()
        print(cast.app_id, media.status.player_state, media.status.current_time)


if __name__ == "__main__":
    logging.disable(logging.CRITICAL)
    try:
        main()
    except TimeoutError as error:
        sys.exit(f"Timeout waiting for {error}")
    except Exception as error:  # noqa: BLE001 - never print Cast payloads or URLs
        sys.exit(f"Sender failed ({type(error).__name__})")
