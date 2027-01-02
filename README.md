# vibecast

[![CI](https://github.com/emilsvennesson/vibecast/actions/workflows/ci.yml/badge.svg)](https://github.com/emilsvennesson/vibecast/actions/workflows/ci.yml)
[![Release](https://github.com/emilsvennesson/vibecast/actions/workflows/release.yml/badge.svg)](https://github.com/emilsvennesson/vibecast/actions/workflows/release.yml)

vibecast is a native Google Cast receiver written in Rust. It lets you cast
from apps like YouTube and Prime Video to any player that implements the
[vibecast WebSocket protocol](crates/vibecast-player-api/src/protocol.rs).
A Kodi add-on and a browser player are included.

Each connected player appears in the Cast menu as a separate device.
When you select one, vibecast handles the Cast session and uses the player's
reported capabilities to choose a stream. The player handles playback.

```mermaid
flowchart LR
    sender["Sender app<br/>(phone, browser)"]

    subgraph vibecast
        receiver["Cast receiver"]
        apps["Apps"]
        bridge["Player bridge"]
        receiver --> apps --> bridge
    end

    sender -- "mDNS + CastV2" --> receiver
    bridge -- "WebSocket" --> kodi["Kodi"]
    bridge -- "WebSocket" --> browser["Browser"]
    bridge -- "WebSocket" --> other["Other players"]
```

## Supported apps

- YouTube (with optional SponsorBlock)
- Prime Video
- SVT Play
- TV4 Play
- Viaplay
- DAZN
- Default Media Receiver for direct HTTP(S) audio and video

### Default Media Receiver compatibility

The built-in Default Media Receiver accepts a playable HTTP(S) `contentUrl`
or a URL in `contentId`. With web receivers preferred, vibecast downloads the
receiver page and runs it against the embedded Cast framework. Both paths use
the same media session, queue, proxy and player bridge. A missing `contentId`
gets a local ID. A web receiver can also resolve an `entity` deep link.

- Senders can load an item or a queue, play, pause, stop, adjust volume and
  mute, and seek by position or offset with an explicit resume state. Browser
  live streams report their seekable window when Shaka provides one.
- `QUEUE_LOAD` and `LOAD.queueData` accept up to 1,000 items. Senders can
  query, insert, reorder, update, remove, jump, shuffle and repeat. A queue
  keeps its media session ID across item changes. Playback advances at the
  end of the item or its requested playback duration.
- The player reports selectable audio and subtitle tracks. External HTTP(S)
  captions use the receiver's relay without the stream's credentials. The
  browser implements caption colors and font scale. Kodi uses its own styling.
- The browser accepts 0.5× to 2× playback. Kodi advertises 0.8× to 1.5× only
  after the current player accepts tempo control. Older player clients can
  omit these capabilities.

Queue entries must contain media. Cloud queue lookup, gapless preloading,
ad-break control and custom receiver UIs are outside this implementation.
Playback still depends on the selected player's codecs, DRM and the service's
authorization. See the [sender harness](tools/sender/README.md) to reproduce
the built-in, local JavaScript and live receiver tests.

### Experimental web receivers

For an unregistered Cast app ID, vibecast can look up the web receiver and run
its JavaScript with embedded QuickJS. The selected player handles playback and
DRM. Bundled providers take priority by default.

When a receiver appends supported fragmented MP4 tracks through MediaSource,
vibecast serves them as DASH. Apps that provide a manifest URL keep their
original streaming format. See the [runtime limits](docs/cast-compatibility.md#distinguish-two-delivery-paths).

Enable this trial on a trusted network by adding the following to
`~/.vibecast/config.toml` and restarting. Merge keys into existing sections.

```toml
[cast]
dynamic_receivers = true
# Uncomment to run web receivers even for bundled Cast IDs.
# prefer_web_receivers = true
# Optional reporting overrides for all web receivers and players.
# receiver_resolution = [3840, 2160]
# Add hevc-main and/or hevc-main10 to limit HEVC to specific profiles.
# receiver_video_codecs = ["h264", "hevc", "hevc-main", "hevc-main10"]
```

To try a bundled service's web receiver, enable both flags. This applies to
**all eight-digit hexadecimal app IDs**. A failed web launch stays failed.
Bundled settings are preserved, though features implemented by those providers
do not run while the web receiver is selected.

Signed-out YouTube playback works for the public clip in the
[sender tests](tools/sender/README.md#live-receivers-without-bundled-providers).
The TV web app chooses a combined audio and video stream. Available quality
can differ from the bundled provider, and its SponsorBlock integration is
available only with the bundled provider.

By default the web receiver sees the selected player's resolution and codecs.
Use `[1920, 1080]` for an HD comparison. Overrides affect capability queries
and can cause a service to select media the player cannot decode. They do not
guarantee a particular bitrate. Set `model`, `manufacturer` and `locale` in
`[device]`, `user_agent` and `build_revision` in `[cast]`, and display, input
and hi-res audio flags in `[cast.device_capabilities]`. The same section
accepts optional booleans `audio_assistant`, `bluetooth_supported` and
`cast_lite_only`. Omit unknown values so they stay absent from both the
capability header and receiver JavaScript. An explicit `false` reports
that the capability is unavailable.

The receiver reports `is_cbcs_supported = true` automatically for compatible
CBCS player profiles. Set this boolean in `[cast.device_capabilities]` to
override the reported value. This does not change player DRM support.

For Android builds, use `./gradlew :app:assembleDebug -PdynamicReceivers=true`
from `android/`. The build flag controls execution. Opted-in builds read the
Cast profile and preference from `config.toml` in the app's private files
directory. The app setting controls the model.

This runs downloaded code in the receiver process with access to LAN resources.
The runtime limits memory, time and host APIs, but a worker thread cannot contain
a native crash. Leave it disabled on untrusted networks. Only a subset of the
Cast Application Framework works. Custom interfaces, browser-specific APIs and
service-specific authentication may require an explicit provider.

See the [sender harness](tools/sender/README.md) for reproducible playback tests,
the compatibility matrix and provider generation.

## Install

You need [device certificates](#certificates) from a real Cast device.
They are not included with vibecast.

### Linux and macOS

Download a [release](https://github.com/emilsvennesson/vibecast/releases/latest)
for Linux (x86_64 or ARM64) or macOS (Apple Silicon), or use Homebrew.

```sh
brew install emilsvennesson/vibecast/vibecast
vibecast
```

If you start `vibecast` in a terminal without certificates, it shows a
setup link and an eight-digit code. Open the link on the same computer,
enter the code and select `certs.json`. The receiver starts automatically.
To replace certificates, stop the receiver and run `vibecast --setup`.

To run from source, use `cargo run -p vibecast-cli --release`.

### Docker

Use host networking for mDNS discovery and mount the directory
containing `certs.json`.

```sh
docker run --rm --network host \
  -v "$HOME/.vibecast:/data" \
  ghcr.io/emilsvennesson/vibecast:latest --data-dir /data
```

### Android TV

1. Install the APK from [Releases](https://github.com/emilsvennesson/vibecast/releases/latest)
   on Android TV 8.0 or later (ARM64 or x86_64).
2. Open vibecast. Scan the QR code or open the link on a device on the same
   network.
3. Enter the code shown on the TV if prompted, then upload `certs.json`.

Use a trusted network. The upload uses unencrypted HTTP.

## Connect a player

Start vibecast, then connect a player on the same network.

- **Kodi 21.3+** — Install the [Kodi add-on](kodi/service.vibecast/README.md)
  to play streams in Kodi with Widevine support through inputstream.adaptive.
- **Browser** — Open `http://<host>:8010/` for the built-in Shaka Player.
  It's intended for development and testing.
- **Your own player** — Connect to `ws://<host>:8010/player`, register the
  player's name and capabilities, then handle playback commands and report
  state changes. See the [protocol](crates/vibecast-player-api/src/protocol.rs)
  and [browser implementation](crates/vibecast-bridge/assets/player.js).
  Players can also [report input visibility and standby](docs/cast-compatibility.md#display-state).

Open a supported app on your phone, tap the Cast icon and select the player.
It appears in the list only while connected to vibecast.

## Configuration

vibecast reads optional settings from `~/.vibecast/config.toml`.

```toml
[device]
model = "Chromecast"

[network]
player_port = 8010
```

Command-line flags override the config file: `--data-dir`, `--certs`,
`--model`, `--bind-host`, `--player-port`, `--log-level`.

## Certificates

Cast senders verify the receiver's identity using a certificate chain rooted
in Google's Cast CA and a signed authentication response. On Linux and macOS
you can skip browser setup by placing the file at `~/.vibecast/certs.json`
or passing its path with `--certs`.

<details>
<summary>certs.json format</summary>

```jsonc
{
  "cpu": "-----BEGIN CERTIFICATE-----…",   // device certificate (PEM)
  "ica": "-----BEGIN CERTIFICATE-----…",   // intermediate CA chain (PEM)
  "crl": "…",                              // optional, base64
  "certs": [
    {
      "pu": "-----BEGIN CERTIFICATE-----…", // peer (TLS) certificate (PEM)
      "pr": "-----BEGIN PRIVATE KEY-----…", // its private key (PEM)
      "sig_sha1": "…",                      // pre-computed auth signature, base64
      "sig_sha256": "…"                     // pre-computed auth signature, base64
    }
  ]
}
```

</details>

Each peer certificate is only valid for a limited time. You can list several
entries under `certs`, and vibecast uses whichever one is currently valid,
switching automatically when it expires. When no entry is valid, senders will
reject the device.

## Cast receiver API

Use the [Cast receiver API](cast/README.md) to receive Cast messages in your
own Rust or Python application without running the full vibecast server.
For example, you can let a phone control a presentation or route Cast
playback commands directly to your media player.

The library handles discovery, authentication and sessions. Your application
chooses which Cast app IDs to accept and how to respond to messages.

## Acknowledgments

- [go-cast](https://github.com/tristanpenman/go-cast) by Tristan Penman.
  vibecast started off as a fork of go-cast and used it as a reference for
  the CastV2 protocol and Cast device authentication.

## License

Copyright © 2026–2027 Nils Emil Svensson.

Vibecast is free software under the [GNU Affero General Public License,
version 3 only](LICENSE) (`AGPL-3.0-only`). It comes without warranty.
If you modify Vibecast and let users interact with it over a network,
offer those users the corresponding source for your running version
as described in section 13.

See [NOTICE](NOTICE) for historical licensing and third-party notices.
