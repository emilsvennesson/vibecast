# Android development

For installation and certificate setup, see [Android TV](../README.md#android-tv).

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
Kotlin bindings. Install the debug APK with
`adb install -r app/build/outputs/apk/debug/app-debug.apk`.

To run the Android checks, use `./gradlew lintDebug ktlintCheck detekt`.

## Manage the receiver

The receiver starts when you open the app, when the TV boots and after app
updates. Closing the dashboard leaves the receiver running. To stop it,
choose **Settings → Apps → vibecast → Force stop**. Open the app to restart it.

First launch opens certificate setup. If the receiver cannot load the file,
setup opens again so you can upload a different file. To replace a file that
loads but fails when casting, select **Certificate setup**.

```sh
# Open the dashboard
adb shell am start -n com.vibecast.receiver/.MainActivity

# Follow receiver logs
adb logcat -s vibecast

# Stop the receiver
adb shell am force-stop com.vibecast.receiver
```
