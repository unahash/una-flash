//! Live `hub.unahash.com` catalog client and SHA-256-verified artifact downloader.
use anyhow::{anyhow, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;
use url::Url;

pub const DEFAULT_CATALOG_ORIGIN: &str = "https://hub.unahash.com";
pub const OCI_CATALOG_INDEX_REPO: &str = "una/catalog/index";
pub const OCI_CATALOG_INDEX_TAG: &str = "latest";
pub const MAX_CATALOG_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_FIRMWARE_BYTES: u64 = 96 * 1024 * 1024;
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const CATALOG_INDEX_PATH: &str = "/catalog/index.json";
pub const UNA_AXE_CATALOG_PATH: &str = "/catalog/una-axe.json";
pub const UNAFLASH_PATH: &str = "/catalog/unaflash.json";

const OCI_MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_TITLE_ANNOTATION: &str = "org.opencontainers.image.title";
const OCI_MANIFEST_CACHE_TTL: Duration = Duration::from_secs(10);

const MAX_DOWNLOAD_ATTEMPTS: u32 = 8;
const MAX_DOWNLOAD_TOTAL_REQUESTS: u32 = 24;
const DOWNLOAD_PROGRESS_RESET_BYTES: u64 = 64 * 1024;
const DOWNLOAD_RETRY_BASE_MS: u64 = 300;
const DOWNLOAD_RETRY_MAX_MS: u64 = 2_000;
const MAX_FETCH_ATTEMPTS: u32 = 3;
const FETCH_RETRY_BASE_MS: u64 = 300;

#[derive(Debug, Clone, Deserialize)]
struct OciIndexManifest {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    #[serde(default)]
    layers: Vec<OciLayer>,
}

#[derive(Debug, Clone, Deserialize)]
struct OciLayer {
    digest: String,
    size: u64,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
}

type ManifestCacheMap = BTreeMap<String, (Instant, OciIndexManifest)>;

fn oci_manifest_cache() -> &'static Mutex<ManifestCacheMap> {
    static CACHE: OnceLock<Mutex<ManifestCacheMap>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSectionRef {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    pub layer: String,
    pub path: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub channels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogIndex {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(rename = "generatedAt", default)]
    pub generated_at: String,
    #[serde(default)]
    pub sections: BTreeMap<String, CatalogSectionRef>,
}

impl CatalogIndex {
    pub fn asic_sections(&self) -> Vec<(&str, &CatalogSectionRef)> {
        self.sections
            .iter()
            .filter(|(_, section)| section.kind.eq_ignore_ascii_case("asic"))
            .map(|(k, v)| (k.as_str(), v))
            .collect()
    }

    pub fn section_for_asic_family(&self, family: &str) -> Option<&CatalogSectionRef> {
        let key = format!("asic-{}", family.to_ascii_lowercase());
        if let Some(section) = self.sections.get(&key) {
            if section.kind.eq_ignore_ascii_case("asic") {
                return Some(section);
            }
        }
        self.sections.values().find(|section| {
            section.kind.eq_ignore_ascii_case("asic")
                && section
                    .family
                    .as_deref()
                    .is_some_and(|f| f.eq_ignore_ascii_case(family))
        })
    }

    pub fn family_for_model(&self, model_id: &str) -> Option<&str> {
        for (key, section) in self.asic_sections() {
            if section
                .models
                .iter()
                .any(|m| m.eq_ignore_ascii_case(model_id))
            {
                return section
                    .family
                    .as_deref()
                    .or_else(|| key.strip_prefix("asic-"));
            }
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsicChannelRelease {
    pub version: String,
    #[serde(default)]
    pub release: u64,
    #[serde(rename = "publishedAt", default)]
    pub published_at: String,
    #[serde(rename = "ociRef", default, skip_serializing_if = "Option::is_none")]
    pub oci_ref: Option<String>,
    #[serde(rename = "manualNand")]
    pub manual_nand: ArtifactRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rootfs: Option<ArtifactRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsicFamilyCatalog {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub family: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(rename = "ociRepo", default)]
    pub oci_repo: String,
    #[serde(default)]
    pub channels: BTreeMap<String, AsicChannelRelease>,
}

impl AsicFamilyCatalog {
    /// Return channel releases ordered with `stable` first, then `rc`, then any remaining channels.
    pub fn ordered_releases(&self) -> Vec<(&str, &AsicChannelRelease)> {
        let mut entries: Vec<(&str, &AsicChannelRelease)> = self
            .channels
            .iter()
            .map(|(ch, rel)| (ch.as_str(), rel))
            .collect();
        entries.sort_by(|(ch_a, _), (ch_b, _)| {
            channel_rank(ch_a)
                .cmp(&channel_rank(ch_b))
                .then_with(|| ch_a.cmp(ch_b))
        });
        entries
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Esp32Model {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Esp32Artifact {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Esp32Release {
    pub id: String,
    pub version: String,
    pub channel: String,
    pub kind: String,
    pub chip: String,
    #[serde(default)]
    pub boards: Vec<String>,
    pub app: Esp32Artifact,
    pub merged: Esp32Artifact,
    #[serde(default)]
    pub bootloader: Option<Esp32Artifact>,
    #[serde(rename = "partitionTable", default)]
    pub partition_table: Option<Esp32Artifact>,
    #[serde(rename = "ociRef", default, skip_serializing_if = "Option::is_none")]
    pub oci_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Esp32Catalog {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(default)]
    pub models: Vec<Esp32Model>,
    #[serde(default)]
    pub releases: Vec<Esp32Release>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashReleaseEntry {
    pub version: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(rename = "ociRef", default, skip_serializing_if = "Option::is_none")]
    pub oci_ref: Option<String>,
}

pub type FlashReleases = BTreeMap<String, FlashReleaseEntry>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadOutcome {
    pub path: PathBuf,
    pub sha256: String,
    pub size: u64,
    pub cached: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfUpdateInfo {
    pub current_version: String,
    pub platform: String,
    pub update_available: bool,
    pub latest: Option<FlashReleaseEntry>,
}

pub fn catalog_origin() -> String {
    std::env::var("UNA_FLASH_CATALOG_ORIGIN")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CATALOG_ORIGIN.to_owned())
}

pub fn default_cache_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(dir).join("una-flash").join("cache");
        }
        if let Some(home) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(home).join(".cache").join("una-flash");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg).join("una-flash");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home).join(".cache").join("una-flash");
        }
    }
    std::env::temp_dir().join("una-flash-cache")
}

pub fn current_platform() -> &'static str {
    #[cfg(target_os = "android")]
    {
        "android"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-aarch64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "macos-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "macos-x86_64"
    }
    #[cfg(not(any(
        target_os = "android",
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
    )))]
    {
        "unknown"
    }
}

pub fn is_lowercase_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Semver {
    core: Vec<u64>,
    prerelease: Vec<PrereleaseId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrereleaseId {
    Numeric(u64),
    AlphaNum(String),
}

impl Ord for PrereleaseId {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNum(_)) => Ordering::Less,
            (Self::AlphaNum(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNum(a), Self::AlphaNum(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrereleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Semver {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let max_len = self.core.len().max(other.core.len());
        for i in 0..max_len {
            let a = self.core.get(i).copied().unwrap_or(0);
            let b = other.core.get(i).copied().unwrap_or(0);
            match a.cmp(&b) {
                Ordering::Equal => continue,
                ord => return ord,
            }
        }
        match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (a, b) in self.prerelease.iter().zip(other.prerelease.iter()) {
                    match a.cmp(b) {
                        Ordering::Equal => continue,
                        ord => return ord,
                    }
                }
                self.prerelease.len().cmp(&other.prerelease.len())
            }
        }
    }
}

impl PartialOrd for Semver {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

pub fn parse_semver(raw: &str) -> Option<Semver> {
    let trimmed = raw.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let without_build = without_v.split('+').next()?;
    let (core_str, pre_str) = match without_build.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p)),
        Some(_) => return None,
        None => (without_build, None),
    };
    let mut core = Vec::new();
    for part in core_str.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        core.push(part.parse::<u64>().ok()?);
    }
    if core.is_empty() {
        return None;
    }
    let mut prerelease = Vec::new();
    if let Some(pre) = pre_str {
        for part in pre.split('.') {
            if part.is_empty() {
                return None;
            }
            if part.bytes().all(|b| b.is_ascii_digit()) {
                prerelease.push(PrereleaseId::Numeric(part.parse::<u64>().ok()?));
            } else {
                prerelease.push(PrereleaseId::AlphaNum(part.to_owned()));
            }
        }
    }
    Some(Semver { core, prerelease })
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Canonical release channel ordering (`stable` < `rc` < `nightly` < other).
pub fn channel_rank(channel: &str) -> u8 {
    if channel.eq_ignore_ascii_case("stable") {
        0
    } else if channel.eq_ignore_ascii_case("rc") {
        1
    } else if channel.eq_ignore_ascii_case("nightly") {
        2
    } else {
        3
    }
}

pub fn check_self_update(
    current: &str,
    platform: &str,
    releases: &FlashReleases,
) -> SelfUpdateInfo {
    let latest = releases.get(platform).cloned();
    let update_available = latest
        .as_ref()
        .is_some_and(|entry| is_newer_version(current, &entry.version));
    SelfUpdateInfo {
        current_version: current.to_owned(),
        platform: platform.to_owned(),
        update_available,
        latest,
    }
}

pub(crate) fn ensure_crypto_provider() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

fn http_agent(timeout: Duration) -> ureq::Agent {
    ensure_crypto_provider();
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(timeout))
        .tls_config(tls)
        .user_agent(format!("una-flash/{CURRENT_VERSION}"))
        .build();
    ureq::Agent::new_with_config(config)
}

fn is_loopback_http(url: &Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1"))
}

fn is_valid_oci_blob_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/v2/") else {
        return false;
    };
    let segments: Vec<&str> = rest.split('/').collect();
    // Require /v2/<repo...>/blobs/sha256:<64-lowercase-hex>
    if segments.len() < 3 {
        return false;
    }
    let Some((digest, prefix)) = segments.split_last() else {
        return false;
    };
    let Some((blobs_seg, repo_segs)) = prefix.split_last() else {
        return false;
    };
    if *blobs_seg != "blobs" || repo_segs.is_empty() {
        return false;
    }
    if !repo_segs.iter().all(|seg| {
        !seg.is_empty()
            && *seg != "."
            && *seg != ".."
            && seg.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
            })
    }) {
        return false;
    }
    digest
        .strip_prefix("sha256:")
        .is_some_and(is_lowercase_sha256)
}

fn validate_safe_path(path: &str) -> Result<()> {
    let basic_ok =
        path.starts_with('/') && path.len() > 1 && !path.contains("..") && !path.contains("//");
    let chars_ok = path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'+' | b'~'))
        || is_valid_oci_blob_path(path);
    ensure!(basic_ok && chars_ok, "Invalid URL path: {path}");
    Ok(())
}

fn validate_origin(origin: &str) -> Result<(Url, bool)> {
    let trimmed = origin.trim().trim_end_matches('/');
    let url = Url::parse(trimmed).with_context(|| format!("Invalid catalog origin: {origin}"))?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Catalog origin must not include credentials, query, or fragment"
    );
    if is_loopback_http(&url) {
        return Ok((url, true));
    }
    ensure!(
        url.scheme() == "https",
        "Catalog origin must use HTTPS (or http://127.0.0.1 for local testing)"
    );
    let host = url.host_str().context("Catalog origin is missing host")?;
    ensure!(
        matches!(host, "hub.unahash.com" | "unahash.com"),
        "Unsupported catalog host: {host}"
    );
    Ok((url, false))
}

fn use_oci_index(base: &Url) -> Option<Url> {
    let strip_to_root = |u: &Url| -> Option<Url> {
        let mut root = u.clone();
        root.set_path("/");
        Some(root)
    };
    if base.host_str() == Some("hub.unahash.com") {
        return strip_to_root(base);
    }
    if is_loopback_http(base) && base.path().trim_end_matches('/') == "/oci" {
        return strip_to_root(base);
    }
    None
}

pub fn validate_download_url(
    raw_url: &str,
    _allow_unahash_root: bool,
    allow_loopback: bool,
) -> Result<Url> {
    let url = Url::parse(raw_url).with_context(|| format!("Invalid download URL: {raw_url}"))?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Download URL must not contain credentials, query parameters, or fragments"
    );
    validate_safe_path(url.path())?;
    if is_loopback_http(&url) {
        ensure!(
            allow_loopback,
            "HTTP loopback downloads are only permitted in test mode"
        );
        return Ok(url);
    }
    ensure!(url.scheme() == "https", "Download URL must use HTTPS");
    let host = url.host_str().context("Download URL is missing host")?;
    ensure!(
        host == "hub.unahash.com",
        "Untrusted download host '{host}': expected hub.unahash.com"
    );
    ensure!(
        is_valid_oci_blob_path(url.path()),
        "Download URL path on hub.unahash.com must be a valid OCI blob path"
    );
    ensure!(
        raw_url == format!("https://{host}{}", url.path()),
        "Download URL must be canonical"
    );
    Ok(url)
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

fn is_retryable_ureq_error(err: &ureq::Error) -> bool {
    match err {
        ureq::Error::StatusCode(code) => is_retryable_status(*code),
        ureq::Error::Io(_)
        | ureq::Error::Timeout(_)
        | ureq::Error::ConnectionFailed
        | ureq::Error::Protocol(_) => true,
        ureq::Error::Rustls(rustls_err) => !matches!(
            rustls_err,
            rustls::Error::InvalidCertificate(_)
                | rustls::Error::InvalidCertRevocationList(_)
                | rustls::Error::NoCertificatesPresented
                | rustls::Error::UnsupportedNameType
        ),
        _ => false,
    }
}

fn download_retry_delay(consecutive_failures: u32) -> Duration {
    let millis = DOWNLOAD_RETRY_BASE_MS
        .saturating_mul(u64::from(consecutive_failures.max(1)))
        .min(DOWNLOAD_RETRY_MAX_MS);
    Duration::from_millis(millis)
}

fn parse_strict_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok()
}

fn validate_content_length(headers: &ureq::http::HeaderMap, expected: u64) -> Result<()> {
    if let Some(len_header) = headers.get("content-length") {
        if let Ok(len_str) = len_header.to_str() {
            if let Ok(len) = len_str.trim().parse::<u64>() {
                ensure!(
                    len == expected,
                    "Content-Length mismatch: expected {expected} bytes, server reported {len}"
                );
            }
        }
    }
    Ok(())
}

fn validate_content_range(
    headers: &ureq::http::HeaderMap,
    expected_start: u64,
    expected_total: u64,
) -> Result<()> {
    let header = headers
        .get("content-range")
        .context("Missing Content-Range header on HTTP 206 Partial Content response")?;
    let raw = header
        .to_str()
        .context("Invalid non-ASCII Content-Range header")?
        .trim();
    let range_spec = raw
        .strip_prefix("bytes ")
        .ok_or_else(|| anyhow!("Invalid Content-Range header '{raw}': expected 'bytes ' prefix"))?;
    let (bounds, total_str) = range_spec
        .split_once('/')
        .ok_or_else(|| anyhow!("Invalid Content-Range header '{raw}': missing '/'"))?;
    let (start_str, end_str) = bounds
        .split_once('-')
        .ok_or_else(|| anyhow!("Invalid Content-Range header '{raw}': missing '-'"))?;
    let (Some(start), Some(end), Some(total)) = (
        parse_strict_u64(start_str),
        parse_strict_u64(end_str),
        parse_strict_u64(total_str),
    ) else {
        anyhow::bail!("Invalid numeric values in Content-Range header '{raw}'");
    };
    let expected_end = expected_total
        .checked_sub(1)
        .context("Expected artifact size must be > 0 for Content-Range validation")?;
    ensure!(
        start == expected_start && end == expected_end && total == expected_total,
        "Content-Range mismatch: expected 'bytes {expected_start}-{expected_end}/{expected_total}', got '{raw}'"
    );
    Ok(())
}

fn fetch_bounded(url: &Url, limit: u64, timeout: Duration) -> Result<Vec<u8>> {
    fetch_bounded_with_accept(url, limit, timeout, None)
}

fn fetch_bounded_with_accept(
    url: &Url,
    limit: u64,
    timeout: Duration,
    accept: Option<&str>,
) -> Result<Vec<u8>> {
    let agent = http_agent(timeout);
    let mut last_err: Option<anyhow::Error> = None;

    for attempt in 1..=MAX_FETCH_ATTEMPTS {
        if attempt > 1 {
            std::thread::sleep(Duration::from_millis(FETCH_RETRY_BASE_MS));
        }
        let mut req = agent.get(url.as_str());
        if let Some(accept_header) = accept {
            req = req.header("Accept", accept_header);
        }
        let response = match req.call() {
            Ok(resp) => resp,
            Err(err) => {
                let ctx_err = match &err {
                    ureq::Error::StatusCode(status) => {
                        anyhow!(
                            "Unexpected HTTP status {status} from {url} (redirects are disabled)"
                        )
                    }
                    _ => anyhow!("HTTP request to {url} failed: {err}"),
                };
                if is_retryable_ureq_error(&err) && attempt < MAX_FETCH_ATTEMPTS {
                    last_err = Some(ctx_err);
                    continue;
                }
                return Err(ctx_err);
            }
        };
        let status = response.status().as_u16();
        if status != 200 {
            let err =
                anyhow!("Unexpected HTTP status {status} from {url} (redirects are disabled)");
            if is_retryable_status(status) && attempt < MAX_FETCH_ATTEMPTS {
                last_err = Some(err);
                continue;
            }
            return Err(err);
        }
        if let Some(len_header) = response.headers().get("content-length") {
            if let Ok(len_str) = len_header.to_str() {
                if let Ok(len) = len_str.trim().parse::<u64>() {
                    ensure!(
                        len <= limit,
                        "Response from {url} exceeds size limit ({len} > {limit} bytes)"
                    );
                }
            }
        }
        let mut body = Vec::new();
        if let Err(err) = response
            .into_body()
            .into_reader()
            .take(limit.saturating_add(1))
            .read_to_end(&mut body)
        {
            let ctx_err =
                anyhow::Error::new(err).context(format!("Failed reading response from {url}"));
            if attempt < MAX_FETCH_ATTEMPTS {
                last_err = Some(ctx_err);
                continue;
            }
            return Err(ctx_err);
        }
        ensure!(
            (body.len() as u64) <= limit,
            "Response body from {url} exceeded {limit} bytes"
        );
        return Ok(body);
    }

    Err(last_err.unwrap_or_else(|| anyhow!("HTTP request to {url} failed")))
}

fn invalidate_oci_manifest_cache(cache_key: &str) {
    if let Ok(mut guard) = oci_manifest_cache().lock() {
        guard.remove(cache_key);
    }
}

/// Clear any cached OCI catalog index manifest for `origin` (used on manual refresh).
pub fn invalidate_catalog_cache(origin: &str) {
    if let Ok((base, _)) = validate_origin(origin) {
        if let Some(oci_base) = use_oci_index(&base) {
            invalidate_oci_manifest_cache(oci_base.as_str());
        }
    }
}

fn fetch_oci_manifest(oci_base: &Url) -> Result<OciIndexManifest> {
    let cache_key = oci_base.as_str().to_owned();
    if let Ok(guard) = oci_manifest_cache().lock() {
        if let Some((fetched_at, manifest)) = guard.get(&cache_key) {
            if fetched_at.elapsed() < OCI_MANIFEST_CACHE_TTL {
                return Ok(manifest.clone());
            }
        }
    }
    let manifest_url = oci_base
        .join(&format!(
            "/v2/{OCI_CATALOG_INDEX_REPO}/manifests/{OCI_CATALOG_INDEX_TAG}"
        ))
        .context("Failed building OCI catalog index manifest URL")?;
    let bytes = fetch_bounded_with_accept(
        &manifest_url,
        MAX_CATALOG_BYTES,
        Duration::from_secs(30),
        Some(OCI_MANIFEST_MEDIA_TYPE),
    )?;
    let manifest: OciIndexManifest =
        serde_json::from_slice(&bytes).context("Failed parsing OCI catalog index manifest")?;
    ensure!(
        manifest.schema_version == 2,
        "Unsupported OCI catalog manifest schemaVersion {} (expected 2)",
        manifest.schema_version
    );
    if let Ok(mut guard) = oci_manifest_cache().lock() {
        guard.retain(|_, (t, _)| t.elapsed() < OCI_MANIFEST_CACHE_TTL);
        guard.insert(cache_key, (Instant::now(), manifest.clone()));
    }
    Ok(manifest)
}

fn find_oci_layer<'a>(
    manifest: &'a OciIndexManifest,
    oci_title: &str,
) -> Result<(&'a OciLayer, &'a str)> {
    let matches: Vec<&OciLayer> = manifest
        .layers
        .iter()
        .filter(|layer| {
            layer
                .annotations
                .get(OCI_TITLE_ANNOTATION)
                .map(String::as_str)
                == Some(oci_title)
        })
        .collect();
    ensure!(
        matches.len() == 1,
        "Expected unique OCI layer '{oci_title}' in {OCI_CATALOG_INDEX_REPO}:{OCI_CATALOG_INDEX_TAG}, found {}",
        matches.len()
    );
    let layer = matches[0];
    let expected_hex = layer
        .digest
        .strip_prefix("sha256:")
        .filter(|d| is_lowercase_sha256(d))
        .ok_or_else(|| {
            anyhow!(
                "Invalid OCI layer digest for '{oci_title}': {}",
                layer.digest
            )
        })?;
    ensure!(
        layer.size > 0 && layer.size <= MAX_CATALOG_BYTES,
        "Invalid OCI layer size for '{oci_title}': {}",
        layer.size
    );
    Ok((layer, expected_hex))
}

fn fetch_catalog_envelope(
    origin: &str,
    http_path: &str,
    oci_title: &str,
) -> Result<(Vec<u8>, bool)> {
    let (base, allow_loopback) = validate_origin(origin)?;
    if let Some(oci_base) = use_oci_index(&base) {
        let cache_key = oci_base.as_str().to_owned();
        let manifest = fetch_oci_manifest(&oci_base)?;
        let (layer, expected_hex) = match find_oci_layer(&manifest, oci_title) {
            Ok(found) => found,
            Err(err) => {
                invalidate_oci_manifest_cache(&cache_key);
                return Err(err);
            }
        };
        let blob_url = oci_base
            .join(&format!(
                "/v2/{OCI_CATALOG_INDEX_REPO}/blobs/{}",
                layer.digest
            ))
            .with_context(|| format!("Failed building OCI blob URL for {oci_title}"))?;
        let bytes = match fetch_bounded(&blob_url, MAX_CATALOG_BYTES, Duration::from_secs(30)) {
            Ok(bytes) => bytes,
            Err(err) => {
                invalidate_oci_manifest_cache(&cache_key);
                return Err(err);
            }
        };
        if bytes.len() as u64 != layer.size {
            invalidate_oci_manifest_cache(&cache_key);
            anyhow::bail!(
                "OCI catalog blob size mismatch for '{oci_title}': expected {}, got {}",
                layer.size,
                bytes.len()
            );
        }
        let actual_hex = hex::encode(Sha256::digest(&bytes));
        if actual_hex != expected_hex {
            invalidate_oci_manifest_cache(&cache_key);
            anyhow::bail!(
                "OCI catalog blob SHA-256 mismatch for '{oci_title}': expected {expected_hex}, got {actual_hex}"
            );
        }
        return Ok((bytes, allow_loopback));
    }
    let url = base
        .join(http_path)
        .with_context(|| format!("Failed building {oci_title} URL"))?;
    let bytes = fetch_bounded(&url, MAX_CATALOG_BYTES, Duration::from_secs(30))?;
    Ok((bytes, allow_loopback))
}

fn validate_safe_layer_name(layer: &str) -> Result<()> {
    ensure!(
        !layer.is_empty()
            && !layer.contains('/')
            && !layer.contains("..")
            && layer.ends_with(".json")
            && layer
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')),
        "Invalid catalog section layer name: {layer}"
    );
    Ok(())
}

fn validate_catalog_index(index: &CatalogIndex) -> Result<()> {
    ensure!(
        index.schema_version == 3,
        "Unsupported catalog index schemaVersion {} (expected 3)",
        index.schema_version
    );
    for (name, section) in &index.sections {
        validate_safe_layer_name(&section.layer)?;
        validate_safe_path(&section.path)?;
        ensure!(
            is_lowercase_sha256(&section.sha256),
            "Invalid SHA-256 in catalog index section '{name}'"
        );
        ensure!(
            section.size > 0 && section.size <= MAX_CATALOG_BYTES,
            "Invalid size {} in catalog index section '{name}'",
            section.size
        );
        if section.kind.eq_ignore_ascii_case("asic") {
            let family = section
                .family
                .as_deref()
                .filter(|f| {
                    !f.is_empty()
                        && f.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                })
                .ok_or_else(|| anyhow!("Invalid or missing family in ASIC section '{name}'"))?;
            let expected_key = format!("asic-{family}");
            ensure!(
                name.eq_ignore_ascii_case(&expected_key),
                "ASIC catalog section key '{name}' does not match family '{family}'"
            );
        }
    }
    Ok(())
}

fn validate_artifact_ref(
    artifact: &ArtifactRef,
    label: &str,
    family: &str,
    channel: &str,
    allow_loopback: bool,
) -> Result<()> {
    ensure!(
        is_lowercase_sha256(&artifact.sha256),
        "Invalid SHA-256 in ASIC family '{family}' channel '{channel}' ({label})"
    );
    ensure!(
        artifact.size > 0 && artifact.size <= MAX_FIRMWARE_BYTES,
        "Invalid size {} in ASIC family '{family}' channel '{channel}' ({label})",
        artifact.size
    );
    validate_download_url(&artifact.url, false, allow_loopback)?;
    Ok(())
}

fn validate_asic_family_catalog(
    catalog: &AsicFamilyCatalog,
    expected_family: &str,
    allow_loopback: bool,
) -> Result<()> {
    ensure!(
        catalog.schema_version == 3,
        "Unsupported ASIC family catalog schemaVersion {} (expected 3)",
        catalog.schema_version
    );
    ensure!(
        catalog.family.eq_ignore_ascii_case(expected_family),
        "ASIC family mismatch: expected '{expected_family}', got '{}'",
        catalog.family
    );
    for (channel, rel) in &catalog.channels {
        ensure!(
            !rel.version.trim().is_empty(),
            "Empty version in ASIC family '{}' channel '{channel}'",
            catalog.family
        );
        validate_artifact_ref(
            &rel.manual_nand,
            "manualNand",
            &catalog.family,
            channel,
            allow_loopback,
        )?;
        if let Some(ref rootfs) = rel.rootfs {
            validate_artifact_ref(rootfs, "rootfs", &catalog.family, channel, allow_loopback)?;
        }
    }
    Ok(())
}

fn fetch_verified_section_envelope(
    origin: &str,
    section: &CatalogSectionRef,
    section_name: &str,
) -> Result<(Vec<u8>, bool)> {
    validate_safe_layer_name(&section.layer)?;
    validate_safe_path(&section.path)?;
    ensure!(
        is_lowercase_sha256(&section.sha256),
        "Invalid SHA-256 in catalog index for section '{section_name}'"
    );
    ensure!(
        section.size > 0 && section.size <= MAX_CATALOG_BYTES,
        "Invalid size {} in catalog index for section '{section_name}'",
        section.size
    );
    let (bytes, allow_loopback) = fetch_catalog_envelope(origin, &section.path, &section.layer)?;
    if bytes.len() as u64 != section.size {
        invalidate_catalog_cache(origin);
        anyhow::bail!(
            "Catalog section '{section_name}' size mismatch against index.json: expected {}, got {}",
            section.size,
            bytes.len()
        );
    }
    let actual_sha = hex::encode(Sha256::digest(&bytes));
    if actual_sha != section.sha256 {
        invalidate_catalog_cache(origin);
        anyhow::bail!(
            "Catalog section '{section_name}' SHA-256 mismatch against index.json: expected {}, got {actual_sha}",
            section.sha256
        );
    }
    Ok((bytes, allow_loopback))
}

fn validate_esp32_artifact(
    artifact: &Esp32Artifact,
    max_bytes: u64,
    label: &str,
    release_id: &str,
    allow_loopback: bool,
) -> Result<()> {
    ensure!(
        is_lowercase_sha256(&artifact.sha256),
        "Invalid SHA-256 in UNA Axe release {release_id} ({label})"
    );
    ensure!(
        artifact.size > 0 && artifact.size <= max_bytes,
        "Invalid size {} in UNA Axe release {release_id} ({label}, max {max_bytes})",
        artifact.size
    );
    validate_download_url(&artifact.url, false, allow_loopback)?;
    Ok(())
}

fn validate_esp32_catalog(catalog: &Esp32Catalog, allow_loopback: bool) -> Result<()> {
    ensure!(
        catalog.schema_version == 1,
        "Unsupported una-axe catalog schemaVersion {} (expected 1)",
        catalog.schema_version
    );
    for release in &catalog.releases {
        ensure!(
            release.kind == "esp32-s3",
            "Unsupported UNA Axe release kind '{}' in {} (expected 'esp32-s3')",
            release.kind,
            release.id
        );
        ensure!(
            release.chip == "esp32s3",
            "Unsupported UNA Axe chip '{}' in {} (expected 'esp32s3')",
            release.chip,
            release.id
        );
        validate_esp32_artifact(
            &release.app,
            crate::esp32::MAX_ESP32_APP_BYTES,
            "app",
            &release.id,
            allow_loopback,
        )?;
        validate_esp32_artifact(
            &release.merged,
            crate::esp32::MAX_ESP32_MERGED_BYTES,
            "merged",
            &release.id,
            allow_loopback,
        )?;
        if let Some(ref bl) = release.bootloader {
            validate_esp32_artifact(
                bl,
                crate::esp32::MAX_ESP32_BOOTLOADER_BYTES,
                "bootloader",
                &release.id,
                allow_loopback,
            )?;
        }
        if let Some(ref pt) = release.partition_table {
            validate_esp32_artifact(
                pt,
                crate::esp32::MAX_ESP32_PARTITION_TABLE_BYTES,
                "partitionTable",
                &release.id,
                allow_loopback,
            )?;
        }
    }
    Ok(())
}

pub fn fetch_catalog_index(origin: &str) -> Result<CatalogIndex> {
    let key = crate::signing::release_catalog_verifying_key()?;
    fetch_catalog_index_with_key(origin, &key)
}

pub fn fetch_catalog_index_with_key(
    origin: &str,
    verifying_key: &ed25519_dalek::VerifyingKey,
) -> Result<CatalogIndex> {
    let (bytes, _allow_loopback) =
        fetch_catalog_envelope(origin, CATALOG_INDEX_PATH, "index.json")?;
    let verified =
        crate::signing::verify_signed_envelope(&bytes, verifying_key, MAX_CATALOG_BYTES as usize)
            .context("index.json failed Ed25519 signature verification")?;
    let index: CatalogIndex =
        serde_json::from_slice(&verified).context("Failed parsing index.json")?;
    validate_catalog_index(&index)?;
    Ok(index)
}

pub fn fetch_asic_family_catalog(
    origin: &str,
    index: &CatalogIndex,
    family: &str,
) -> Result<AsicFamilyCatalog> {
    let key = crate::signing::release_catalog_verifying_key()?;
    fetch_asic_family_catalog_with_key(origin, index, family, &key)
}

pub fn fetch_asic_family_catalog_with_key(
    origin: &str,
    index: &CatalogIndex,
    family: &str,
    verifying_key: &ed25519_dalek::VerifyingKey,
) -> Result<AsicFamilyCatalog> {
    let family_lower = family.trim().to_ascii_lowercase();
    let section_name = format!("asic-{family_lower}");
    let section = index
        .section_for_asic_family(&family_lower)
        .ok_or_else(|| anyhow!("Catalog index does not contain ASIC family '{family_lower}'"))?;
    let (bytes, allow_loopback) = fetch_verified_section_envelope(origin, section, &section_name)?;
    let verified =
        crate::signing::verify_signed_envelope(&bytes, verifying_key, MAX_CATALOG_BYTES as usize)
            .with_context(|| format!("{} failed Ed25519 signature verification", section.layer))?;
    let catalog: AsicFamilyCatalog = serde_json::from_slice(&verified)
        .with_context(|| format!("Failed parsing {}", section.layer))?;
    validate_asic_family_catalog(&catalog, &family_lower, allow_loopback)?;
    Ok(catalog)
}

pub fn download_artifact_ref(
    artifact: &ArtifactRef,
    cache_dir: &Path,
    progress: impl FnMut(u64, u64),
) -> Result<DownloadOutcome> {
    download_verified_detailed(
        &artifact.url,
        &artifact.sha256,
        artifact.size,
        cache_dir,
        progress,
    )
}

pub fn fetch_esp32_catalog(origin: &str, index: Option<&CatalogIndex>) -> Result<Esp32Catalog> {
    let key = crate::signing::release_catalog_verifying_key()?;
    fetch_esp32_catalog_with_key(origin, index, &key)
}

pub fn fetch_esp32_catalog_with_key(
    origin: &str,
    index: Option<&CatalogIndex>,
    verifying_key: &ed25519_dalek::VerifyingKey,
) -> Result<Esp32Catalog> {
    let (bytes, allow_loopback) = if let Some(idx) = index {
        let section = idx
            .sections
            .get("una-axe")
            .or_else(|| {
                idx.sections
                    .values()
                    .find(|s| s.kind.eq_ignore_ascii_case("axe"))
            })
            .ok_or_else(|| anyhow!("Catalog index does not contain 'una-axe' section"))?;
        fetch_verified_section_envelope(origin, section, "una-axe")?
    } else {
        fetch_catalog_envelope(origin, UNA_AXE_CATALOG_PATH, "una-axe.json")?
    };
    let verified =
        crate::signing::verify_signed_envelope(&bytes, verifying_key, MAX_CATALOG_BYTES as usize)
            .context("una-axe.json failed Ed25519 signature verification")?;
    let catalog: Esp32Catalog =
        serde_json::from_slice(&verified).context("Failed parsing una-axe.json")?;
    validate_esp32_catalog(&catalog, allow_loopback)?;
    Ok(catalog)
}

pub fn download_esp32_artifact(
    artifact: &Esp32Artifact,
    cache_dir: &Path,
    progress: impl FnMut(u64, u64),
) -> Result<DownloadOutcome> {
    download_verified_detailed(
        &artifact.url,
        &artifact.sha256,
        artifact.size,
        cache_dir,
        progress,
    )
}

pub fn fetch_flash_releases(origin: &str, index: Option<&CatalogIndex>) -> Result<FlashReleases> {
    let key = crate::signing::release_catalog_verifying_key()?;
    fetch_flash_releases_with_key(origin, index, &key)
}

pub fn fetch_flash_releases_with_key(
    origin: &str,
    index: Option<&CatalogIndex>,
    verifying_key: &ed25519_dalek::VerifyingKey,
) -> Result<FlashReleases> {
    let (bytes, allow_loopback) = if let Some(idx) = index {
        let section = idx
            .sections
            .get("unaflash")
            .or_else(|| {
                idx.sections
                    .values()
                    .find(|s| s.kind.eq_ignore_ascii_case("tool"))
            })
            .ok_or_else(|| anyhow!("Catalog index does not contain 'unaflash' section"))?;
        fetch_verified_section_envelope(origin, section, "unaflash")?
    } else {
        fetch_catalog_envelope(origin, UNAFLASH_PATH, "unaflash.json")?
    };
    let verified =
        crate::signing::verify_signed_envelope(&bytes, verifying_key, MAX_CATALOG_BYTES as usize)
            .context("unaflash.json failed Ed25519 signature verification")?;
    let releases: FlashReleases =
        serde_json::from_slice(&verified).context("Failed parsing unaflash.json")?;
    for (platform, entry) in &releases {
        ensure!(
            is_lowercase_sha256(&entry.sha256),
            "Invalid SHA-256 in unaflash.json for platform {platform}"
        );
        ensure!(
            entry.size > 0 && entry.size <= MAX_FIRMWARE_BYTES,
            "Invalid size in unaflash.json for platform {platform}"
        );
        validate_download_url(&entry.url, true, allow_loopback)?;
    }
    Ok(releases)
}

fn artifact_extension(url: &Url) -> String {
    let file_name = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .unwrap_or("");
    let lower = file_name.to_ascii_lowercase();
    for compound in ["tar.gz", "tar.xz", "tar.zst"] {
        if lower.ends_with(&format!(".{compound}")) {
            return compound.to_owned();
        }
    }
    if let Some((_, ext)) = lower.rsplit_once('.') {
        if !ext.is_empty() && ext.len() <= 8 && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return ext.to_owned();
        }
    }
    "bin".to_owned()
}

fn verify_existing_file(path: &Path, expected_sha256: &str, expected_size: u64) -> Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if !meta.is_file() || meta.len() != expected_size {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > expected_size {
            return Ok(false);
        }
        hasher.update(&buf[..n]);
    }
    Ok(total == expected_size && hex::encode(hasher.finalize()) == expected_sha256)
}

fn loopback_allowed_by_env() -> bool {
    if cfg!(test) {
        return true;
    }
    std::env::var("UNA_FLASH_CATALOG_ORIGIN")
        .ok()
        .and_then(|v| Url::parse(v.trim()).ok())
        .is_some_and(|u| is_loopback_http(&u))
}

pub fn download_verified(
    url: &str,
    expected_sha256: &str,
    expected_size: u64,
    cache_dir: &Path,
    progress: impl FnMut(u64, u64),
) -> Result<PathBuf> {
    let outcome =
        download_verified_detailed(url, expected_sha256, expected_size, cache_dir, progress)?;
    Ok(outcome.path)
}

pub fn download_verified_detailed(
    url: &str,
    expected_sha256: &str,
    expected_size: u64,
    cache_dir: &Path,
    mut progress: impl FnMut(u64, u64),
) -> Result<DownloadOutcome> {
    ensure!(
        is_lowercase_sha256(expected_sha256),
        "Expected lowercase 64-hex SHA-256"
    );
    ensure!(
        expected_size > 0 && expected_size <= MAX_FIRMWARE_BYTES,
        "Expected artifact size between 1 and {MAX_FIRMWARE_BYTES} bytes, got {expected_size}"
    );
    let parsed_url = validate_download_url(url, true, loopback_allowed_by_env())?;
    fs::create_dir_all(cache_dir)
        .with_context(|| format!("Failed creating cache directory {}", cache_dir.display()))?;

    let ext = artifact_extension(&parsed_url);
    let final_path = cache_dir.join(format!("{expected_sha256}.{ext}"));

    if verify_existing_file(&final_path, expected_sha256, expected_size)? {
        progress(expected_size, expected_size);
        return Ok(DownloadOutcome {
            path: final_path,
            sha256: expected_sha256.to_owned(),
            size: expected_size,
            cached: true,
        });
    }

    let agent = http_agent(Duration::from_secs(300));
    let mut temp = NamedTempFile::new_in(cache_dir)
        .with_context(|| format!("Failed creating temp file in {}", cache_dir.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    let mut downloaded = 0u64;
    let mut consecutive_failures = 0u32;
    let mut total_requests = 0u32;
    let mut last_err: Option<anyhow::Error> = None;

    while downloaded < expected_size {
        if consecutive_failures >= MAX_DOWNLOAD_ATTEMPTS
            || total_requests >= MAX_DOWNLOAD_TOTAL_REQUESTS
        {
            break;
        }
        if total_requests > 0 {
            std::thread::sleep(download_retry_delay(consecutive_failures));
        }
        total_requests += 1;

        let mut req = agent
            .get(parsed_url.as_str())
            .header("Accept-Encoding", "identity");
        if downloaded > 0 {
            req = req.header("Range", format!("bytes={downloaded}-"));
        }

        let response = match req.call() {
            Ok(resp) => resp,
            Err(err) => {
                let ctx_err = match &err {
                    ureq::Error::StatusCode(status) => anyhow!(
                        "Unexpected HTTP status {status} downloading {parsed_url} (redirects are disabled)"
                    ),
                    _ => anyhow!("Failed downloading {parsed_url}: {err}"),
                };
                if is_retryable_ureq_error(&err) {
                    consecutive_failures += 1;
                    last_err = Some(ctx_err);
                    continue;
                }
                return Err(ctx_err);
            }
        };

        let status = response.status().as_u16();
        let expected_remaining = match (downloaded, status) {
            (0, 200) => {
                validate_content_length(response.headers(), expected_size)?;
                expected_size
            }
            (offset, 206) if offset > 0 => {
                validate_content_range(response.headers(), offset, expected_size)?;
                let remaining = expected_size - offset;
                validate_content_length(response.headers(), remaining)?;
                remaining
            }
            (offset, 200) if offset > 0 => {
                validate_content_length(response.headers(), expected_size)?;
                temp.as_file_mut()
                    .set_len(0)
                    .context("Failed truncating temp file for full download restart")?;
                temp.as_file_mut()
                    .seek(SeekFrom::Start(0))
                    .context("Failed rewinding temp file for full download restart")?;
                hasher = Sha256::new();
                downloaded = 0;
                expected_size
            }
            (_, other) if is_retryable_status(other) => {
                consecutive_failures += 1;
                last_err = Some(anyhow!(
                    "Unexpected HTTP status {other} downloading {parsed_url} (redirects are disabled)"
                ));
                continue;
            }
            (_, other) => {
                anyhow::bail!(
                    "Unexpected HTTP status {other} downloading {parsed_url} (redirects are disabled)"
                );
            }
        };

        let mut reader = response
            .into_body()
            .into_reader()
            .take(expected_remaining.saturating_add(1));
        let attempt_start = downloaded;
        let mut stream_err: Option<anyhow::Error> = None;

        loop {
            let n = match reader.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    stream_err = Some(
                        anyhow::Error::new(e)
                            .context(format!("Failed reading stream from {parsed_url}")),
                    );
                    break;
                }
            };
            if n == 0 {
                break;
            }
            downloaded += n as u64;
            ensure!(
                downloaded <= expected_size && downloaded <= MAX_FIRMWARE_BYTES,
                "Download exceeded expected size ({expected_size} bytes)"
            );
            temp.as_file_mut().write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            progress(downloaded, expected_size);
        }

        if downloaded == expected_size {
            break;
        }

        let made_progress = downloaded.saturating_sub(attempt_start);
        if made_progress >= DOWNLOAD_PROGRESS_RESET_BYTES {
            consecutive_failures = 0;
        } else {
            consecutive_failures += 1;
        }

        last_err = Some(stream_err.unwrap_or_else(|| {
            anyhow!("Downloaded size mismatch: expected {expected_size} bytes, got {downloaded}")
        }));
    }

    if downloaded != expected_size {
        if let Some(err) = last_err {
            return Err(err.context(format!(
                "Download failed after {total_requests} request(s) at {downloaded}/{expected_size} bytes"
            )));
        }
        anyhow::bail!("Downloaded size mismatch: expected {expected_size} bytes, got {downloaded}");
    }

    let actual_sha = hex::encode(hasher.finalize());
    ensure!(
        actual_sha == expected_sha256,
        "Downloaded SHA-256 mismatch: expected {expected_sha256}, got {actual_sha}"
    );

    temp.as_file_mut().flush()?;
    temp.as_file_mut().sync_all()?;
    match temp.persist(&final_path) {
        Ok(_) => {}
        Err(persist_err) => {
            if !verify_existing_file(&final_path, expected_sha256, expected_size)? {
                return Err(persist_err.error).with_context(|| {
                    format!("Failed moving verified file to {}", final_path.display())
                });
            }
        }
    }

    Ok(DownloadOutcome {
        path: final_path,
        sha256: actual_sha,
        size: expected_size,
        cached: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;

    const LIVE_ASIC_Z15_SAMPLE: &str = r#"{
      "schemaVersion": 3,
      "family": "z15",
      "scope": "z15",
      "models": ["z15", "z15e", "z15j"],
      "ociRepo": "una/firmwares/z15",
      "channels": {
        "rc": {
          "version": "2.2.0-rc.1",
          "release": 25,
          "publishedAt": "2027-01-01T10:15:00Z",
          "ociRef": "hub.unahash.com/una/firmwares/z15:2.2.0-rc.1",
          "manualNand": {
            "url": "https://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:d1ed54b9ea7abfa09c876473f6ca245a478283a4d612d8954a4312ba2fa79df0",
            "sha256": "d1ed54b9ea7abfa09c876473f6ca245a478283a4d612d8954a4312ba2fa79df0",
            "size": 25636724
          },
          "rootfs": {
            "url": "https://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:e83607ee501245ef75821714563b728c457f3f82fcd696e48638747e2b5dace2",
            "sha256": "e83607ee501245ef75821714563b728c457f3f82fcd696e48638747e2b5dace2",
            "size": 24900000
          }
        },
        "stable": {
          "version": "2.1.0",
          "release": 22,
          "publishedAt": "2026-12-28T12:00:00Z",
          "ociRef": "hub.unahash.com/una/firmwares/z15:2.1.0",
          "manualNand": {
            "url": "https://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "size": 25484941
          },
          "rootfs": {
            "url": "https://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:6fbbc08ac0d8829ac8b2acf657e1c263f9722143e6deedd828563023e2cad407",
            "sha256": "6fbbc08ac0d8829ac8b2acf657e1c263f9722143e6deedd828563023e2cad407",
            "size": 24739840
          }
        }
      }
    }"#;

    const LIVE_ASIC_Z11_SAMPLE: &str = r#"{
      "schemaVersion": 3,
      "family": "z11",
      "scope": "z11",
      "models": ["z11", "z11e", "z11j"],
      "ociRepo": "una/firmwares/z11",
      "channels": {
        "stable": {
          "version": "2.1.0",
          "release": 18,
          "publishedAt": "2026-12-28T12:00:00Z",
          "ociRef": "hub.unahash.com/una/firmwares/z11:2.1.0",
          "manualNand": {
            "url": "https://hub.unahash.com/v2/una/firmwares/z11/blobs/sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "size": 21100000
          },
          "rootfs": {
            "url": "https://hub.unahash.com/v2/una/firmwares/z11/blobs/sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
            "sha256": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
            "size": 20500000
          }
        }
      }
    }"#;

    const LIVE_UNAFLASH_SAMPLE: &str = r#"{
      "android": {
        "ociRef": "hub.unahash.com/una/tools/una-flash:0.8.0",
        "sha256": "17e334fb58b7fc2e1aacc1352d53cb7d95f615920d0d6345e521568aef215304",
        "size": 23483188,
        "url": "https://hub.unahash.com/v2/una/tools/una-flash/blobs/sha256:17e334fb58b7fc2e1aacc1352d53cb7d95f615920d0d6345e521568aef215304",
        "version": "0.8.0"
      },
      "windows-x64": {
        "ociRef": "hub.unahash.com/una/tools/una-flash:0.7.7",
        "sha256": "0b7d38c14526b5b61da67a1025c7abb66cc0f54e258aa217b071d942fb8a74fc",
        "size": 6150633,
        "url": "https://hub.unahash.com/v2/una/tools/una-flash/blobs/sha256:0b7d38c14526b5b61da67a1025c7abb66cc0f54e258aa217b071d942fb8a74fc",
        "version": "0.7.7"
      }
    }"#;

    fn build_test_index_json(
        env_flash: &[u8],
        env_axe: &[u8],
        env_z15: &[u8],
        env_z11: &[u8],
    ) -> String {
        let sha_of = |b: &[u8]| hex::encode(Sha256::digest(b));
        serde_json::json!({
            "schemaVersion": 3,
            "generatedAt": "2027-01-01T10:15:00Z",
            "sections": {
                "unaflash": {
                    "kind": "tool",
                    "layer": "unaflash.json",
                    "path": "/catalog/unaflash.json",
                    "sha256": sha_of(env_flash),
                    "size": env_flash.len() as u64
                },
                "una-axe": {
                    "kind": "axe",
                    "layer": "una-axe.json",
                    "path": "/catalog/una-axe.json",
                    "sha256": sha_of(env_axe),
                    "size": env_axe.len() as u64
                },
                "asic-z15": {
                    "kind": "asic",
                    "family": "z15",
                    "models": ["z15", "z15e", "z15j"],
                    "layer": "asic-z15.json",
                    "path": "/catalog/asic-z15.json",
                    "sha256": sha_of(env_z15),
                    "size": env_z15.len() as u64,
                    "channels": {
                        "stable": "2.1.0",
                        "rc": "2.2.0-rc.1"
                    }
                },
                "asic-z11": {
                    "kind": "asic",
                    "family": "z11",
                    "models": ["z11", "z11e", "z11j"],
                    "layer": "asic-z11.json",
                    "path": "/catalog/asic-z11.json",
                    "sha256": sha_of(env_z11),
                    "size": env_z11.len() as u64,
                    "channels": {
                        "stable": "2.1.0"
                    }
                }
            }
        })
        .to_string()
    }

    #[test]
    fn parse_split_catalog_v3_index_family_and_unaflash_schemas() {
        let z15: AsicFamilyCatalog = serde_json::from_str(LIVE_ASIC_Z15_SAMPLE).unwrap();
        validate_asic_family_catalog(&z15, "z15", false).unwrap();
        assert_eq!(z15.schema_version, 3);
        assert_eq!(z15.family, "z15");
        assert_eq!(z15.models, vec!["z15", "z15e", "z15j"]);
        assert_eq!(z15.oci_repo, "una/firmwares/z15");

        // `stable` MUST be ranked before `rc` even when `rc` has a higher semver.
        let ordered = z15.ordered_releases();
        assert_eq!(ordered.len(), 2);
        assert_eq!(ordered[0].0, "stable");
        assert_eq!(ordered[0].1.version, "2.1.0");
        assert_eq!(ordered[1].0, "rc");
        assert_eq!(ordered[1].1.version, "2.2.0-rc.1");
        assert_eq!(
            ordered[0].1.oci_ref.as_deref(),
            Some("hub.unahash.com/una/firmwares/z15:2.1.0")
        );

        // Schema, family, digest, and URL validation failures must fail closed.
        let mut bad_schema = z15.clone();
        bad_schema.schema_version = 2;
        assert!(validate_asic_family_catalog(&bad_schema, "z15", false).is_err());
        assert!(validate_asic_family_catalog(&z15, "z11", false).is_err());

        let mut bad_sha = z15.clone();
        bad_sha
            .channels
            .get_mut("stable")
            .unwrap()
            .manual_nand
            .sha256 = "DEAD".into();
        assert!(validate_asic_family_catalog(&bad_sha, "z15", false).is_err());

        let mut bad_url = z15.clone();
        bad_url.channels.get_mut("stable").unwrap().manual_nand.url =
            "https://unahash.com/firmwares/manual-nand/a.zip".into();
        assert!(validate_asic_family_catalog(&bad_url, "z15", false).is_err());

        let mut legacy_url = z15;
        legacy_url
            .channels
            .get_mut("stable")
            .unwrap()
            .manual_nand
            .url = "https://updates.unahash.com/firmwares/manual-nand/a.zip".into();
        assert!(validate_asic_family_catalog(&legacy_url, "z15", false).is_err());

        let idx_json = build_test_index_json(b"flash", b"axe", b"z15", b"z11");
        let index: CatalogIndex = serde_json::from_str(&idx_json).unwrap();
        validate_catalog_index(&index).unwrap();
        assert_eq!(index.schema_version, 3);
        assert_eq!(index.asic_sections().len(), 2);
        assert_eq!(index.family_for_model("z15e"), Some("z15"));
        assert_eq!(index.family_for_model("Z11J"), Some("z11"));
        assert_eq!(index.family_for_model("s19"), None);
        assert!(index.section_for_asic_family("z15").is_some());
        assert!(index.section_for_asic_family("s19").is_none());

        let releases: FlashReleases = serde_json::from_str(LIVE_UNAFLASH_SAMPLE).unwrap();
        assert_eq!(releases.len(), 2);
        assert_eq!(releases["android"].version, "0.8.0");
        assert_eq!(
            releases["android"].oci_ref.as_deref(),
            Some("hub.unahash.com/una/tools/una-flash:0.8.0")
        );
        assert_eq!(releases["windows-x64"].version, "0.7.7");

        let info = check_self_update("0.7.0", "windows-x64", &releases);
        assert!(info.update_available);
        let info_cur = check_self_update("0.8.0", "windows-x64", &releases);
        assert!(!info_cur.update_available);
    }

    #[test]
    fn url_validation_enforces_strict_hosts_and_paths() {
        let valid_sha = "a".repeat(64);
        let http_hub_url =
            format!("http://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:{valid_sha}");
        // Legacy hosts and plaintext HTTP must be rejected unconditionally.
        for legacy in [
            "https://updates.unahash.com/firmwares/manual-nand/abc.zip",
            "https://unahash.com/unaflash/UNA-Flash-0.3.0.zip",
            "https://unahash.com/firmwares/abc.zip",
            http_hub_url.as_str(),
        ] {
            let err = validate_download_url(legacy, true, false).unwrap_err();
            assert!(
                err.to_string().contains("hub.unahash.com") || err.to_string().contains("HTTPS"),
                "unexpected error for {legacy}: {err}"
            );
        }

        for bad in [
            "http://updates.unahash.com/firmwares/abc.zip",
            "https://evil.example/firmwares/abc.zip",
            "https://hub.unahash.com.evil.example/firmwares/abc.zip",
            &format!(
                "https://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:{valid_sha}?token=1"
            ),
            &format!("https://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:{valid_sha}#frag"),
            &format!(
                "https://user:pass@hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:{valid_sha}"
            ),
            "https://hub.unahash.com/../secret.zip",
            "http://127.0.0.1:8080/test.zip",
            "https://hub.unahash.com/v2/una/z15/blobs/sha256-abc.zip",
        ] {
            assert!(
                validate_download_url(bad, true, false).is_err(),
                "expected rejection for {bad}"
            );
        }

        assert!(validate_download_url("http://127.0.0.1:8080/test.zip", false, true).is_ok());

        assert!(validate_download_url(
            &format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{valid_sha}"),
            false,
            false
        )
        .is_ok());
        assert!(validate_download_url(
            &format!("https://hub.unahash.com/v2/una/blobs/sha256:{valid_sha}"),
            false,
            false
        )
        .is_ok());
        for bad_oci in [
            "https://hub.unahash.com/v2/evil:colon/file.bin".to_owned(),
            format!("https://hub.unahash.com/v2/evil:colon/blobs/sha256:{valid_sha}"),
            format!(
                "https://hub.unahash.com/v2/una/firmwares/una-axe/manifests/sha256:{valid_sha}"
            ),
            format!(
                "https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{valid_sha}/extra"
            ),
            "https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:abc:def".to_owned(),
            format!("https://hub.unahash.com/v2/blobs/sha256:{valid_sha}"),
            format!("https://hub.unahash.com/v2/UNA/firmwares/una-axe/blobs/sha256:{valid_sha}"),
            format!("https://hub.unahash.com/v2/una/../una-axe/blobs/sha256:{valid_sha}"),
            format!("https://hub.unahash.com/v2/una/./blobs/sha256:{valid_sha}"),
            format!("https://hub.unahash.com/v2/una//blobs/sha256:{valid_sha}"),
            format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha512:{valid_sha}"),
            format!(
                "https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{}",
                "A".repeat(64)
            ),
            format!(
                "https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{}",
                "a".repeat(63)
            ),
            format!(
                "https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{}",
                "a".repeat(65)
            ),
            format!(
                "https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{}",
                "g".repeat(64)
            ),
            format!("https://evil.example/v2/una/firmwares/una-axe/blobs/sha256:{valid_sha}"),
        ] {
            assert!(
                validate_download_url(&bad_oci, true, false).is_err(),
                "expected rejection for {bad_oci}"
            );
        }

        // Catalog origin must strictly allow only hub.unahash.com and unahash.com.
        assert!(validate_origin("https://hub.unahash.com").is_ok());
        assert!(validate_origin("https://unahash.com").is_ok());
        assert!(validate_origin("https://releases.unahash.com").is_err());
        assert!(validate_origin("https://evil.unahash.com").is_err());
        assert!(validate_origin("https://evil.example").is_err());
        // hub.unahash.com and loopback /oci route through OCI catalog index.
        let hub_url = validate_origin("https://hub.unahash.com").unwrap().0;
        assert_eq!(
            use_oci_index(&hub_url).as_ref().map(Url::as_str),
            Some("https://hub.unahash.com/")
        );
        let oci_loop = validate_origin("http://127.0.0.1:8080/oci").unwrap().0;
        assert_eq!(
            use_oci_index(&oci_loop).as_ref().map(Url::as_str),
            Some("http://127.0.0.1:8080/")
        );
        let direct_loop = validate_origin("http://127.0.0.1:8080").unwrap().0;
        assert!(use_oci_index(&direct_loop).is_none());
        let web_origin = validate_origin("https://unahash.com").unwrap().0;
        assert!(use_oci_index(&web_origin).is_none());
    }

    #[test]
    fn semver_comparison_handles_core_and_prerelease() {
        assert!(is_newer_version("0.2.5", "0.3.0"));
        assert!(is_newer_version("0.2.9", "0.10.0"));
        assert!(is_newer_version("0.3.0-rc.1", "0.3.0"));
        assert!(is_newer_version("0.3.0-rc.1", "0.3.0-rc.2"));
        assert!(is_newer_version("0.3.0-alpha.1", "0.3.0-beta.1"));
        assert!(is_newer_version("v0.3.0", "v0.3.1"));
        assert!(!is_newer_version("0.3.0", "0.3.0"));
        assert!(!is_newer_version("0.3.0", "0.3.0-rc.1"));
        assert!(!is_newer_version("0.3.1", "0.3.0"));
        assert!(!is_newer_version("0.3.0", "0.3.0+build.5"));
        assert!(!is_newer_version("not-a-version", "0.3.0"));
    }

    fn spawn_mock_server(
        responses: Vec<(String, u16, Vec<u8>, Option<String>)>,
    ) -> (String, Arc<AtomicUsize>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let handle = thread::spawn(move || {
            for (expected_path, status, body, location) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                hits_clone.fetch_add(1, Ordering::SeqCst);
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                }
                assert!(
                    request_line.contains(&format!("GET {expected_path} ")),
                    "unexpected request line: {request_line}"
                );
                let reason = match status {
                    200 => "OK",
                    302 => "Found",
                    _ => "Error",
                };
                let mut headers = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                if let Some(loc) = location {
                    headers.push_str(&format!("Location: {loc}\r\n"));
                }
                headers.push_str("\r\n");
                stream.write_all(headers.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
                stream.flush().unwrap();
            }
        });
        (format!("http://{addr}"), hits, handle)
    }

    #[test]
    fn mock_http_verified_download_cache_and_sha_rejection() {
        let payload = b"UNA OS verified firmware package payload".to_vec();
        let sha = hex::encode(Sha256::digest(&payload));
        let size = payload.len() as u64;

        let (origin, hits, handle) = spawn_mock_server(vec![
            ("/good.zip".into(), 200, payload.clone(), None),
            (
                "/bad.zip".into(),
                200,
                b"tampered payload bytes".to_vec(),
                None,
            ),
            (
                "/redir.zip".into(),
                302,
                Vec::new(),
                Some(format!(
                    "https://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:{}",
                    "d".repeat(64)
                )),
            ),
        ]);

        let cache = tempfile::tempdir().unwrap();
        let mut updates = Vec::new();
        let first = download_verified_detailed(
            &format!("{origin}/good.zip"),
            &sha,
            size,
            cache.path(),
            |done, total| updates.push((done, total)),
        )
        .unwrap();
        assert!(!first.cached);
        assert_eq!(first.sha256, sha);
        assert_eq!(first.size, size);
        assert_eq!(fs::read(&first.path).unwrap(), payload);
        assert_eq!(updates.last().copied(), Some((size, size)));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Second call must reuse cache without making another HTTP request.
        let second = download_verified_detailed(
            &format!("{origin}/good.zip"),
            &sha,
            size,
            cache.path(),
            |_, _| {},
        )
        .unwrap();
        assert!(second.cached);
        assert_eq!(second.path, first.path);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // SHA-256 mismatch must fail and not leave a file at expected path.
        let wrong_sha = "b".repeat(64);
        let bad_err = download_verified(
            &format!("{origin}/bad.zip"),
            &wrong_sha,
            22,
            cache.path(),
            |_, _| {},
        )
        .unwrap_err();
        assert!(bad_err.to_string().contains("SHA-256 mismatch"));
        assert!(!cache.path().join(format!("{wrong_sha}.zip")).exists());

        // Redirects must be rejected (max_redirects(0)).
        let redir_err = download_verified(
            &format!("{origin}/redir.zip"),
            &"c".repeat(64),
            10,
            cache.path(),
            |_, _| {},
        )
        .unwrap_err();
        let msg = redir_err.to_string();
        assert!(
            msg.contains("302") || msg.contains("redirect") || msg.contains("Redirect"),
            "unexpected redirect error: {msg}"
        );

        handle.join().unwrap();
    }

    fn sign_test_envelope(payload: &str, key: &ed25519_dalek::SigningKey) -> Vec<u8> {
        use ed25519_dalek::Signer;
        let sig = hex::encode(key.sign(payload.as_bytes()).to_bytes());
        serde_json::to_vec(&serde_json::json!({
            "signed": payload,
            "signature": sig,
        }))
        .unwrap()
    }

    #[test]
    fn mock_http_fetch_index_lazy_family_and_rejections() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[11u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let env_flash = sign_test_envelope(LIVE_UNAFLASH_SAMPLE, &signing_key);
        let env_z15 = sign_test_envelope(LIVE_ASIC_Z15_SAMPLE, &signing_key);
        let env_z11 = sign_test_envelope(LIVE_ASIC_Z11_SAMPLE, &signing_key);
        let index_json = build_test_index_json(&env_flash, b"unused-axe", &env_z15, &env_z11);
        let env_index = sign_test_envelope(&index_json, &signing_key);
        let unsigned_index = index_json.as_bytes().to_vec();
        let tampered_index = String::from_utf8(env_index.clone())
            .unwrap()
            .replace("2.1.0", "9.9.9")
            .into_bytes();
        // Validly signed by the same key, but different bytes than index.json SHA-256 -> must fail.
        let different_z15 = sign_test_envelope(
            &LIVE_ASIC_Z15_SAMPLE.replace("2.1.0", "2.1.9"),
            &signing_key,
        );
        // Tampered Ed25519 signature over the exact bytes referenced in a modified index.
        let bad_sig_z15 = String::from_utf8(env_z15.clone())
            .unwrap()
            .replace("2.1.0", "2.1.8")
            .into_bytes();
        let index_for_bad_sig =
            build_test_index_json(&env_flash, b"unused-axe", &bad_sig_z15, &env_z11);
        let env_index_bad_sig = sign_test_envelope(&index_for_bad_sig, &signing_key);

        let (origin, hits, handle) = spawn_mock_server(vec![
            (CATALOG_INDEX_PATH.into(), 200, env_index, None),
            ("/catalog/asic-z15.json".into(), 200, env_z15, None),
            (UNAFLASH_PATH.into(), 200, env_flash, None),
            (CATALOG_INDEX_PATH.into(), 200, unsigned_index, None),
            (CATALOG_INDEX_PATH.into(), 200, tampered_index, None),
            ("/catalog/asic-z15.json".into(), 200, different_z15, None),
            (CATALOG_INDEX_PATH.into(), 200, env_index_bad_sig, None),
            ("/catalog/asic-z15.json".into(), 200, bad_sig_z15, None),
        ]);

        // 1. Startup fetches ONLY index.json.
        let index = fetch_catalog_index_with_key(&origin, &verifying_key).unwrap();
        assert_eq!(index.schema_version, 3);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 2. Lazy fetch loads ONLY asic-z15.json (never asic-z11.json or una-axe.json).
        let z15 =
            fetch_asic_family_catalog_with_key(&origin, &index, "z15", &verifying_key).unwrap();
        assert_eq!(z15.family, "z15");
        let ordered = z15.ordered_releases();
        assert_eq!(ordered[0].0, "stable");
        assert_eq!(ordered[1].0, "rc");
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        // 3. unaflash.json verified against index.json.
        let releases =
            fetch_flash_releases_with_key(&origin, Some(&index), &verifying_key).unwrap();
        assert_eq!(releases.len(), 2);
        assert_eq!(hits.load(Ordering::SeqCst), 3);

        // 4. Unsigned and tampered index.json fail closed.
        assert!(fetch_catalog_index_with_key(&origin, &verifying_key).is_err());
        assert!(fetch_catalog_index_with_key(&origin, &verifying_key).is_err());

        // 5. Section SHA-256 mismatch against index.json fails closed even if validly signed.
        let sha_err =
            fetch_asic_family_catalog_with_key(&origin, &index, "z15", &verifying_key).unwrap_err();
        assert!(
            sha_err.to_string().contains("SHA-256 mismatch")
                || sha_err.to_string().contains("size mismatch"),
            "unexpected section hash error: {sha_err}"
        );

        // 6. Matching index SHA-256 but tampered Ed25519 signature fails closed.
        let index_bad_sig = fetch_catalog_index_with_key(&origin, &verifying_key).unwrap();
        let sig_err =
            fetch_asic_family_catalog_with_key(&origin, &index_bad_sig, "z15", &verifying_key)
                .unwrap_err();
        assert!(
            sig_err.to_string().contains("Ed25519 signature"),
            "unexpected section sig error: {sig_err}"
        );

        // 7. Unknown family fails immediately without network request.
        assert!(
            fetch_asic_family_catalog_with_key(&origin, &index, "s19", &verifying_key).is_err()
        );

        handle.join().unwrap();
    }

    #[test]
    fn mock_http_fetch_asic_family_and_download_manual_nand_zip() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[22u8; 32]);
        let verifying_key = signing_key.verifying_key();
        // Build a valid signed manual-nand ZIP fixture and serve it as an OCI blob without .zip extension.
        let mut zip_buf = std::io::Cursor::new(Vec::new());
        let (kernel_sha, dtb_sha) = {
            use ed25519_dalek::Signer;
            use zip::write::SimpleFileOptions;
            let mk_image = |name: &[u8], body: &[u8]| {
                let mut img = vec![0u8; 64];
                img[0..4].copy_from_slice(&0x27051956u32.to_be_bytes());
                let size = body.len() as u32;
                img[12..16].copy_from_slice(&size.to_be_bytes());
                img[32..32 + name.len()].copy_from_slice(name);
                let dcrc = crc32fast::hash(body);
                img[24..28].copy_from_slice(&dcrc.to_be_bytes());
                img[29] = 2;
                img[30] = 3;
                img.extend_from_slice(body);
                let hcrc = crc32fast::hash(&img[..64]);
                img[4..8].copy_from_slice(&hcrc.to_be_bytes());
                img
            };
            let runtime = mk_image(b"UNA OS Z15 runtime", b"runtime");
            let recovery = mk_image(b"UNA OS Z15 recovery", b"recovery");
            let kernel = b"fixture-kernel";
            let dtb = b"fixture-dtb";
            let uenv = b"bootargs=console=ttyPS0 una_clean_installer=1\n";
            let mut writer = zip::ZipWriter::new(&mut zip_buf);
            let opts = SimpleFileOptions::default();
            let mut files = BTreeMap::new();
            for (name, content) in [
                ("bin/uramdisk.image.gz", runtime.as_slice()),
                ("bin/uImage", kernel.as_slice()),
                ("devicetree.dtb", dtb.as_slice()),
                ("uEnv.txt", uenv.as_slice()),
                ("uramdisk.image.gz", recovery.as_slice()),
            ] {
                writer.start_file(name, opts).unwrap();
                writer.write_all(content).unwrap();
                files.insert(name.to_owned(), hex::encode(Sha256::digest(content)));
            }
            let manifest = serde_json::json!({
                "schemaVersion": 1,
                "version": "2.1.0",
                "model": "z15-family",
                "files": files,
            });
            let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
            let sig = signing_key.sign(&manifest_bytes).to_bytes();
            writer.start_file("manifest.json", opts).unwrap();
            writer.write_all(&manifest_bytes).unwrap();
            writer.start_file("manifest.sig", opts).unwrap();
            writer.write_all(&sig).unwrap();
            writer.finish().unwrap();
            (
                hex::encode(Sha256::digest(kernel)),
                hex::encode(Sha256::digest(dtb)),
            )
        };
        let payload = zip_buf.into_inner();
        let sha = hex::encode(Sha256::digest(&payload));
        let size = payload.len() as u64;
        let oci_blob_path = format!("/v2/una/firmwares/z15/blobs/sha256:{sha}");

        let env_z15 = sign_test_envelope(LIVE_ASIC_Z15_SAMPLE, &signing_key);
        let env_index = sign_test_envelope(
            &build_test_index_json(b"f", b"a", &env_z15, b"z11"),
            &signing_key,
        );

        let (origin, _, handle) = spawn_mock_server(vec![
            (CATALOG_INDEX_PATH.into(), 200, env_index, None),
            ("/catalog/asic-z15.json".into(), 200, env_z15, None),
            (oci_blob_path.clone(), 200, payload.clone(), None),
        ]);

        let index = fetch_catalog_index_with_key(&origin, &verifying_key).unwrap();
        let family =
            fetch_asic_family_catalog_with_key(&origin, &index, "z15", &verifying_key).unwrap();
        assert_eq!(family.ordered_releases()[0].0, "stable");

        let artifact = ArtifactRef {
            url: format!("{origin}{oci_blob_path}"),
            sha256: sha.clone(),
            size,
        };
        let cache = tempfile::tempdir().unwrap();
        let outcome = download_artifact_ref(&artifact, cache.path(), |_, _| {}).unwrap();
        assert!(!outcome.cached);
        assert_eq!(outcome.sha256, sha);
        assert_eq!(
            outcome.path.extension().and_then(|e| e.to_str()),
            Some("bin")
        );
        assert_eq!(fs::read(&outcome.path).unwrap(), payload);

        // End-to-end: downloaded extensionless OCI blob saved as <sha>.bin verifies cleanly as a manual-NAND ZIP.
        crate::release::verify_public_release_with_hashes_and_key(
            &outcome.path,
            &sha,
            "z15e",
            &kernel_sha,
            &dtb_sha,
            &verifying_key,
            crate::release::ReleaseVerifyOptions::default(),
        )
        .unwrap();

        handle.join().unwrap();
    }

    #[test]
    fn mock_http_fetch_esp32_catalog_verify_and_download_bin() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[33u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let app_payload = b"ESP32-S3 UNA Axe app fixture".to_vec();
        let app_sha = hex::encode(Sha256::digest(&app_payload));
        let merged_sha = "b".repeat(64);
        let bl_sha = "c".repeat(64);
        let pt_sha = "d".repeat(64);

        let sample_valid = serde_json::json!({
            "schemaVersion": 1,
            "models": [
                { "id": "nerdqaxe-pp", "name": "NerdQAxe++ (4x BM1370)" },
                { "id": "bitaxe-gamma", "name": "Bitaxe Gamma (BM1370)" }
            ],
            "releases": [
                {
                    "id": "una-axe-1.0.0",
                    "version": "1.0.0",
                    "channel": "stable",
                    "kind": "esp32-s3",
                    "chip": "esp32s3",
                    "boards": ["nerdqaxe-pp", "bitaxe-gamma", "nerdoctaxe-gamma", "nerdaxe-gaia"],
                    "app": {
                        "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{app_sha}"),
                        "sha256": app_sha,
                        "size": app_payload.len() as u64
                    },
                    "merged": {
                        "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{merged_sha}"),
                        "sha256": merged_sha,
                        "size": 1024 * 1024
                    },
                    "bootloader": {
                        "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{bl_sha}"),
                        "sha256": bl_sha,
                        "size": 24 * 1024
                    },
                    "partitionTable": {
                        "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{pt_sha}"),
                        "sha256": pt_sha,
                        "size": 4096
                    }
                }
            ]
        });
        let valid_json = serde_json::to_string(&sample_valid).unwrap();

        let mut bad_chip = sample_valid.clone();
        bad_chip["releases"][0]["chip"] = serde_json::json!("esp32");
        let bad_chip_json = serde_json::to_string(&bad_chip).unwrap();

        let mut bad_kind = sample_valid.clone();
        bad_kind["releases"][0]["kind"] = serde_json::json!("manual-nand");
        let bad_kind_json = serde_json::to_string(&bad_kind).unwrap();

        let mut bad_url = sample_valid.clone();
        bad_url["releases"][0]["app"]["url"] =
            serde_json::json!("https://evil.example/una-axe.bin");
        let bad_url_json = serde_json::to_string(&bad_url).unwrap();

        let bin_path = format!("/una-axe/{app_sha}.bin");
        let (origin, _, handle) = spawn_mock_server(vec![
            (
                UNA_AXE_CATALOG_PATH.into(),
                200,
                sign_test_envelope(&valid_json, &signing_key),
                None,
            ),
            // Unsigned plain JSON rejected
            (
                UNA_AXE_CATALOG_PATH.into(),
                200,
                valid_json.as_bytes().to_vec(),
                None,
            ),
            // Invalid chip rejected
            (
                UNA_AXE_CATALOG_PATH.into(),
                200,
                sign_test_envelope(&bad_chip_json, &signing_key),
                None,
            ),
            // Invalid kind rejected
            (
                UNA_AXE_CATALOG_PATH.into(),
                200,
                sign_test_envelope(&bad_kind_json, &signing_key),
                None,
            ),
            // Untrusted URL rejected
            (
                UNA_AXE_CATALOG_PATH.into(),
                200,
                sign_test_envelope(&bad_url_json, &signing_key),
                None,
            ),
            // Verified .bin download
            (bin_path.clone(), 200, app_payload.clone(), None),
        ]);

        let cat = fetch_esp32_catalog_with_key(&origin, None, &verifying_key).unwrap();
        assert_eq!(cat.schema_version, 1);
        assert_eq!(cat.models.len(), 2);
        assert_eq!(cat.releases.len(), 1);
        assert_eq!(cat.releases[0].chip, "esp32s3");
        assert!(cat.releases[0].bootloader.is_some());
        assert!(cat.releases[0].partition_table.is_some());
        assert!(cat.releases[0].oci_ref.is_none());
        let reserialized = serde_json::to_value(&cat.releases[0]).unwrap();
        assert!(reserialized.get("ociRef").is_none());

        // Unsigned, bad chip, bad kind, bad URL all fail closed
        assert!(fetch_esp32_catalog_with_key(&origin, None, &verifying_key).is_err());
        assert!(fetch_esp32_catalog_with_key(&origin, None, &verifying_key).is_err());
        assert!(fetch_esp32_catalog_with_key(&origin, None, &verifying_key).is_err());
        assert!(fetch_esp32_catalog_with_key(&origin, None, &verifying_key).is_err());

        // Verified .bin download + cache hit
        let artifact = Esp32Artifact {
            url: format!("{origin}{bin_path}"),
            sha256: app_sha.clone(),
            size: app_payload.len() as u64,
        };
        let cache = tempfile::tempdir().unwrap();
        let out1 = download_esp32_artifact(&artifact, cache.path(), |_, _| {}).unwrap();
        assert!(!out1.cached);
        assert_eq!(out1.path.extension().and_then(|e| e.to_str()), Some("bin"));
        assert_eq!(fs::read(&out1.path).unwrap(), app_payload);

        let out2 = download_esp32_artifact(&artifact, cache.path(), |_, _| {}).unwrap();
        assert!(out2.cached);
        assert_eq!(out2.path, out1.path);

        handle.join().unwrap();
    }

    #[test]
    fn mock_http_fetch_esp32_catalog_oci_ref_and_download_blob() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[44u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let app_payload = b"ESP32-S3 UNA Axe OCI blob fixture".to_vec();
        let app_sha = hex::encode(Sha256::digest(&app_payload));
        let merged_sha = "b".repeat(64);
        let bl_sha = "c".repeat(64);
        let pt_sha = "d".repeat(64);
        let oci_ref = "hub.unahash.com/una/firmwares/una-axe:1.2.3";

        let sample_oci = serde_json::json!({
            "schemaVersion": 1,
            "models": [
                { "id": "nerdqaxe-pp", "name": "NerdQAxe++ (4x BM1370)" }
            ],
            "releases": [
                {
                    "id": "una-axe-1.2.3",
                    "version": "1.2.3",
                    "channel": "stable",
                    "kind": "esp32-s3",
                    "chip": "esp32s3",
                    "boards": ["nerdqaxe-pp"],
                    "ociRef": oci_ref,
                    "app": {
                        "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{app_sha}"),
                        "sha256": app_sha,
                        "size": app_payload.len() as u64
                    },
                    "merged": {
                        "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{merged_sha}"),
                        "sha256": merged_sha,
                        "size": 1024 * 1024
                    },
                    "bootloader": {
                        "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{bl_sha}"),
                        "sha256": bl_sha,
                        "size": 24 * 1024
                    },
                    "partitionTable": {
                        "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{pt_sha}"),
                        "sha256": pt_sha,
                        "size": 4096
                    }
                }
            ]
        });
        let oci_json = serde_json::to_string(&sample_oci).unwrap();
        let blob_path = format!("/v2/una/firmwares/una-axe/blobs/sha256:{app_sha}");

        let (origin, _, handle) = spawn_mock_server(vec![
            (
                UNA_AXE_CATALOG_PATH.into(),
                200,
                sign_test_envelope(&oci_json, &signing_key),
                None,
            ),
            (blob_path.clone(), 200, app_payload.clone(), None),
        ]);

        let cat = fetch_esp32_catalog_with_key(&origin, None, &verifying_key).unwrap();
        assert_eq!(cat.releases.len(), 1);
        assert_eq!(cat.releases[0].oci_ref.as_deref(), Some(oci_ref));
        assert!(cat.releases[0]
            .app
            .url
            .starts_with("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:"));

        let reserialized = serde_json::to_value(&cat.releases[0]).unwrap();
        assert_eq!(
            reserialized.get("ociRef").and_then(|v| v.as_str()),
            Some(oci_ref)
        );

        let artifact = Esp32Artifact {
            url: format!("{origin}{blob_path}"),
            sha256: app_sha.clone(),
            size: app_payload.len() as u64,
        };
        let cache = tempfile::tempdir().unwrap();
        let out1 = download_esp32_artifact(&artifact, cache.path(), |_, _| {}).unwrap();
        assert!(!out1.cached);
        assert_eq!(out1.sha256, app_sha);
        assert_eq!(out1.path.extension().and_then(|e| e.to_str()), Some("bin"));
        assert_eq!(
            out1.path.file_name().and_then(|n| n.to_str()),
            Some(format!("{app_sha}.bin").as_str())
        );
        assert_eq!(fs::read(&out1.path).unwrap(), app_payload);

        let out2 = download_esp32_artifact(&artifact, cache.path(), |_, _| {}).unwrap();
        assert!(out2.cached);
        assert_eq!(out2.path, out1.path);
        assert_eq!(out2.sha256, app_sha);

        handle.join().unwrap();
    }

    type MockResponse = (String, u16, Vec<u8>, Option<String>, Option<String>);

    fn spawn_mock_server_with_accept(
        responses: Vec<MockResponse>,
    ) -> (String, Arc<AtomicUsize>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let handle = thread::spawn(move || {
            for (expected_path, status, body, location, expected_accept) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                hits_clone.fetch_add(1, Ordering::SeqCst);
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut accept_header = None;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some((name, val)) = line.split_once(':') {
                        if name.trim().eq_ignore_ascii_case("accept") {
                            accept_header = Some(val.trim().to_owned());
                        }
                    }
                }
                assert!(
                    request_line.contains(&format!("GET {expected_path} ")),
                    "unexpected request line: {request_line}"
                );
                if let Some(expected) = expected_accept {
                    assert_eq!(
                        accept_header.as_deref(),
                        Some(expected.as_str()),
                        "unexpected Accept header for {expected_path}"
                    );
                }
                let reason = match status {
                    200 => "OK",
                    302 => "Found",
                    _ => "Error",
                };
                let mut headers = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                if let Some(loc) = location {
                    headers.push_str(&format!("Location: {loc}\r\n"));
                }
                headers.push_str("\r\n");
                stream.write_all(headers.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
                stream.flush().unwrap();
            }
        });
        (format!("http://{addr}"), hits, handle)
    }

    fn build_oci_manifest_bytes(entries: &[(&str, &str, u64)]) -> Vec<u8> {
        let layers: Vec<serde_json::Value> = entries
            .iter()
            .map(|(title, digest, size)| {
                serde_json::json!({
                    "mediaType": "application/vnd.unahash.catalog.v1+json",
                    "digest": digest,
                    "size": size,
                    "annotations": {
                        OCI_TITLE_ANNOTATION: title,
                    }
                })
            })
            .collect();
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": OCI_MANIFEST_MEDIA_TYPE,
            "layers": layers,
        }))
        .unwrap()
    }

    #[test]
    fn mock_http_oci_split_catalog_v3_lazy_family_loading_with_manifest_cache() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[77u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let sha = "a".repeat(64);
        let axe_sample = serde_json::json!({
            "schemaVersion": 1,
            "models": [{ "id": "nerdqaxe-pp", "name": "NerdQAxe++" }],
            "releases": [{
                "id": "una-axe-1.0.0",
                "version": "1.0.0",
                "channel": "stable",
                "kind": "esp32-s3",
                "chip": "esp32s3",
                "boards": ["nerdqaxe-pp"],
                "ociRef": "hub.unahash.com/una/firmwares/una-axe:1.0.0",
                "app": {
                    "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{sha}"),
                    "sha256": sha,
                    "size": 1024
                },
                "merged": {
                    "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{sha}"),
                    "sha256": sha,
                    "size": 2048
                }
            }]
        })
        .to_string();

        let env_z15 = sign_test_envelope(LIVE_ASIC_Z15_SAMPLE, &signing_key);
        let env_z11 = sign_test_envelope(LIVE_ASIC_Z11_SAMPLE, &signing_key);
        let env_axe = sign_test_envelope(&axe_sample, &signing_key);
        let env_flash = sign_test_envelope(LIVE_UNAFLASH_SAMPLE, &signing_key);
        let index_json = build_test_index_json(&env_flash, &env_axe, &env_z15, &env_z11);
        let env_index = sign_test_envelope(&index_json, &signing_key);

        let dig_index = format!("sha256:{}", hex::encode(Sha256::digest(&env_index)));
        let dig_z15 = format!("sha256:{}", hex::encode(Sha256::digest(&env_z15)));
        let dig_z11 = format!("sha256:{}", hex::encode(Sha256::digest(&env_z11)));
        let dig_axe = format!("sha256:{}", hex::encode(Sha256::digest(&env_axe)));
        let dig_flash = format!("sha256:{}", hex::encode(Sha256::digest(&env_flash)));

        let manifest_bytes = build_oci_manifest_bytes(&[
            ("index.json", &dig_index, env_index.len() as u64),
            ("asic-z15.json", &dig_z15, env_z15.len() as u64),
            ("asic-z11.json", &dig_z11, env_z11.len() as u64),
            ("una-axe.json", &dig_axe, env_axe.len() as u64),
            ("unaflash.json", &dig_flash, env_flash.len() as u64),
        ]);

        let manifest_path =
            format!("/v2/{OCI_CATALOG_INDEX_REPO}/manifests/{OCI_CATALOG_INDEX_TAG}");
        // Server ONLY expects manifest + index.json + asic-z15.json.
        // Neither asic-z11.json nor una-axe.json nor unaflash.json may be touched!
        let (base, hits, handle) = spawn_mock_server_with_accept(vec![
            (
                manifest_path,
                200,
                manifest_bytes,
                None,
                Some(OCI_MANIFEST_MEDIA_TYPE.into()),
            ),
            (
                format!("/v2/{OCI_CATALOG_INDEX_REPO}/blobs/{dig_index}"),
                200,
                env_index,
                None,
                None,
            ),
            (
                format!("/v2/{OCI_CATALOG_INDEX_REPO}/blobs/{dig_z15}"),
                200,
                env_z15,
                None,
                None,
            ),
        ]);
        let origin = format!("{base}/oci");

        // Startup: index.json only (1 manifest GET + 1 blob GET = 2 requests).
        let index = fetch_catalog_index_with_key(&origin, &verifying_key).unwrap();
        assert_eq!(index.schema_version, 3);
        assert_eq!(index.asic_sections().len(), 2);
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        // Lazy family fetch: ONLY asic-z15.json (reuses cached manifest -> 3 total requests).
        let z15 =
            fetch_asic_family_catalog_with_key(&origin, &index, "z15", &verifying_key).unwrap();
        assert_eq!(z15.family, "z15");
        let ordered = z15.ordered_releases();
        assert_eq!(ordered.len(), 2);
        assert_eq!(ordered[0].0, "stable");
        assert_eq!(ordered[0].1.version, "2.1.0");
        assert_eq!(ordered[1].0, "rc");
        assert_eq!(ordered[1].1.version, "2.2.0-rc.1");
        assert_eq!(hits.load(Ordering::SeqCst), 3);

        invalidate_oci_manifest_cache(&format!("{base}/"));
        handle.join().unwrap();
    }

    #[test]
    fn mock_http_oci_split_catalog_v3_verifies_unaflash_and_una_axe_against_index() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[78u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let sha = "a".repeat(64);
        let axe_sample = serde_json::json!({
            "schemaVersion": 1,
            "models": [{ "id": "nerdqaxe-pp", "name": "NerdQAxe++" }],
            "releases": [{
                "id": "una-axe-1.0.0",
                "version": "1.0.0",
                "channel": "stable",
                "kind": "esp32-s3",
                "chip": "esp32s3",
                "boards": ["nerdqaxe-pp"],
                "ociRef": "hub.unahash.com/una/firmwares/una-axe:1.0.0",
                "app": {
                    "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{sha}"),
                    "sha256": sha,
                    "size": 1024
                },
                "merged": {
                    "url": format!("https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{sha}"),
                    "sha256": sha,
                    "size": 2048
                }
            }]
        })
        .to_string();

        let env_z15 = sign_test_envelope(LIVE_ASIC_Z15_SAMPLE, &signing_key);
        let env_z11 = sign_test_envelope(LIVE_ASIC_Z11_SAMPLE, &signing_key);
        let env_axe = sign_test_envelope(&axe_sample, &signing_key);
        let env_flash = sign_test_envelope(LIVE_UNAFLASH_SAMPLE, &signing_key);
        let index_json = build_test_index_json(&env_flash, &env_axe, &env_z15, &env_z11);
        let env_index = sign_test_envelope(&index_json, &signing_key);

        let dig_index = format!("sha256:{}", hex::encode(Sha256::digest(&env_index)));
        let dig_axe = format!("sha256:{}", hex::encode(Sha256::digest(&env_axe)));
        let dig_flash = format!("sha256:{}", hex::encode(Sha256::digest(&env_flash)));

        let manifest_bytes = build_oci_manifest_bytes(&[
            ("index.json", &dig_index, env_index.len() as u64),
            ("una-axe.json", &dig_axe, env_axe.len() as u64),
            ("unaflash.json", &dig_flash, env_flash.len() as u64),
        ]);

        let manifest_path =
            format!("/v2/{OCI_CATALOG_INDEX_REPO}/manifests/{OCI_CATALOG_INDEX_TAG}");
        let (base, hits, handle) = spawn_mock_server_with_accept(vec![
            (
                manifest_path,
                200,
                manifest_bytes,
                None,
                Some(OCI_MANIFEST_MEDIA_TYPE.into()),
            ),
            (
                format!("/v2/{OCI_CATALOG_INDEX_REPO}/blobs/{dig_index}"),
                200,
                env_index,
                None,
                None,
            ),
            (
                format!("/v2/{OCI_CATALOG_INDEX_REPO}/blobs/{dig_flash}"),
                200,
                env_flash,
                None,
                None,
            ),
            (
                format!("/v2/{OCI_CATALOG_INDEX_REPO}/blobs/{dig_axe}"),
                200,
                env_axe,
                None,
                None,
            ),
        ]);
        let origin = format!("{base}/oci");

        let index = fetch_catalog_index_with_key(&origin, &verifying_key).unwrap();
        let flash = fetch_flash_releases_with_key(&origin, Some(&index), &verifying_key).unwrap();
        let axe = fetch_esp32_catalog_with_key(&origin, Some(&index), &verifying_key).unwrap();
        assert_eq!(flash.len(), 2);
        assert_eq!(axe.releases.len(), 1);
        // 1 cached manifest GET + 3 blob GETs = 4 total HTTP requests.
        assert_eq!(hits.load(Ordering::SeqCst), 4);

        invalidate_oci_manifest_cache(&format!("{base}/"));
        handle.join().unwrap();
    }

    #[test]
    fn mock_http_oci_index_rejects_tampered_blob_missing_layer_duplicate_and_bad_sig() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[88u8; 32]);
        let verifying_key = signing_key.verifying_key();

        let env_z15 = sign_test_envelope(LIVE_ASIC_Z15_SAMPLE, &signing_key);
        let good_index_json = build_test_index_json(b"flash", b"axe", &env_z15, b"z11");
        let good_env = sign_test_envelope(&good_index_json, &signing_key);
        let good_dig = format!("sha256:{}", hex::encode(Sha256::digest(&good_env)));
        let good_len = good_env.len() as u64;

        let tampered_env = String::from_utf8(good_env.clone())
            .unwrap()
            .replace("2.1.0", "9.9.9")
            .into_bytes();
        let tampered_dig = format!("sha256:{}", hex::encode(Sha256::digest(&tampered_env)));
        let tampered_len = tampered_env.len() as u64;

        let manifest_path =
            format!("/v2/{OCI_CATALOG_INDEX_REPO}/manifests/{OCI_CATALOG_INDEX_TAG}");
        let m_tampered_blob = build_oci_manifest_bytes(&[("index.json", &good_dig, good_len)]);
        let m_missing = build_oci_manifest_bytes(&[("other.json", &good_dig, good_len)]);
        let m_duplicate = build_oci_manifest_bytes(&[
            ("index.json", &good_dig, good_len),
            ("index.json", &good_dig, good_len),
        ]);
        let m_bad_sig = build_oci_manifest_bytes(&[("index.json", &tampered_dig, tampered_len)]);

        let (base, _, handle) = spawn_mock_server_with_accept(vec![
            // 1. Blob bytes do not match manifest digest (same length) -> error + cache invalidated.
            (
                manifest_path.clone(),
                200,
                m_tampered_blob,
                None,
                Some(OCI_MANIFEST_MEDIA_TYPE.into()),
            ),
            (
                format!("/v2/{OCI_CATALOG_INDEX_REPO}/blobs/{good_dig}"),
                200,
                tampered_env.clone(),
                None,
                None,
            ),
            // 2. Missing requested layer title -> error + cache invalidated.
            (
                manifest_path.clone(),
                200,
                m_missing,
                None,
                Some(OCI_MANIFEST_MEDIA_TYPE.into()),
            ),
            // 3. Duplicate layer title -> error + cache invalidated.
            (
                manifest_path.clone(),
                200,
                m_duplicate,
                None,
                Some(OCI_MANIFEST_MEDIA_TYPE.into()),
            ),
            // 4. Digest matches tampered blob, but Ed25519 signature fails -> fail closed.
            (
                manifest_path,
                200,
                m_bad_sig,
                None,
                Some(OCI_MANIFEST_MEDIA_TYPE.into()),
            ),
            (
                format!("/v2/{OCI_CATALOG_INDEX_REPO}/blobs/{tampered_dig}"),
                200,
                tampered_env,
                None,
                None,
            ),
        ]);
        let origin = format!("{base}/oci");

        let err_digest = fetch_catalog_index_with_key(&origin, &verifying_key).unwrap_err();
        assert!(
            err_digest.to_string().contains("SHA-256 mismatch")
                || err_digest.to_string().contains("size mismatch"),
            "unexpected digest error: {err_digest}"
        );

        let err_missing = fetch_catalog_index_with_key(&origin, &verifying_key).unwrap_err();
        assert!(
            err_missing.to_string().contains("found 0"),
            "unexpected missing layer error: {err_missing}"
        );

        let err_dup = fetch_catalog_index_with_key(&origin, &verifying_key).unwrap_err();
        assert!(
            err_dup.to_string().contains("found 2"),
            "unexpected duplicate layer error: {err_dup}"
        );

        let err_sig = fetch_catalog_index_with_key(&origin, &verifying_key).unwrap_err();
        assert!(
            err_sig.to_string().contains("Ed25519 signature"),
            "unexpected signature error: {err_sig}"
        );

        invalidate_oci_manifest_cache(&format!("{base}/"));
        handle.join().unwrap();
    }

    fn read_request_headers(stream: &std::net::TcpStream) -> (String, BTreeMap<String, String>) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let mut headers = BTreeMap::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
            }
        }
        (request_line, headers)
    }

    fn make_test_payload(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| ((i.wrapping_mul(37)).wrapping_add(i >> 8) & 0xff) as u8)
            .collect()
    }

    #[test]
    fn mock_http_download_resumes_with_206_after_mid_stream_drop() {
        let payload = make_test_payload(128 * 1024);
        let sha = hex::encode(Sha256::digest(&payload));
        let size = payload.len() as u64;
        let split = 40_000usize;
        let payload_server = payload.clone();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let handle = thread::spawn(move || {
            // Attempt 1: send partial 200 OK body then drop connection mid-stream.
            let (mut stream, _) = listener.accept().unwrap();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let (req_line, headers) = read_request_headers(&stream);
            assert!(req_line.contains("GET /fw.bin "), "req: {req_line}");
            assert_eq!(
                headers.get("accept-encoding").map(String::as_str),
                Some("identity")
            );
            assert!(!headers.contains_key("range"));
            let hdr =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
            stream.write_all(hdr.as_bytes()).unwrap();
            stream.write_all(&payload_server[..split]).unwrap();
            stream.flush().unwrap();
            drop(stream);

            // Attempt 2: honor Range header with 206 Partial Content.
            let (mut stream, _) = listener.accept().unwrap();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let (req_line, headers) = read_request_headers(&stream);
            assert!(req_line.contains("GET /fw.bin "), "req: {req_line}");
            assert_eq!(
                headers.get("accept-encoding").map(String::as_str),
                Some("identity")
            );
            assert_eq!(
                headers.get("range").map(String::as_str),
                Some(format!("bytes={split}-").as_str())
            );
            let remaining = &payload_server[split..];
            let hdr = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {split}-{}/{size}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                size - 1,
                remaining.len()
            );
            stream.write_all(hdr.as_bytes()).unwrap();
            stream.write_all(remaining).unwrap();
            stream.flush().unwrap();
        });

        let cache = tempfile::tempdir().unwrap();
        let mut updates = Vec::new();
        let outcome = download_verified_detailed(
            &format!("http://{addr}/fw.bin"),
            &sha,
            size,
            cache.path(),
            |done, total| updates.push((done, total)),
        )
        .unwrap();

        handle.join().unwrap();
        assert!(!outcome.cached);
        assert_eq!(outcome.sha256, sha);
        assert_eq!(outcome.size, size);
        assert_eq!(fs::read(&outcome.path).unwrap(), payload);
        assert_eq!(updates.last().copied(), Some((size, size)));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn mock_http_download_restarts_when_200_ignores_range() {
        let payload = make_test_payload(64 * 1024);
        let sha = hex::encode(Sha256::digest(&payload));
        let size = payload.len() as u64;
        let split = 20_000usize;
        let payload_server = payload.clone();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let handle = thread::spawn(move || {
            // Attempt 1: send partial 200 OK body then drop connection.
            let (mut stream, _) = listener.accept().unwrap();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let (_, headers) = read_request_headers(&stream);
            assert_eq!(
                headers.get("accept-encoding").map(String::as_str),
                Some("identity")
            );
            let hdr =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
            stream.write_all(hdr.as_bytes()).unwrap();
            stream.write_all(&payload_server[..split]).unwrap();
            stream.flush().unwrap();
            drop(stream);

            // Attempt 2: ignore Range header and return full 200 OK body.
            let (mut stream, _) = listener.accept().unwrap();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let (_, headers) = read_request_headers(&stream);
            assert_eq!(
                headers.get("accept-encoding").map(String::as_str),
                Some("identity")
            );
            assert_eq!(
                headers.get("range").map(String::as_str),
                Some(format!("bytes={split}-").as_str())
            );
            let hdr =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
            stream.write_all(hdr.as_bytes()).unwrap();
            stream.write_all(&payload_server).unwrap();
            stream.flush().unwrap();
        });

        let cache = tempfile::tempdir().unwrap();
        let outcome = download_verified_detailed(
            &format!("http://{addr}/fw.bin"),
            &sha,
            size,
            cache.path(),
            |_, _| {},
        )
        .unwrap();

        handle.join().unwrap();
        assert!(!outcome.cached);
        assert_eq!(outcome.sha256, sha);
        assert_eq!(outcome.size, size);
        assert_eq!(fs::read(&outcome.path).unwrap(), payload);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn mock_http_download_rejects_invalid_content_range_on_206() {
        let payload = make_test_payload(32 * 1024);
        let sha = hex::encode(Sha256::digest(&payload));
        let size = payload.len() as u64;
        let split = 8_192usize;

        let bad_headers = [
            Some(format!("bytes 999-{}/{size}", size - 1)),
            Some(format!("bytes {split}-{}/{}", size - 1, size + 1)),
            Some(format!("bytes {split}-{}/{size}", size - 2)),
            None,
        ];

        for bad_content_range in bad_headers {
            let payload_server = payload.clone();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let hits_clone = Arc::clone(&hits);
            let handle = thread::spawn(move || {
                // Attempt 1: send partial 200 OK then drop.
                let (mut stream, _) = listener.accept().unwrap();
                hits_clone.fetch_add(1, Ordering::SeqCst);
                let _ = read_request_headers(&stream);
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(hdr.as_bytes()).unwrap();
                stream.write_all(&payload_server[..split]).unwrap();
                stream.flush().unwrap();
                drop(stream);

                // Attempt 2: return 206 with invalid/missing Content-Range.
                let (mut stream, _) = listener.accept().unwrap();
                hits_clone.fetch_add(1, Ordering::SeqCst);
                let _ = read_request_headers(&stream);
                let remaining = &payload_server[split..];
                let mut hdr = String::from("HTTP/1.1 206 Partial Content\r\n");
                if let Some(cr) = bad_content_range {
                    hdr.push_str(&format!("Content-Range: {cr}\r\n"));
                }
                hdr.push_str(&format!(
                    "Content-Length: {}\r\nConnection: close\r\n\r\n",
                    remaining.len()
                ));
                stream.write_all(hdr.as_bytes()).unwrap();
                stream.write_all(remaining).unwrap();
                stream.flush().unwrap();
            });

            let cache = tempfile::tempdir().unwrap();
            let err = download_verified_detailed(
                &format!("http://{addr}/fw.bin"),
                &sha,
                size,
                cache.path(),
                |_, _| {},
            )
            .unwrap_err();
            handle.join().unwrap();

            assert!(
                err.to_string().contains("Content-Range"),
                "expected Content-Range error, got: {err}"
            );
            assert!(!cache.path().join(format!("{sha}.bin")).exists());
            assert_eq!(hits.load(Ordering::SeqCst), 2);
        }
    }

    #[test]
    fn mock_http_fetch_bounded_retries_transient_error_and_fails_on_404() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let handle = thread::spawn(move || {
            // Attempt 1: drop connection immediately (transient transport error).
            let (stream, _) = listener.accept().unwrap();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let _ = read_request_headers(&stream);
            drop(stream);

            // Attempt 2: return 503 Service Unavailable (retryable).
            let (mut stream, _) = listener.accept().unwrap();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let _ = read_request_headers(&stream);
            stream
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            stream.flush().unwrap();
            drop(stream);

            // Attempt 3: return 200 OK.
            let (mut stream, _) = listener.accept().unwrap();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let _ = read_request_headers(&stream);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
            stream.flush().unwrap();

            // Separate call returning 404 must not retry.
            let (mut stream, _) = listener.accept().unwrap();
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let _ = read_request_headers(&stream);
            stream
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            stream.flush().unwrap();
        });

        let ok_url = Url::parse(&format!("http://{addr}/ok")).unwrap();
        let body = fetch_bounded(&ok_url, 1024, Duration::from_secs(5)).unwrap();
        assert_eq!(body, b"ok");
        assert_eq!(hits.load(Ordering::SeqCst), 3);

        let missing_url = Url::parse(&format!("http://{addr}/missing")).unwrap();
        let err = fetch_bounded(&missing_url, 1024, Duration::from_secs(5)).unwrap_err();
        assert!(err.to_string().contains("404"), "unexpected error: {err}");
        assert_eq!(hits.load(Ordering::SeqCst), 4);

        handle.join().unwrap();
    }

    #[test]
    fn current_platform_matches_release_identifiers() {
        let p = current_platform();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        assert_eq!(p, "macos-arm64");
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        assert_eq!(p, "macos-x86_64");
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        assert_eq!(p, "linux-x86_64");
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        assert_eq!(p, "windows-x64");
        assert!(!p.is_empty());
    }
}
