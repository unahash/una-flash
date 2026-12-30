//! Live `hub.unahash.com` catalog client and SHA-256-verified artifact downloader.
use anyhow::{anyhow, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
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

const CATALOG_PATH: &str = "/releases/catalog-v2.json";
const CATALOG_V1_PATH: &str = "/releases/catalog-v1.json";
pub const UNA_AXE_CATALOG_PATH: &str = "/releases/una-axe.json";
const UNAFLASH_PATH: &str = "/unaflash.json";

const OCI_MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
const OCI_TITLE_ANNOTATION: &str = "org.opencontainers.image.title";
const OCI_MANIFEST_CACHE_TTL: Duration = Duration::from_secs(10);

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
pub struct CatalogV1Model {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualNandRelease {
    pub id: String,
    #[serde(rename = "modelId")]
    pub model_id: String,
    pub version: String,
    pub channel: String,
    pub kind: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(rename = "ociRef", default, skip_serializing_if = "Option::is_none")]
    pub oci_ref: Option<String>,
}

impl ManualNandRelease {
    pub fn matches_model(&self, model_id: &str) -> bool {
        self.model_id.eq_ignore_ascii_case(model_id)
    }

    pub fn model_label<'a>(&'a self, models: &'a [CatalogV1Model]) -> &'a str {
        models
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(&self.model_id))
            .map(|m| m.name.as_str())
            .unwrap_or(&self.model_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogV1 {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(default)]
    pub models: Vec<CatalogV1Model>,
    #[serde(default)]
    pub releases: Vec<ManualNandRelease>,
}

impl CatalogV1 {
    pub fn filter_by_model(&self, model_id: &str) -> Self {
        let releases = self
            .releases
            .iter()
            .filter(|r| r.matches_model(model_id))
            .cloned()
            .collect();
        Self {
            schema_version: self.schema_version,
            models: self.models.clone(),
            releases,
        }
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
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    #[serde(rename = "familyId", default)]
    pub family_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetRef {
    #[serde(rename = "modelId", default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(rename = "familyId", default, skip_serializing_if = "Option::is_none")]
    pub family_id: Option<String>,
}

impl TargetRef {
    pub fn matches_model(&self, model_id: &str, models: &[CatalogModel]) -> bool {
        if let Some(ref target_model) = self.model_id {
            if target_model.eq_ignore_ascii_case(model_id) {
                return true;
            }
        }
        if let Some(ref target_family) = self.family_id {
            if let Some(model) = models.iter().find(|m| m.id.eq_ignore_ascii_case(model_id)) {
                return model.family_id.eq_ignore_ascii_case(target_family);
            }
        }
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    #[serde(default)]
    pub scope: String,
    pub channel: String,
    #[serde(default)]
    pub component: String,
    #[serde(default)]
    pub release: u64,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreVersion {
    pub id: String,
    pub version: String,
    pub artifact: Artifact,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareRelease {
    pub id: String,
    #[serde(rename = "coreVersionId", default)]
    pub core_version_id: String,
    #[serde(default)]
    pub target: TargetRef,
    pub version: String,
    pub channel: String,
    pub kind: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(rename = "ociRef", default, skip_serializing_if = "Option::is_none")]
    pub oci_ref: Option<String>,
}

impl FirmwareRelease {
    pub fn matches_model(&self, model_id: &str, models: &[CatalogModel]) -> bool {
        self.target.matches_model(model_id, models)
    }

    pub fn target_label<'a>(&'a self, models: &'a [CatalogModel]) -> &'a str {
        if let Some(ref model_id) = self.target.model_id {
            if let Some(m) = models.iter().find(|m| m.id == *model_id) {
                return &m.name;
            }
            return model_id;
        }
        if let Some(ref family_id) = self.target.family_id {
            return family_id;
        }
        "unknown"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleRelease {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(rename = "coreVersionIds", default)]
    pub core_version_ids: Vec<String>,
    #[serde(default)]
    pub targets: Vec<TargetRef>,
    pub artifact: Artifact,
}

impl ModuleRelease {
    pub fn matches_model(&self, model_id: &str, models: &[CatalogModel]) -> bool {
        if self.targets.is_empty() {
            return true;
        }
        self.targets
            .iter()
            .any(|target| target.matches_model(model_id, models))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogV2 {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(default)]
    pub models: Vec<CatalogModel>,
    #[serde(rename = "coreVersions", default)]
    pub core_versions: Vec<CoreVersion>,
    #[serde(default)]
    pub firmwares: Vec<FirmwareRelease>,
    #[serde(default)]
    pub modules: Vec<ModuleRelease>,
}

impl CatalogV2 {
    pub fn filter_by_model(&self, model_id: &str) -> Self {
        let firmwares = self
            .firmwares
            .iter()
            .filter(|f| f.matches_model(model_id, &self.models))
            .cloned()
            .collect();
        let modules = self
            .modules
            .iter()
            .filter(|m| m.matches_model(model_id, &self.models))
            .cloned()
            .collect();
        Self {
            schema_version: self.schema_version,
            models: self.models.clone(),
            core_versions: self.core_versions.clone(),
            firmwares,
            modules,
        }
    }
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
    let mut req = agent.get(url.as_str());
    if let Some(accept_header) = accept {
        req = req.header("Accept", accept_header);
    }
    let response = req
        .call()
        .map_err(|e| anyhow!("HTTP request to {url} failed: {e}"))?;
    let status = response.status().as_u16();
    ensure!(
        status == 200,
        "Unexpected HTTP status {status} from {url} (redirects are disabled)"
    );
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
    response
        .into_body()
        .into_reader()
        .take(limit.saturating_add(1))
        .read_to_end(&mut body)
        .with_context(|| format!("Failed reading response from {url}"))?;
    ensure!(
        (body.len() as u64) <= limit,
        "Response body from {url} exceeded {limit} bytes"
    );
    Ok(body)
}

fn invalidate_oci_manifest_cache(cache_key: &str) {
    if let Ok(mut guard) = oci_manifest_cache().lock() {
        guard.remove(cache_key);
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

fn validate_catalog(catalog: &CatalogV2, allow_loopback: bool) -> Result<()> {
    ensure!(
        catalog.schema_version == 2,
        "Unsupported catalog schemaVersion {} (expected 2)",
        catalog.schema_version
    );
    for core in &catalog.core_versions {
        ensure!(
            is_lowercase_sha256(&core.artifact.sha256),
            "Invalid SHA-256 in coreVersion {}",
            core.id
        );
        ensure!(
            core.artifact.size > 0 && core.artifact.size <= MAX_FIRMWARE_BYTES,
            "Invalid size in coreVersion {}",
            core.id
        );
        validate_download_url(&core.artifact.url, false, allow_loopback)?;
    }
    for fw in &catalog.firmwares {
        ensure!(
            is_lowercase_sha256(&fw.sha256),
            "Invalid SHA-256 in firmware {}",
            fw.id
        );
        ensure!(
            fw.size > 0 && fw.size <= MAX_FIRMWARE_BYTES,
            "Invalid size in firmware {}",
            fw.id
        );
        validate_download_url(&fw.url, false, allow_loopback)?;
    }
    for module in &catalog.modules {
        ensure!(
            is_lowercase_sha256(&module.artifact.sha256),
            "Invalid SHA-256 in module {}",
            module.id
        );
        ensure!(
            module.artifact.size > 0 && module.artifact.size <= MAX_FIRMWARE_BYTES,
            "Invalid size in module {}",
            module.id
        );
        validate_download_url(&module.artifact.url, false, allow_loopback)?;
    }
    Ok(())
}

fn validate_catalog_v1(catalog: &CatalogV1, allow_loopback: bool) -> Result<()> {
    ensure!(
        catalog.schema_version == 1,
        "Unsupported catalog-v1 schemaVersion {} (expected 1)",
        catalog.schema_version
    );
    for release in &catalog.releases {
        ensure!(
            is_lowercase_sha256(&release.sha256),
            "Invalid SHA-256 in manual-nand release {}",
            release.id
        );
        ensure!(
            release.size > 0 && release.size <= MAX_FIRMWARE_BYTES,
            "Invalid size in manual-nand release {}",
            release.id
        );
        validate_download_url(&release.url, false, allow_loopback)?;
    }
    Ok(())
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

pub fn fetch_esp32_catalog(origin: &str) -> Result<Esp32Catalog> {
    let key = crate::signing::release_catalog_verifying_key()?;
    fetch_esp32_catalog_with_key(origin, &key)
}

pub fn fetch_esp32_catalog_with_key(
    origin: &str,
    verifying_key: &ed25519_dalek::VerifyingKey,
) -> Result<Esp32Catalog> {
    let (bytes, allow_loopback) =
        fetch_catalog_envelope(origin, UNA_AXE_CATALOG_PATH, "una-axe.json")?;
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

pub fn fetch_manual_nand_catalog(origin: &str) -> Result<CatalogV1> {
    let key = crate::signing::release_catalog_verifying_key()?;
    fetch_manual_nand_catalog_with_key(origin, &key)
}

pub fn fetch_manual_nand_catalog_with_key(
    origin: &str,
    verifying_key: &ed25519_dalek::VerifyingKey,
) -> Result<CatalogV1> {
    let (bytes, allow_loopback) =
        fetch_catalog_envelope(origin, CATALOG_V1_PATH, "catalog-v1.json")?;
    let verified =
        crate::signing::verify_signed_envelope(&bytes, verifying_key, MAX_CATALOG_BYTES as usize)
            .context("catalog-v1.json failed Ed25519 signature verification")?;
    let catalog: CatalogV1 =
        serde_json::from_slice(&verified).context("Failed parsing catalog-v1.json")?;
    validate_catalog_v1(&catalog, allow_loopback)?;
    Ok(catalog)
}

pub fn download_manual_nand_release(
    release: &ManualNandRelease,
    cache_dir: &Path,
    progress: impl FnMut(u64, u64),
) -> Result<DownloadOutcome> {
    download_verified_detailed(
        &release.url,
        &release.sha256,
        release.size,
        cache_dir,
        progress,
    )
}

pub fn fetch_catalog(origin: &str) -> Result<CatalogV2> {
    let key = crate::signing::release_catalog_verifying_key()?;
    fetch_catalog_with_key(origin, &key)
}

pub fn fetch_catalog_with_key(
    origin: &str,
    verifying_key: &ed25519_dalek::VerifyingKey,
) -> Result<CatalogV2> {
    let (bytes, allow_loopback) = fetch_catalog_envelope(origin, CATALOG_PATH, "catalog-v2.json")?;
    let verified =
        crate::signing::verify_signed_envelope(&bytes, verifying_key, MAX_CATALOG_BYTES as usize)
            .context("catalog-v2.json failed Ed25519 signature verification")?;
    let catalog: CatalogV2 =
        serde_json::from_slice(&verified).context("Failed parsing catalog-v2.json")?;
    validate_catalog(&catalog, allow_loopback)?;
    Ok(catalog)
}

pub fn fetch_flash_releases(origin: &str) -> Result<FlashReleases> {
    let key = crate::signing::release_catalog_verifying_key()?;
    fetch_flash_releases_with_key(origin, &key)
}

pub fn fetch_flash_releases_with_key(
    origin: &str,
    verifying_key: &ed25519_dalek::VerifyingKey,
) -> Result<FlashReleases> {
    let (bytes, allow_loopback) = fetch_catalog_envelope(origin, UNAFLASH_PATH, "unaflash.json")?;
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
    let response = agent
        .get(parsed_url.as_str())
        .call()
        .map_err(|e| anyhow!("Failed downloading {parsed_url}: {e}"))?;
    let status = response.status().as_u16();
    ensure!(
        status == 200,
        "Unexpected HTTP status {status} downloading {parsed_url} (redirects are disabled)"
    );
    if let Some(len_header) = response.headers().get("content-length") {
        if let Ok(len_str) = len_header.to_str() {
            if let Ok(len) = len_str.trim().parse::<u64>() {
                ensure!(
                    len == expected_size,
                    "Content-Length mismatch: expected {expected_size} bytes, server reported {len}"
                );
            }
        }
    }

    let mut temp = NamedTempFile::new_in(cache_dir)
        .with_context(|| format!("Failed creating temp file in {}", cache_dir.display()))?;
    let mut reader = response
        .into_body()
        .into_reader()
        .take(expected_size.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    let mut downloaded = 0u64;

    loop {
        let n = reader
            .read(&mut buf)
            .with_context(|| format!("Failed reading stream from {parsed_url}"))?;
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

    ensure!(
        downloaded == expected_size,
        "Downloaded size mismatch: expected {expected_size} bytes, got {downloaded}"
    );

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

    const LIVE_CATALOG_SAMPLE: &str = r#"{
      "schemaVersion": 2,
      "models": [
        { "familyId": "z15", "id": "z15e", "name": "Antminer Z15e" },
        { "familyId": "z15", "id": "z15", "name": "Antminer Z15" }
      ],
      "coreVersions": [
        {
          "id": "z15e-pilot-core-r78",
          "version": "0.8.50-dev.1",
          "artifact": {
            "channel": "nightly",
            "component": "web",
            "release": 78,
            "scope": "z15e-una-os-pilot",
            "sha256": "6fbbc08ac0d8829ac8b2acf657e1c263f9722143e6deedd828563023e2cad407",
            "size": 3399168,
            "url": "https://hub.unahash.com/v2/una/os/web/blobs/sha256:6fbbc08ac0d8829ac8b2acf657e1c263f9722143e6deedd828563023e2cad407"
          }
        }
      ],
      "firmwares": [
        {
          "id": "z15e-stable-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
          "coreVersionId": "z15e-pilot-core-r78",
          "target": { "modelId": "z15e" },
          "version": "2.0.0",
          "channel": "stable",
          "kind": "manual-nand",
          "ociRef": "hub.unahash.com/una/firmwares/z15:2.0.0",
          "url": "https://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
          "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
          "size": 12345678
        }
      ],
      "modules": [
        {
          "id": "z15e-pilot-telemetry-r79",
          "name": "Telemetry (Z15e pilot)",
          "version": "0.1.0",
          "coreVersionIds": ["z15e-pilot-core-r78"],
          "targets": [{ "modelId": "z15e" }],
          "artifact": {
            "channel": "nightly",
            "component": "telemetry",
            "release": 79,
            "scope": "z15e-una-os-pilot",
            "sha256": "e83607ee501245ef75821714563b728c457f3f82fcd696e48638747e2b5dace2",
            "size": 793088,
            "url": "https://hub.unahash.com/v2/una/os/telemetry/blobs/sha256:e83607ee501245ef75821714563b728c457f3f82fcd696e48638747e2b5dace2"
          }
        }
      ]
    }"#;

    const LIVE_CATALOG_V1_SAMPLE: &str = r#"{
      "schemaVersion": 1,
      "models": [
        { "id": "z15", "name": "Antminer Z15" },
        { "id": "z15e", "name": "Antminer Z15e" },
        { "id": "z15j", "name": "Antminer Z15j" }
      ],
      "releases": [
        {
          "channel": "rc",
          "id": "z15-rc-d1ed54b9ea7abfa09c876473f6ca245a478283a4d612d8954a4312ba2fa79df0",
          "kind": "manual-nand",
          "modelId": "z15",
          "ociRef": "hub.unahash.com/una/firmwares/z15:2.0.0-rc.1",
          "sha256": "d1ed54b9ea7abfa09c876473f6ca245a478283a4d612d8954a4312ba2fa79df0",
          "size": 24164581,
          "url": "https://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:d1ed54b9ea7abfa09c876473f6ca245a478283a4d612d8954a4312ba2fa79df0",
          "version": "2.0.0-rc.1"
        },
        {
          "channel": "rc",
          "id": "z15e-rc-d1ed54b9ea7abfa09c876473f6ca245a478283a4d612d8954a4312ba2fa79df0",
          "kind": "manual-nand",
          "modelId": "z15e",
          "ociRef": "hub.unahash.com/una/firmwares/z15:2.0.0-rc.1",
          "sha256": "d1ed54b9ea7abfa09c876473f6ca245a478283a4d612d8954a4312ba2fa79df0",
          "size": 24164581,
          "url": "https://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:d1ed54b9ea7abfa09c876473f6ca245a478283a4d612d8954a4312ba2fa79df0",
          "version": "2.0.0-rc.1"
        },
        {
          "channel": "rc",
          "id": "z15j-rc-d1ed54b9ea7abfa09c876473f6ca245a478283a4d612d8954a4312ba2fa79df0",
          "kind": "manual-nand",
          "modelId": "z15j",
          "ociRef": "hub.unahash.com/una/firmwares/z15:2.0.0-rc.1",
          "sha256": "d1ed54b9ea7abfa09c876473f6ca245a478283a4d612d8954a4312ba2fa79df0",
          "size": 24164581,
          "url": "https://hub.unahash.com/v2/una/firmwares/z15/blobs/sha256:d1ed54b9ea7abfa09c876473f6ca245a478283a4d612d8954a4312ba2fa79df0",
          "version": "2.0.0-rc.1"
        }
      ]
    }"#;

    const LIVE_UNAFLASH_SAMPLE: &str = r#"{
      "android": {
        "ociRef": "hub.unahash.com/una/tools/una-flash:0.7.2",
        "sha256": "17e334fb58b7fc2e1aacc1352d53cb7d95f615920d0d6345e521568aef215304",
        "size": 23483188,
        "url": "https://hub.unahash.com/v2/una/tools/una-flash/blobs/sha256:17e334fb58b7fc2e1aacc1352d53cb7d95f615920d0d6345e521568aef215304",
        "version": "0.7.2"
      },
      "windows-x64": {
        "ociRef": "hub.unahash.com/una/tools/una-flash:0.7.1",
        "sha256": "0b7d38c14526b5b61da67a1025c7abb66cc0f54e258aa217b071d942fb8a74fc",
        "size": 6150633,
        "url": "https://hub.unahash.com/v2/una/tools/una-flash/blobs/sha256:0b7d38c14526b5b61da67a1025c7abb66cc0f54e258aa217b071d942fb8a74fc",
        "version": "0.7.1"
      }
    }"#;

    #[test]
    fn parse_live_catalog_and_unaflash_schemas() {
        let catalog: CatalogV2 = serde_json::from_str(LIVE_CATALOG_SAMPLE).unwrap();
        validate_catalog(&catalog, false).unwrap();
        assert_eq!(catalog.schema_version, 2);
        assert_eq!(catalog.models.len(), 2);
        assert_eq!(catalog.core_versions.len(), 1);
        assert_eq!(catalog.firmwares.len(), 1);
        assert_eq!(catalog.modules.len(), 1);
        assert!(catalog.firmwares[0].matches_model("z15e", &catalog.models));
        assert!(!catalog.firmwares[0].matches_model("z15", &catalog.models));
        assert_eq!(
            catalog.firmwares[0].oci_ref.as_deref(),
            Some("hub.unahash.com/una/firmwares/z15:2.0.0")
        );

        let filtered = catalog.filter_by_model("z15");
        assert!(filtered.firmwares.is_empty());
        assert!(filtered.modules.is_empty());

        let releases: FlashReleases = serde_json::from_str(LIVE_UNAFLASH_SAMPLE).unwrap();
        assert_eq!(releases.len(), 2);
        assert_eq!(releases["android"].version, "0.7.2");
        assert_eq!(
            releases["android"].oci_ref.as_deref(),
            Some("hub.unahash.com/una/tools/una-flash:0.7.2")
        );
        assert_eq!(releases["windows-x64"].version, "0.7.1");

        let info = check_self_update("0.7.0", "windows-x64", &releases);
        assert!(info.update_available);
        let info_cur = check_self_update("0.7.2", "windows-x64", &releases);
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
        let payload = b"UNA OS v2 verified firmware package payload".to_vec();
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
    fn mock_http_fetch_catalog_and_releases() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[11u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let catalog_body = sign_test_envelope(LIVE_CATALOG_SAMPLE, &signing_key);
        let releases_body = sign_test_envelope(LIVE_UNAFLASH_SAMPLE, &signing_key);
        let unsigned_body = LIVE_CATALOG_SAMPLE.as_bytes().to_vec();
        let mut tampered_body = sign_test_envelope(LIVE_CATALOG_SAMPLE, &signing_key);
        let tampered_str = String::from_utf8(tampered_body)
            .unwrap()
            .replace("Antminer Z15e", "Antminer X999");
        tampered_body = tampered_str.into_bytes();

        let (origin, _, handle) = spawn_mock_server(vec![
            (CATALOG_PATH.into(), 200, catalog_body, None),
            (UNAFLASH_PATH.into(), 200, releases_body, None),
            (CATALOG_PATH.into(), 200, unsigned_body, None),
            (CATALOG_PATH.into(), 200, tampered_body, None),
        ]);

        let catalog = fetch_catalog_with_key(&origin, &verifying_key).unwrap();
        assert_eq!(catalog.schema_version, 2);
        assert_eq!(catalog.firmwares.len(), 1);

        let releases = fetch_flash_releases_with_key(&origin, &verifying_key).unwrap();
        assert_eq!(releases.len(), 2);

        // Unsigned catalog must fail closed.
        assert!(fetch_catalog_with_key(&origin, &verifying_key).is_err());
        // Tampered signed catalog must fail closed.
        assert!(fetch_catalog_with_key(&origin, &verifying_key).is_err());

        handle.join().unwrap();
    }

    #[test]
    fn parse_live_catalog_v1_and_filter_by_model() {
        let catalog: CatalogV1 = serde_json::from_str(LIVE_CATALOG_V1_SAMPLE).unwrap();
        validate_catalog_v1(&catalog, false).unwrap();
        assert_eq!(catalog.schema_version, 1);
        assert_eq!(catalog.models.len(), 3);
        assert_eq!(catalog.releases.len(), 3);
        for model in ["z15", "z15e", "z15j"] {
            let filtered = catalog.filter_by_model(model);
            assert_eq!(filtered.releases.len(), 1);
            assert_eq!(filtered.releases[0].model_id, model);
            assert_eq!(filtered.releases[0].kind, "manual-nand");
            assert_eq!(
                filtered.releases[0].oci_ref.as_deref(),
                Some("hub.unahash.com/una/firmwares/z15:2.0.0-rc.1")
            );
        }
        assert!(catalog.filter_by_model("s19").releases.is_empty());

        let mut bad_schema = catalog.clone();
        bad_schema.schema_version = 2;
        assert!(validate_catalog_v1(&bad_schema, false).is_err());

        let mut bad_sha = catalog.clone();
        bad_sha.releases[0].sha256 = "DEAD".into();
        assert!(validate_catalog_v1(&bad_sha, false).is_err());

        let mut bad_url = catalog.clone();
        bad_url.releases[0].url = "https://unahash.com/firmwares/manual-nand/a.zip".into();
        assert!(validate_catalog_v1(&bad_url, false).is_err());

        let mut legacy_url = catalog;
        legacy_url.releases[0].url =
            "https://updates.unahash.com/firmwares/manual-nand/a.zip".into();
        assert!(validate_catalog_v1(&legacy_url, false).is_err());
    }

    #[test]
    fn mock_http_fetch_manual_nand_catalog_and_download() {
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
                "version": "2.0.0-rc.1",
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

        let (origin, _, handle) = spawn_mock_server(vec![
            (
                CATALOG_V1_PATH.into(),
                200,
                sign_test_envelope(LIVE_CATALOG_V1_SAMPLE, &signing_key),
                None,
            ),
            (oci_blob_path.clone(), 200, payload.clone(), None),
        ]);

        let catalog = fetch_manual_nand_catalog_with_key(&origin, &verifying_key).unwrap();
        assert_eq!(catalog.schema_version, 1);
        assert_eq!(catalog.releases.len(), 3);

        let release = ManualNandRelease {
            id: format!("z15e-rc-{sha}"),
            model_id: "z15e".into(),
            version: "2.0.0-rc.1".into(),
            channel: "rc".into(),
            kind: "manual-nand".into(),
            url: format!("{origin}{oci_blob_path}"),
            sha256: sha.clone(),
            size,
            oci_ref: Some("hub.unahash.com/una/firmwares/z15:2.0.0-rc.1".into()),
        };
        let cache = tempfile::tempdir().unwrap();
        let outcome = download_manual_nand_release(&release, cache.path(), |_, _| {}).unwrap();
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

        let cat = fetch_esp32_catalog_with_key(&origin, &verifying_key).unwrap();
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
        assert!(fetch_esp32_catalog_with_key(&origin, &verifying_key).is_err());
        assert!(fetch_esp32_catalog_with_key(&origin, &verifying_key).is_err());
        assert!(fetch_esp32_catalog_with_key(&origin, &verifying_key).is_err());
        assert!(fetch_esp32_catalog_with_key(&origin, &verifying_key).is_err());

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

        let cat = fetch_esp32_catalog_with_key(&origin, &verifying_key).unwrap();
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
    fn mock_http_oci_index_fetches_all_four_signed_catalogs_with_manifest_cache() {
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

        let env_v1 = sign_test_envelope(LIVE_CATALOG_V1_SAMPLE, &signing_key);
        let env_v2 = sign_test_envelope(LIVE_CATALOG_SAMPLE, &signing_key);
        let env_axe = sign_test_envelope(&axe_sample, &signing_key);
        let env_flash = sign_test_envelope(LIVE_UNAFLASH_SAMPLE, &signing_key);

        let dig_v1 = format!("sha256:{}", hex::encode(Sha256::digest(&env_v1)));
        let dig_v2 = format!("sha256:{}", hex::encode(Sha256::digest(&env_v2)));
        let dig_axe = format!("sha256:{}", hex::encode(Sha256::digest(&env_axe)));
        let dig_flash = format!("sha256:{}", hex::encode(Sha256::digest(&env_flash)));

        let manifest_bytes = build_oci_manifest_bytes(&[
            ("catalog-v1.json", &dig_v1, env_v1.len() as u64),
            ("catalog-v2.json", &dig_v2, env_v2.len() as u64),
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
                format!("/v2/{OCI_CATALOG_INDEX_REPO}/blobs/{dig_v1}"),
                200,
                env_v1,
                None,
                None,
            ),
            (
                format!("/v2/{OCI_CATALOG_INDEX_REPO}/blobs/{dig_v2}"),
                200,
                env_v2,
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
            (
                format!("/v2/{OCI_CATALOG_INDEX_REPO}/blobs/{dig_flash}"),
                200,
                env_flash,
                None,
                None,
            ),
        ]);
        let origin = format!("{base}/oci");

        let v1 = fetch_manual_nand_catalog_with_key(&origin, &verifying_key).unwrap();
        let v2 = fetch_catalog_with_key(&origin, &verifying_key).unwrap();
        let axe = fetch_esp32_catalog_with_key(&origin, &verifying_key).unwrap();
        let flash = fetch_flash_releases_with_key(&origin, &verifying_key).unwrap();

        assert_eq!(v1.releases.len(), 3);
        assert_eq!(v2.firmwares.len(), 1);
        assert_eq!(axe.releases.len(), 1);
        assert_eq!(flash.len(), 2);
        // 1 cached manifest GET + 4 blob GETs = 5 total HTTP requests.
        assert_eq!(hits.load(Ordering::SeqCst), 5);
        invalidate_oci_manifest_cache(&format!("{base}/"));
        handle.join().unwrap();
    }

    #[test]
    fn mock_http_oci_index_rejects_tampered_blob_missing_layer_duplicate_and_bad_sig() {
        let signing_key = ed25519_dalek::SigningKey::from_bytes(&[88u8; 32]);
        let verifying_key = signing_key.verifying_key();

        let good_env = sign_test_envelope(LIVE_CATALOG_SAMPLE, &signing_key);
        let good_dig = format!("sha256:{}", hex::encode(Sha256::digest(&good_env)));
        let good_len = good_env.len() as u64;

        let tampered_env = String::from_utf8(good_env.clone())
            .unwrap()
            .replace("Antminer Z15e", "Antminer X999")
            .into_bytes();
        let tampered_dig = format!("sha256:{}", hex::encode(Sha256::digest(&tampered_env)));
        let tampered_len = tampered_env.len() as u64;

        let manifest_path =
            format!("/v2/{OCI_CATALOG_INDEX_REPO}/manifests/{OCI_CATALOG_INDEX_TAG}");
        let m_tampered_blob = build_oci_manifest_bytes(&[("catalog-v2.json", &good_dig, good_len)]);
        let m_missing = build_oci_manifest_bytes(&[("other.json", &good_dig, good_len)]);
        let m_duplicate = build_oci_manifest_bytes(&[
            ("catalog-v2.json", &good_dig, good_len),
            ("catalog-v2.json", &good_dig, good_len),
        ]);
        let m_bad_sig =
            build_oci_manifest_bytes(&[("catalog-v2.json", &tampered_dig, tampered_len)]);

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

        let err_digest = fetch_catalog_with_key(&origin, &verifying_key).unwrap_err();
        assert!(
            err_digest.to_string().contains("SHA-256 mismatch")
                || err_digest.to_string().contains("size mismatch"),
            "unexpected digest error: {err_digest}"
        );

        let err_missing = fetch_catalog_with_key(&origin, &verifying_key).unwrap_err();
        assert!(
            err_missing.to_string().contains("found 0"),
            "unexpected missing layer error: {err_missing}"
        );

        let err_dup = fetch_catalog_with_key(&origin, &verifying_key).unwrap_err();
        assert!(
            err_dup.to_string().contains("found 2"),
            "unexpected duplicate layer error: {err_dup}"
        );

        let err_sig = fetch_catalog_with_key(&origin, &verifying_key).unwrap_err();
        assert!(
            err_sig.to_string().contains("Ed25519 signature"),
            "unexpected signature error: {err_sig}"
        );

        invalidate_oci_manifest_cache(&format!("{base}/"));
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
