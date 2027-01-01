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
2. Open vibecast and allow local network access if prompted. The TV
   shows a QR code and a setup link.
3. Scan the QR code or open the link on a computer on the same network.
   Use a trusted network. Your browser may warn about the TV’s temporary HTTPS certificate.
4. Enter the code on the TV if prompted, choose `certs.json` and select
   **Install certificates**.

To replace the file later, select **Certificate setup** on the receiver screen.
Press Back to cancel without changing the installed certificates.

The receiver starts automatically and runs alongside Android TV's built-in
Cast receiver. To play video on the TV itself, install the
[Kodi add-on](kodi/service.vibecast/README.md) on the TV and keep its default
connection settings.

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

Browser setup accepts one file up to 2 MB. On TV, the code refreshes while
setup is open. Leaving that screen stops uploads. On desktop, setup closes
after five minutes or when you press Ctrl+C. Both stop after a successful
upload or five incorrect codes. A rejected file leaves your existing
certificates in place. Keep `certs.json` private.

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

MIT. See [`LICENSE`](LICENSE).
