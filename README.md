<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/banner-light.svg" />
    <img alt="UNA Flash — Cross-Platform Installer &amp; Ed25519 Verifier for Antminer Z15 Series" src="docs/assets/banner-dark.svg" width="100%" />
  </picture>
</p>

<p align="center">
  <a href="https://github.com/unahash/una-flash/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/unahash/una-flash/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="LICENSE"><img alt="License: AGPL-3.0-only" src="https://img.shields.io/badge/license-AGPL--3.0--only-be3f1c?style=flat-square" /></a>
  <a href="rust-toolchain.toml"><img alt="Rust 1.100+" src="https://img.shields.io/badge/rust-1.100%2B-16202b?style=flat-square" /></a>
  <a href="https://unahash.com"><img alt="Website" src="https://img.shields.io/badge/web-unahash.com-18322a?style=flat-square" /></a>
  <a href="https://docs.unahash.com"><img alt="Docs" src="https://img.shields.io/badge/docs-docs.unahash.com-252036?style=flat-square" /></a>
</p>

<p align="center">
  <a href="README.ru.md">Русская версия</a> ·
  <a href="packaging/README.md">Desktop Packaging</a> ·
  <a href="android/README.md">Android APK</a>
</p>

UNA Flash is a GUI-only installer that flashes verified [UNA OS](https://github.com/unahash/una-os) `manual-nand` releases onto Antminer Z15 / Z15e / Z15j controllers over authenticated SSH (plus bootable FAT32 recovery SD cards) and verified [UNA Axe](https://github.com/unahash/una-axe) firmware onto ESP32-S3 Bitaxe / NerdQAxe++ miners over COM / USB-C serial or Wi-Fi HTTP OTA.

- Pure-Rust embedded SSH client (`russh` + `ring`, no OpenSSL dependency) for Antminer Z15 series.
- Built-in ESP32-S3 flashing via COM / USB-C serial (Full Merged `0x0` or 3-part Preserve NVS) and Wi-Fi HTTP OTA for Bitaxe / NerdQAxe++.
- Strict Ed25519 cryptographic signature verification for split release catalogs (`index.json`, `asic-<family>.json`, `una-axe.json`, `unaflash.json`) and manual-NAND archives.
- Atomic controller-side NAND transactions with live `mtd1` backup, full readback SHA-256 verification, and automatic rollback on write failure.
- Safe FAT32 SD card preparation with removable-volume detection, symlink rejection, and non-empty directory protection.

---

## Verification & Flashing Pipeline

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/pipeline-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/pipeline-light.svg" />
    <img alt="UNA Flash Cryptographic Verification and Atomic Deployment Pipeline" src="docs/assets/pipeline-dark.svg" width="100%" />
  </picture>
</p>

## Supported Hardware & Modes

<table>
  <tr>
    <td width="38%" align="center" valign="middle">
      <img alt="Antminer Z15e 3-Hashboard Hardware Illustration" src="docs/assets/z15e-hardware.webp" width="320" />
    </td>
    <td width="62%" valign="middle">
      <strong>Antminer Z15 / Z15e / Z15j Series (SSH / SD)</strong>
      <p>UNA Flash supports in-place SSH installation over stock Bitmain firmware, direct updates on existing UNA OS controllers via embedded <code>una-mtd-helper</code>, and offline FAT32 recovery SD card preparation.</p>
      <ul>
        <li><strong>Live backup:</strong> snapshots active <code>mtd1</code> to RAM before touching flash.</li>
        <li><strong>Full readback:</strong> verifies the entire 32 MiB partition SHA-256 after programming.</li>
        <li><strong>Auto-rollback:</strong> restores the original NAND image automatically on any write error.</li>
      </ul>
      <strong>UNA Axe — Bitaxe / NerdQAxe++ (ESP32-S3: COM / USB-C &amp; Wi-Fi OTA)</strong>
      <p>Selecting any Bitaxe, NerdQAxe++, or Gamma Hex model in the unified Model dropdown lazily loads the Ed25519-signed <code>una-axe.json</code> catalog section and switches to ESP32-S3 flashing controls.</p>
      <ul>
        <li><strong>COM / USB-C Serial (default on desktop):</strong> flash a <em>Full Merged (0x0)</em> factory image or <em>3-part Preserve NVS</em> (bootloader <code>0x0</code>, partition table <code>0x8000</code>, app <code>0x20000</code>) to keep Wi-Fi and miner settings.</li>
        <li><strong>Wi-Fi HTTP OTA:</strong> check device info and upload verified app <code>.bin</code> images over HTTP on both desktop and Android.</li>
      </ul>
    </td>
  </tr>
</table>

| Controller State | Requirements |
| :--- | :--- |
| Stock Bitmain firmware (Z15 / Z15e / Z15j) | SSH `root` access (password or private key). Stops active `cgminer`/`bmminer`, backs up live `mtd1` to RAM, flashes and verifies full 32 MiB readback SHA-256 with automatic rollback on failure. |
| Installed UNA OS runtime | Uses embedded `una-mtd-helper` (if built with `UNA_MTD_HELPER_BIN`) or system MTD tools to stop active services, back up `mtd1`, flash, and clear stale `expected-boot.json`. If neither is available, instructs to update via UNA OS web UI OTA or a recovery SD card. |
| Recovery SD card (`una_clean_installer=1`) | Verifies SD card files (`uramdisk.image.gz`, `bin/uramdisk.image.gz`, `bin/uImage`), runs `/opt/una/bin/una-nand` backup/install, and verifies final `mtd1` readback. |

## Workspace Crates

| Crate | Purpose |
| :--- | :--- |
| `crates/una-flash-core` | Shared Ed25519 catalog & release verification, SSH transport, ESP32-S3 serial/OTA flashing, NAND transaction orchestration, and SD card preparation. |
| `crates/una-flash-ui` | Cross-platform desktop (Linux, macOS, Windows) and Android GUI built with `eframe`/`egui`. |
| `crates/una-mtd-helper` | Standalone ARMv7 Linux MTD utility for safe `mtd1` erase/program/readback/rollback when flashing from clean UNA OS runtimes without BusyBox `mtd-utils`. |
| `crates/xtask` | Desktop distribution packaging (`.tar.gz`, `.deb`, `.zip`, macOS `.app`), dependency license notice aggregation, and internal `verify-public-release` helper. |

## Cryptographic Verification & Security Model

### Pinned Ed25519 Catalog Trust Anchor

UNA Flash pins the official UNA release catalog Ed25519 public key (`RELEASE_CATALOG_PUBLIC_KEY_PEM`) inside `una-flash-core`:

- Allowed catalog origins: `https://hub.unahash.com` and `https://unahash.com` (plus `http://127.0.0.1` for local mock testing).
- Allowed artifact download host: `https://hub.unahash.com` (OCI blob paths `/v2/<repo>/blobs/sha256:<digest>`).
- HTTP redirects are disabled (`max_redirects(0)`), and response sizes are strictly bounded (catalogs <= 2 MiB, firmware archives <= 96 MiB).
- Split Catalog v3 (`index.json`, per-family `asic-<family>.json`, `una-axe.json`, and `unaflash.json`) is fetched directly from the OCI catalog index (`https://hub.unahash.com/v2/una/catalog/index/manifests/latest`) with lazy per-family loading and verified by OCI layer size, SHA-256 digest against `index.json`, and Ed25519 JSON envelope (`{"signed": "<payload>", "signature": "<128-hex>"}`). Missing or invalid signatures fail closed.

### Local Manual-NAND ZIP Verification

When opening a local manual-NAND archive in the GUI Local ZIP tab (or via the internal `cargo run -p xtask -- verify-public-release` helper), UNA Flash verifies:

1. Full archive SHA-256 against the user-supplied expected digest.
2. Absence of path traversal or disallowed entries.
3. Valid ARM U-Boot ramdisk headers and CRC32 checksums, plus Z15 family kernel (`bin/uImage`), device tree (`devicetree.dtb`), `uEnv.txt` (`una_clean_installer=1`), and optional `BOOT.bin`.
4. **Ed25519 signed manifest (`manifest.json` + `manifest.sig`)**: required by default. Verifies the detached Ed25519 signature over `manifest.json` and checks full SHA-256 digests of `bin/uramdisk.image.gz`, `uramdisk.image.gz`, `bin/uImage`, `devicetree.dtb`, `uEnv.txt`, and `BOOT.bin` (if present).

> [!IMPORTANT]
> To flash or prepare an unsigned local test archive that you built yourself, you must explicitly opt in via the explicit warning checkbox in the GUI Local ZIP tab (or `--allow-unsigned-local` with `xtask verify-public-release`).

### SD Card Preparation Safeguards

The GUI SD picker enforces:

- No fallback to `$HOME` or current working directory when no removable volume is detected.
- OS-native removable drive filtering (Linux `/proc/mounts` + `/sys/block/*/removable`, Windows `GetDriveTypeW(DRIVE_REMOVABLE)`, macOS `diskutil`).
- Rejection of symlinks on target directory, `bin/`, and extracted files.
- Refusal to write into `/`, `$HOME`, system directories, or non-empty directories containing non-UNA files (unless explicitly confirmed).
- Automatic removal of stale `UNA-NAND-STATUS.txt` (and stale `BOOT.bin` if omitted by the new release).

## Using UNA Flash GUI

1. **Antminer Z15 / Z15e / Z15j:** pick an Antminer model in **1 Firmware**, download a verified `manual-nand` ZIP from the signed catalog (or select a Local ZIP), enter SSH credentials in **2 Connect**, run **Check ASIC**, and click **Flash UNA OS**. Legacy third-party firmware config files on `/config` are backed up locally (`~/.local/state/una-flash/backups`) and verified before removal.
2. **UNA Axe (ESP32-S3: NerdQAxe++, Bitaxe Gamma, Gamma Hex):** pick any Bitaxe / NerdQAxe++ model in **1 Firmware**. Card 2 automatically switches to **COM / USB** (default on desktop) or **Wi-Fi OTA (HTTP)**. Download a verified release from the lazily loaded `una-axe.json` catalog section (or pick local `.bin` files in **Local .bin**), choose **Full image (0x0 — merged)** or **Keep Wi-Fi & config (3-part)**, select the COM port (or device IP), and click **Flash UNA Axe**.

## Internal Release Verification Helper

```bash
cargo run -p xtask -- verify-public-release \
  --model z15e \
  --firmware /path/to/manual-NAND.zip \
  --sha256 '<64-hex-sha256>'
```

## Building from Source

Requires Rust `1.100.1` (pinned in [`rust-toolchain.toml`](rust-toolchain.toml), MSRV `1.100`).

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --locked --release -p una-flash-ui
```

### Embedding `una-mtd-helper` (Recommended for Release Builds)

Clean UNA OS runtimes omit BusyBox `mtd-utils`. To embed the ARMv7 `una-mtd-helper` binary inside `una-flash-core` so UNA Flash can flash clean UNA OS runtimes directly over SSH:

```bash
# 1. Cross-compile una-mtd-helper for ARMv7 Linux (static musl recommended)
rustup target add armv7-unknown-linux-musleabihf
cargo build --locked --release --target armv7-unknown-linux-musleabihf -p una-mtd-helper

# 2. Build una-flash-ui with UNA_MTD_HELPER_BIN pointing to the ARMv7 ELF
export UNA_MTD_HELPER_BIN="$(pwd)/target/armv7-unknown-linux-musleabihf/release/una-mtd-helper"
cargo build --locked --release -p una-flash-ui
```

> [!NOTE]
> If `UNA_MTD_HELPER_BIN` is not set, `una-flash-core`'s build script emits a Cargo warning and runtime flashing will require external MTD tools, OTA updates, or a recovery SD card.

## Additional Guides

- [Desktop packaging guide](packaging/README.md) ([RU](packaging/README.ru.md))
- [Android APK guide](android/README.md) ([RU](android/README.ru.md))

## License

Licensed under the [GNU Affero General Public License v3.0 (`AGPL-3.0-only`)](LICENSE).

---

## UNAHASH Open-Source Ecosystem

| Repository | Description | License |
| :--- | :--- | :--- |
| [`unahash/una-os`](https://github.com/unahash/una-os) | Mining OS Web UI, Telemetry Backend & On-Device Runtime | `AGPL-3.0-only` |
| [`unahash/una-flash`](https://github.com/unahash/una-flash) | Cross-Platform Installer & Ed25519 Release Verifier | `AGPL-3.0-only` |
| [`unahash/una-libs`](https://github.com/unahash/una-libs) | Shared Rust Contracts, SV2 Wire (`ext 0x5343`), Equihash, Stratum & MTD | `MPL-2.0` |
| [`unahash/una-axe`](https://github.com/unahash/una-axe) | Bitaxe / NerdQAxe++ ESP32-S3 Firmware | `GPL-3.0-or-later` |

[Website](https://unahash.com) · [Documentation](https://docs.unahash.com) · [Releases](https://unahash.com/releases/) · [OCI Hub](https://hub.unahash.com)
