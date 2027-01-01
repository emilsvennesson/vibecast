# Embedded Cast receiver

Run one receiver per device identity. A Rust host implements `Handler`.
Python uses a context manager backed by the same Rust receiver. Both examples
accept the app ID `DASHBOARD` and namespace `urn:x-cast:example.dashboard`.
A compatible sender must know that ID and namespace.

## Handling messages

For example, a sender launches `DASHBOARD` and sends `{"slide": 3}` on the
`urn:x-cast:example.dashboard` namespace. Only that sender receives `{"shown": 3}`.

**[Rust handler](examples/src/main.rs)**

```rust
let response = json!({"shown": data["slide"]});
let _ = channel.reply(&sender, &namespace, &response).await;
```

**[Python event loop](examples/dashboard.py)**

```python
for event in receiver.events():
    if event.kind == "message":
        event.reply({"shown": event.data["slide"]})
```

## Before you start

Provide your own [certificate manifest](../README.md#certificates). Use a stable,
unique device ID and replace the example IP with your computer’s LAN address.
Keep the manifest outside the checkout. Run these commands from the repository root.

```sh
export CERTS="$HOME/.vibecast/certs.json"
export LOCAL_IP=192.168.1.20
export DEVICE_ID=610dbe31-9364-40ce-bf75-14d86298bba3
```

## Rust

The [example](examples/src/main.rs) is a standalone Cargo project.
The first command starts the dashboard. Stop it with Ctrl+C before trying
the second command, which adds a [simulated player](examples/src/media.rs).

```sh
cargo run --manifest-path cast/examples/Cargo.toml
cargo run --manifest-path cast/examples/Cargo.toml --features media
```

To embed locally, use the paths in the [example manifest](examples/Cargo.toml)
relative to your own project. For a released version, replace each path with
the repository Git URL and the same published tag. Here `cast-vX.Y.Z` is a placeholder.

```toml
[dependencies]
cast-receiver = { git = "https://github.com/emilsvennesson/vibecast", tag = "cast-vX.Y.Z", features = ["mdns"] }
cast-media = { git = "https://github.com/emilsvennesson/vibecast", tag = "cast-vX.Y.Z", optional = true }
```

Call `ReceiverParams::from_manifest`, then `cast_receiver::spawn(params, host)`.
Rust mDNS is opt-in. If the host manages discovery, use the returned ports,
instance name and TXT records. The manifest selects an active certificate at
startup. Long-running hosts can drive rotation with the shared resolver and
`rotation_handle()`. Call `shutdown().await` to drain sessions.

## Python

Use Python 3.11 or later in a virtual environment. Install the wheel for
your system from the [Cast release](CHANGELOG.md). Linux builds target
x86_64 on the CI runner’s glibc baseline. macOS builds target Apple Silicon.
For a source checkout, build with Rust and Python using the following commands.

```sh
python3 -m venv .venv
source .venv/bin/activate
python -m pip install wheel
python cast/python/build.py
python -m pip install target/wheels/cast_receiver-*.whl
python cast/examples/dashboard.py
```

Run `python cast/examples/dashboard.py --media` to simulate playback.
The wheel includes the native library. Each context serves one app ID.
Use a separate context and device ID for each simultaneously advertised device.
Restart the context to select a new certificate after rotation.

## Check the result

The example prints its Cast port and advertises **Dashboard**. With
`LOCAL_IP=127.0.0.1` it binds only to loopback and skips advertising.
Launch the dashboard, connect to its transport and send `{"slide":3}`.
The sender should receive `{"shown":3}`. The media variant also sends
`MEDIA_STATUS` on connection, accepts LOAD, PLAY, PAUSE, SEEK and STOP,
and answers volume and status requests.

Rust callbacks run in order. Move long-running work off the receiver task.
A cloned `Channel` can reply to one sender or broadcast to current subscribers.
In Python, consume `events()` promptly. A stalled consumer can raise
`ReceiverError.Overflow`. Use `event.report("PLAYING", position=0)` after a
successful load and `event.report("IDLE", reason="ERROR")` for a failed load.
Use `local=True` for unsolicited updates. Disconnected senders, expired
sessions and superseded loads invalidate their corresponding replies.
