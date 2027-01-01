# vibecast for Android TV

Run the vibecast receiver on your TV and cast from [supported apps](../README.md#supported-apps)
to a connected player. For playback on the TV itself, install the
[Kodi add-on](../kodi/service.vibecast/README.md) on the same device.

The Android app runs alongside the TV's built-in Cast receiver. It provides
a receiver dashboard and a background service. Playback runs in the player
you connect.

## Install and provision certificates

You need Android TV 8.0 or later on ARM64 or x86_64, a computer with
`adb` connected to the TV, and your own [device certificates](../README.md#certificates).

**Use a [debug build](#build-from-source) for these steps.** The app reads
`certs.json` from private storage. The signed release APK does not include
certificates, and Android blocks `run-as` for release builds.

From the `android/` directory, install the APK and copy the certificate
file directly into the app's private directory.

```sh
adb install -r app/build/outputs/apk/debug/app-debug.apk
adb shell run-as com.vibecast.receiver mkdir -p files
adb shell -T 'run-as com.vibecast.receiver sh -c "cat > files/certs.json"' < ~/.vibecast/certs.json
```

Open vibecast on the TV. The dashboard shows the address players should
connect to and the latest receiver logs.

## Connect a player

- **Kodi on the same TV** — Keep the add-on's default host `127.0.0.1` and
  port `8010`.
- **Kodi on another device** — Set **vibecast host** to the TV's IP address
  and **vibecast port** to the port shown on the dashboard.
- **Browser** — Open the dashboard's player URL on another device to test
  playback in the [browser player](../README.md#connect-a-player).

Open a supported app on your phone and tap the Cast icon. Each connected
player appears separately. With Kodi's default settings, select
**Kodi [vibecast]**.

## Manage the receiver

The receiver starts when you open the app, when the TV boots and after app
updates. Closing the dashboard leaves the receiver running. To stop it,
choose **Settings → Apps → vibecast → Force stop**. Open the app to restart it.

If the dashboard reports missing certificates, repeat the certificate copy
above. The service retries automatically within about 30 seconds.

```sh
# Open the dashboard
adb shell am start -n com.vibecast.receiver/.MainActivity

# Follow receiver logs
adb logcat -s vibecast

# Stop the receiver
adb shell am force-stop com.vibecast.receiver
```

## Build from source

Install JDK 17, the Android SDK with platform 37 and build-tools 36, and
Android NDK r28 or later. Gradle uses `ANDROID_NDK_HOME` if set, otherwise
it selects the newest NDK under `$ANDROID_HOME/ndk/`.

From the repository root, install the Rust targets and build the debug APK.

```sh
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk
cd android
./gradlew :app:assembleDebug
```

Gradle builds the Rust receiver for both architectures and generates the
Kotlin bindings. [Install the debug APK](#install-and-provision-certificates)
from `app/build/outputs/apk/debug/app-debug.apk`.

To run the Android checks, use `./gradlew lintDebug ktlintCheck detekt`.
