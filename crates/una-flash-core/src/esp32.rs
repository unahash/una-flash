//! UNA Axe (ESP32-S3 / Bitaxe / NerdQAxe++) image verification, HTTP OTA, and USB-C serial flashing.

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;
use url::Url;

use crate::catalog::{ensure_crypto_provider, is_lowercase_sha256, CURRENT_VERSION};

/// Standard Espressif application/bootloader image magic byte (`esp_image_header_t.magic`).
pub const ESP_IMAGE_MAGIC: u8 = 0xE9;
/// Espressif extended header chip ID for ESP32-S3 (`esp_image_header_t.chip_id`).
pub const ESP32S3_CHIP_ID: u16 = 0x0009;
/// Espressif partition table entry magic (`0x50AA`, little-endian bytes `[0xAA, 0x50]`).
pub const ESP_PARTITION_MAGIC: u16 = 0x50AA;

/// Maximum size for a single ESP32-S3 OTA application image (`ota_0`/`ota_1` = 3 MiB).
pub const MAX_ESP32_APP_BYTES: u64 = 3 * 1024 * 1024;
/// Maximum size for a full merged ESP32-S3 flash image (16 MiB).
pub const MAX_ESP32_MERGED_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum size for an ESP32-S3 second-stage bootloader binary (64 KiB).
pub const MAX_ESP32_BOOTLOADER_BYTES: u64 = 64 * 1024;
/// Maximum size for an ESP32-S3 partition table binary (16 KiB).
pub const MAX_ESP32_PARTITION_TABLE_BYTES: u64 = 16 * 1024;

/// Flash offset of the ESP32-S3 second-stage bootloader.
pub const OFFSET_BOOTLOADER: u32 = 0x0;
/// Flash offset of the ESP32-S3 partition table.
pub const OFFSET_PARTITION_TABLE: u32 = 0x8000;
/// Flash offset of the primary OTA application partition (`ota_0`).
pub const OFFSET_APP: u32 = 0x20000;

/// Default host IP when connected to UNA Axe over USB-C CDC-NCM.
pub const DEFAULT_AXE_HOST: &str = "192.168.7.1";
/// Default serial flashing baud rate for ESP32-S3 USB-C flashing.
pub const DEFAULT_SERIAL_BAUD: u32 = 460_800;

const ESP_IMAGE_HEADER_LEN: usize = 24;
const ESP_PARTITION_ENTRY_LEN: usize = 32;
const MAX_AXE_INFO_BYTES: u64 = 256 * 1024;
const MAX_ERROR_BODY_BYTES: u64 = 4096;

#[cfg(not(target_os = "android"))]
const ESP32S3_RTC_CNTL_OPTION1_REG: u32 = 0x6000_812C;
#[cfg(not(target_os = "android"))]
const ESP32S3_FORCE_DOWNLOAD_BOOT_MASK: u32 = 0x1;

/// Type of ESP32-S3 binary artifact being verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Esp32ImageKind {
    App,
    Merged,
    Bootloader,
    PartitionTable,
}

/// Verified ESP32-S3 binary image metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedEsp32Image {
    pub path: PathBuf,
    pub kind: Esp32ImageKind,
    pub sha256: String,
    pub size: u64,
    pub chip_id: Option<u16>,
}

fn validate_esp32s3_header(buf: &[u8], label: &str) -> Result<u16> {
    ensure!(
        buf.len() >= ESP_IMAGE_HEADER_LEN,
        "{label} is too small for an ESP-IDF image header ({} < {ESP_IMAGE_HEADER_LEN} bytes)",
        buf.len()
    );
    ensure!(
        buf[0] == ESP_IMAGE_MAGIC,
        "{label} has invalid ESP image magic 0x{:02X} (expected 0x{:02X})",
        buf[0],
        ESP_IMAGE_MAGIC
    );
    let chip_id = u16::from_le_bytes([buf[12], buf[13]]);
    ensure!(
        chip_id == ESP32S3_CHIP_ID,
        "{label} targets chip ID 0x{chip_id:04X}, expected ESP32-S3 (0x{ESP32S3_CHIP_ID:04X})"
    );
    Ok(chip_id)
}

fn validate_partition_table_bytes(buf: &[u8], require_ota0: bool) -> Result<()> {
    ensure!(
        buf.len() >= ESP_PARTITION_ENTRY_LEN,
        "Partition table is too small ({} < {ESP_PARTITION_ENTRY_LEN} bytes)",
        buf.len()
    );
    let first_magic = u16::from_le_bytes([buf[0], buf[1]]);
    ensure!(
        first_magic == ESP_PARTITION_MAGIC,
        "Invalid ESP partition table magic 0x{first_magic:04X} (expected 0x{ESP_PARTITION_MAGIC:04X})"
    );
    if !require_ota0 {
        return Ok(());
    }

    let mut found_ota0 = false;
    for chunk in buf.as_chunks::<ESP_PARTITION_ENTRY_LEN>().0 {
        let magic = u16::from_le_bytes([chunk[0], chunk[1]]);
        if magic != ESP_PARTITION_MAGIC {
            break;
        }
        let ptype = chunk[2];
        let subtype = chunk[3];
        let offset = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let size = u32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
        let label_end = chunk[12..28].iter().position(|&b| b == 0).unwrap_or(16);
        let label = std::str::from_utf8(&chunk[12..12 + label_end]).unwrap_or("");
        // App type = 0x00, ota_0 subtype = 0x10
        if ptype == 0x00 && subtype == 0x10 {
            ensure!(
                offset == OFFSET_APP,
                "Partition '{label}' (ota_0) starts at 0x{offset:X}, expected 0x{OFFSET_APP:X}"
            );
            ensure!(
                u64::from(size) >= MAX_ESP32_APP_BYTES,
                "Partition '{label}' (ota_0) size 0x{size:X} is smaller than required 0x{:X} (3 MiB)",
                MAX_ESP32_APP_BYTES
            );
            found_ota0 = true;
            break;
        }
    }
    ensure!(
        found_ota0,
        "Partition table is missing an ota_0 app partition at 0x{OFFSET_APP:X} (>= 3 MiB)"
    );
    Ok(())
}

/// Validate an ESP32-S3 binary image on disk and compute/verify its SHA-256 digest.
pub fn verify_esp32s3_image(
    path: &Path,
    kind: Esp32ImageKind,
    expected_sha256: Option<&str>,
) -> Result<VerifiedEsp32Image> {
    let expected_lower = match expected_sha256.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let lower = raw.to_ascii_lowercase();
            ensure!(
                is_lowercase_sha256(&lower),
                "Expected a valid 64-character hex SHA-256 digest"
            );
            Some(lower)
        }
        None => None,
    };

    let meta = fs::metadata(path)
        .with_context(|| format!("Failed reading image metadata for {}", path.display()))?;
    ensure!(
        meta.is_file(),
        "Image path is not a regular file: {}",
        path.display()
    );
    let size = meta.len();
    let (min_bytes, max_bytes, label) = match kind {
        Esp32ImageKind::App => (
            ESP_IMAGE_HEADER_LEN as u64,
            MAX_ESP32_APP_BYTES,
            "ESP32-S3 app image",
        ),
        Esp32ImageKind::Bootloader => (
            ESP_IMAGE_HEADER_LEN as u64,
            MAX_ESP32_BOOTLOADER_BYTES,
            "ESP32-S3 bootloader image",
        ),
        Esp32ImageKind::PartitionTable => (
            ESP_PARTITION_ENTRY_LEN as u64,
            MAX_ESP32_PARTITION_TABLE_BYTES,
            "ESP32-S3 partition table",
        ),
        Esp32ImageKind::Merged => (
            u64::from(OFFSET_APP) + ESP_IMAGE_HEADER_LEN as u64,
            MAX_ESP32_MERGED_BYTES,
            "ESP32-S3 merged flash image",
        ),
    };
    ensure!(
        size >= min_bytes && size <= max_bytes,
        "{label} size {size} bytes is outside valid bounds ({min_bytes}..={max_bytes} bytes)"
    );

    let data = fs::read(path)
        .with_context(|| format!("Failed reading {label} from {}", path.display()))?;
    ensure!(
        data.len() as u64 == size,
        "{label} size changed while reading ({} != {size})",
        data.len()
    );

    let sha256 = hex::encode(Sha256::digest(&data));
    if let Some(expected) = expected_lower {
        ensure!(
            sha256 == expected,
            "{label} SHA-256 mismatch: expected {expected}, got {sha256}"
        );
    }

    let chip_id = match kind {
        Esp32ImageKind::App => Some(validate_esp32s3_header(&data, label)?),
        Esp32ImageKind::Bootloader => Some(validate_esp32s3_header(&data, label)?),
        Esp32ImageKind::PartitionTable => {
            validate_partition_table_bytes(&data, true)?;
            None
        }
        Esp32ImageKind::Merged => {
            let bl_chip = validate_esp32s3_header(&data, "Merged bootloader header (0x0)")?;
            let pt_off = OFFSET_PARTITION_TABLE as usize;
            ensure!(
                data.len() >= pt_off + ESP_PARTITION_ENTRY_LEN,
                "Merged image does not contain partition table at 0x{OFFSET_PARTITION_TABLE:X}"
            );
            validate_partition_table_bytes(&data[pt_off..], false)?;
            let app_off = OFFSET_APP as usize;
            let app_chip =
                validate_esp32s3_header(&data[app_off..], "Merged app image header (0x20000)")?;
            ensure!(
                bl_chip == app_chip,
                "Merged bootloader chip ID 0x{bl_chip:04X} does not match app chip ID 0x{app_chip:04X}"
            );
            Some(app_chip)
        }
    };

    Ok(VerifiedEsp32Image {
        path: path.to_path_buf(),
        kind,
        sha256,
        size,
        chip_id,
    })
}

/// Information reported by a Bitaxe / NerdQAxe++ / UNA Axe device over `/api/system/info`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxeDeviceInfo {
    pub host: String,
    pub hostname: Option<String>,
    pub board_model: Option<String>,
    pub asic_model: Option<String>,
    pub version: Option<String>,
    pub free_heap: Option<u64>,
    pub stratum_url: Option<String>,
    pub frequency_mhz: Option<f64>,
    pub core_voltage_mv: Option<f64>,
    pub temp_c: Option<f64>,
    pub raw_json: Value,
}

/// Report returned after a successful HTTP OTA flash of an Axe device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxeOtaReport {
    pub host: String,
    pub device: AxeDeviceInfo,
    pub sha256: String,
    pub bytes_sent: u64,
    pub http_status: u16,
}

fn axe_http_agent(timeout: Duration) -> ureq::Agent {
    ensure_crypto_provider();
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(timeout))
        .tls_config(tls)
        .user_agent(format!("una-flash/{CURRENT_VERSION}"))
        .build();
    ureq::Agent::new_with_config(config)
}

/// Normalize a user-provided host or base URL (`192.168.7.1`, `bitaxe.local`, `http://192.168.1.50`)
/// into a validated root HTTP(S) [`Url`].
pub fn normalize_axe_base_url(host: &str) -> Result<Url> {
    let trimmed = host.trim();
    ensure!(
        !trimmed.is_empty(),
        "Enter an Axe device IP address or hostname"
    );
    ensure!(
        !trimmed.bytes().any(|b| b < 0x20 || b == 0x7f),
        "Device host contains invalid control characters"
    );

    let candidate = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    };
    let mut url = Url::parse(&candidate)
        .with_context(|| format!("Invalid Axe device host or URL: {host}"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "Unsupported URL scheme '{}' (expected http or https)",
        url.scheme()
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "Device URL must not include embedded credentials"
    );
    ensure!(
        url.query().is_none() && url.fragment().is_none(),
        "Device URL must not include query parameters or fragments"
    );
    ensure!(
        url.path().is_empty() || url.path() == "/",
        "Device URL must not include a path ('{}')",
        url.path()
    );
    ensure!(
        url.host_str().is_some_and(|h| !h.is_empty()),
        "Device URL is missing a host"
    );
    url.set_path("/");
    Ok(url)
}

fn read_bounded_body(response: ureq::http::Response<ureq::Body>, limit: u64) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .context("Failed reading HTTP response body from device")?;
    ensure!(
        (buf.len() as u64) <= limit,
        "HTTP response body exceeded {limit} bytes"
    );
    Ok(buf)
}

fn read_error_snippet(response: ureq::http::Response<ureq::Body>) -> String {
    let mut buf = Vec::new();
    let _ = response
        .into_body()
        .into_reader()
        .take(MAX_ERROR_BODY_BYTES)
        .read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).trim().to_owned()
}

fn first_str(val: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| val.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Probe a Bitaxe / NerdQAxe++ / UNA Axe device via `GET /api/system/info`.
pub fn probe_axe_device(host: &str) -> Result<AxeDeviceInfo> {
    let base = normalize_axe_base_url(host)?;
    let url = base
        .join("/api/system/info")
        .context("Failed building /api/system/info URL")?;
    let agent = axe_http_agent(Duration::from_secs(10));
    let response = agent
        .get(url.as_str())
        .call()
        .map_err(|e| anyhow!("Failed connecting to Axe device at {url}: {e}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        let snippet = read_error_snippet(response);
        if snippet.is_empty() {
            bail!("Device at {url} returned HTTP {status}");
        }
        bail!("Device at {url} returned HTTP {status}: {snippet}");
    }
    let body = read_bounded_body(response, MAX_AXE_INFO_BYTES)?;
    let raw_json: Value =
        serde_json::from_slice(&body).context("Device /api/system/info returned invalid JSON")?;
    ensure!(
        raw_json.is_object(),
        "Device /api/system/info did not return a JSON object"
    );

    Ok(AxeDeviceInfo {
        host: base.as_str().trim_end_matches('/').to_owned(),
        hostname: first_str(&raw_json, &["hostname", "hostName"]),
        board_model: first_str(&raw_json, &["boardModel", "boardVersion", "deviceModel"]),
        asic_model: first_str(&raw_json, &["ASICModel", "asicModel"]),
        version: first_str(&raw_json, &["version", "axeOSVersion"]),
        free_heap: raw_json.get("freeHeap").and_then(Value::as_u64),
        stratum_url: first_str(&raw_json, &["stratumURL", "stratumUrl"]),
        frequency_mhz: raw_json.get("frequency").and_then(Value::as_f64),
        core_voltage_mv: raw_json.get("coreVoltage").and_then(Value::as_f64),
        temp_c: raw_json.get("temp").and_then(Value::as_f64),
        raw_json,
    })
}

/// Request that the Axe device reboot into ESP32-S3 USB ROM bootloader mode via `POST /api/v1/bootloader`.
pub fn enter_axe_bootloader(host: &str) -> Result<()> {
    let base = normalize_axe_base_url(host)?;
    let url = base
        .join("/api/v1/bootloader")
        .context("Failed building /api/v1/bootloader URL")?;
    let agent = axe_http_agent(Duration::from_secs(10));
    let response = agent
        .post(url.as_str())
        .send_empty()
        .map_err(|e| anyhow!("Failed requesting bootloader mode at {url}: {e}"))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let snippet = read_error_snippet(response);
        if snippet.is_empty() {
            bail!("Device at {url} rejected bootloader request with HTTP {status}");
        }
        bail!("Device at {url} rejected bootloader request with HTTP {status}: {snippet}");
    }
    Ok(())
}

struct ProgressReader<R, F> {
    inner: R,
    sent: u64,
    total: u64,
    on_progress: F,
}

impl<R: Read, F: FnMut(u64, u64)> Read for ProgressReader<R, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.sent = self.sent.saturating_add(n as u64);
            (self.on_progress)(self.sent.min(self.total), self.total);
        }
        Ok(n)
    }
}

/// Verify an ESP32-S3 application binary, probe the target device, and flash it via HTTP `POST /api/system/OTA`.
pub fn ota_flash_axe_device(
    host: &str,
    app_path: &Path,
    expected_sha256: Option<&str>,
    mut progress: impl FnMut(u64, u64),
) -> Result<AxeOtaReport> {
    let verified = verify_esp32s3_image(app_path, Esp32ImageKind::App, expected_sha256)?;
    let device = probe_axe_device(host)?;
    let base = normalize_axe_base_url(host)?;
    let url = base
        .join("/api/system/OTA")
        .context("Failed building /api/system/OTA URL")?;

    let file = File::open(app_path)
        .with_context(|| format!("Failed opening app binary {}", app_path.display()))?;
    let total = verified.size;
    progress(0, total);

    let mut reader = ProgressReader {
        inner: file.take(total),
        sent: 0,
        total,
        on_progress: &mut progress,
    };

    let agent = axe_http_agent(Duration::from_secs(180));
    let response = agent
        .post(url.as_str())
        .header("Content-Type", "application/octet-stream")
        .header("Content-Length", &total.to_string())
        .send(ureq::SendBody::from_reader(&mut reader))
        .map_err(|e| anyhow!("HTTP OTA upload to {url} failed: {e}"))?;

    let sent = reader.sent;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let snippet = read_error_snippet(response);
        if snippet.is_empty() {
            bail!("Device at {url} rejected OTA image with HTTP {status}");
        }
        bail!("Device at {url} rejected OTA image with HTTP {status}: {snippet}");
    }
    ensure!(
        sent == total,
        "Incomplete OTA upload to {url}: sent {sent} of {total} bytes"
    );
    progress(total, total);

    Ok(AxeOtaReport {
        host: device.host.clone(),
        device,
        sha256: verified.sha256,
        bytes_sent: sent,
        http_status: status,
    })
}

/// Detected desktop serial port metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SerialPortInfo {
    pub port: String,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub product: Option<String>,
    pub manufacturer: Option<String>,
    pub likely_esp32: bool,
}

/// Plan describing which verified ESP32-S3 binaries to flash over USB-C serial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsbFlashPlan {
    /// Full factory merged image written at `0x0` (overwrites NVS/settings).
    Merged {
        merged_path: PathBuf,
        expected_sha256: Option<String>,
    },
    /// 3-part flash (`0x0` bootloader, `0x8000` partition table, `0x20000` app) that skips `0x9000` NVS.
    PreserveNvs {
        bootloader_path: PathBuf,
        partition_table_path: PathBuf,
        app_path: PathBuf,
        expected_app_sha256: Option<String>,
    },
}

/// Report returned after a successful USB-C serial flash of an ESP32-S3 board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxeUsbReport {
    pub port: String,
    pub baud: u32,
    pub mode: String,
    pub chip: String,
    pub bytes_written: u64,
    pub app_sha256: Option<String>,
    pub merged_sha256: Option<String>,
}

/// List available serial ports, sorting likely ESP32-S3 USB-C adapters first.
#[cfg(not(target_os = "android"))]
pub fn list_esp32_ports() -> Result<Vec<SerialPortInfo>> {
    let ports = serialport::available_ports().context("Failed enumerating serial ports")?;
    let mut infos: Vec<SerialPortInfo> = ports
        .into_iter()
        .map(|p| match p.port_type {
            serialport::SerialPortType::UsbPort(u) => {
                let likely_esp32 = matches!(u.vid, 0x303A | 0x10C4 | 0x1A86 | 0x0403);
                SerialPortInfo {
                    port: p.port_name,
                    vid: Some(u.vid),
                    pid: Some(u.pid),
                    product: u.product,
                    manufacturer: u.manufacturer,
                    likely_esp32,
                }
            }
            _ => SerialPortInfo {
                port: p.port_name,
                vid: None,
                pid: None,
                product: None,
                manufacturer: None,
                likely_esp32: false,
            },
        })
        .collect();

    infos.sort_by(|a, b| {
        b.likely_esp32
            .cmp(&a.likely_esp32)
            .then_with(|| (b.vid == Some(0x303A)).cmp(&(a.vid == Some(0x303A))))
            .then_with(|| a.port.cmp(&b.port))
    });
    Ok(infos)
}

/// Serial port enumeration is not available on Android (use HTTP OTA over Wi-Fi or `192.168.7.1`).
#[cfg(target_os = "android")]
pub fn list_esp32_ports() -> Result<Vec<SerialPortInfo>> {
    Ok(Vec::new())
}

#[cfg(not(target_os = "android"))]
struct VerifiedUsbSegments {
    mode: &'static str,
    segments: Vec<(u32, Vec<u8>)>,
    total_bytes: u64,
    app_sha256: Option<String>,
    merged_sha256: Option<String>,
}

#[cfg(not(target_os = "android"))]
fn pad_segment_4(mut data: Vec<u8>) -> Vec<u8> {
    let rem = data.len() % 4;
    if rem != 0 {
        data.resize(data.len() + (4 - rem), 0xFF);
    }
    data
}

#[cfg(not(target_os = "android"))]
fn prepare_usb_segments(plan: &UsbFlashPlan) -> Result<VerifiedUsbSegments> {
    match plan {
        UsbFlashPlan::Merged {
            merged_path,
            expected_sha256,
        } => {
            let verified = verify_esp32s3_image(
                merged_path,
                Esp32ImageKind::Merged,
                expected_sha256.as_deref(),
            )?;
            let raw = fs::read(merged_path).with_context(|| {
                format!("Failed reading merged image {}", merged_path.display())
            })?;
            let total_bytes = raw.len() as u64;
            Ok(VerifiedUsbSegments {
                mode: "merged",
                segments: vec![(OFFSET_BOOTLOADER, pad_segment_4(raw))],
                total_bytes,
                app_sha256: None,
                merged_sha256: Some(verified.sha256),
            })
        }
        UsbFlashPlan::PreserveNvs {
            bootloader_path,
            partition_table_path,
            app_path,
            expected_app_sha256,
        } => {
            let _bl = verify_esp32s3_image(bootloader_path, Esp32ImageKind::Bootloader, None)?;
            let _pt =
                verify_esp32s3_image(partition_table_path, Esp32ImageKind::PartitionTable, None)?;
            let app = verify_esp32s3_image(
                app_path,
                Esp32ImageKind::App,
                expected_app_sha256.as_deref(),
            )?;
            let bl_bytes = fs::read(bootloader_path).with_context(|| {
                format!("Failed reading bootloader {}", bootloader_path.display())
            })?;
            let pt_bytes = fs::read(partition_table_path).with_context(|| {
                format!(
                    "Failed reading partition table {}",
                    partition_table_path.display()
                )
            })?;
            let app_bytes = fs::read(app_path)
                .with_context(|| format!("Failed reading app image {}", app_path.display()))?;
            let total_bytes = (bl_bytes.len() + pt_bytes.len() + app_bytes.len()) as u64;
            Ok(VerifiedUsbSegments {
                mode: "preserve-nvs",
                segments: vec![
                    (OFFSET_BOOTLOADER, pad_segment_4(bl_bytes)),
                    (OFFSET_PARTITION_TABLE, pad_segment_4(pt_bytes)),
                    (OFFSET_APP, pad_segment_4(app_bytes)),
                ],
                total_bytes,
                app_sha256: Some(app.sha256),
                merged_sha256: None,
            })
        }
    }
}

#[cfg(not(target_os = "android"))]
struct FlashProgressBridge<'a, F> {
    segment_sizes: Vec<(u32, u64)>,
    total_bytes: u64,
    completed_bytes: u64,
    current_addr: u32,
    current_segment_bytes: u64,
    current_chunks: usize,
    on_progress: &'a mut F,
}

#[cfg(not(target_os = "android"))]
impl<F: FnMut(&str, u64, u64)> espflash::target::ProgressCallbacks for FlashProgressBridge<'_, F> {
    fn init(&mut self, addr: u32, total: usize) {
        self.current_addr = addr;
        self.current_chunks = total.max(1);
        self.current_segment_bytes = self
            .segment_sizes
            .iter()
            .find(|(a, _)| *a == addr)
            .map(|(_, s)| *s)
            .unwrap_or(0);
        let stage = format!("flashing_0x{addr:x}");
        (self.on_progress)(&stage, self.completed_bytes, self.total_bytes);
    }

    fn update(&mut self, current: usize) {
        let seg_done = self.current_segment_bytes.saturating_mul(current as u64)
            / (self.current_chunks as u64);
        let done = self
            .completed_bytes
            .saturating_add(seg_done)
            .min(self.total_bytes);
        let stage = format!("flashing_0x{:x}", self.current_addr);
        (self.on_progress)(&stage, done, self.total_bytes);
    }

    fn verifying(&mut self) {
        let done = self
            .completed_bytes
            .saturating_add(self.current_segment_bytes)
            .min(self.total_bytes);
        (self.on_progress)("verifying", done, self.total_bytes);
    }

    fn finish(&mut self, _skipped: bool) {
        self.completed_bytes = self
            .completed_bytes
            .saturating_add(self.current_segment_bytes)
            .min(self.total_bytes);
        let stage = format!("flashed_0x{:x}", self.current_addr);
        (self.on_progress)(&stage, self.completed_bytes, self.total_bytes);
    }
}

/// Validate ESP32-S3 binaries and flash them over USB-C serial using `espflash`.
#[cfg(not(target_os = "android"))]
pub fn serial_flash_esp32s3(
    port: &str,
    baud: u32,
    plan: &UsbFlashPlan,
    mut progress: impl FnMut(&str, u64, u64),
) -> Result<AxeUsbReport> {
    use espflash::{
        connection::{Connection, ResetAfterOperation, ResetBeforeOperation},
        flasher::Flasher,
        image_format::Segment,
        target::Chip,
    };
    use std::borrow::Cow;

    let port = port.trim();
    ensure!(
        !port.is_empty(),
        "Specify a serial port (e.g. /dev/ttyACM0 or COM3)"
    );
    ensure!(
        (9600..=2_000_000).contains(&baud),
        "Serial baud rate {baud} is out of supported range (9600..=2000000)"
    );

    // Validate EVERY image BEFORE opening the serial port.
    progress("validating", 0, 1);
    let prepared = prepare_usb_segments(plan)?;

    let usb_info = serialport::available_ports()
        .ok()
        .and_then(|ports| {
            ports.into_iter().find_map(|p| {
                if p.port_name == port {
                    match p.port_type {
                        serialport::SerialPortType::UsbPort(u) => Some(u),
                        _ => None,
                    }
                } else {
                    None
                }
            })
        })
        .unwrap_or(serialport::UsbPortInfo {
            vid: 0,
            pid: 0,
            serial_number: None,
            manufacturer: None,
            product: None,
        });

    progress("connecting", 0, prepared.total_bytes);
    let serial = serialport::new(port, 115_200)
        .timeout(Duration::from_secs(3))
        .open_native()
        .with_context(|| format!("Failed opening serial port {port}"))?;

    let connection = Connection::new(
        serial,
        usb_info,
        ResetAfterOperation::NoResetNoStub,
        ResetBeforeOperation::DefaultReset,
        baud,
    );

    let mut flasher = Flasher::connect(
        connection,
        true,
        true,
        false,
        Some(Chip::Esp32s3),
        Some(baud),
    )
    .map_err(|e| anyhow!("Failed connecting to ESP32-S3 bootloader on {port}: {e}"))?;

    ensure!(
        flasher.chip() == Chip::Esp32s3,
        "Connected chip {:?} is not an ESP32-S3",
        flasher.chip()
    );

    let segment_sizes: Vec<(u32, u64)> = prepared
        .segments
        .iter()
        .map(|(addr, bytes)| (*addr, bytes.len() as u64))
        .collect();
    let segments: Vec<Segment<'_>> = prepared
        .segments
        .iter()
        .map(|(addr, bytes)| Segment {
            addr: *addr,
            data: Cow::Borrowed(bytes.as_slice()),
        })
        .collect();

    let mut bridge = FlashProgressBridge {
        segment_sizes,
        total_bytes: prepared.total_bytes,
        completed_bytes: 0,
        current_addr: 0,
        current_segment_bytes: 0,
        current_chunks: 1,
        on_progress: &mut progress,
    };

    flasher
        .write_bins_to_flash(&segments, &mut bridge)
        .map_err(|e| anyhow!("Failed writing ESP32-S3 flash on {port}: {e}"))?;

    // Clear ESP32-S3 RTC_CNTL_OPTION1_REG force-download bit so boards entered via
    // /api/v1/bootloader boot into the newly flashed firmware instead of download mode.
    progress("resetting", prepared.total_bytes, prepared.total_bytes);
    if !flasher.secure_download_mode() {
        let _ = flasher.connection().write_reg(
            ESP32S3_RTC_CNTL_OPTION1_REG,
            0,
            Some(ESP32S3_FORCE_DOWNLOAD_BOOT_MASK),
        );
        let use_wdt = Chip::Esp32s3
            .is_using_usb_otg(flasher.connection())
            .unwrap_or(false);
        if use_wdt {
            if Chip::Esp32s3.rtc_wdt_reset(flasher.connection()).is_err() {
                let _ = flasher.connection().reset();
            }
        } else {
            let _ = flasher.connection().reset();
        }
    } else {
        let _ = flasher.connection().reset();
    }

    progress("done", prepared.total_bytes, prepared.total_bytes);
    Ok(AxeUsbReport {
        port: port.to_owned(),
        baud,
        mode: prepared.mode.to_owned(),
        chip: "esp32s3".to_owned(),
        bytes_written: prepared.total_bytes,
        app_sha256: prepared.app_sha256,
        merged_sha256: prepared.merged_sha256,
    })
}

/// Android stub for USB-C serial flashing (desktop-only).
#[cfg(target_os = "android")]
pub fn serial_flash_esp32s3(
    _port: &str,
    _baud: u32,
    plan: &UsbFlashPlan,
    _progress: impl FnMut(&str, u64, u64),
) -> Result<AxeUsbReport> {
    // Still validate image arguments consistently if called programmatically.
    match plan {
        UsbFlashPlan::Merged {
            merged_path,
            expected_sha256,
        } => {
            verify_esp32s3_image(
                merged_path,
                Esp32ImageKind::Merged,
                expected_sha256.as_deref(),
            )?;
        }
        UsbFlashPlan::PreserveNvs {
            bootloader_path,
            partition_table_path,
            app_path,
            expected_app_sha256,
        } => {
            verify_esp32s3_image(bootloader_path, Esp32ImageKind::Bootloader, None)?;
            verify_esp32s3_image(partition_table_path, Esp32ImageKind::PartitionTable, None)?;
            verify_esp32s3_image(
                app_path,
                Esp32ImageKind::App,
                expected_app_sha256.as_deref(),
            )?;
        }
    }
    bail!(
        "USB-C serial flashing is supported on Desktop (Linux, macOS, Windows); on Android use HTTP OTA over Wi-Fi or USB-C (192.168.7.1)."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    fn make_esp32_image(chip_id: u16, total_len: usize) -> Vec<u8> {
        let mut buf = vec![0u8; total_len.max(ESP_IMAGE_HEADER_LEN)];
        buf[0] = ESP_IMAGE_MAGIC;
        buf[1] = 1; // segment_count
        buf[12..14].copy_from_slice(&chip_id.to_le_bytes());
        buf
    }

    fn make_partition_entry(
        ptype: u8,
        subtype: u8,
        offset: u32,
        size: u32,
        label: &str,
    ) -> [u8; 32] {
        let mut entry = [0u8; 32];
        entry[0..2].copy_from_slice(&ESP_PARTITION_MAGIC.to_le_bytes());
        entry[2] = ptype;
        entry[3] = subtype;
        entry[4..8].copy_from_slice(&offset.to_le_bytes());
        entry[8..12].copy_from_slice(&size.to_le_bytes());
        let bytes = label.as_bytes();
        let copy_len = bytes.len().min(15);
        entry[12..12 + copy_len].copy_from_slice(&bytes[..copy_len]);
        entry
    }

    fn make_valid_partition_table() -> Vec<u8> {
        let mut pt = Vec::new();
        pt.extend_from_slice(&make_partition_entry(0x01, 0x02, 0x9000, 0x6000, "nvs"));
        pt.extend_from_slice(&make_partition_entry(
            0x00,
            0x10,
            OFFSET_APP,
            MAX_ESP32_APP_BYTES as u32,
            "ota_0",
        ));
        pt.extend_from_slice(&make_partition_entry(
            0x00,
            0x11,
            OFFSET_APP + MAX_ESP32_APP_BYTES as u32,
            MAX_ESP32_APP_BYTES as u32,
            "ota_1",
        ));
        pt.resize(0x1000, 0xFF);
        pt
    }

    fn make_valid_merged_image() -> Vec<u8> {
        let mut merged = vec![0xFFu8; OFFSET_APP as usize + 512];
        let bl = make_esp32_image(ESP32S3_CHIP_ID, 64);
        let pt = make_valid_partition_table();
        let app = make_esp32_image(ESP32S3_CHIP_ID, 512);
        merged[0..bl.len()].copy_from_slice(&bl);
        merged[OFFSET_PARTITION_TABLE as usize..OFFSET_PARTITION_TABLE as usize + pt.len()]
            .copy_from_slice(&pt);
        merged[OFFSET_APP as usize..OFFSET_APP as usize + app.len()].copy_from_slice(&app);
        merged
    }

    #[test]
    fn verifies_valid_and_rejects_invalid_esp32s3_images() {
        let dir = tempfile::tempdir().unwrap();

        // Valid app + SHA-256 verification
        let app_bytes = make_esp32_image(ESP32S3_CHIP_ID, 1024);
        let app_sha = hex::encode(Sha256::digest(&app_bytes));
        let app_path = dir.path().join("una-axe-esp32s3.bin");
        fs::write(&app_path, &app_bytes).unwrap();
        let verified =
            verify_esp32s3_image(&app_path, Esp32ImageKind::App, Some(&app_sha)).unwrap();
        assert_eq!(verified.sha256, app_sha);
        assert_eq!(verified.chip_id, Some(ESP32S3_CHIP_ID));
        assert_eq!(verified.size, 1024);

        // Wrong SHA-256 rejected
        let wrong_sha = "0".repeat(64);
        assert!(verify_esp32s3_image(&app_path, Esp32ImageKind::App, Some(&wrong_sha)).is_err());

        // Wrong chip ID (ESP32 = 0x0000) rejected
        let esp32_app = dir.path().join("wrong-chip.bin");
        fs::write(&esp32_app, make_esp32_image(0x0000, 1024)).unwrap();
        assert!(verify_esp32s3_image(&esp32_app, Esp32ImageKind::App, None).is_err());

        // Wrong magic byte rejected
        let mut bad_magic = app_bytes.clone();
        bad_magic[0] = 0x00;
        let bad_magic_path = dir.path().join("bad-magic.bin");
        fs::write(&bad_magic_path, &bad_magic).unwrap();
        assert!(verify_esp32s3_image(&bad_magic_path, Esp32ImageKind::App, None).is_err());

        // Valid bootloader
        let bl_path = dir.path().join("bootloader.bin");
        fs::write(&bl_path, make_esp32_image(ESP32S3_CHIP_ID, 16 * 1024)).unwrap();
        assert!(verify_esp32s3_image(&bl_path, Esp32ImageKind::Bootloader, None).is_ok());

        // Valid partition table with ota_0 @ 0x20000 >= 3 MiB
        let pt_path = dir.path().join("partition-table.bin");
        fs::write(&pt_path, make_valid_partition_table()).unwrap();
        let pt_v = verify_esp32s3_image(&pt_path, Esp32ImageKind::PartitionTable, None).unwrap();
        assert_eq!(pt_v.chip_id, None);

        // Partition table missing ota_0 rejected
        let mut no_ota = Vec::new();
        no_ota.extend_from_slice(&make_partition_entry(0x01, 0x02, 0x9000, 0x6000, "nvs"));
        no_ota.extend_from_slice(&make_partition_entry(
            0x00, 0x00, 0x10000, 0x100000, "factory",
        ));
        let no_ota_path = dir.path().join("pt-no-ota.bin");
        fs::write(&no_ota_path, &no_ota).unwrap();
        assert!(verify_esp32s3_image(&no_ota_path, Esp32ImageKind::PartitionTable, None).is_err());

        // Partition table with undersized ota_0 rejected
        let mut small_ota = Vec::new();
        small_ota.extend_from_slice(&make_partition_entry(
            0x00, 0x10, OFFSET_APP, 0x100000, "ota_0",
        ));
        let small_ota_path = dir.path().join("pt-small-ota.bin");
        fs::write(&small_ota_path, &small_ota).unwrap();
        assert!(
            verify_esp32s3_image(&small_ota_path, Esp32ImageKind::PartitionTable, None).is_err()
        );

        // Valid merged image
        let merged = make_valid_merged_image();
        let merged_path = dir.path().join("una-axe-esp32s3-merged.bin");
        fs::write(&merged_path, &merged).unwrap();
        let mv = verify_esp32s3_image(&merged_path, Esp32ImageKind::Merged, None).unwrap();
        assert_eq!(mv.chip_id, Some(ESP32S3_CHIP_ID));

        // Merged image with corrupted app chip ID at 0x20000 rejected
        let mut bad_merged = merged.clone();
        bad_merged[OFFSET_APP as usize + 12..OFFSET_APP as usize + 14]
            .copy_from_slice(&0x0005u16.to_le_bytes());
        let bad_merged_path = dir.path().join("bad-merged.bin");
        fs::write(&bad_merged_path, &bad_merged).unwrap();
        assert!(verify_esp32s3_image(&bad_merged_path, Esp32ImageKind::Merged, None).is_err());
    }

    #[test]
    fn normalizes_and_validates_axe_urls() {
        assert_eq!(
            normalize_axe_base_url("192.168.7.1").unwrap().as_str(),
            "http://192.168.7.1/"
        );
        assert_eq!(
            normalize_axe_base_url("bitaxe.local").unwrap().as_str(),
            "http://bitaxe.local/"
        );
        assert_eq!(
            normalize_axe_base_url("http://192.168.1.50:8080")
                .unwrap()
                .as_str(),
            "http://192.168.1.50:8080/"
        );
        assert!(normalize_axe_base_url("").is_err());
        assert!(normalize_axe_base_url("ftp://192.168.7.1").is_err());
        assert!(normalize_axe_base_url("http://user:pass@192.168.7.1").is_err());
        assert!(normalize_axe_base_url("http://192.168.7.1/api/system/OTA").is_err());
        assert!(normalize_axe_base_url("http://192.168.7.1/?a=1").is_err());
    }

    struct MockRequest {
        method: String,
        path: String,
        content_length: Option<usize>,
        body: Vec<u8>,
    }

    fn spawn_axe_mock_server(
        responses: Vec<(u16, &'static str, Vec<u8>)>,
    ) -> (String, thread::JoinHandle<Vec<MockRequest>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut recorded = Vec::new();
            for (status, content_type, resp_body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let path = parts.next().unwrap_or("").to_owned();

                let mut content_length: Option<usize> = None;
                let mut chunked = false;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line == "\n" || line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        let key = k.trim().to_ascii_lowercase();
                        let val = v.trim().to_ascii_lowercase();
                        if key == "content-length" {
                            content_length = val.parse().ok();
                        } else if key == "transfer-encoding" && val.contains("chunked") {
                            chunked = true;
                        }
                    }
                }

                let mut body = Vec::new();
                if let Some(len) = content_length {
                    body.resize(len, 0);
                    reader.read_exact(&mut body).unwrap();
                } else if chunked {
                    loop {
                        let mut size_line = String::new();
                        reader.read_line(&mut size_line).unwrap();
                        let chunk_size = usize::from_str_radix(size_line.trim(), 16).unwrap_or(0);
                        if chunk_size == 0 {
                            let mut crlf = String::new();
                            let _ = reader.read_line(&mut crlf);
                            break;
                        }
                        let start = body.len();
                        body.resize(start + chunk_size, 0);
                        reader.read_exact(&mut body[start..]).unwrap();
                        let mut crlf = String::new();
                        let _ = reader.read_line(&mut crlf);
                    }
                }

                recorded.push(MockRequest {
                    method,
                    path,
                    content_length,
                    body,
                });

                let reason = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let header = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(&resp_body).unwrap();
                stream.flush().unwrap();
            }
            recorded
        });
        (format!("http://{}", addr), handle)
    }

    #[test]
    fn mock_http_probe_bootloader_and_ota_streaming() {
        let info_json = br#"{
            "hostname": "nerdqaxe-01",
            "boardModel": "NerdQAxe++",
            "ASICModel": "BM1370",
            "version": "1.0.36",
            "freeHeap": 142000,
            "stratumURL": "stratum.unahash.com",
            "frequency": 600,
            "coreVoltage": 1150,
            "temp": 58.5
        }"#;

        let dir = tempfile::tempdir().unwrap();
        let app_bytes = make_esp32_image(ESP32S3_CHIP_ID, 64 * 1024 + 123);
        let app_sha = hex::encode(Sha256::digest(&app_bytes));
        let app_path = dir.path().join("una-axe-esp32s3.bin");
        fs::write(&app_path, &app_bytes).unwrap();

        let (base_url, handle) = spawn_axe_mock_server(vec![
            (200, "application/json", info_json.to_vec()),
            (200, "text/plain", b"Rebooting to bootloader".to_vec()),
            // ota_flash_axe_device probes info, then POSTs OTA
            (200, "application/json", info_json.to_vec()),
            (200, "text/plain", b"OTA OK".to_vec()),
            // second OTA attempt fails with HTTP 500
            (200, "application/json", info_json.to_vec()),
            (500, "text/plain", b"ESP_ERR_OTA_VALIDATE_FAILED".to_vec()),
        ]);

        let info = probe_axe_device(&base_url).unwrap();
        assert_eq!(info.hostname.as_deref(), Some("nerdqaxe-01"));
        assert_eq!(info.board_model.as_deref(), Some("NerdQAxe++"));
        assert_eq!(info.asic_model.as_deref(), Some("BM1370"));
        assert_eq!(info.version.as_deref(), Some("1.0.36"));
        assert_eq!(info.free_heap, Some(142000));
        assert_eq!(info.temp_c, Some(58.5));

        enter_axe_bootloader(&base_url).unwrap();

        let mut progress_events = Vec::new();
        let report = ota_flash_axe_device(&base_url, &app_path, Some(&app_sha), |done, total| {
            progress_events.push((done, total));
        })
        .unwrap();
        assert_eq!(report.http_status, 200);
        assert_eq!(report.bytes_sent, app_bytes.len() as u64);
        assert_eq!(report.sha256, app_sha);
        assert!(progress_events.len() >= 2);
        assert_eq!(
            progress_events.first().copied(),
            Some((0, app_bytes.len() as u64))
        );
        assert_eq!(
            progress_events.last().copied(),
            Some((app_bytes.len() as u64, app_bytes.len() as u64))
        );

        let err = ota_flash_axe_device(&base_url, &app_path, None, |_, _| {}).unwrap_err();
        assert!(err.to_string().contains("500"));
        assert!(err.to_string().contains("ESP_ERR_OTA_VALIDATE_FAILED"));

        let recorded = handle.join().unwrap();
        assert_eq!(recorded.len(), 6);
        assert_eq!(recorded[0].method, "GET");
        assert_eq!(recorded[0].path, "/api/system/info");
        assert_eq!(recorded[1].method, "POST");
        assert_eq!(recorded[1].path, "/api/v1/bootloader");
        assert_eq!(recorded[3].method, "POST");
        assert_eq!(recorded[3].path, "/api/system/OTA");
        assert_eq!(recorded[3].content_length, Some(app_bytes.len()));
        assert_eq!(recorded[3].body, app_bytes);
    }

    #[test]
    fn serial_flash_validates_images_before_opening_port() {
        let dir = tempfile::tempdir().unwrap();
        let bad_file = dir.path().join("not-esp32s3.bin");
        fs::write(&bad_file, b"invalid payload").unwrap();
        let plan = UsbFlashPlan::Merged {
            merged_path: bad_file,
            expected_sha256: None,
        };
        let err = serial_flash_esp32s3("/dev/nonexistent-esp-port", 460_800, &plan, |_, _, _| {})
            .unwrap_err();
        assert!(
            err.to_string().contains("outside valid bounds"),
            "expected pre-port image validation error, got: {err:#}"
        );
    }
}
