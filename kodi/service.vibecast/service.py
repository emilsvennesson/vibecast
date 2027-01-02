from __future__ import annotations

import json
import os
import queue
import threading
import time
import uuid
from collections import deque
from dataclasses import dataclass
from typing import Any
from urllib.parse import urlencode, urlparse, urlunparse

import websocket
import xbmc
import xbmcaddon
import xbmcgui
import xbmcvfs

from protocol import (
    PLAYBACK_MESSAGE_TYPES,
    SETTINGS_SNAPSHOT,
    SETTINGS_UPDATE_RESULT,
    ProtocolError,
    decode_server_message,
    registration_message,
    stream_request_headers,
)
from settings_model import SettingsCatalog
from settings_ui import AppSettingsDialog

ADDON_ID = "service.vibecast"
ADDON_NAME = "vibecast"

INTERNAL_EVENT_TYPE = "__internal__"

CONNECTION_STATE_STARTING = "starting"
CONNECTION_STATE_WAITING = "waiting"
CONNECTION_STATE_CONNECTED = "connected"
CONNECTION_STATE_DISCONNECTED = "disconnected"

PLAYER_STATE_IDLE = "IDLE"
PLAYER_STATE_PLAYING = "PLAYING"
PLAYER_STATE_PAUSED = "PAUSED"
PLAYER_STATE_BUFFERING = "BUFFERING"

IDLE_REASON_CANCELLED = "CANCELLED"
IDLE_REASON_INTERRUPTED = "INTERRUPTED"
IDLE_REASON_FINISHED = "FINISHED"
IDLE_REASON_ERROR = "ERROR"

LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})

COMMAND_TICK_SECONDS = 0.1
STATE_REPORT_INTERVAL_SECONDS = 1.0
SEEK_COMMAND_DEBOUNCE_SECONDS = 0.25
SEEK_SETTLE_REPORT_SECONDS = 0.4


def log(message: str, level: int = xbmc.LOGINFO) -> None:
    xbmc.log(f"[{ADDON_ID}] {message}", level)


def _setting_string(addon: xbmcaddon.Addon, key: str, default: str) -> str:
    getter = getattr(addon, "getSettingString", None)
    value_raw = getter(key) if callable(getter) else addon.getSetting(key)
    value = str(value_raw).strip()
    return value if value else default


def _setting_bool(addon: xbmcaddon.Addon, key: str, default: bool) -> bool:
    getter = getattr(addon, "getSettingBool", None)
    if callable(getter):
        return bool(getter(key))

    value = addon.getSetting(key).strip().lower()
    if value in {"true", "1", "yes", "on"}:
        return True
    if value in {"false", "0", "no", "off"}:
        return False
    return default


def _resolve_hdcp_level(value: str, platform: str) -> str | None:
    """Map the hdcp_level setting to the wire vocabulary (`1.4`/`2.2`) or
    `None` when HDCP is not reported. Kodi cannot read the negotiated HDMI
    link, so `auto` assumes the platform's typical link: Android TV devices
    (Shield, CCwGTV) negotiate HDCP 2.2 on essentially every modern TV, and
    other platforms default to the safer 1.4."""
    if value in ("", "auto"):
        return "2.2" if platform == "android" else "1.4"
    if value in ("none", "off", "disabled", "0"):
        return None
    normalized = value.strip().lower().removeprefix("v")
    if normalized in ("1", "1.4"):
        return "1.4"
    if normalized in ("2", "2.2", "2_2"):
        return "2.2"
    log(f"unknown hdcp_level {value!r}; reporting no HDCP", xbmc.LOGWARNING)
    return None


#: Resolution presets offered by the max_resolution setting.
RESOLUTIONS: dict[str, tuple[int, int]] = {
    "720p": (1280, 720),
    "1080p": (1920, 1080),
    "2160p": (3840, 2160),
}


def _resolve_max_resolution(
    value: str, detected_width: int, detected_height: int
) -> tuple[int, int]:
    """Map the max_resolution setting to output dimensions; anything other
    than a known preset (including `auto`) follows Kodi's detected screen."""
    preset = RESOLUTIONS.get(value.strip().lower())
    return preset if preset else (detected_width, detected_height)


def _enabled_codecs(
    addon: xbmcaddon.Addon, entries: tuple[tuple[str, str, bool], ...]
) -> list[str]:
    """Collect the codec tokens whose toggle is enabled; if everything is
    switched off, fall back to the first (safest) codec."""
    codecs = [
        token for token, setting_id, default in entries
        if _setting_bool(addon, setting_id, default)
    ]
    return codecs or [entries[0][0]]


VIDEO_CODEC_SETTINGS: tuple[tuple[str, str, bool], ...] = (
    ("h264", "video_h264", True),
    ("hevc", "video_hevc", True),
    ("vp8", "video_vp8", False),
    ("vp9", "video_vp9", False),
    ("av1", "video_av1", False),
)

AUDIO_CODEC_SETTINGS: tuple[tuple[str, str, bool], ...] = (
    ("aac", "audio_aac", True),
    ("ac3", "audio_ac3", True),
    ("eac3", "audio_eac3", True),
    ("opus", "audio_opus", False),
    ("vorbis", "audio_vorbis", False),
    ("mp3", "audio_mp3", False),
    ("flac", "audio_flac", False),
    ("heaac", "audio_heaac", False),
    ("aac-mpeg2", "audio_aac_mpeg2", False),
)


def _parse_float(value: str, default: float, *, minimum: float) -> float:
    try:
        parsed = float(value)
    except ValueError:
        return default
    if parsed < minimum:
        return minimum
    return parsed


def _parse_port(value: str, default: int) -> int:
    try:
        parsed = int(value)
    except ValueError:
        return default
    if parsed < 1:
        return 1
    if parsed > 65535:
        return 65535
    return parsed


def _parse_int(value: str, default: int) -> int:
    try:
        return int(value)
    except (TypeError, ValueError):
        return default


def _detect_platform() -> str:
    checks = (
        ("System.Platform.Android", "android"),
        ("System.Platform.Windows", "windows"),
        ("System.Platform.OSX", "macos"),
        ("System.Platform.IOS", "ios"),
        ("System.Platform.Linux", "linux"),
    )
    for condition, name in checks:
        if xbmc.getCondVisibility(condition):
            return name
    return "linux"


def _detect_resolution() -> tuple[int, int]:
    width = _parse_int(xbmc.getInfoLabel("System.ScreenWidth"), 0)
    height = _parse_int(xbmc.getInfoLabel("System.ScreenHeight"), 0)
    return width, height


def _coerce_float(value: Any, *, default: float | None = None) -> float | None:
    if isinstance(value, bool):
        return default
    if isinstance(value, (int, float)):
        return float(value)
    if isinstance(value, str):
        stripped = value.strip()
        if not stripped:
            return default
        try:
            return float(stripped)
        except ValueError:
            return default
    return default


def _coerce_str(value: Any) -> str | None:
    if not isinstance(value, str):
        return None
    stripped = value.strip()
    if not stripped:
        return None
    return stripped


@dataclass(slots=True, frozen=True)
class ServiceConfig:
    host: str
    port: int
    use_tls: bool
    reconnect_seconds: float
    ping_interval: float
    ping_timeout: float
    rewrite_loopback_urls: bool
    show_notifications: bool
    debug_logging: bool
    player_name: str
    platform: str
    max_width: int
    max_height: int
    video_codecs: list[str]
    audio_codecs: list[str]
    hdr_enabled: bool
    widevine_level: str
    hdcp_level: str | None
    max_avc_level_idc: int | None = None
    max_hevc_level_idc: int | None = None
    max_vp9_level: int | None = None
    max_av1_level_idx: int | None = None

    @classmethod
    def from_addon(cls, addon: xbmcaddon.Addon) -> ServiceConfig:
        host = _setting_string(addon, "server_host", "127.0.0.1")
        port = _parse_port(_setting_string(addon, "server_port", "8010"), 8010)
        use_tls = _setting_bool(addon, "use_tls", False)
        reconnect_seconds = _parse_float(
            _setting_string(addon, "reconnect_seconds", "2.0"),
            2.0,
            minimum=0.2,
        )
        ping_timeout = _parse_float(
            _setting_string(addon, "ping_timeout", "10.0"),
            10.0,
            minimum=1.0,
        )
        ping_interval = _parse_float(
            _setting_string(addon, "ping_interval", "20.0"),
            20.0,
            minimum=1.0,
        )
        if ping_interval <= ping_timeout:
            ping_interval = ping_timeout + 1.0

        # Player identity + capabilities: auto-detect, overridable in settings.
        detected_width, detected_height = _detect_resolution()
        platform = _setting_string(addon, "platform", "auto")
        if platform in ("", "auto"):
            platform = _detect_platform()
        max_width, max_height = _resolve_max_resolution(
            _setting_string(addon, "max_resolution", "auto"),
            detected_width,
            detected_height,
        )
        video_codecs = _enabled_codecs(addon, VIDEO_CODEC_SETTINGS)
        audio_codecs = _enabled_codecs(addon, AUDIO_CODEC_SETTINGS)
        widevine_level = _setting_string(addon, "widevine_level", "auto")
        if widevine_level in ("", "auto"):
            widevine_level = "L1" if platform == "android" else "L3"
        hdcp_level = _resolve_hdcp_level(
            _setting_string(addon, "hdcp_level", "auto"), platform
        )

        def decoder_limit(key: str, levels: tuple[int, ...]) -> int | None:
            value = _parse_int(_setting_string(addon, key, ""), -1)
            return value if value in levels else None

        return cls(
            host=host,
            port=port,
            use_tls=use_tls,
            reconnect_seconds=reconnect_seconds,
            ping_interval=ping_interval,
            ping_timeout=ping_timeout,
            rewrite_loopback_urls=_setting_bool(
                addon,
                "rewrite_loopback_urls",
                True,
            ),
            show_notifications=_setting_bool(addon, "show_notifications", True),
            debug_logging=_setting_bool(addon, "debug_logging", False),
            player_name=_setting_string(addon, "player_name", "Kodi"),
            platform=platform,
            max_width=max_width or 1920,
            max_height=max_height or 1080,
            video_codecs=video_codecs or ["h264"],
            audio_codecs=audio_codecs or ["aac"],
            hdr_enabled=_setting_bool(addon, "hdr", False),
            widevine_level=widevine_level,
            hdcp_level=hdcp_level,
            max_avc_level_idc=decoder_limit(
                "max_avc_level_idc", (30, 31, 32, 40, 41, 42, 50, 51, 52, 60, 61, 62)
            ),
            max_hevc_level_idc=decoder_limit(
                "max_hevc_level_idc", (90, 93, 120, 123, 150, 153, 156, 180, 183, 186)
            ),
            max_vp9_level=decoder_limit(
                "max_vp9_level", (10, 11, 20, 21, 30, 31, 40, 41, 50, 51, 52, 60, 61, 62)
            ),
            max_av1_level_idx=decoder_limit(
                "max_av1_level_idx", (0, 1, 4, 5, 8, 9, 12, 13, 14, 15, 16, 17, 18, 19)
            ),
        )

    @property
    def ws_url(self) -> str:
        scheme = "wss" if self.use_tls else "ws"
        return f"{scheme}://{self.host}:{self.port}/player"


class VibecastPlayer(xbmc.Player):
    def __init__(self, service: VibecastService) -> None:
        super().__init__()
        self._service = service

    def onAVStarted(self) -> None:  # noqa: N802
        self._service.on_av_started()

    def onPlayBackStarted(self) -> None:  # noqa: N802
        # InputStream is not seekable until onAVStarted fires.
        pass

    def onPlayBackPaused(self) -> None:  # noqa: N802
        self._service.on_playback_paused()

    def onPlayBackResumed(self) -> None:  # noqa: N802
        self._service.on_playback_resumed()

    def onPlayBackSeek(self, _time: int, _seek_offset: int) -> None:  # noqa: N802
        self._service.on_playback_seek()

    def onPlayBackSeekChapter(self, _chapter: int) -> None:  # noqa: N802
        self._service.on_playback_seek()

    def onPlayBackStopped(self) -> None:  # noqa: N802
        self._service.on_playback_stopped()

    def onPlayBackEnded(self) -> None:  # noqa: N802
        self._service.on_playback_ended()

    def onPlayBackError(self) -> None:  # noqa: N802
        self._service.on_playback_error()


class VibecastMonitor(xbmc.Monitor):
    def __init__(self, service: VibecastService) -> None:
        super().__init__()
        self._service = service

    def onNotification(self, sender: str, method: str, _data: str) -> None:  # noqa: N802
        if sender != ADDON_ID or method.rsplit(".", 1)[-1] != "open_app_settings":
            return
        self._service.enqueue_open_app_settings()


class VibecastService:
    def __init__(self) -> None:
        self._addon = xbmcaddon.Addon(id=ADDON_ID)
        self._config = ServiceConfig.from_addon(self._addon)
        self._player_id = self._ensure_player_id()
        self._settings_catalog = SettingsCatalog()
        self._settings_dialog: AppSettingsDialog | None = None
        self._monitor = VibecastMonitor(self)
        self._player = VibecastPlayer(self)

        self._state_lock = threading.RLock()
        self._ws_lock = threading.Lock()
        self._stop_event = threading.Event()

        self._ws: websocket.WebSocketApp | None = None
        self._ws_connected = False
        self._ws_thread: threading.Thread | None = None
        self._last_ws_error: str | None = None
        self._connection_state = CONNECTION_STATE_STARTING

        self._replacing_music = False
        self._music_queue = None
        self._music_paths: list[str] = []
        self._queued_token: int | None = None
        self._advancing = False
        self._active_session_id: str | None = None
        self._active_media: dict[str, Any] | None = None
        self._stream_queue: deque[dict[str, Any]] = deque()
        self._command_queue: queue.Queue[dict[str, Any]] = queue.Queue()

        self._state_hint = PLAYER_STATE_IDLE
        self._av_started = False
        self._is_paused = False
        self._pending_seek = 0.0
        self._autoplay_enabled = True

        self._expected_stop_session_id: str | None = None
        self._expected_stop_reason: str | None = None
        self._expected_stop_load: int | None = None

        self._last_state_key: tuple[Any, ...] | None = None
        self._last_known_time = 0.0
        self._last_known_duration: float | None = None
        self._next_state_report_at = 0.0

        self._deferred_seek_session_id: str | None = None
        self._deferred_seek_position: float | None = None
        self._deferred_seek_apply_at: float | None = None
        self._deferred_seek_report_at: float | None = None

    def run(self) -> None:
        log(
            f"starting ({ADDON_NAME}) ws={self._config.ws_url} "
            f"reconnect={self._config.reconnect_seconds:.1f}s"
        )
        self._start_ws_thread()

        while not self._monitor.waitForAbort(COMMAND_TICK_SECONDS):
            self._tick()

        self.stop()

    def stop(self) -> None:
        self._stop_event.set()
        self._release_playlist()
        if self._settings_dialog is not None:
            self._settings_dialog.close()
        self._close_websocket()
        ws_thread = self._ws_thread
        if ws_thread is not None and ws_thread.is_alive():
            ws_thread.join(timeout=5.0)
        log("stopped")

    def _start_ws_thread(self) -> None:
        self._ws_thread = threading.Thread(
            target=self._ws_loop,
            name="vibecast-ws",
            daemon=True,
        )
        self._ws_thread.start()

    def _ws_loop(self) -> None:
        while not self._stop_event.is_set():
            ws = websocket.WebSocketApp(
                self._config.ws_url,
                on_open=self._on_ws_open,
                on_message=self._on_ws_message,
                on_error=self._on_ws_error,
                on_close=self._on_ws_close,
            )

            with self._ws_lock:
                self._ws = ws

            try:
                ws.run_forever(
                    ping_interval=self._config.ping_interval,
                    ping_timeout=self._config.ping_timeout,
                    ping_payload="vibecast",
                )
            except (OSError, websocket.WebSocketException) as exc:
                log(f"websocket loop failed: {exc}", xbmc.LOGWARNING)
            finally:
                with self._ws_lock:
                    if self._ws is ws:
                        self._ws = None
                        self._ws_connected = False

            if self._stop_event.wait(self._config.reconnect_seconds):
                break

    def _ensure_player_id(self) -> str:
        """Load a stable player id from the add-on profile, creating one once."""
        profile = xbmcvfs.translatePath(self._addon.getAddonInfo("profile"))
        try:
            os.makedirs(profile, exist_ok=True)
        except OSError:
            pass
        path = os.path.join(profile, "player_id")
        try:
            with open(path, "r", encoding="utf-8") as handle:
                existing = handle.read().strip()
            if existing:
                return existing
        except OSError:
            pass
        new_id = str(uuid.uuid4())
        try:
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(new_id)
        except OSError:
            log("could not persist player id", xbmc.LOGWARNING)
        return new_id

    def _build_register_frame(self) -> dict[str, Any]:
        cfg = self._config
        capabilities: dict[str, Any] = {
            "platform": cfg.platform,
            "drm": [
                {
                    "system": "com.widevine.alpha",
                    "securityLevel": cfg.widevine_level,
                },
                {"system": "org.w3.clearkey"},
            ],
            "videoCodecs": cfg.video_codecs,
            "audioCodecs": cfg.audio_codecs,
            "maxResolution": {"width": cfg.max_width, "height": cfg.max_height},
            "hdrFormats": ["hdr10"] if cfg.hdr_enabled else [],
            "frameRates": [24, 25, 30, 50, 60],
            "subtitleFormats": ["ttml", "vtt"],
            "trackControl": True,
            "gaplessAudio": True,
        }
        if cfg.max_avc_level_idc is not None and "h264" in cfg.video_codecs:
            capabilities["maxAvcLevelIdc"] = cfg.max_avc_level_idc
        if cfg.max_hevc_level_idc is not None and "hevc" in cfg.video_codecs:
            capabilities["maxHevcLevelIdc"] = cfg.max_hevc_level_idc
        if cfg.max_vp9_level is not None and "vp9" in cfg.video_codecs:
            capabilities["maxVp9Level"] = cfg.max_vp9_level
        if cfg.max_av1_level_idx is not None and "av1" in cfg.video_codecs:
            capabilities["maxAv1LevelIdx"] = cfg.max_av1_level_idx
        if cfg.hdcp_level:
            capabilities["hdcpLevel"] = cfg.hdcp_level
        return registration_message(
            self._player_id,
            cfg.player_name or "Kodi",
            capabilities,
        )

    def _on_ws_open(self, ws: websocket.WebSocketApp) -> None:
        # The first frame must be the registration announcing this player's
        # identity + capabilities, before any state report. The server drops any
        # socket whose first frame isn't a valid `register`, so a failed send
        # means the connection is unusable: close it and let the loop reconnect
        # rather than marking it connected and sending reports into the void.
        try:
            ws.send(json.dumps(self._build_register_frame(), separators=(",", ":")))
        except (OSError, websocket.WebSocketException) as exc:
            log(f"failed to send register frame: {exc}", xbmc.LOGWARNING)
            with self._ws_lock:
                self._last_ws_error = str(exc)
            ws.close()
            return
        with self._ws_lock:
            self._ws_connected = True
            self._last_ws_error = None
        self._enqueue_internal_event("ws_open")
        if self._config.debug_logging:
            log(
                f"websocket connected; registered as "
                f"{self._config.player_name or 'Kodi'} ({self._player_id})",
                xbmc.LOGDEBUG,
            )

    def _on_ws_message(self, _ws: websocket.WebSocketApp, message: Any) -> None:
        if not isinstance(message, str):
            return

        try:
            server_message = decode_server_message(message)
        except ProtocolError:
            log("ignoring malformed websocket payload", xbmc.LOGWARNING)
            return

        self._command_queue.put(server_message.payload)

    def _on_ws_error(self, _ws: websocket.WebSocketApp, error: Any) -> None:
        error_text = str(error)
        with self._ws_lock:
            self._last_ws_error = error_text
        self._enqueue_internal_event("ws_error", error=error_text)
        log(f"websocket error: {error_text}", xbmc.LOGWARNING)

    def _on_ws_close(
        self,
        _ws: websocket.WebSocketApp,
        status_code: Any,
        close_message: Any,
    ) -> None:
        with self._ws_lock:
            self._ws_connected = False
        if self._stop_event.is_set():
            return
        self._enqueue_internal_event(
            "ws_close",
            statusCode=status_code,
            closeMessage=close_message,
        )
        if self._config.debug_logging:
            log(
                f"websocket closed status={status_code} message={close_message}",
                xbmc.LOGDEBUG,
            )

    def _close_websocket(self) -> None:
        with self._ws_lock:
            ws = self._ws
        if ws is None:
            return
        try:
            ws.close()
        except (OSError, RuntimeError):
            return

    def _enqueue_internal_event(self, event: str, **data: Any) -> None:
        payload: dict[str, Any] = {
            "type": INTERNAL_EVENT_TYPE,
            "event": event,
        }
        payload.update(data)
        self._command_queue.put(payload)

    def enqueue_open_app_settings(self) -> None:
        self._enqueue_internal_event("open_app_settings")

    def _handle_command(self, payload: dict[str, Any]) -> None:
        command_type = _coerce_str(payload.get("type"))
        if command_type is None:
            return

        if command_type == INTERNAL_EVENT_TYPE:
            self._handle_internal_event(payload)
            return

        if command_type == SETTINGS_SNAPSHOT:
            self._handle_settings_snapshot(payload)
            return
        if command_type == SETTINGS_UPDATE_RESULT:
            self._handle_settings_update_result(payload)
            return

        if self._config.debug_logging:
            log(f"command: {command_type}", xbmc.LOGDEBUG)

        if command_type == "preload":
            self._handle_preload(payload)
            return
        if command_type not in PLAYBACK_MESSAGE_TYPES:
            return
        if command_type == "load":
            self._handle_load(payload)
            return
        if command_type == "metadata":
            self._handle_metadata(payload)
            return
        if command_type in ("tracks", "rate"):
            with self._state_lock:
                media = self._active_media
                if media is None or payload.get("sessionId") != self._active_session_id:
                    return
                key = "activeTrackIds" if command_type == "tracks" else "playbackRate"
                media[key] = payload[key]
                if command_type == "tracks" and payload.get("addedTracks"):
                    media.setdefault("tracks", []).extend(payload["addedTracks"])
                if not self._av_started:
                    return
            self._apply_controls(media, command_type)
            return
        if command_type == "play":
            self._handle_play(payload)
            return
        if command_type == "pause":
            self._handle_pause(payload)
            return
        if command_type == "seek":
            self._handle_seek(payload)
            return
        if command_type == "stop":
            self._handle_stop(payload)
            return
        if command_type == "volume":
            self._handle_volume(payload)

    def _handle_internal_event(self, payload: dict[str, Any]) -> None:
        event_name = _coerce_str(payload.get("event"))
        if event_name is None:
            return

        if event_name == "ws_open":
            self._handle_ws_open_event()
            return
        if event_name == "ws_close":
            status_code = payload.get("statusCode")
            close_message = payload.get("closeMessage")
            self._handle_ws_close_event(status_code, close_message)
            return
        if event_name == "open_app_settings":
            self._open_app_settings()
            return
        if event_name == "ws_error" and self._config.debug_logging:
            error_text = _coerce_str(payload.get("error"))
            if error_text is not None:
                log(f"websocket transient error: {error_text}", xbmc.LOGDEBUG)

    def _handle_ws_open_event(self) -> None:
        if self._connection_state == CONNECTION_STATE_CONNECTED:
            return

        self._connection_state = CONNECTION_STATE_CONNECTED
        self._settings_catalog.set_connected(False)
        self._refresh_settings_dialog()
        endpoint = f"{self._config.host}:{self._config.port}"
        log(f"connected to vibecast player endpoint {endpoint}")
        self._notify(
            f"Connected to vibecast ({endpoint})",
            xbmcgui.NOTIFICATION_INFO,
        )

    def _handle_ws_close_event(self, status_code: Any, close_message: Any) -> None:
        endpoint = f"{self._config.host}:{self._config.port}"
        self._settings_catalog.set_connected(False)
        self._refresh_settings_dialog()
        last_error: str | None
        with self._ws_lock:
            last_error = self._last_ws_error
            self._last_ws_error = None

        details = f" status={status_code} message={close_message}"
        if last_error:
            details = f"{details} error={last_error}"

        if self._connection_state == CONNECTION_STATE_CONNECTED:
            self._connection_state = CONNECTION_STATE_DISCONNECTED
            log(
                f"disconnected from vibecast player endpoint {endpoint}; retrying.{details}",
                xbmc.LOGWARNING,
            )
            self._notify(
                f"Disconnected from vibecast ({endpoint}); retrying.",
                xbmcgui.NOTIFICATION_WARNING,
            )
            return

        if self._connection_state == CONNECTION_STATE_STARTING:
            self._connection_state = CONNECTION_STATE_WAITING
            log(
                f"unable to connect to vibecast player endpoint {endpoint} yet; retrying.{details}",
                xbmc.LOGWARNING,
            )
            self._notify(
                f"Could not connect to vibecast yet ({endpoint}).",
                xbmcgui.NOTIFICATION_WARNING,
            )

    def _handle_settings_snapshot(self, payload: dict[str, Any]) -> None:
        try:
            self._settings_catalog.replace_snapshot(payload)
        except ProtocolError as exc:
            log(f"ignoring invalid settings snapshot: {exc}", xbmc.LOGWARNING)
            return
        self._refresh_settings_dialog()

    def _handle_settings_update_result(self, payload: dict[str, Any]) -> None:
        try:
            status = self._settings_catalog.apply_update_result(payload)
        except ProtocolError as exc:
            log(f"ignoring invalid settings update result: {exc}", xbmc.LOGWARNING)
            return
        self._refresh_settings_dialog()
        if self._config.debug_logging:
            log(f"settings update result: {status}", xbmc.LOGDEBUG)
        self._notify(f"App settings update: {status}", xbmcgui.NOTIFICATION_INFO)

    def _open_app_settings(self) -> None:
        if self._settings_dialog is None:
            addon_path = self._addon.getAddonInfo("path")
            dialog = AppSettingsDialog(
                "AppSettings.xml",
                addon_path,
                "Default",
                "1080i",
            )
            dialog.bind(self._settings_catalog, self._submit_settings_change)
            self._settings_dialog = dialog

        self._settings_dialog.show()
        self._settings_dialog.refresh()

    def _refresh_settings_dialog(self) -> None:
        if self._settings_dialog is not None:
            self._settings_dialog.refresh()

    def _submit_settings_change(
        self,
        app_key: str,
        setting_key: str,
        value: Any,
    ) -> None:
        try:
            payload = self._settings_catalog.begin_update(
                str(uuid.uuid4()),
                app_key,
                setting_key,
                value,
            )
        except ProtocolError as exc:
            log(f"settings update rejected locally: {exc}", xbmc.LOGWARNING)
            return

        if not self._send_payload(payload):
            self._settings_catalog.set_connected(False)
        self._refresh_settings_dialog()

    def _notify(self, message: str, icon: int) -> None:
        if not self._config.show_notifications:
            return
        xbmcgui.Dialog().notification(
            ADDON_NAME,
            message,
            icon,
            4000,
            sound=False,
        )

    def _owns_playlist(self) -> bool:
        # Kodi's music playlist is global. Never clear a queue changed by the user.
        playlist = self._music_queue
        if playlist is None or playlist.size() != len(self._music_paths):
            return False
        try:
            return all(playlist[i].getPath() == path for i, path in enumerate(self._music_paths))
        except (IndexError, RuntimeError):
            return False

    def _release_playlist(self) -> None:
        if self._owns_playlist():
            self._music_queue.clear()
        self._music_queue = None
        self._music_paths = []
        self._queued_token = None
        self._advancing = False

    def _handle_preload(self, payload: dict[str, Any]) -> None:
        if payload.get("sessionId") != self._active_session_id or not self._owns_playlist():
            return
        token = payload.get("preloadId")
        if type(token) is not int or token <= 0:
            return
        media = payload.get("media")
        if media is None:
            if self._queued_token == token and not self._advancing:
                self._music_queue.remove(self._music_paths.pop())
                self._queued_token = None
            return
        if self._queued_token is not None or not isinstance(media, dict):
            return
        if not media.get("gapless") or not (self._active_media or {}).get("gapless"):
            return
        # PAPlayer only prepares a slave stream five seconds before EOF.
        # Shorter files can overlap and lose samples when opened at drain time.
        if (self._safe_player_duration() or 0) <= 5:
            return
        streams = media.get("streams")
        if not isinstance(streams, list) or not streams or not isinstance(streams[0], dict):
            return
        stream = streams[0]
        url = _coerce_str(stream.get("url"))
        mime = _coerce_str(stream.get("contentType"))
        if not url or not mime:
            return
        path = self._rewrite_if_loopback(url)
        if path in self._music_paths:
            return
        listing = xbmcgui.ListItem(path=path, offscreen=True)
        listing.setMimeType(mime)
        listing.setContentLookup(False)
        if media.get("title"):
            listing.getMusicInfoTag().setTitle(media["title"])
        self._queued_token = token
        self._music_paths.append(path)
        self._music_queue.add(path, listing)

    def _handle_load(self, payload: dict[str, Any]) -> None:
        session_id = _coerce_str(payload.get("sessionId"))
        if session_id is None:
            return

        media = payload.get("media")
        if not isinstance(media, dict):
            self._report_error(
                session_id, "PLAYBACK_INVALID_LOAD", "Missing media object."
            )
            return

        raw_streams = media.get("streams")
        if not isinstance(raw_streams, list):
            self._report_error(
                session_id, "PLAYBACK_INVALID_LOAD", "Missing streams list."
            )
            return

        stream_queue = deque(
            stream for stream in raw_streams if isinstance(stream, dict)
        )
        if not stream_queue:
            self._report_error(
                session_id, "PLAYBACK_INVALID_LOAD", "No valid stream entries."
            )
            return

        promoted = (self._advancing and self._queued_token is not None
                    and self._queued_token == media.get("preloadId")
                    and self._active_session_id == session_id and self._player.isPlayingAudio())
        if promoted:
            self._queued_token = None
            self._advancing = False
        else:
            self._replacing_music = self._active_session_id == session_id and self._player.isPlayingAudio()
            self._release_playlist()
        with self._state_lock:
            previous_session_id = self._active_session_id
            if previous_session_id is not None and previous_session_id != session_id:
                self._interrupt_session(previous_session_id)

            self._active_session_id = session_id
            self._active_media = media
            self._av_started = False
            self._metadata_pending = False
            self._stream_queue = stream_queue
            self._state_hint = PLAYER_STATE_BUFFERING
            self._is_paused = False
            self._pending_seek = max(
                _coerce_float(media.get("startTime"), default=0.0) or 0.0, 0.0
            )
            self._autoplay_enabled = media.get("autoplay") is not False
            self._last_state_key = None
            self._last_known_time = self._pending_seek
            self._last_known_duration = _coerce_float(
                media.get("duration"), default=None
            )
            self._clear_deferred_seek_locked()

        if promoted:
            self._stream_queue.popleft()
            self.on_av_started()
            return
        self._report_state(session_id, PLAYER_STATE_BUFFERING, force=True)
        if self._play_next_stream_candidate(session_id):
            return

        self._report_error(
            session_id,
            "PLAYBACK_LOAD_FAILED",
            "No stream candidate could be started.",
        )
        self._report_state(
            session_id,
            PLAYER_STATE_IDLE,
            idle_reason=IDLE_REASON_ERROR,
            force=True,
        )
        self._clear_active_session(session_id)

    def _handle_metadata(self, payload: dict[str, Any]) -> None:
        with self._state_lock:
            if self._active_media is None or payload.get("sessionId") != self._active_session_id:
                return
            for key in ("title", "subtitle", "images"):
                if key in payload:
                    self._active_media[key] = payload[key]
            self._metadata_pending = True
        self._refresh_metadata()

    def _refresh_metadata(self) -> None:
        with self._state_lock:
            if not self._metadata_pending or not self._av_started or self._active_media is None:
                return
            self._metadata_pending = False
            media = self._active_media.copy()

        # Older Kodi versions lack getPlayingItem. Keep metadata for stream retries.
        if not hasattr(self._player, "getPlayingItem"):
            return
        try:
            item = self._player.getPlayingItem()
            self._populate_metadata(item, media)
            self._player.updateInfoTag(item)
        except RuntimeError:
            # Playback can end between receiving metadata and updating the item.
            return

    def _handle_play(self, payload: dict[str, Any]) -> None:
        session_id = _coerce_str(payload.get("sessionId"))
        if not self._is_active_session(session_id):
            return

        with self._state_lock:
            self._state_hint = PLAYER_STATE_PLAYING
            should_toggle = self._is_paused and self._player.isPlaying()
            self._is_paused = False

        if should_toggle:
            self._player.pause()
        self._report_current_state(force=True)

    def _handle_pause(self, payload: dict[str, Any]) -> None:
        session_id = _coerce_str(payload.get("sessionId"))
        if not self._is_active_session(session_id):
            return

        with self._state_lock:
            self._state_hint = PLAYER_STATE_PAUSED
            should_toggle = (not self._is_paused) and self._player.isPlaying()
            self._is_paused = True

        if should_toggle:
            self._player.pause()
        self._report_current_state(force=True)

    def _handle_seek(self, payload: dict[str, Any]) -> None:
        session_id = _coerce_str(payload.get("sessionId"))
        if not self._is_active_session(session_id):
            return
        if session_id is None:
            return

        position = _coerce_float(payload.get("position"), default=0.0)
        if position is None:
            position = 0.0
        if position < 0:
            position = 0.0

        now = time.monotonic()
        with self._state_lock:
            self._pending_seek = position
            self._last_known_time = position
            self._state_hint = PLAYER_STATE_BUFFERING
            self._deferred_seek_session_id = session_id
            self._deferred_seek_position = position
            self._deferred_seek_apply_at = now + SEEK_COMMAND_DEBOUNCE_SECONDS
            self._deferred_seek_report_at = now + SEEK_SETTLE_REPORT_SECONDS

        # Report position immediately so the sender UI tracks the drag.
        # The actual Kodi seekTime() is deferred until the drag settles.
        self._report_state(session_id, PLAYER_STATE_BUFFERING, force=True)

    def _handle_stop(self, payload: dict[str, Any]) -> None:
        session_id = _coerce_str(payload.get("sessionId"))
        if not self._is_active_session(session_id):
            return
        if session_id is None:
            return

        with self._state_lock:
            self._expected_stop_load = (self._active_media or {}).get("loadId")
            self._expected_stop_session_id = session_id
            self._expected_stop_reason = IDLE_REASON_CANCELLED
            self._clear_deferred_seek_locked()

        if self._player.isPlaying():
            self._player.stop()
            return

        self._report_state(
            session_id,
            PLAYER_STATE_IDLE,
            idle_reason=IDLE_REASON_CANCELLED,
            force=True,
        )
        self._clear_active_session(session_id)

    def _handle_volume(self, payload: dict[str, Any]) -> None:
        session_id = _coerce_str(payload.get("sessionId"))
        if not self._is_active_session(session_id):
            return

        level = _coerce_float(payload.get("level"), default=None)
        if level is not None:
            if level < 0:
                level = 0.0
            if level > 1:
                level = 1.0
            volume_percent = int(round(level * 100))
            self._execute_json_rpc("Application.SetVolume", {"volume": volume_percent})

        muted = payload.get("muted")
        if isinstance(muted, bool):
            self._execute_json_rpc("Application.SetMute", {"mute": muted})

    def _play_next_stream_candidate(self, session_id: str) -> bool:
        while True:
            with self._state_lock:
                if not self._is_active_session(session_id):
                    return False
                if not self._stream_queue:
                    return False
                candidate = self._stream_queue.popleft()

            ok, error_message = self._start_stream(session_id, candidate)
            if ok:
                return True

            if self._config.debug_logging:
                log(f"stream candidate rejected: {error_message}", xbmc.LOGDEBUG)

    def _start_stream(
        self, session_id: str, stream: dict[str, Any]
    ) -> tuple[bool, str]:
        stream_url = _coerce_str(stream.get("url"))
        if stream_url is None:
            return False, "missing stream URL"

        stream_url = self._rewrite_if_loopback(stream_url)

        content_type = _coerce_str(stream.get("contentType"))
        protocol, mime_type = self._infer_protocol(stream_url, content_type)

        drm = stream.get("drm")
        if protocol is None and isinstance(drm, dict):
            return False, "DRM requires an adaptive stream"
        if protocol is not None and not self._ensure_inputstream(protocol, drm):
            return False, "inputstream setup failed"

        list_item = xbmcgui.ListItem(path=stream_url, offscreen=True)
        if mime_type:
            list_item.setMimeType(mime_type)
            list_item.setContentLookup(False)
        if protocol is not None:
            list_item.setProperty("inputstream", "inputstream.adaptive")

        with self._state_lock:
            media = self._active_media

        if media and media.get("gapless"):
            if media.get("title"):
                list_item.getMusicInfoTag().setTitle(media["title"])
        else:
            self._populate_metadata(list_item, media)

        # Headers the stream's CDN requires (e.g. a User-Agent its token is
        # bound to). Kodi 21+ splits manifest and segment headers.
        request_headers = stream_request_headers(stream)
        if request_headers and protocol is not None:
            list_item.setProperty("inputstream.adaptive.manifest_headers", request_headers)
            list_item.setProperty("inputstream.adaptive.stream_headers", request_headers)

        if isinstance(drm, dict):
            success, reason = self._configure_drm(list_item, drm)
            if not success:
                return False, reason

        if self._config.debug_logging:
            log(
                f"starting playback protocol={protocol} session={session_id}",
                xbmc.LOGDEBUG,
            )

        if media and media.get("gapless"):
            queue = xbmc.PlayList(xbmc.PLAYLIST_MUSIC)
            if queue.size() == 0:
                self._music_queue = queue
                self._music_paths = [stream_url]
                queue.add(stream_url, list_item)
                self._player.play(queue)
                return True, ""
        self._player.play(item=stream_url, listitem=list_item)
        return True, ""

    def _ensure_inputstream(self, protocol: str, drm: Any) -> bool:
        try:
            from inputstreamhelper import (
                Helper,  # pylint: disable=import-outside-toplevel
            )
        except ImportError:
            log("inputstreamhelper import failed", xbmc.LOGERROR)
            return False

        drm_argument: str | None = None
        if isinstance(drm, dict):
            drm_system = _coerce_str(drm.get("system"))
            if drm_system == "com.widevine.alpha":
                drm_argument = "com.widevine.alpha"

        helper = (
            Helper(protocol, drm=drm_argument) if drm_argument else Helper(protocol)
        )
        return bool(helper.check_inputstream())

    def _configure_drm(
        self, list_item: xbmcgui.ListItem, drm: dict[str, Any]
    ) -> tuple[bool, str]:
        drm_system = _coerce_str(drm.get("system"))
        if drm_system is None:
            return False, "missing DRM system"

        license_url = _coerce_str(drm.get("licenseUrl"))
        if license_url is None:
            return False, "missing DRM license URL"

        license_url = self._rewrite_if_loopback(license_url)

        headers_value = ""
        raw_headers = drm.get("headers")
        if isinstance(raw_headers, dict):
            clean_headers = {
                str(key): str(value)
                for key, value in raw_headers.items()
                if _coerce_str(key) is not None and _coerce_str(value) is not None
            }
            if clean_headers:
                headers_value = urlencode(clean_headers)

        # Kodi 21+ handles Widevine request formatting more reliably via
        # drm_legacy than the older license_key placeholder path.
        drm_legacy_parts = [drm_system, license_url]
        if headers_value:
            drm_legacy_parts.append(headers_value)
        list_item.setProperty(
            "inputstream.adaptive.drm_legacy",
            "|".join(drm_legacy_parts),
        )
        return True, ""

    def _populate_metadata(
        self,
        list_item: xbmcgui.ListItem,
        media: dict[str, Any] | None,
    ) -> None:
        if media is None:
            return

        title = _coerce_str(media.get("title"))
        subtitle = _coerce_str(media.get("subtitle"))

        if title is not None or subtitle is not None:
            tag = list_item.getVideoInfoTag()
            if title is not None:
                tag.setTitle(title)
            if subtitle is not None:
                tag.setPlot(subtitle)

        images = media.get("images")
        if not isinstance(images, list):
            return

        for image in images:
            if not isinstance(image, dict):
                continue
            image_url = _coerce_str(image.get("url"))
            if image_url is None:
                continue
            list_item.setArt(
                {
                    "thumb": image_url,
                    "icon": image_url,
                    "fanart": image_url,
                }
            )
            return

    def _infer_protocol(
        self, stream_url: str, content_type: str | None
    ) -> tuple[str | None, str | None]:
        lowered_type = (content_type or "").lower()
        lowered_url = urlparse(stream_url).path.lower()

        if "mpegurl" in lowered_type or lowered_url.endswith(".m3u8"):
            return "hls", "application/vnd.apple.mpegurl"
        if "ms-sstr" in lowered_type or ".ism" in lowered_url:
            return "ism", "application/vnd.ms-sstr+xml"
        if "dash" in lowered_type or lowered_url.endswith(".mpd"):
            return "mpd", "application/dash+xml"
        return None, content_type

    def _is_active_session(self, session_id: str | None) -> bool:
        if session_id is None:
            return False
        with self._state_lock:
            return session_id == self._active_session_id

    def _interrupt_session(self, previous_session_id: str) -> None:
        self._expected_stop_load = (self._active_media or {}).get("loadId")
        self._expected_stop_session_id = previous_session_id
        self._expected_stop_reason = IDLE_REASON_INTERRUPTED

        if self._player.isPlaying():
            self._player.stop()
        else:
            self._report_state(
                previous_session_id,
                PLAYER_STATE_IDLE,
                idle_reason=IDLE_REASON_INTERRUPTED,
                force=True,
            )

    def _clear_active_session(self, session_id: str | None) -> None:
        with self._state_lock:
            if session_id is not None and self._active_session_id != session_id:
                return

            self._release_playlist()
            self._expected_stop_load = None
            self._expected_stop_session_id = self._expected_stop_reason = None
            self._active_session_id = None
            self._active_media = None
            self._stream_queue.clear()
            self._state_hint = PLAYER_STATE_IDLE
            self._is_paused = False
            self._pending_seek = 0.0
            self._autoplay_enabled = True
            self._last_state_key = None
            self._clear_deferred_seek_locked()

    def _report_error(self, session_id: str, code: str, message: str) -> None:
        payload = {
            "type": "error",
            "loadId": (self._active_media or {}).get("loadId"),
            "sessionId": session_id,
            "code": code,
            "message": message,
        }
        self._send_payload(payload)

    def _report_current_state(self, *, force: bool) -> None:
        with self._state_lock:
            session_id = self._active_session_id
            state = self._state_hint
            is_paused = self._is_paused

        if session_id is None:
            return

        if self._av_started and self._player.isPlaying():
            state = PLAYER_STATE_PAUSED if is_paused else PLAYER_STATE_PLAYING
        self._report_state(session_id, state, force=force)

    def _report_state(
        self,
        session_id: str,
        player_state: str,
        *,
        idle_reason: str | None = None,
        force: bool,
    ) -> None:
        current_time, duration = self._player_metrics(player_state)
        rounded_duration: float | str = (
            "none" if duration is None else round(duration, 1)
        )

        state_key = (
            session_id,
            player_state,
            idle_reason,
            round(current_time, 1),
            rounded_duration,
        )

        with self._state_lock:
            # The manifest can advance even with no change in paused player time.
            paused_live = (player_state == PLAYER_STATE_PAUSED
                           and (self._active_media or {}).get("streamType") == "LIVE")
            if not force and not paused_live and state_key == self._last_state_key:
                return
            self._last_state_key = state_key

        payload: dict[str, Any] = {
            "type": "state",
            "loadId": (self._active_media or {}).get("loadId"),
            "sessionId": session_id,
            "playerState": player_state,
            "currentTime": current_time,
            "windowRelative": True,
        }
        if (self._active_media or {}).get("tempoSupported"):
            payload["playbackRateRange"] = [80, 150]
        if duration is not None:
            payload["duration"] = duration
        if idle_reason is not None:
            payload["idleReason"] = idle_reason

        self._send_payload(payload)

    def _player_metrics(self, player_state: str) -> tuple[float, float | None]:
        # Kodi may still expose the previous file while its replacement opens.
        if (player_state == PLAYER_STATE_IDLE or not self._av_started
                or self._deferred_seek_position is not None):
            return self._last_known_time, self._last_known_duration

        if not self._player.isPlaying():
            return self._last_known_time, self._last_known_duration

        current_time = self._safe_player_time()
        if current_time is not None:
            self._last_known_time = current_time

        duration = self._safe_player_duration()
        if duration is not None and duration > 0:
            self._last_known_duration = duration

        return self._last_known_time, self._last_known_duration

    def _safe_player_time(self) -> float | None:
        try:
            return max(self._player.getTime(), 0.0)
        except RuntimeError:
            return None

    def _safe_player_duration(self) -> float | None:
        try:
            duration = self._player.getTotalTime()
        except RuntimeError:
            return None
        if duration <= 0:
            return None
        return duration

    def _send_payload(self, payload: dict[str, Any]) -> bool:
        message = json.dumps(payload, separators=(",", ":"))
        with self._ws_lock:
            ws = self._ws
            connected = self._ws_connected
        if ws is None or not connected:
            return False

        try:
            ws.send(message)
        except (OSError, websocket.WebSocketException):
            return False
        return True

    def _execute_json_rpc(self, method: str, params: dict[str, Any]) -> dict[str, Any]:
        payload = {
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        }
        result = json.loads(xbmc.executeJSONRPC(json.dumps(payload))).get("result")
        return result if isinstance(result, dict) else {}

    def _rewrite_if_loopback(self, url: str) -> str:
        if not self._config.rewrite_loopback_urls:
            return url

        parsed = urlparse(url)
        host = parsed.hostname
        if host is None or host not in LOOPBACK_HOSTS:
            return url

        replacement_host = self._config.host
        if not replacement_host:
            return url

        netloc_host = replacement_host
        if ":" in replacement_host and not replacement_host.startswith("["):
            netloc_host = f"[{replacement_host}]"
        if parsed.port is not None:
            netloc_host = f"{netloc_host}:{parsed.port}"

        rewritten = parsed._replace(netloc=netloc_host)
        return urlunparse(rewritten)

    def _coalesce_seek_commands(
        self, commands: list[dict[str, Any]]
    ) -> list[dict[str, Any]]:
        reduced: list[dict[str, Any]] = []
        for command in commands:
            command_type = _coerce_str(command.get("type"))
            if command_type != "seek":
                reduced.append(command)
                continue

            session_id = _coerce_str(command.get("sessionId"))
            if session_id is None or not reduced:
                reduced.append(command)
                continue

            previous = reduced[-1]
            previous_type = _coerce_str(previous.get("type"))
            previous_session = _coerce_str(previous.get("sessionId"))
            if previous_type == "seek" and previous_session == session_id:
                reduced[-1] = command
                continue

            reduced.append(command)
        return reduced

    def _process_deferred_seek(self) -> None:
        now = time.monotonic()
        with self._state_lock:
            session_id = self._deferred_seek_session_id
            position = self._deferred_seek_position
            apply_at = self._deferred_seek_apply_at

        if session_id is None or position is None or apply_at is None:
            return
        if now < apply_at:
            return
        if not self._is_active_session(session_id):
            with self._state_lock:
                self._clear_deferred_seek_locked()
            return

        if self._player.isPlaying():
            self._player.seekTime(position)

        with self._state_lock:
            self._deferred_seek_position = None
            self._deferred_seek_apply_at = None

    def _flush_settled_seek_report(self) -> None:
        now = time.monotonic()
        with self._state_lock:
            report_at = self._deferred_seek_report_at
            session_id = self._active_session_id
            is_paused = self._is_paused
            state_hint = self._state_hint

        if report_at is None or now < report_at:
            return

        if session_id is None:
            with self._state_lock:
                self._deferred_seek_report_at = None
            return

        report_state = state_hint
        if self._player.isPlaying():
            report_state = PLAYER_STATE_PAUSED if is_paused else PLAYER_STATE_PLAYING

        with self._state_lock:
            self._deferred_seek_report_at = None
        self._report_state(session_id, report_state, force=True)

    def _clear_deferred_seek_locked(self) -> None:
        self._deferred_seek_session_id = None
        self._deferred_seek_position = None
        self._deferred_seek_apply_at = None
        self._deferred_seek_report_at = None

    def _tick(self) -> None:
        queued_commands: list[dict[str, Any]] = []
        while True:
            try:
                queued_commands.append(self._command_queue.get_nowait())
            except queue.Empty:
                break

        for command in self._coalesce_seek_commands(queued_commands):
            self._handle_command(command)

        self._process_deferred_seek()
        self._flush_settled_seek_report()

        with self._ws_lock:
            connected = self._ws_connected
        if not connected:
            return

        with self._state_lock:
            seeking = (
                self._deferred_seek_report_at is not None
                or self._deferred_seek_apply_at is not None
            )
        if seeking:
            return

        now = time.monotonic()
        if now < self._next_state_report_at:
            return
        self._next_state_report_at = now + STATE_REPORT_INTERVAL_SECONDS
        self._report_current_state(force=False)

    def _discover_tracks(self, media: dict[str, Any]) -> None:
        tracks = list(media.get("tracks", []))
        used = {track["trackId"] for track in tracks}
        self._stream_indices: dict[int, int] = {}
        selected = []
        # SetTempo can exist even when the stream or Kodi settings disable
        # tempo control. Probe normal speed on this newly started item.
        result = self._execute_json_rpc("Player.SetTempo", {
            "playerid": 1 if self._player.isPlayingVideo() else 0, "tempo": 1.0,
        })
        media["tempoSupported"] = "tempo" in result
        props = self._execute_json_rpc("Player.GetProperties", {
            "playerid": 1 if self._player.isPlayingVideo() else 0,
            "properties": ["audiostreams", "currentaudiostream", "subtitles",
                           "currentsubtitle", "subtitleenabled"],
        })
        for kind, streams, current in (
            ("AUDIO", "audiostreams", "currentaudiostream"),
            ("TEXT", "subtitles", "currentsubtitle"),
        ):
            for stream in props.get(streams) or []:
                language = stream.get("language") or "und"
                forced = kind == "TEXT" and stream.get("isforced") is True
                track = next((t for t in tracks if t["type"] == kind
                              and not t.get("trackContentId") and t.get("language") == language
                              and ("forced-subtitle" in t.get("roles", [])) == forced
                              and t["trackId"] not in self._stream_indices), None)
                if track is None:
                    # CAF createTrack() allocates positive IDs from the visible list.
                    step = -1 if forced else 1
                    ident = step
                    while ident in used:
                        ident += step
                    used.add(ident)
                    track = {"type": kind, "trackId": ident, "language": language,
                             "name": stream.get("name") or language}
                    if forced:
                        track["roles"] = ["forced-subtitle"]
                    tracks.append(track)
                self._stream_indices[track["trackId"]] = stream["index"]
                if (kind == "AUDIO" or props.get("subtitleenabled")) and (
                    (props.get(current) or {}).get("index") == stream["index"]
                ):
                    selected.append(track["trackId"])
                    if kind == "AUDIO":
                        media["activeAudioId"] = track["trackId"]
        media["tracks"] = tracks
        media.setdefault("activeTrackIds", selected)

    def _apply_controls(self, media: dict[str, Any], command: str | None = None) -> None:
        if command == "rate" and media.get("tempoSupported") and not self._is_paused:
            self._execute_json_rpc("Player.SetTempo", {
                "playerid": 1 if self._player.isPlayingVideo() else 0,
                "tempo": float(media["playbackRate"]),
            })
        if command == "rate" or not media.get("tracks"):
            return
        selected = list(media["activeTrackIds"])
        subtitles = False
        for track in media["tracks"]:
            ident = track["trackId"]
            if ident not in selected:
                continue
            index = self._stream_indices.get(ident)
            if track["type"] == "AUDIO" and index is not None:
                if media.get("activeAudioId") != ident:
                    self._player.setAudioStream(index)
                    media["activeAudioId"] = ident
            elif track["type"] == "TEXT":
                url = track.get("trackContentId", "")
                if index is not None:
                    self._player.setSubtitleStream(index)
                    media.pop("externalSubtitle", None)
                elif urlparse(url).scheme in ("http", "https"):
                    if media.get("externalSubtitle") != ident:
                        self._player.setSubtitles(self._rewrite_if_loopback(url))
                        media["externalSubtitle"] = ident
                else:
                    continue
                subtitles = True
        # A text-only selection leaves the current audio stream playing.
        if "activeAudioId" in media and media["activeAudioId"] not in selected:
            selected.append(media["activeAudioId"])
        if self._player.isPlayingVideo():
            self._player.showSubtitles(subtitles)
        self._send_payload({"type": "tracks", "sessionId": self._active_session_id,
                            "loadId": media["loadId"], "tracks": media["tracks"],
                            "activeTrackIds": selected})

    def on_av_started(self) -> None:
        # PAPlayer can issue AVStarted followed by Ended on a failed open.
        if not self._player.isPlaying():
            return
        self._replacing_music = False
        if (self._queued_token is not None and self._owns_playlist()
                and self._music_queue.getposition() == len(self._music_paths) - 1):
            if not self._advancing:
                self._advancing = True
                self._report_state(self._active_session_id, PLAYER_STATE_IDLE,
                                   idle_reason=IDLE_REASON_FINISHED,force=True)
            return
        with self._state_lock:
            session_id = self._active_session_id
            self._av_started = True
            pending_seek = self._pending_seek
            autoplay_enabled = self._autoplay_enabled
            self._clear_deferred_seek_locked()
            self._pending_seek = 0.0
            self._state_hint = PLAYER_STATE_PLAYING
            self._is_paused = False

        if session_id is None:
            return

        self._refresh_metadata()
        media = self._active_media
        if media and media.get("loadId") is not None:
            self._discover_tracks(media)
            self._apply_controls(media)
        from_start = (media and media.get("streamType") == "LIVE"
                      and media.get("startAtLiveEdge") is False)
        if (pending_seek > 0 or from_start) and self._player.isPlaying():
            self._player.seekTime(pending_seek)

        if not autoplay_enabled and self._player.isPlaying():
            self._player.pause()
            with self._state_lock:
                self._state_hint = PLAYER_STATE_PAUSED
                self._is_paused = True
            self._report_state(session_id, PLAYER_STATE_PAUSED, force=True)
            return

        self._report_state(session_id, PLAYER_STATE_PLAYING, force=True)

    def on_playback_paused(self) -> None:
        with self._state_lock:
            if not self._av_started:
                return
            session_id = self._active_session_id
            self._state_hint = PLAYER_STATE_PAUSED
            self._is_paused = True
        if session_id is not None:
            self._report_state(session_id, PLAYER_STATE_PAUSED, force=True)

    def on_playback_resumed(self) -> None:
        with self._state_lock:
            if not self._av_started:
                return
            session_id = self._active_session_id
            self._state_hint = PLAYER_STATE_PLAYING
            self._is_paused = False
        if session_id is not None:
            if self._active_media and self._active_media.get("tempoSupported"):
                self._apply_controls(self._active_media, "rate")
            self._report_state(session_id, PLAYER_STATE_PLAYING, force=True)

    def on_playback_seek(self) -> None:
        with self._state_lock:
            session_id = self._active_session_id
            self._state_hint = PLAYER_STATE_BUFFERING
            if session_id is not None:
                self._deferred_seek_report_at = (
                    time.monotonic() + SEEK_SETTLE_REPORT_SECONDS
                )

    def on_playback_stopped(self) -> None:
        # Kodi reports the previous playlist stop after accepting its replacement.
        if self._replacing_music and self._expected_stop_session_id is None:
            self._replacing_music = False
            return
        with self._state_lock:
            session_id = self._expected_stop_session_id or self._active_session_id
            idle_reason = self._expected_stop_reason or IDLE_REASON_CANCELLED
            self._expected_stop_session_id = None
            self._expected_stop_reason = None
            previous_load = self._expected_stop_load
            self._expected_stop_load = None
            if previous_load is not None and previous_load != (self._active_media or {}).get("loadId"):
                return

        if session_id is None:
            return

        self._report_state(
            session_id,
            PLAYER_STATE_IDLE,
            idle_reason=idle_reason,
            force=True,
        )
        self._clear_active_session(session_id)

    def on_playback_ended(self) -> None:
        with self._state_lock:
            session_id = self._active_session_id
            started = self._av_started
        if session_id is None:
            return

        self._report_state(
            session_id,
            PLAYER_STATE_IDLE,
            idle_reason=IDLE_REASON_FINISHED if started else IDLE_REASON_ERROR,
            force=True,
        )
        self._clear_active_session(session_id)

    def on_playback_error(self) -> None:
        with self._state_lock:
            session_id = self._active_session_id
        if session_id is None:
            return

        if self._play_next_stream_candidate(session_id):
            self._report_state(session_id, PLAYER_STATE_BUFFERING, force=True)
            return

        self._report_error(
            session_id, "PLAYBACK_ERROR", "Kodi player reported an error."
        )
        self._report_state(
            session_id,
            PLAYER_STATE_IDLE,
            idle_reason=IDLE_REASON_ERROR,
            force=True,
        )
        self._clear_active_session(session_id)


if __name__ == "__main__":
    VibecastService().run()
