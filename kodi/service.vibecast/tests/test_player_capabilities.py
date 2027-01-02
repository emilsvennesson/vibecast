import sys
import threading
import types
import unittest
from pathlib import Path
from unittest.mock import Mock, patch


ADDON_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ADDON_ROOT))

STUBBED_MODULES = ("xbmc", "xbmcaddon", "xbmcgui", "xbmcvfs", "websocket", "settings_ui")
missing = object()
original_modules = {name: sys.modules.get(name, missing) for name in STUBBED_MODULES}

xbmc = types.ModuleType("xbmc")
xbmc.LOGINFO = 1
xbmc.LOGWARNING = 2
xbmc.log_calls = []
xbmc.log = lambda message, level=1: xbmc.log_calls.append((message, level))
xbmc.Player = object
xbmc.Monitor = object
xbmc.getInfoLabel = lambda label: {"System.ScreenWidth": "1920", "System.ScreenHeight": "1080"}.get(label, "")
xbmc.getCondVisibility = lambda condition: condition == "System.Platform.Android"
sys.modules["xbmc"] = xbmc

xbmcaddon = types.ModuleType("xbmcaddon")


class FakeAddon:
    def __init__(self, settings):
        self.settings = settings

    def getSetting(self, key):
        return self.settings.get(key, "")


xbmcaddon.Addon = FakeAddon
sys.modules["xbmcaddon"] = xbmcaddon

xbmcgui = types.ModuleType("xbmcgui")
xbmcgui.NOTIFICATION_INFO = 1
xbmcgui.NOTIFICATION_WARNING = 2
sys.modules["xbmcgui"] = xbmcgui

sys.modules["xbmcvfs"] = types.ModuleType("xbmcvfs")

websocket = types.ModuleType("websocket")
websocket.WebSocketApp = object
websocket.WebSocketException = Exception
sys.modules["websocket"] = websocket

settings_ui = types.ModuleType("settings_ui")
settings_ui.AppSettingsDialog = object
sys.modules["settings_ui"] = settings_ui

from service import ServiceConfig, VibecastService, _resolve_hdcp_level
import service

for module_name, original in original_modules.items():
    if original is missing:
        sys.modules.pop(module_name, None)
    else:
        sys.modules[module_name] = original


def setUpModule():
    # `service` may already be imported by another test file with a minimal
    # xbmc stub bound into its globals; point it at this file's stub (a
    # superset) for the duration of these tests.
    service.xbmc = xbmc
    service.xbmcaddon = xbmcaddon


def config_with(settings):
    return ServiceConfig.from_addon(FakeAddon(settings))


def register_frame_for(config):
    service = VibecastService.__new__(VibecastService)
    service._player_id = "player-1"
    service._config = config
    return service._build_register_frame()


class StreamProtocolTests(unittest.TestCase):
    def test_replacement_does_not_report_previous_audio_before_av_start(self):
        player = VibecastService.__new__(VibecastService)
        player._state_lock = threading.RLock()
        player._active_session_id = "queue"
        player._active_media = {"loadId": 2}
        player._av_started = False
        player._is_paused = False
        player._state_hint = "BUFFERING"
        player._last_known_time = 0
        player._last_known_duration = 60
        player._player = Mock()
        player._player.isPlaying.return_value = True
        player._player.getTime.return_value = 7
        player._player.getTotalTime.return_value = 10
        player._send_payload = Mock()
        player._report_current_state(force=True)
        report = player._send_payload.call_args.args[0]
        self.assertEqual(report["playerState"], "BUFFERING")
        self.assertEqual(report["currentTime"], 0)
        self.assertEqual(report["duration"], 60)

    def test_failed_audio_open_does_not_complete_a_replacement(self):
        player = VibecastService.__new__(VibecastService)
        player._state_lock = threading.RLock()
        player._active_session_id = "queue"
        player._active_media = {"loadId": 2}
        player._av_started = False
        player._queued_token = None
        player._player = Mock()
        player._player.isPlaying.return_value = False
        player._report_state = Mock()
        player._clear_active_session = Mock()
        player.on_playback_paused()
        player.on_playback_resumed()
        player._report_state.assert_not_called()
        player.on_av_started()
        player.on_playback_ended()
        player._report_state.assert_called_once_with("queue", "IDLE", idle_reason="ERROR", force=True)

    def test_late_stop_does_not_clear_new_load_in_same_session(self):
        service = VibecastService.__new__(VibecastService)
        service._state_lock = threading.RLock()
        service._active_session_id = "queue"
        service._active_media = {"loadId": 2}
        service._replacing_music = False
        service._expected_stop_session_id = "queue"
        service._expected_stop_reason = "CANCELLED"
        service._expected_stop_load = 1
        service._report_state = Mock()
        service.on_playback_stopped()
        self.assertEqual(service._active_media["loadId"], 2)
        service._report_state.assert_not_called()
        self.assertIsNone(service._expected_stop_load)

    def test_gapless_cleanup_preserves_playlist_edited_by_user(self):
        service = VibecastService.__new__(VibecastService)
        playlist = unittest.mock.MagicMock()
        playlist.size.return_value = 1
        playlist[0].getPath.return_value = "other"
        service._music_queue = playlist
        service._music_paths = ["ours"]
        service._release_playlist()
        playlist.clear.assert_not_called()
        self.assertIsNone(service._music_queue)

    def test_invalid_preload_cannot_cancel_or_append_music(self):
        service = VibecastService.__new__(VibecastService)
        service._active_session_id = "queue"
        service._active_media = {"gapless": True}
        service._owns_playlist = Mock(return_value=True)
        service._safe_player_duration = Mock(return_value=60)
        service._music_queue = Mock()
        service._music_paths = ["song", "next"]
        service._queued_token = 1
        service._advancing = False
        for fields in ({}, {"preloadId": True}, {"preloadId": 1, "media": {}}):
            service._handle_preload({"sessionId": "queue", **fields})
        self.assertEqual(service._music_paths, ["song", "next"])
        service._music_queue.remove.assert_not_called()
        service._queued_token = None
        for streams in ([], [None], [{}], [{"url": "next"}]):
            service._handle_preload({
                "sessionId": "queue", "preloadId": 2,
                "media": {"gapless": True, "streams": streams},
            })
        service._music_queue.add.assert_not_called()
        self.assertIsNone(service._queued_token)

    def test_only_matching_preload_cancels_the_queued_item(self):
        service = VibecastService.__new__(VibecastService)
        playlist = unittest.mock.MagicMock()
        playlist.size.return_value = 2
        playlist.__getitem__.side_effect = [
            Mock(getPath=lambda path=path: path) for path in ["a", "b", "a", "b"]
        ]
        service._active_session_id = "session"
        service._music_queue = playlist
        service._music_paths = ["a", "b"]
        service._queued_token = 9
        service._advancing = False
        service._handle_preload({"sessionId": "session", "preloadId": 8})
        playlist.remove.assert_not_called()
        service._handle_preload({"sessionId": "session", "preloadId": 9})
        playlist.remove.assert_called_once_with("b")
        self.assertEqual(service._music_paths, ["a"])

    def test_explicit_live_zero_seeks_but_default_joins_live(self):
        for edge in (True, False, None):
            player = VibecastService.__new__(VibecastService)
            player._state_lock = threading.RLock()
            player._active_session_id = "live"
            player._active_media = {"streamType": "LIVE", "startAtLiveEdge": edge}
            player._player = Mock()
            player._queued_token = None
            player._pending_seek = 0
            player._autoplay_enabled = True
            player._report_state = Mock()
            player._refresh_metadata = Mock()
            player.on_av_started()
            if edge is False:
                player._player.seekTime.assert_called_once_with(0)
            else:
                player._player.seekTime.assert_not_called()

    def test_metadata_waits_for_active_item_and_does_not_restart_playback(self):
        player = VibecastService.__new__(VibecastService)
        player._state_lock = threading.RLock()
        player._active_session_id = "session"
        player._active_media = {"streams": [{"url": "https://example.test/movie"}]}
        player._player = Mock()
        player._queued_token = None
        player._av_started = False
        player._pending_seek = 0
        player._autoplay_enabled = True
        player._report_state = Mock()
        player._handle_metadata({"sessionId": "session", "title": "Movie"})
        player._handle_metadata({"sessionId": "other", "title": "Stale"})
        player._player.updateInfoTag.assert_not_called()
        player.on_av_started()
        item = player._player.getPlayingItem.return_value
        item.getVideoInfoTag().setTitle.assert_called_once_with("Movie")
        player._player.updateInfoTag.assert_called_once_with(item)
        player._handle_metadata({"sessionId": "session", "subtitle": "Part II"})
        item.getVideoInfoTag().setPlot.assert_called_once_with("Part II")
        self.assertEqual(len(player._active_media["streams"]), 1)
        player._player.play.assert_not_called()

    def test_window_relative_seek_and_state_use_raw_player_seconds(self):
        player = VibecastService.__new__(VibecastService)
        player._state_lock = threading.RLock()
        player._active_session_id = "session"
        player._active_media = {"streamType": "LIVE"}
        player._av_started = True
        player._player = Mock()
        player._last_known_duration = 60
        player._player.getTime.return_value = 3.5
        player._player.getTotalTime.return_value = 60
        player._send_payload = Mock()
        player._handle_seek({"sessionId": "session", "position": 3})
        self.assertEqual(player._send_payload.call_args.args[0]["currentTime"], 3)
        with patch("service.time.monotonic", return_value=float("inf")):
            player._process_deferred_seek()
        player._player.seekTime.assert_called_once_with(3)
        for _ in range(2):
            player._report_state("session", "PAUSED", force=False)
        self.assertEqual(player._send_payload.call_count, 3)
        state = player._send_payload.call_args.args[0]
        self.assertTrue(state["windowRelative"])
        self.assertEqual(state["currentTime"], 3.5)

    def test_resume_during_seek_debounce_preserves_the_pending_position(self):
        player = VibecastService.__new__(VibecastService)
        player._state_lock = threading.RLock()
        player._active_session_id = "session"
        player._active_media = None
        player._is_paused = True
        player._av_started = True
        player._player = Mock()
        player._report_state = Mock()
        player._report_current_state = Mock()
        player._handle_seek({"sessionId": "session", "position": 15})
        player._handle_play({"sessionId": "session"})
        player.on_playback_resumed()
        with patch("service.time.monotonic", return_value=float("inf")):
            player._process_deferred_seek()
            player._process_deferred_seek()
        player._player.seekTime.assert_called_once_with(15)

    def test_forced_subtitle_is_distinct_from_regular_track_in_same_language(self):
        player = VibecastService.__new__(VibecastService)
        player._player = Mock()
        player._execute_json_rpc = Mock(side_effect=[{}, {
            "subtitles": [{"index": 3, "language": "sv", "isforced": True},
                          {"index": 4, "language": "sv", "isforced": False}],
            "currentsubtitle": {"index": 3}, "subtitleenabled": True,
        }])
        media = {"tracks": [{"type": "TEXT", "language": "sv", "trackId": 7}]}
        player._discover_tracks(media)
        self.assertEqual(len(media["tracks"]), 2)
        regular, forced = media["tracks"]
        self.assertNotIn("roles", regular)
        self.assertLess(forced["trackId"], 0)
        self.assertEqual(forced["roles"], ["forced-subtitle"])
        self.assertEqual(media["activeTrackIds"], [forced["trackId"]])

    def test_track_selection_uses_cast_ids_and_per_item_tempo_support(self):
        service = VibecastService.__new__(VibecastService)
        service._state_lock = threading.RLock()
        service._active_session_id = "session"
        service._av_started = True
        service._is_paused = False
        service._config = config_with({})
        service._player = Mock()
        service._send_payload = Mock()
        service._execute_json_rpc = Mock(side_effect=[
            {"tempo": 1.0},
            {"audiostreams": [{"index": 3, "language": "sv"}, {"index": 4, "language": "en"}],
             "currentaudiostream": {"index": 3}, "subtitles": None},
            {"tempo": 1.25},
        ])
        media = {"loadId": 2, "tracks": [
            {"trackId": 1, "type": "TEXT", "trackContentId": "https://example.test/a.vtt"}
        ]}
        service._active_media = media
        service._discover_tracks(media)
        self.assertEqual(media["activeTrackIds"], [2])
        service._handle_command({"type": "tracks", "sessionId": "other", "activeTrackIds": [1]})
        service._player.setSubtitles.assert_not_called()
        service._handle_command({"type": "tracks", "sessionId": "session", "activeTrackIds": [1]})
        self.assertEqual(service._send_payload.call_args.args[0]["activeTrackIds"], [1, 2])
        service._handle_command({"type": "tracks", "sessionId": "session", "activeTrackIds": [1, 3]})
        service._player.setAudioStream.assert_called_once_with(4)
        service._player.setSubtitles.assert_called_once_with("https://example.test/a.vtt")
        service._player.showSubtitles.assert_called_with(True)
        self.assertEqual(service._send_payload.call_args.args[0]["loadId"], 2)
        service._handle_command({"type": "rate", "sessionId": "session", "playbackRate": 1.25})
        service._execute_json_rpc.assert_called_with("Player.SetTempo", {"playerid": 1, "tempo": 1.25})

    def test_signed_adaptive_urls_and_progressive_files(self):
        player = VibecastService.__new__(VibecastService)
        for path, mime, expected in (
            ("audio.wav", "audio/wav", (None, "audio/wav")),
            ("video.mp4", "video/mp4", (None, "video/mp4")),
            ("m0.relay.mpd?v=2", None, ("mpd", "application/dash+xml")),
            ("m0.m3u8?child=1", None, ("hls", "application/vnd.apple.mpegurl")),
        ):
            with self.subTest(path=path):
                self.assertEqual(player._infer_protocol("https://cdn.example/" + path, mime), expected)


class HdcpResolutionTests(unittest.TestCase):
    def test_auto_reports_2_2_on_android_and_1_4_elsewhere(self):
        self.assertEqual(_resolve_hdcp_level("auto", "android"), "2.2")
        self.assertEqual(_resolve_hdcp_level("", "android"), "2.2")
        self.assertEqual(_resolve_hdcp_level("auto", "linux"), "1.4")

    def test_explicit_values_are_normalized(self):
        self.assertEqual(_resolve_hdcp_level("1.4", "linux"), "1.4")
        self.assertEqual(_resolve_hdcp_level("2.2", "linux"), "2.2")
        self.assertEqual(_resolve_hdcp_level(" V2.2 ", "linux"), "2.2")
        self.assertEqual(_resolve_hdcp_level("2", "linux"), "2.2")

    def test_off_and_unknown_values_are_not_reported(self):
        self.assertIsNone(_resolve_hdcp_level("none", "android"))
        self.assertIsNone(_resolve_hdcp_level("bogus", "android"))

    def test_from_addon_resolves_auto_by_detected_platform(self):
        xbmc.log_calls.clear()
        config = config_with({})
        self.assertEqual(config.platform, "android")
        self.assertEqual(config.hdcp_level, "2.2")
        self.assertEqual(config.widevine_level, "L1")

        config = config_with({"platform": "linux"})
        self.assertEqual(config.hdcp_level, "1.4")
        self.assertEqual(config.widevine_level, "L3")

    def test_from_addon_honors_explicit_hdcp_setting(self):
        config = config_with({"hdcp_level": "none"})
        self.assertIsNone(config.hdcp_level)
        config = config_with({"hdcp_level": "1.4"})
        self.assertEqual(config.hdcp_level, "1.4")


class ResolutionAndCodecTests(unittest.TestCase):
    def test_resolution_auto_follows_the_detected_screen(self):
        config = config_with({})
        self.assertEqual((config.max_width, config.max_height), (1920, 1080))

    def test_resolution_presets_override_detection(self):
        config = config_with({"max_resolution": "2160p"})
        self.assertEqual((config.max_width, config.max_height), (3840, 2160))
        config = config_with({"max_resolution": "720p"})
        self.assertEqual((config.max_width, config.max_height), (1280, 720))

    def test_decoder_levels_are_optional_and_independent_of_resolution(self):
        for settings in ({}, {"max_avc_level_idc": "153", "max_hevc_level_idc": "invalid"}):
            caps = register_frame_for(config_with(settings))["player"]["capabilities"]
            self.assertNotIn("maxAvcLevelIdc", caps)
            self.assertNotIn("maxHevcLevelIdc", caps)
        config = config_with({
            "max_resolution": "2160p", "max_avc_level_idc": "41", "max_hevc_level_idc": "153",
        })
        caps = register_frame_for(config)["player"]["capabilities"]
        self.assertEqual(caps["maxResolution"]["height"], 2160)
        self.assertEqual(caps["maxAvcLevelIdc"], 41)
        self.assertEqual(caps["maxHevcLevelIdc"], 153)

    def test_vp9_and_av1_levels_use_codec_specific_values(self):
        for vp9, av1, expected in [
            ("41", "9", (41, 9)), ("10", "0", (10, 0)),
            ("none", "none", (None, None)), ("42", "41", (None, None)),
        ]:
            config = config_with({
                "video_vp9": "true", "video_av1": "true",
                "max_vp9_level": vp9, "max_av1_level_idx": av1,
            })
            caps = register_frame_for(config)["player"]["capabilities"]
            self.assertEqual((caps.get("maxVp9Level"), caps.get("maxAv1LevelIdx")), expected)
        disabled = config_with({"max_vp9_level": "41", "max_av1_level_idx": "9"})
        caps = register_frame_for(disabled)["player"]["capabilities"]
        self.assertNotIn("maxVp9Level", caps)
        self.assertNotIn("maxAv1LevelIdx", caps)

    def test_disabled_codec_does_not_report_level(self):
        config = config_with({
            "video_hevc": "false", "max_avc_level_idc": "42", "max_hevc_level_idc": "120",
        })
        caps = register_frame_for(config)["player"]["capabilities"]
        self.assertEqual(caps["maxAvcLevelIdc"], 42)
        self.assertNotIn("maxHevcLevelIdc", caps)

    def test_codec_toggles_default_to_the_safe_set(self):
        config = config_with({})
        self.assertEqual(config.video_codecs, ["h264", "hevc"])
        self.assertEqual(config.audio_codecs, ["aac", "ac3", "eac3"])

    def test_optional_media_codecs_are_advertised_on_registration(self):
        config = config_with({
            "video_vp8": "true", "audio_vorbis": "true", "audio_mp3": "true",
            "audio_flac": "true", "audio_heaac": "true", "audio_aac_mpeg2": "true",
        })
        caps = register_frame_for(config)["player"]["capabilities"]
        self.assertEqual(caps["videoCodecs"], ["h264", "hevc", "vp8"])
        self.assertEqual(caps["audioCodecs"], [
            "aac", "ac3", "eac3", "vorbis", "mp3", "flac", "heaac", "aac-mpeg2",
        ])

    def test_codec_toggles_select_and_fall_back(self):
        config = config_with({
            "video_h264": "false", "video_hevc": "false",
            "video_vp9": "true", "video_av1": "true",
            "audio_aac": "false", "audio_ac3": "false",
            "audio_eac3": "false", "audio_opus": "true",
        })
        self.assertEqual(config.video_codecs, ["vp9", "av1"])
        self.assertEqual(config.audio_codecs, ["opus"])

        everything_off = config_with({
            "video_h264": "false", "video_hevc": "false",
            "video_vp9": "false", "video_av1": "false",
            "audio_aac": "false", "audio_ac3": "false",
            "audio_eac3": "false", "audio_opus": "false",
        })
        # All-off falls back to the safest codec rather than registering nothing.
        self.assertEqual(everything_off.video_codecs, ["h264"])
        self.assertEqual(everything_off.audio_codecs, ["aac"])


class RegisterFrameHdcpTests(unittest.TestCase):
    def test_register_frame_carries_hdcp_level(self):
        frame = register_frame_for(config_with({}))
        capabilities = frame["player"]["capabilities"]
        self.assertEqual(capabilities["hdcpLevel"], "2.2")

    def test_register_frame_omits_hdcp_when_not_reported(self):
        frame = register_frame_for(config_with({"hdcp_level": "none"}))
        capabilities = frame["player"]["capabilities"]
        self.assertNotIn("hdcpLevel", capabilities)


if __name__ == "__main__":
    unittest.main()
