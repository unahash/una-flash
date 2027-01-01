#!/bin/sh
# Build the same Rust transaction engine inside a NativeActivity APK.
set -eu
if [ -n "${JAVA_HOME:-}" ]; then export PATH="$JAVA_HOME/bin:$PATH"; fi
cd "$(dirname "$0")"
: "${ANDROID_HOME:?Set ANDROID_HOME to Android SDK 35}"
: "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to NDK r28c or newer}"
: "${ANDROID_KEYSTORE:?Select the private release keystore}"
: "${ANDROID_KEYSTORE_PASSWORD_FILE:?Select its private password file}"
version="$(awk -F'"' '/^version[[:space:]]*=/ { print $2; exit }' ../crates/una-flash-ui/Cargo.toml)"
if [ -z "$version" ]; then
    echo 'Failed to read version from ../crates/una-flash-ui/Cargo.toml' >&2
    exit 1
fi
alias_name=${ANDROID_KEY_ALIAS:-una-flash}
output=${APK_OUTPUT:-../dist/releases/${version}/UNA-Flash-${version}-Android.apk}
build_tools="$ANDROID_HOME/build-tools/${ANDROID_BUILD_TOOLS_VERSION:-35.0.0}"
target_dir="${CARGO_TARGET_DIR:-$PWD/../target}"
case "$(uname -s)" in
    Linux) host=linux-x86_64 ;;
    Darwin) host=darwin-x86_64 ;;
    *) echo 'Build the APK on Linux or macOS' >&2; exit 1 ;;
esac
# Build and embed the static ARMv7 una-mtd-helper inside libuna_flash_ui.so if not prebuilt.
if [ -z "${UNA_MTD_HELPER_BIN:-}" ]; then
    env -u CC -u CXX -u AR -u CARGO_BUILD_TARGET \
        RUSTFLAGS='-C linker=rust-lld -C strip=symbols' \
        cargo build --manifest-path ../Cargo.toml --locked --release \
            --target armv7-unknown-linux-musleabihf -p una-mtd-helper
    export UNA_MTD_HELPER_BIN="$target_dir/armv7-unknown-linux-musleabihf/release/una-mtd-helper"
fi
ndk="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$host/bin"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ndk/aarch64-linux-android26-clang"
export CC_aarch64_linux_android="$CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER" AR_aarch64_linux_android="$ndk/llvm-ar"
export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="$ndk/x86_64-linux-android26-clang"
export CC_x86_64_linux_android="$CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER" AR_x86_64_linux_android="$ndk/llvm-ar"
# Align ELF LOAD segments as well as the ZIP entries for 16 KiB page devices.
export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS='-C link-arg=-Wl,-z,max-page-size=16384'
export CARGO_TARGET_X86_64_LINUX_ANDROID_RUSTFLAGS='-C link-arg=-Wl,-z,max-page-size=16384'
for abi in arm64-v8a x86_64; do
    case "$abi" in arm64-v8a) target=aarch64-linux-android ;; x86_64) target=x86_64-linux-android ;; esac
    cargo build --manifest-path ../Cargo.toml --locked --release --target "$target" -p una-flash-ui --lib
    mkdir -p "build/rust-libs/$abi"
    cp "$target_dir/$target/release/libuna_flash_ui.so" "build/rust-libs/$abi/"
done
mkdir -p build/rust-notices
cargo run --manifest-path ../Cargo.toml --locked --quiet -p xtask -- notices aarch64-linux-android build/rust-notices/THIRD-PARTY-NOTICES.txt
"${GRADLE:-gradle}" assembleRelease "$@"
unsigned=build/outputs/apk/release/UNAFlash-release-unsigned.apk
if [ ! -f "$unsigned" ]; then
    unsigned=build/outputs/apk/release/android-release-unsigned.apk
fi
if [ ! -f "$unsigned" ]; then
    echo 'Unsigned release APK not found in build/outputs/apk/release/' >&2
    ls -la build/outputs/apk/release/ >&2 || true
    exit 1
fi
mkdir -p "$(dirname "$output")"
temporary="$output.tmp"
trap 'rm -f "$temporary" "$temporary.idsig"' EXIT
"$build_tools/zipalign" -c -P 16 4 "$unsigned"
"$build_tools/apksigner" sign --ks "$ANDROID_KEYSTORE" --ks-key-alias "$alias_name" \
    --ks-pass "file:$ANDROID_KEYSTORE_PASSWORD_FILE" --v4-signing-enabled false --out "$temporary" "$unsigned"
"$build_tools/apksigner" verify --verbose --print-certs "$temporary"
mv "$temporary" "$output"
