import sys
import types
import unittest
from pathlib import Path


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
