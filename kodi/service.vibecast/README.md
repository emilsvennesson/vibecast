# vibecast for Kodi

Cast from [supported apps](../../README.md#supported-apps) to Kodi using
the Cast button on your phone. The add-on connects Kodi to a running
vibecast receiver. Kodi plays the stream and reports playback status
back to the sender through vibecast.

## Install

You need Kodi 21.3 or later and a vibecast receiver running on the same
device or another machine on your network. Follow the setup guide for
[Linux or macOS](../../README.md#linux-and-macos) or
[Android TV](../../README.md#android-tv).

1. From the repository root, package the add-on.

   ```sh
   cd kodi
   zip -r service.vibecast.zip service.vibecast
   ```

2. Copy `service.vibecast.zip` to a location Kodi can access.
3. In Kodi, open **Add-ons → Install from zip file** and select the ZIP.
   The add-on requires `script.module.inputstreamhelper` and
   `script.module.websocket` from the Kodi repository.

## Connect to vibecast

Open the vibecast add-on's **Connection** settings.

| Where vibecast runs | vibecast host | vibecast port |
| --- | --- | --- |
| On the same device as Kodi | `127.0.0.1` | `8010` |
| On another device | Its LAN address, e.g. `192.168.1.20` | `8010` |

If you changed the receiver's player port, enter that port instead.
The host field takes just the hostname or IP address.

Once Kodi connects, open a supported app on your phone, tap the Cast icon
and select **Kodi [vibecast]**. To distinguish multiple Kodi installations,
change **Player → Player name** on each one. For example, entering
`Living Room` gives you **Living Room [vibecast]** in the Cast menu.

## Playback settings

Under **Player**, you can change the platform, maximum resolution, codecs,
HDR support, Widevine security level and HDMI HDCP level that Kodi reports
to vibecast. These settings help vibecast select a compatible stream.

**Maximum H.264 level** and **Maximum HEVC level** are optional. If you know
the decoder limits, choose the levels shown in the device specifications,
for example 4.1 and 5.1. Leave an unknown level at **Unspecified**. Kodi
sends the configured limit only for an enabled codec. Restart the add-on
after changing these settings so it registers the new capabilities.

Open **Player → App settings...** to configure individual streaming apps
for this player. The receiver stores these settings. You can view them
while disconnected and edit them once Kodi reconnects.

## Troubleshooting

**Kodi is missing from the Cast menu**

Open `http://<vibecast-host>:8010/` from the Kodi device to check that the
receiver is reachable. If the browser player loads but Kodi is still missing,
check the add-on's host and port. The add-on connects over WebSocket at
`ws://<vibecast-host>:8010/player`.

**Prime Video fails to start on an older TV**

Kodi cannot read the HDCP level negotiated over HDMI. On Android,
**Auto** assumes HDCP 2.2. If your HDMI connection supports only HDCP 1.4,
set **Player → HDMI HDCP level** to **HDCP 1.4** so Prime Video selects a
compatible stream. UHD playback requires HDCP 2.2.
