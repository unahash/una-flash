# UNA Flash for Android

[Русская версия](README.ru.md)

The Android APK supports Android 8.0 (API 26) and newer on ARM64 (`arm64-v8a`) and x86-64 (`x86_64`), sharing the workspace version from `crates/una-flash-ui/Cargo.toml`. The app connects to the ASIC controller over SSH (and UNA Axe devices over HTTP OTA) using the shared Rust `una-flash-core` library for release verification, transport, and atomic NAND installation, while Android provides the system file picker (Storage Access Framework) and on-screen keyboard.

## Flashing an ASIC

1. Install the signed APK and connect the phone to the same local network or VPN as the ASIC.
2. Enter the ASIC host/IP and SSH port. Authenticate with SSH password or select a private key (plus passphrase if encrypted), optional OpenSSH `known_hosts` file, and select a `manual-nand` ZIP from the signed catalog or local storage (with its expected SHA-256).
3. Tap **Check ASIC**. The app verifies both the controller state and the firmware archive.
4. Tap **Flash UNA OS**, verify the MAC address and image digest, then confirm. Keep the ASIC powered on until flashing and full readback verification complete.
5. Use **Status** in the log drawer to query controller progress after a reconnect. Backups of retired legacy firmware configuration files can be exported via **Backups** using Android's system document dialog.

For the default SSH port (`22`), `known_hosts` matches the hostname or IP directly. For non-standard ports, use `[host]:port`. Always verify SSH host keys against a trusted source.

## Building a Signed APK

Requires Rust with Android targets, JDK 17 or 21, Gradle 8.10.2, Android SDK Platform 35, Build Tools 35.0.0, and Android NDK r28c. Run the commands below from this directory (`android/`):

```sh
rustup target add aarch64-linux-android x86_64-linux-android armv7-unknown-linux-musleabihf
export ANDROID_HOME=/path/to/android-sdk
export ANDROID_NDK_HOME=/path/to/android-ndk-r28c
export JAVA_HOME=/path/to/jdk
export ANDROID_KEYSTORE=/private/path/una-flash-release.p12
export ANDROID_KEYSTORE_PASSWORD_FILE=/private/path/keystore.pass
./build-release.sh
```

The script automatically builds and embeds the static ARMv7 `una-mtd-helper` (unless `UNA_MTD_HELPER_BIN` is already set), compiles both ABIs with 16 KiB ELF page alignment, bundles third-party notices, verifies 16 KiB ZIP alignment with `zipalign`, signs the APK with `apksigner`, and writes the result to `../dist/releases/<version>/UNA-Flash-<version>-Android.apk`. Set `GRADLE` if Gradle is in a custom location. Subsequent releases must be signed with the same keystore key (alias `una-flash` by default, override with `ANDROID_KEY_ALIAS`).
