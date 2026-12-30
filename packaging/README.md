# UNA Flash Distribution Packaging

[Русская версия](README.ru.md)

Exact dependency versions and source formats are pinned in `Cargo.lock`. Every desktop package bundles both the GUI application (`UNA Flash`) and `flash-cli` for the same architecture. Keep both binaries together in the same directory when relocating them (inside a macOS `.app` bundle, both live under `Contents/MacOS`).

## Desktop Targets

Run the commands below from the repository root, substituting `TARGET` from the table:

| Platform | TARGET | Outputs |
| --- | --- | --- |
| Linux x86-64 | `x86_64-unknown-linux-gnu` | `.tar.gz` and `.deb` (`amd64`) |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | `.tar.gz` and `.deb` (`arm64`) |
| macOS 11+, Apple Silicon | `aarch64-apple-darwin` | `.zip` containing `UNA Flash.app` |
| macOS 11+, Intel | `x86_64-apple-darwin` | `.zip` containing `UNA Flash.app` |
| Windows x64 | `x86_64-pc-windows-msvc` or `x86_64-pc-windows-gnullvm` | `.zip` containing `.exe` binaries |

```sh
rustup target add "$TARGET"
cargo build --locked --release --target "$TARGET" -p flash-cli -p una-flash-ui --bins
cargo run --locked -p xtask -- "$TARGET"
```

On Windows PowerShell, use `$env:TARGET` instead of `$TARGET`. Native builds only require the standard system linker. Cross-compilation requires configuring the Cargo linker, a C compiler for `ring`, and the target platform SDK. For broad Linux compatibility, build against glibc 2.28. The Linux GUI uses X11 or XWayland with OpenGL; `.deb` packages declare their required system dependencies automatically.

macOS builds require the macOS SDK and `MACOSX_DEPLOYMENT_TARGET=11.0`. The packager applies an ad-hoc signature via `codesign` on macOS or via the binary pointed to by `RCODESIGN` during cross-builds. Ad-hoc archives are intended for manual local launch; trusted public distribution requires a Developer ID certificate and separate notarization.

`xtask` generates a third-party dependency license notice file for every distribution. Packaging reads dependency metadata offline from the local Cargo cache; if crates are not cached yet, run `cargo fetch --locked` beforehand.

## Android

See the [Android APK guide](../android/README.md) for APK build and signing instructions.
