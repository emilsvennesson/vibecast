# Google Cast receiver API

Add a Google Cast receiver to a Rust or Python application. It runs in your
process and handles network discovery, device authentication and Cast sessions.
You don't need to run the vibecast server or connect over WebSocket.

You choose which Cast app IDs to accept and which messages to handle.
Media support is optional. If you already have a playback engine, you can
use it to handle commands and send playback status back to the sender.

| API | Rust | Python |
| --- | --- | --- |
| Accept launches, receive messages and send replies | [`cast-receiver`](cast-receiver/src/lib.rs) | [`cast_receiver`](python/cast_receiver/__init__.py) |
| Handle playback commands and report status | [`cast-media`](cast-media/src/lib.rs) | [`cast_receiver.media`](python/cast_receiver/media.py) |

## Try the dashboard

The [Rust](examples/src/main.rs) and [Python](examples/dashboard.py) examples
implement the same receiver. A sender launches the app ID `DASHBOARD` and
sends `{"slide": 3}` on the `urn:x-cast:example.dashboard` namespace. The
receiver replies to that sender with `{"shown": 3}`.

You'll need a sender that uses this app ID and namespace, plus your own
[device certificates](../README.md#certificates). Run the commands from the
repository root. Set `LOCAL_IP` to your computer's LAN address and choose a
stable, unique ID for each receiver.

```sh
export CERTS="$HOME/.vibecast/certs.json"
export LOCAL_IP=192.168.1.20
export DEVICE_ID=610dbe31-9364-40ce-bf75-14d86298bba3
```

Choose one of the examples below. Both print the Cast port and advertise
**Dashboard** on the local network. For local testing, set
`LOCAL_IP=127.0.0.1` to listen on loopback with discovery disabled.

### Rust

```sh
cargo run --manifest-path cast/examples/Cargo.toml
```

Implement [`Handler`](cast-receiver/src/router.rs) to select app IDs in
`supports`, declare namespaces in `launch` and process messages in `event`.
The [dashboard handler](examples/src/main.rs) uses the session's `Channel`
to reply to the sender that requested the slide.

```rust
let response = json!({"shown": data["slide"]});
let _ = channel.reply(&sender, &namespace, &response).await;
```

### Python

The wheel includes the native receiver. To build it from source, use Rust
and Python 3.11 or later on Linux x86_64 or macOS Apple Silicon.

```sh
python3 -m venv .venv
source .venv/bin/activate
python -m pip install wheel
python cast/python/build.py
python -m pip install target/wheels/cast_receiver-*.whl
python cast/examples/dashboard.py
```

The [Python example](examples/dashboard.py) opens a `Receiver` context for
the dashboard app ID and namespace. Each message carries its own reply method.

```python
for event in receiver.events():
    if event.kind == "message":
        event.reply({"shown": event.data["slide"]})
```

## Add playback controls

Restart either example with media support enabled.

```sh
# Rust
cargo run --manifest-path cast/examples/Cargo.toml --features media

# Python
python cast/examples/dashboard.py --media
```

The examples simulate playback. Send `LOAD`, `PLAY`, `PAUSE`, `SEEK` or
`STOP` and watch the receiver return `MEDIA_STATUS` updates.

To control a real player, pass each command to your playback engine and
report the resulting state. In Rust, the [media example](examples/src/media.rs)
shows how to use `MediaSession`. In Python, set `media=True` on the receiver
and call `event.report("PLAYING", position=0)` when playback starts or
`event.report("IDLE", reason="ERROR")` if loading fails.

Rust hosts receive `LoadRequest.current_time` and `QueueItem.start_time` as
`Option<f64>`. For live content, `None` joins live and `Some(0.0)` requests
the beginning of the available window. For buffered content, use
`unwrap_or_default()` to start at zero when the sender omits the position.

The media session handles queue queries and mutations. On natural completion,
a Rust host calls `media.advance()` before reporting terminal idle. If it returns
a load, play it with the same media session ID. Use `media.generation` to
discard reports from older items. The Python binding emits the next `LOAD`
when the host reports `IDLE` with reason `FINISHED`. Rust hosts opt into
track selection and speed changes with `track_control` and
`playback_rate_range` (percentages).

## Use the API in your project

The libraries have [their own releases](CHANGELOG.md). Use the same
`cast-vX.Y.Z` release for all Rust dependencies and Python wheels.

### Rust dependencies

Use the [example manifest](examples/Cargo.toml) for local paths. For a Git
dependency, replace `cast-vX.Y.Z` with a published tag. Omit `cast-media`
if you only need custom messages.

```toml
[dependencies]
cast-receiver = { git = "https://github.com/emilsvennesson/vibecast", tag = "cast-vX.Y.Z", features = ["mdns"] }
cast-media = { git = "https://github.com/emilsvennesson/vibecast", tag = "cast-vX.Y.Z" }
```

Create the receiver with `ReceiverParams::from_manifest` and
`cast_receiver::spawn(params, handler)`. Enable `advertise_mdns` for built-in
discovery. If your platform handles discovery, use the returned ports,
instance name and TXT records instead.

Callbacks run in order. Clone the `Channel` to send replies or broadcast
updates from a background task. Long-running receivers can rotate certificates
using `rotation_handle()`. Call `shutdown().await` to drain active sessions.

### Python wheels

Download the wheel for your platform from the [Cast releases](https://github.com/emilsvennesson/vibecast/releases?q=cast-v)
and install it in a virtual environment with `python -m pip install ./cast_receiver-*.whl`.
Each `Receiver` context serves one app ID. Use a separate context and device
ID for each receiver you want to advertise simultaneously.

Read `events()` promptly to avoid `ReceiverError.Overflow`. Exiting the
context stops the receiver. Reopen it to select a new certificate after
rotation.
