use crate::i18n::{strings, Lang};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use una_flash_core::catalog::{channel_rank, parse_semver, ManualNandRelease};
use zeroize::Zeroizing;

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
    #[default]
    All,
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

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// Order manual-NAND releases newest-first, breaking version ties by channel rank and id.
pub fn compare_releases_desc(a: &ManualNandRelease, b: &ManualNandRelease) -> Ordering {
    compare_versions_desc(&a.version, &b.version)
        .then_with(|| channel_rank(&a.channel).cmp(&channel_rank(&b.channel)))
        .then_with(|| b.id.cmp(&a.id))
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

/// Maps raw stage identifiers from `una-flash-core` / `flash-cli` to the 6-step UI stepper:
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
    fn manual_nand_releases_sort_newest_first() {
        let mk = |id: &str, version: &str, channel: &str| ManualNandRelease {
            id: id.into(),
            model_id: "z15e".into(),
            version: version.into(),
            channel: channel.into(),
            kind: "manual-nand".into(),
            url: format!("https://releases.unahash.com/{id}.zip"),
            sha256: "a".repeat(64),
            size: 100,
        };
        let mut list = [
            mk("old", "2.0.0-rc.1", "rc"),
            mk("rc10", "2.0.0-rc.10", "rc"),
            mk("rc2", "2.0.0-rc.2", "rc"),
            mk("stable", "2.0.0", "stable"),
            mk("v1", "1.9.9", "stable"),
        ];
        list.sort_by(compare_releases_desc);
        let ids: Vec<_> = list.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["stable", "rc10", "rc2", "old", "v1"]);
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
}
