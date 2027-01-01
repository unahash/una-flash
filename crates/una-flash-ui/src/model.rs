use crate::i18n::{strings, Lang};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;
use una_flash_core::catalog::{channel_rank, parse_semver, CatalogIndex, Esp32Model, Esp32Release};
use una_flash_core::esp32::{
    verify_esp32s3_image, AxeDeviceInfo, Esp32ImageKind, VerifiedEsp32Image, DEFAULT_AXE_HOST,
    DEFAULT_SERIAL_BAUD,
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TargetFamily {
    #[default]
    AntminerZ15,
    UnaAxe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AxeFlashMethod {
    #[cfg_attr(target_os = "android", default)]
    HttpOta,
    #[cfg(not(target_os = "android"))]
    #[cfg_attr(not(target_os = "android"), default)]
    UsbSerial,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AxeUsbMode {
    #[default]
    Merged,
    PreserveNvs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AxeFileSlot {
    App,
    Merged,
    Bootloader,
    PartitionTable,
}

impl AxeFileSlot {
    pub fn image_kind(self) -> Esp32ImageKind {
        match self {
            Self::App => Esp32ImageKind::App,
            Self::Merged => Esp32ImageKind::Merged,
            Self::Bootloader => Esp32ImageKind::Bootloader,
            Self::PartitionTable => Esp32ImageKind::PartitionTable,
        }
    }

    pub fn label_for(self, lang: Lang) -> &'static str {
        let s = strings(lang);
        match self {
            Self::App => s.axe_slot_app,
            Self::Merged => s.axe_slot_merged,
            Self::Bootloader => s.axe_slot_bootloader,
            Self::PartitionTable => s.axe_slot_partition_table,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AxeState {
    pub source_mode: SourceMode,
    pub method: AxeFlashMethod,
    pub usb_mode: AxeUsbMode,
    pub host: String,
    pub selected_port: String,
    pub baud: u32,
    pub app_file: Document,
    pub merged_file: Document,
    pub bootloader_file: Document,
    pub partition_table_file: Document,
    pub app_verified: Option<std::result::Result<VerifiedEsp32Image, String>>,
    pub merged_verified: Option<std::result::Result<VerifiedEsp32Image, String>>,
    pub bootloader_verified: Option<std::result::Result<VerifiedEsp32Image, String>>,
    pub partition_table_verified: Option<std::result::Result<VerifiedEsp32Image, String>>,
    pub selected_release_id: Option<String>,
    pub probed_device: Option<AxeDeviceInfo>,
    pub busy: bool,
    pub progress: Option<(String, u64, u64)>,
    pub status: String,
    pub error: bool,
    pub completed: bool,
}

impl Default for AxeState {
    fn default() -> Self {
        Self {
            source_mode: SourceMode::Catalog,
            method: AxeFlashMethod::default(),
            usb_mode: AxeUsbMode::Merged,
            host: DEFAULT_AXE_HOST.into(),
            selected_port: String::new(),
            baud: DEFAULT_SERIAL_BAUD,
            app_file: Document::default(),
            merged_file: Document::default(),
            bootloader_file: Document::default(),
            partition_table_file: Document::default(),
            app_verified: None,
            merged_verified: None,
            bootloader_verified: None,
            partition_table_verified: None,
            selected_release_id: None,
            probed_device: None,
            busy: false,
            progress: None,
            status: String::new(),
            error: false,
            completed: false,
        }
    }
}

impl AxeState {
    pub fn file(&self, slot: AxeFileSlot) -> &Document {
        match slot {
            AxeFileSlot::App => &self.app_file,
            AxeFileSlot::Merged => &self.merged_file,
            AxeFileSlot::Bootloader => &self.bootloader_file,
            AxeFileSlot::PartitionTable => &self.partition_table_file,
        }
    }

    pub fn verified(
        &self,
        slot: AxeFileSlot,
    ) -> Option<&std::result::Result<VerifiedEsp32Image, String>> {
        match slot {
            AxeFileSlot::App => self.app_verified.as_ref(),
            AxeFileSlot::Merged => self.merged_verified.as_ref(),
            AxeFileSlot::Bootloader => self.bootloader_verified.as_ref(),
            AxeFileSlot::PartitionTable => self.partition_table_verified.as_ref(),
        }
    }

    pub fn set_file(&mut self, slot: AxeFileSlot, doc: Document, expected_sha256: Option<&str>) {
        let verified = if doc.location.trim().is_empty() || doc.location.starts_with("content://") {
            None
        } else {
            Some(
                verify_esp32s3_image(Path::new(&doc.location), slot.image_kind(), expected_sha256)
                    .map_err(|e| format!("{e:#}")),
            )
        };
        match slot {
            AxeFileSlot::App => {
                self.app_file = doc;
                self.app_verified = verified;
            }
            AxeFileSlot::Merged => {
                self.merged_file = doc;
                self.merged_verified = verified;
            }
            AxeFileSlot::Bootloader => {
                self.bootloader_file = doc;
                self.bootloader_verified = verified;
            }
            AxeFileSlot::PartitionTable => {
                self.partition_table_file = doc;
                self.partition_table_verified = verified;
            }
        }
        self.completed = false;
        self.error = false;
        self.status.clear();
    }

    pub fn has_ready_firmware(&self) -> bool {
        let slot_ok = |slot: AxeFileSlot| {
            let doc = self.file(slot);
            if doc.location.trim().is_empty() {
                return false;
            }
            if doc.location.starts_with("content://") {
                return true;
            }
            matches!(self.verified(slot), Some(Ok(_)))
        };

        match self.method {
            AxeFlashMethod::HttpOta => slot_ok(AxeFileSlot::App),
            #[cfg(not(target_os = "android"))]
            AxeFlashMethod::UsbSerial => match self.usb_mode {
                AxeUsbMode::Merged => slot_ok(AxeFileSlot::Merged),
                AxeUsbMode::PreserveNvs => {
                    slot_ok(AxeFileSlot::Bootloader)
                        && slot_ok(AxeFileSlot::PartitionTable)
                        && slot_ok(AxeFileSlot::App)
                }
            },
        }
    }

    pub fn can_flash(&self) -> bool {
        if self.busy || !self.has_ready_firmware() {
            return false;
        }
        match self.method {
            AxeFlashMethod::HttpOta => !self.host.trim().is_empty(),
            #[cfg(not(target_os = "android"))]
            AxeFlashMethod::UsbSerial => !self.selected_port.trim().is_empty(),
        }
    }

    pub fn invalidate_probe(&mut self) {
        self.probed_device = None;
        self.completed = false;
        self.error = false;
        self.status.clear();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiModel {
    pub id: String,
    pub name: String,
    pub family_id: String,
    pub channels: BTreeMap<String, String>,
}

pub fn format_asic_model_name(model_id: &str) -> String {
    match model_id.to_ascii_lowercase().as_str() {
        "z15e" => "Antminer Z15e".into(),
        "z15" => "Antminer Z15".into(),
        "z15j" => "Antminer Z15j".into(),
        "z15-pro" => "Antminer Z15 Pro".into(),
        "z15k" => "Antminer Z15k".into(),
        "z11" => "Antminer Z11".into(),
        "z11e" => "Antminer Z11e".into(),
        "z11j" => "Antminer Z11j".into(),
        other => {
            let formatted = other
                .split('-')
                .filter(|part| !part.is_empty())
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => {
                            let mut s = first.to_uppercase().to_string();
                            s.push_str(chars.as_str());
                            s
                        }
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            format!("Antminer {formatted}")
        }
    }
}

pub fn infer_asic_family(model_id: &str) -> Option<String> {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.starts_with("z15") {
        Some("z15".into())
    } else if lower.starts_with("z11") {
        Some("z11".into())
    } else {
        None
    }
}

pub fn detect_asic_family(detected: &str, index: &CatalogIndex) -> Option<String> {
    let trimmed = detected.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(family) = index.family_for_model(trimmed) {
        return Some(family.to_ascii_lowercase());
    }
    let tokens: Vec<String> = trimmed
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .filter(|tok| !tok.is_empty())
        .map(str::to_owned)
        .collect();
    for tok in &tokens {
        if let Some(family) = index.family_for_model(tok) {
            return Some(family.to_ascii_lowercase());
        }
        if index.section_for_asic_family(tok).is_some() {
            return Some(tok.clone());
        }
    }
    None
}

pub fn is_axe_model(model_id: &str, models: &[UiModel]) -> bool {
    if models.iter().any(|m| {
        m.id.eq_ignore_ascii_case(model_id)
            && (m.family_id.eq_ignore_ascii_case("bitaxe")
                || m.family_id.eq_ignore_ascii_case("una-axe"))
    }) {
        return true;
    }
    let id = model_id.to_ascii_lowercase();
    matches!(id.as_str(), "nerdqaxe-pp" | "bitaxe-gamma" | "max")
        || [
            "nerdqaxe",
            "bitaxe",
            "gamma",
            "supra",
            "ultra",
            "touch",
            "turbo-touch",
            "gt-",
            "naja-",
        ]
        .iter()
        .any(|prefix| id.starts_with(prefix))
}

pub fn models_from_index(index: Option<&CatalogIndex>, axe_models: &[Esp32Model]) -> Vec<UiModel> {
    let mut merged: Vec<UiModel> = Vec::new();
    let mut push_unique = |m: UiModel| {
        if !merged.iter().any(|x| x.id.eq_ignore_ascii_case(&m.id)) {
            merged.push(m);
        }
    };

    let mut added_asic = false;
    if let Some(idx) = index {
        for (key, section) in idx.asic_sections() {
            let family = section
                .family
                .as_deref()
                .or_else(|| key.strip_prefix("asic-"))
                .unwrap_or(key);
            for model_id in &section.models {
                added_asic = true;
                push_unique(UiModel {
                    id: model_id.clone(),
                    name: format_asic_model_name(model_id),
                    family_id: family.to_ascii_lowercase(),
                    channels: section.channels.clone(),
                });
            }
        }
    }

    if !added_asic {
        for (id, family) in [
            ("z15e", "z15"),
            ("z15", "z15"),
            ("z15j", "z15"),
            ("z11", "z11"),
            ("z11e", "z11"),
            ("z11j", "z11"),
        ] {
            push_unique(UiModel {
                id: id.into(),
                name: format_asic_model_name(id),
                family_id: family.into(),
                channels: BTreeMap::new(),
            });
        }
    }

    for m in axe_models {
        push_unique(UiModel {
            id: m.id.clone(),
            name: m.name.clone(),
            family_id: "una-axe".into(),
            channels: BTreeMap::new(),
        });
    }

    for (id, name) in [
        ("nerdqaxe-pp", "NerdQAxe++ (BM1370)"),
        ("bitaxe-gamma", "Bitaxe Gamma (BM1370)"),
    ] {
        push_unique(UiModel {
            id: id.into(),
            name: name.into(),
            family_id: "una-axe".into(),
            channels: BTreeMap::new(),
        });
    }

    let snapshot = merged.clone();
    merged.sort_by(|a, b| {
        let rank = |m: &UiModel| {
            if is_axe_model(&m.id, &snapshot) {
                match m.id.to_ascii_lowercase().as_str() {
                    "nerdqaxe-pp" => 100,
                    "bitaxe-gamma" => 101,
                    _ => 102,
                }
            } else {
                match m.id.to_ascii_lowercase().as_str() {
                    "z15e" => 0,
                    "z15" => 1,
                    "z15j" => 2,
                    "z15-pro" | "z15k" => 3,
                    "z11" => 10,
                    "z11e" => 11,
                    "z11j" => 12,
                    _ => 50,
                }
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.family_id.cmp(&b.family_id))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    merged
}

pub fn compare_esp32_releases_desc(a: &Esp32Release, b: &Esp32Release) -> Ordering {
    channel_rank(&a.channel)
        .cmp(&channel_rank(&b.channel))
        .then_with(|| compare_versions_desc(&a.version, &b.version))
        .then_with(|| b.id.cmp(&a.id))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Check,
    Install,
    Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SourceMode {
    #[default]
    Catalog,
    Local,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ChannelFilter {
    All,
    #[default]
    Stable,
    Rc,
}

impl ChannelFilter {
    pub fn matches(self, channel: &str) -> bool {
        match self {
            Self::All => true,
            Self::Stable => channel.eq_ignore_ascii_case("stable"),
            Self::Rc => channel.eq_ignore_ascii_case("rc"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileSlot {
    Identity,
    HostKeys,
    Firmware,
}

impl FileSlot {
    #[cfg(target_os = "android")]
    pub const ALL: [Self; 3] = [Self::Identity, Self::HostKeys, Self::Firmware];

    pub fn label_for(self, lang: Lang) -> &'static str {
        let s = strings(lang);
        match self {
            Self::Identity => s.file_slot_identity,
            Self::HostKeys => s.file_slot_host_keys,
            Self::Firmware => s.file_slot_firmware,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    /// A desktop path or an Android SAF document URI.
    pub location: String,
    pub label: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Form {
    pub host: String,
    pub port: String,
    pub username: String,
    #[serde(skip)]
    pub password: Zeroizing<String>,
    pub identity: Document,
    pub known_hosts: Document,
    pub firmware: Document,
    pub sha256: String,
    #[serde(skip)]
    pub passphrase: Zeroizing<String>,
    #[serde(skip)]
    pub allow_unsigned_local: bool,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: "22".into(),
            username: "root".into(),
            password: Zeroizing::new(String::new()),
            identity: Document::default(),
            known_hosts: Document::default(),
            firmware: Document::default(),
            sha256: String::new(),
            passphrase: Zeroizing::new(String::new()),
            allow_unsigned_local: false,
        }
    }
}

pub fn is_valid_sha256(value: &str) -> bool {
    let hash = value.trim();
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Form {
    pub fn file(&self, slot: FileSlot) -> &Document {
        match slot {
            FileSlot::Identity => &self.identity,
            FileSlot::HostKeys => &self.known_hosts,
            FileSlot::Firmware => &self.firmware,
        }
    }

    pub fn file_mut(&mut self, slot: FileSlot) -> &mut Document {
        match slot {
            FileSlot::Identity => &mut self.identity,
            FileSlot::HostKeys => &mut self.known_hosts,
            FileSlot::Firmware => &mut self.firmware,
        }
    }

    #[cfg(test)]
    pub fn validate(&self) -> Result<()> {
        self.validate_for(Lang::Ru)
    }

    pub fn validate_for(&self, lang: Lang) -> Result<()> {
        let s = strings(lang);
        ensure!(!self.host.trim().is_empty(), "{}", s.err_enter_host);
        ensure!(
            self.port.trim().parse::<u16>().is_ok_and(|p| p > 0),
            "{}",
            s.err_invalid_port
        );
        una_flash_core::validate_username(&self.username)?;
        let has_key = !self.identity.location.trim().is_empty();
        let has_password = !self.password.is_empty();
        ensure!(has_key || has_password, "{}", s.err_auth_required);
        ensure!(
            !self.firmware.location.trim().is_empty(),
            "{}",
            s.err_choose_firmware
        );
        ensure!(is_valid_sha256(&self.sha256), "{}", s.err_invalid_sha256);
        Ok(())
    }
}

#[derive(Clone)]
pub struct Checked {
    pub token: String,
    pub host: String,
    pub port: u16,
    pub mac: String,
    pub model: String,
    pub mode_key: String,
    pub digest: String,
    pub reuse: bool,
    pub host_key_fingerprint: Option<String>,
    pub host_key_mode: Option<String>,
}

impl Checked {
    pub fn mode_label(&self, lang: Lang) -> &'static str {
        let s = strings(lang);
        match self.mode_key.as_str() {
            "runtime" => s.mode_runtime,
            "stock" => s.mode_stock,
            _ => s.mode_recovery,
        }
    }

    pub fn parse(result: &Value) -> Result<Self> {
        let field = |name| -> Result<String> {
            result[name]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .with_context(|| format!("Missing field: {name}"))
        };
        ensure!(result["status"] == "ready", "Device is not ready.");
        let token = field("confirmation")?;
        ensure!(
            token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid confirmation token."
        );
        let mode_key = match field("mode")?.as_str() {
            "runtime" => "runtime",
            "stock" => "stock",
            "recovery" => "recovery",
            _ => bail!("Unknown device mode."),
        }
        .to_owned();
        Ok(Self {
            token,
            host: field("host")?,
            port: u16::try_from(
                result["port"]
                    .as_u64()
                    .context("Missing port in response.")?,
            )?,
            mac: field("mac")?,
            model: field("model")?,
            mode_key,
            digest: field("sha256")?,
            reuse: match field("nand_action")?.as_str() {
                "reuse" => true,
                "program" => false,
                _ => bail!("Unknown NAND action."),
            },
            host_key_fingerprint: result["host_key_fingerprint"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            host_key_mode: result["host_key_mode"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        })
    }
}

/// Compare two version strings in descending order (newest first) using the canonical SemVer parser.
pub fn compare_versions_desc(a: &str, b: &str) -> Ordering {
    match (parse_semver(a), parse_semver(b)) {
        (Some(sa), Some(sb)) => sb.cmp(&sa),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => b.cmp(a),
    }
}

/// Layout breakpoint: use the single-screen 2-column desktop workspace at >= 740px width.
pub fn is_two_column_layout(width: f32) -> bool {
    width >= 740.0
}

/// Concise bottom-dock status text summarizing the current workflow state.
pub fn dock_status_summary(
    lang: Lang,
    busy: bool,
    error: bool,
    completed: bool,
    checked: bool,
    has_firmware: bool,
    raw_status: &str,
) -> &str {
    let s = strings(lang);
    if busy {
        if raw_status.is_empty() {
            s.status_busy_default
        } else {
            raw_status
        }
    } else if error {
        if raw_status.is_empty() {
            s.status_error_default
        } else {
            raw_status
        }
    } else if completed {
        s.status_completed
    } else if checked {
        s.status_checked_ready
    } else if has_firmware {
        s.status_firmware_ready
    } else {
        s.status_idle
    }
}

/// Maps raw stage identifiers from `una-flash-core` to the 6-step UI stepper:
/// 0=Prepare, 1=Check, 2=Backup, 3=Write NAND, 4=Verify, 5=Done.
pub fn stage_index(raw_stage: &str) -> Option<usize> {
    match raw_stage {
        "starting" | "waiting_for_status" => Some(0),
        "preflight" | "preflight_failed" | "stopping_miner" => Some(1),
        "backing_up" => Some(2),
        "installing" | "restoring" | "restored" | "restore_failed" | "install_failed" => Some(3),
        "cleaning_legacy_firmware" | "cleanup_failed" => Some(4),
        "verified" => Some(5),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_bound_check_unlocks_install() {
        let hash = "a".repeat(64);
        let mut response = json!({"status":"ready","host":"asic","port":2244,"model":"Z15e","mac":"00:12:34:56:78:90","mode":"runtime",
                                  "confirmation":hash,"sha256":hash,"nand_action":"reuse"});
        assert!(Checked::parse(&response).unwrap().reuse);
        for (field, invalid) in [
            ("nand_action", ""),
            ("status", "verified"),
            ("confirmation", "unbound"),
            ("mode", "unknown"),
        ] {
            let old = std::mem::replace(&mut response[field], json!(invalid));
            assert!(Checked::parse(&response).is_err());
            response[field] = old;
        }
    }

    #[test]
    fn mobile_preferences_do_not_serialize_secrets() {
        let form = Form {
            passphrase: Zeroizing::new("private passphrase".into()),
            password: Zeroizing::new("private ssh password".into()),
            ..Form::default()
        };
        let persisted = serde_json::to_string(&form).unwrap();
        assert!(!persisted.contains("passphrase"));
        assert!(!persisted.contains("private ssh password"));
        let restored: Form = serde_json::from_str(&persisted).unwrap();
        assert!(restored.passphrase.is_empty());
        assert!(restored.password.is_empty());
        assert_eq!(restored.username, "root");
    }

    #[test]
    fn form_accepts_password_without_key_or_known_hosts() {
        let mut form = Form {
            host: "192.168.1.50".into(),
            port: "22".into(),
            username: "root".into(),
            password: Zeroizing::new("secret".into()),
            firmware: Document {
                location: "/tmp/fw.zip".into(),
                label: "fw.zip".into(),
            },
            sha256: "a".repeat(64),
            ..Form::default()
        };
        assert!(form.validate().is_ok());

        form.password.clear();
        assert!(form.validate().is_err());

        form.identity = Document {
            location: "/tmp/id_ed25519".into(),
            label: "id_ed25519".into(),
        };
        assert!(form.validate().is_ok());
    }

    #[test]
    fn split_catalog_index_models_and_family_detection() {
        let index: CatalogIndex = serde_json::from_value(json!({
            "schemaVersion": 3,
            "generatedAt": "2027-01-01T10:15:00Z",
            "sections": {
                "asic-z15": {
                    "kind": "asic",
                    "family": "z15",
                    "models": ["z15", "z15e", "z15j"],
                    "layer": "asic-z15.json",
                    "path": "/catalog/asic-z15.json",
                    "sha256": "a".repeat(64),
                    "size": 2100,
                    "channels": { "stable": "2.1.0", "rc": "2.2.0-rc.1" }
                },
                "asic-z11": {
                    "kind": "asic",
                    "family": "z11",
                    "models": ["z11", "z11e", "z11j"],
                    "layer": "asic-z11.json",
                    "path": "/catalog/asic-z11.json",
                    "sha256": "b".repeat(64),
                    "size": 1900,
                    "channels": { "stable": "2.1.0" }
                }
            }
        }))
        .unwrap();

        let models = models_from_index(Some(&index), &[]);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "z15e",
                "z15",
                "z15j",
                "z11",
                "z11e",
                "z11j",
                "nerdqaxe-pp",
                "bitaxe-gamma"
            ]
        );
        assert_eq!(
            models[0].channels.get("stable").map(String::as_str),
            Some("2.1.0")
        );
        assert_eq!(
            models[0].channels.get("rc").map(String::as_str),
            Some("2.2.0-rc.1")
        );

        assert_eq!(detect_asic_family("z15e", &index).as_deref(), Some("z15"));
        assert_eq!(
            detect_asic_family("Antminer Z15 family", &index).as_deref(),
            Some("z15")
        );
        assert_eq!(
            detect_asic_family("Antminer Z11j", &index).as_deref(),
            Some("z11")
        );
        assert_eq!(detect_asic_family("unknown-device", &index), None);
    }

    #[test]
    fn checked_parses_optional_host_key_fingerprint() {
        let hash = "a".repeat(64);
        let response = json!({
            "status": "ready",
            "host": "192.168.1.50",
            "port": 22,
            "model": "Antminer Z15 family",
            "mac": "aa:bb:cc:dd:ee:ff",
            "mode": "runtime",
            "confirmation": hash,
            "sha256": hash,
            "nand_action": "program",
            "host_key_fingerprint": "SHA256:abc123",
            "host_key_mode": "tofu"
        });
        let checked = Checked::parse(&response).unwrap();
        assert_eq!(
            checked.host_key_fingerprint.as_deref(),
            Some("SHA256:abc123")
        );
        assert_eq!(checked.host_key_mode.as_deref(), Some("tofu"));
    }

    #[test]
    fn stage_index_maps_all_lifecycle_stages() {
        assert_eq!(stage_index("starting"), Some(0));
        assert_eq!(stage_index("preflight"), Some(1));
        assert_eq!(stage_index("backing_up"), Some(2));
        assert_eq!(stage_index("installing"), Some(3));
        assert_eq!(stage_index("cleaning_legacy_firmware"), Some(4));
        assert_eq!(stage_index("verified"), Some(5));
        assert_eq!(stage_index("custom"), None);
    }

    #[test]
    fn layout_breakpoint_and_dock_status_summary() {
        assert!(is_two_column_layout(960.0));
        assert!(is_two_column_layout(740.0));
        assert!(!is_two_column_layout(739.0));
        assert!(!is_two_column_layout(412.0));

        assert_eq!(
            dock_status_summary(Lang::Ru, false, false, false, false, false, ""),
            "Выберите и скачайте прошивку слева"
        );
        assert_eq!(
            dock_status_summary(Lang::Ru, false, false, false, false, true, ""),
            "Прошивка готова — подключитесь к ASIC"
        );
        assert_eq!(
            dock_status_summary(Lang::Ru, false, false, false, true, true, ""),
            "ASIC готов к прошивке — нажмите «Прошить UNA OS»"
        );
        assert_eq!(
            dock_status_summary(Lang::Ru, false, false, true, false, true, ""),
            "Прошивка завершена!"
        );
        assert_eq!(
            dock_status_summary(Lang::Ru, true, false, false, false, true, "Проверка..."),
            "Проверка..."
        );
        assert_eq!(
            dock_status_summary(Lang::Ru, false, true, false, false, true, "Auth failed"),
            "Auth failed"
        );
        assert_eq!(
            dock_status_summary(Lang::En, false, false, true, false, true, ""),
            "Flashing completed!"
        );
    }

    #[test]
    fn una_axe_target_family_and_state_transitions() {
        use std::fs;
        use una_flash_core::catalog::{Esp32Artifact, Esp32Release};
        use una_flash_core::esp32::{
            ESP32S3_CHIP_ID, ESP_IMAGE_MAGIC, ESP_PARTITION_MAGIC, MAX_ESP32_APP_BYTES, OFFSET_APP,
            OFFSET_PARTITION_TABLE,
        };

        assert_eq!(TargetFamily::default(), TargetFamily::AntminerZ15);
        let family = TargetFamily::UnaAxe;
        assert_ne!(family, TargetFamily::AntminerZ15);

        let dir = tempfile::tempdir().unwrap();
        let make_img = |chip: u16, len: usize| {
            let mut b = vec![0u8; len];
            b[0] = ESP_IMAGE_MAGIC;
            b[12..14].copy_from_slice(&chip.to_le_bytes());
            b
        };
        let make_pt = || {
            let mut pt = vec![0xFFu8; 0x1000];
            pt[0..2].copy_from_slice(&ESP_PARTITION_MAGIC.to_le_bytes());
            pt[2] = 0x00;
            pt[3] = 0x10;
            pt[4..8].copy_from_slice(&OFFSET_APP.to_le_bytes());
            pt[8..12].copy_from_slice(&(MAX_ESP32_APP_BYTES as u32).to_le_bytes());
            pt[12..17].copy_from_slice(b"ota_0");
            pt
        };

        let app_path = dir.path().join("app.bin");
        fs::write(&app_path, make_img(ESP32S3_CHIP_ID, 2048)).unwrap();
        let bad_app_path = dir.path().join("bad-app.bin");
        fs::write(&bad_app_path, make_img(0x0000, 2048)).unwrap();
        let bl_path = dir.path().join("bootloader.bin");
        fs::write(&bl_path, make_img(ESP32S3_CHIP_ID, 1024)).unwrap();
        let pt_path = dir.path().join("partition-table.bin");
        fs::write(&pt_path, make_pt()).unwrap();
        let merged_path = dir.path().join("merged.bin");
        let mut merged = vec![0xFFu8; OFFSET_APP as usize + 512];
        merged[0..1024].copy_from_slice(&make_img(ESP32S3_CHIP_ID, 1024));
        merged[OFFSET_PARTITION_TABLE as usize..OFFSET_PARTITION_TABLE as usize + 0x1000]
            .copy_from_slice(&make_pt());
        merged[OFFSET_APP as usize..OFFSET_APP as usize + 512]
            .copy_from_slice(&make_img(ESP32S3_CHIP_ID, 512));
        fs::write(&merged_path, &merged).unwrap();

        let mut axe = AxeState::default();
        assert_eq!(axe.host, DEFAULT_AXE_HOST);
        #[cfg(not(target_os = "android"))]
        assert_eq!(axe.method, AxeFlashMethod::UsbSerial);
        #[cfg(target_os = "android")]
        assert_eq!(axe.method, AxeFlashMethod::HttpOta);
        assert!(!axe.has_ready_firmware());
        assert!(!axe.can_flash());

        // Switch to HTTP OTA to test app.bin validation and host checks
        axe.method = AxeFlashMethod::HttpOta;

        // Invalid chip image fails verification and keeps flash disabled
        axe.set_file(
            AxeFileSlot::App,
            Document {
                location: bad_app_path.to_string_lossy().into_owned(),
                label: "bad-app.bin".into(),
            },
            None,
        );
        assert!(matches!(axe.app_verified, Some(Err(_))));
        assert!(!axe.has_ready_firmware());
        assert!(!axe.can_flash());

        // Valid ESP32-S3 app enables HTTP OTA flash
        axe.set_file(
            AxeFileSlot::App,
            Document {
                location: app_path.to_string_lossy().into_owned(),
                label: "app.bin".into(),
            },
            None,
        );
        assert!(matches!(axe.app_verified, Some(Ok(_))));
        assert!(axe.has_ready_firmware());
        assert!(axe.can_flash());

        // Clearing host disables HTTP OTA flash
        axe.host.clear();
        assert!(!axe.can_flash());
        axe.host = "192.168.7.1".into();
        assert!(axe.can_flash());

        // Probe invalidation clears status and completion
        axe.completed = true;
        axe.status = "done".into();
        axe.invalidate_probe();
        assert!(!axe.completed);
        assert!(axe.status.is_empty());

        #[cfg(not(target_os = "android"))]
        {
            // Desktop USB Serial Merged mode requires merged binary + serial port
            axe.method = AxeFlashMethod::UsbSerial;
            axe.usb_mode = AxeUsbMode::Merged;
            assert!(!axe.has_ready_firmware());
            axe.set_file(
                AxeFileSlot::Merged,
                Document {
                    location: merged_path.to_string_lossy().into_owned(),
                    label: "merged.bin".into(),
                },
                None,
            );
            assert!(axe.has_ready_firmware());
            assert!(!axe.can_flash()); // no port selected yet
            axe.selected_port = "/dev/ttyACM0".into();
            assert!(axe.can_flash());

            // Preserve NVS 3-part mode requires bootloader + partition table + app
            axe.usb_mode = AxeUsbMode::PreserveNvs;
            assert!(!axe.has_ready_firmware());
            axe.set_file(
                AxeFileSlot::Bootloader,
                Document {
                    location: bl_path.to_string_lossy().into_owned(),
                    label: "bootloader.bin".into(),
                },
                None,
            );
            assert!(!axe.has_ready_firmware());
            axe.set_file(
                AxeFileSlot::PartitionTable,
                Document {
                    location: pt_path.to_string_lossy().into_owned(),
                    label: "partition-table.bin".into(),
                },
                None,
            );
            assert!(axe.has_ready_firmware());
            assert!(axe.can_flash());
        }

        // Verify ESP32 release descending ordering
        let mk_rel = |id: &str, ver: &str, ch: &str| Esp32Release {
            id: id.into(),
            version: ver.into(),
            channel: ch.into(),
            kind: "esp32-s3".into(),
            chip: "esp32s3".into(),
            boards: vec!["nerdqaxe-pp".into()],
            app: Esp32Artifact {
                url: format!(
                    "https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{}",
                    "a".repeat(64)
                ),
                sha256: "a".repeat(64),
                size: 1024,
            },
            merged: Esp32Artifact {
                url: format!(
                    "https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:{}",
                    "b".repeat(64)
                ),
                sha256: "b".repeat(64),
                size: 2048,
            },
            bootloader: None,
            partition_table: None,
            oci_ref: None,
        };
        let mut rels = [
            mk_rel("r1", "1.0.0-rc.1", "rc"),
            mk_rel("r2", "1.1.0", "stable"),
            mk_rel("r3", "1.0.0", "stable"),
        ];
        rels.sort_by(compare_esp32_releases_desc);
        let versions: Vec<&str> = rels.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(versions, vec!["1.1.0", "1.0.0", "1.0.0-rc.1"]);
    }

    #[test]
    fn unified_model_detection_sorting_and_channel_filter() {
        let models = vec![
            UiModel {
                id: "gamma-hex-70x".into(),
                name: "Gamma Hex 70x".into(),
                family_id: "bitaxe".into(),
                channels: BTreeMap::new(),
            },
            UiModel {
                id: "custom-board".into(),
                name: "Custom Axe".into(),
                family_id: "una-axe".into(),
                channels: BTreeMap::new(),
            },
            UiModel {
                id: "z15e".into(),
                name: "Antminer Z15e".into(),
                family_id: "z15".into(),
                channels: BTreeMap::new(),
            },
        ];

        assert!(is_axe_model("gamma-hex-70x", &models));
        assert!(is_axe_model("GAMMA-HEX-70X", &models));
        assert!(is_axe_model("nerdqaxe-pp", &models));
        assert!(is_axe_model("bitaxe-gamma", &models));
        assert!(is_axe_model("custom-board", &models));
        assert!(is_axe_model("gamma-601", &[]));
        assert!(is_axe_model("supra-400", &[]));
        assert!(is_axe_model("ultra-204", &[]));
        assert!(is_axe_model("max", &[]));
        assert!(!is_axe_model("z15e", &models));
        assert!(!is_axe_model("z15", &models));
        assert!(!is_axe_model("z15j", &[]));
        assert!(!is_axe_model("z11", &[]));

        let offline = models_from_index(None, &[]);
        let offline_ids: Vec<&str> = offline.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            offline_ids,
            vec![
                "z15e",
                "z15",
                "z15j",
                "z11",
                "z11e",
                "z11j",
                "nerdqaxe-pp",
                "bitaxe-gamma"
            ]
        );

        assert_eq!(ChannelFilter::default(), ChannelFilter::Stable);
        assert!(ChannelFilter::All.matches("stable"));
        assert!(ChannelFilter::All.matches("rc"));
        assert!(ChannelFilter::Stable.matches("stable"));
        assert!(ChannelFilter::Stable.matches("STABLE"));
        assert!(!ChannelFilter::Stable.matches("rc"));
        assert!(ChannelFilter::Rc.matches("rc"));
        assert!(ChannelFilter::Rc.matches("RC"));
        assert!(!ChannelFilter::Rc.matches("stable"));

        let mk_art = || {
            una_flash_core::catalog::Esp32Artifact {
            url: "https://hub.unahash.com/v2/una/firmwares/una-axe/blobs/sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            sha256: "a".repeat(64),
            size: 1024,
        }
        };
        let stable_rel = Esp32Release {
            id: "una-axe-1.5.0".into(),
            version: "1.5.0".into(),
            channel: "stable".into(),
            kind: "esp32-s3".into(),
            chip: "esp32s3".into(),
            boards: vec!["bitaxe-gamma".into()],
            app: mk_art(),
            merged: mk_art(),
            bootloader: None,
            partition_table: None,
            oci_ref: None,
        };
        let rc_rel = Esp32Release {
            id: "una-axe-2.0.0-rc.1".into(),
            version: "2.0.0-rc.1".into(),
            channel: "rc".into(),
            kind: "esp32-s3".into(),
            chip: "esp32s3".into(),
            boards: vec!["bitaxe-gamma".into()],
            app: mk_art(),
            merged: mk_art(),
            bootloader: None,
            partition_table: None,
            oci_ref: None,
        };
        let mut esp_releases = [rc_rel, stable_rel];
        esp_releases.sort_by(compare_esp32_releases_desc);
        assert_eq!(esp_releases[0].channel, "stable");
        assert_eq!(esp_releases[0].version, "1.5.0");
        assert_eq!(esp_releases[1].channel, "rc");
        assert_eq!(esp_releases[1].version, "2.0.0-rc.1");
    }
}
