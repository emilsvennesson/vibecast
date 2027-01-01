# vibecast

[![CI](https://github.com/emilsvennesson/vibecast/actions/workflows/ci.yml/badge.svg)](https://github.com/emilsvennesson/vibecast/actions/workflows/ci.yml)
[![Release](https://github.com/emilsvennesson/vibecast/actions/workflows/release.yml/badge.svg)](https://github.com/emilsvennesson/vibecast/actions/workflows/release.yml)

vibecast turns each connected player into a separate Google Cast device.
You can also embed the same receiver in your own **Rust or Python** project,
with optional media controls.

**[Run vibecast](#run-vibecast)** · **[Build a Cast receiver](#build-a-cast-receiver)** · [Working examples](cast/examples/)

Both paths require your own [device certificates](#certificates) for real senders.

## Run vibecast

[Install the server](#install), then connect a [player](#platforms).
Each player registers its name and playback capabilities over WebSocket.
Choose that device in a supported sender app. vibecast manages the session
and streaming provider, and the player renders the stream.

```mermaid
flowchart TD
    sender["Sender app"] -->|CastV2| receiver["cast-receiver"]
    receiver --> media["cast-media"]
    media --> apps["vibecast providers"]
    apps --> bridge["Player bridge"]
    bridge -->|WebSocket| kodi["Kodi"]
    bridge -->|WebSocket| browser["Browser"]
    bridge -->|WebSocket| other["Other players"]
```

### Supported apps

- YouTube (with optional SponsorBlock)
- Prime Video
- SVT Play
- TV4 Play
- Viaplay
- DAZN

### Platforms

**Receiver (server)**

- **Linux** (x86_64, aarch64) and **macOS** (Apple Silicon): the `vibecast`
  binary, available through Homebrew, Docker, or release tarballs.
- **Android TV**: an APK that runs the receiver as a foreground service,
  alongside the device's built-in Cast receiver. It has no native player yet, so
  playback goes through one of the players below. See
  [`android/README.md`](android/README.md).

**Players**

- **Browser**: the receiver serves a Shaka Player page at `http://<host>:8010/`.
  It's intended for development and testing.
- **Kodi** (21.3+): the add-on in [`kodi/service.vibecast/`](kodi/service.vibecast/README.md)
  plays streams with Kodi's own player and Widevine through inputstream.adaptive.

### Install

Prebuilt binaries, the Android APK, and Docker images are published with each
[release](https://github.com/emilsvennesson/vibecast/releases/latest).

```sh
# Homebrew (macOS Apple Silicon + Linux)
brew install emilsvennesson/vibecast/vibecast

# Docker (multi-arch). mDNS requires host networking.
docker run --rm --network host \
  -v "$HOME/.vibecast:/data" \
  ghcr.io/emilsvennesson/vibecast:latest --data-dir /data

# From source
cargo run -p vibecast-cli --release
```

Start `vibecast`, then open the browser player or connect the Kodi add-on.
The Cast device appears in your phone's Cast menu once a player is connected.

### Configuration

Everything is optional. vibecast reads `~/.vibecast/config.toml`:

```toml
[device]
model = "Chromecast"

[network]
player_port = 8010
```

Command-line flags override the config file: `--data-dir`, `--certs`,
`--model`, `--bind-host`, `--player-port`, `--log-level`.

## Build a Cast receiver

Embed the receiver directly in your process. Your host chooses which Cast app
IDs and message namespaces to accept. You can run a dashboard without any
vibecast providers, player WebSocket or playback engine.

| Capability | Rust | Python |
| --- | --- | --- |
| Discovery, sessions and custom messages | [`cast-receiver`](cast/cast-receiver/) | `cast_receiver` |
| Optional media commands and playback status | [`cast-media`](cast/cast-media/) | `cast_receiver.media` |

For example, a sender launches `DASHBOARD` and sends `{"slide": 3}` on the
`urn:x-cast:example.dashboard` namespace. Only that sender receives `{"shown": 3}`.

**[Rust handler](cast/examples/src/main.rs)**

```rust
let response = json!({"shown": data["slide"]});
let _ = channel.reply(&sender, &namespace, &response).await;
```

**[Python event loop](cast/examples/dashboard.py)**

```python
for event in receiver.events():
    if event.kind == "message":
        event.reply({"shown": event.data["slide"]})
```

[Run either example](cast/README.md) with your own [certificates](#certificates).
Enable [media support](cast/examples/src/media.rs) to simulate playback and
report state changes to connected senders. Your application supplies the player.

The libraries have [their own releases](cast/CHANGELOG.md). Use a matching
Git tag and Python wheel from the same Cast release, or build both locally.
See [CI and releases](docs/ci-cd.md) for the two release schedules.

## Certificates

Senders require Cast device authentication: a certificate chain rooted in
Google's Cast CA plus a signed auth response. Passing it requires device-auth
material from a real Cast device, and **none is included in this repository or
its releases**.

Put the material in `certs.json` in the data directory (`~/.vibecast/certs.json`
by default, or set a different path with `--certs`):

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

Each peer certificate is only valid for a limited time. You can list several
entries under `certs`, and vibecast uses whichever one is currently valid,
switching automatically when it expires. When no entry is valid, senders will
reject the device.

On Android, copy the same file into the app's private storage with adb. See
[`android/README.md`](android/README.md#install-and-provision-certificates).

## Acknowledgments

- [go-cast](https://github.com/tristanpenman/go-cast) by Tristan Penman.
  vibecast started off as a fork of go-cast and used it as a reference for
  the CastV2 protocol and Cast device authentication.

## License

MIT. See [`LICENSE`](LICENSE).
