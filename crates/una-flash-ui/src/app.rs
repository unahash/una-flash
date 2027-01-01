#[cfg(not(target_os = "android"))]
use crate::desktop;
use crate::i18n::Lang;
#[cfg(target_os = "android")]
use crate::mobile;
#[cfg(not(target_os = "android"))]
use crate::model::AxeFileSlot;
#[cfg(not(target_os = "android"))]
use crate::model::FileSlot;
use crate::model::{
    infer_asic_family, is_valid_sha256, models_from_index, AxeState, ChannelFilter, Checked,
    Document, Form, Operation, SourceMode, TargetFamily, UiModel,
};
use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
#[cfg(not(target_os = "android"))]
use una_flash_core::catalog;
use una_flash_core::catalog::{
    AsicFamilyCatalog, CatalogIndex, DownloadOutcome, Esp32Catalog, FlashReleases, SelfUpdateInfo,
};
use una_flash_core::esp32::{AxeDeviceInfo, AxeOtaReport};
#[cfg(not(target_os = "android"))]
use una_flash_core::esp32::{AxeUsbReport, SerialPortInfo};
use una_flash_core::ssh::{
    self, GeneratedSshKey, DEFAULT_GENERATED_KEY_COMMENT, DEFAULT_GENERATED_KEY_NAME,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AxeDownloadTarget {
    App,
    #[cfg(not(target_os = "android"))]
    Merged,
    #[cfg(not(target_os = "android"))]
    PreserveNvs,
}

pub(crate) struct AxeDownloadedBundle {
    pub(crate) app: Option<(String, DownloadOutcome)>,
    #[cfg(not(target_os = "android"))]
    pub(crate) merged: Option<(String, DownloadOutcome)>,
    #[cfg(not(target_os = "android"))]
    pub(crate) bootloader: Option<(String, DownloadOutcome)>,
    #[cfg(not(target_os = "android"))]
    pub(crate) partition_table: Option<(String, DownloadOutcome)>,
}

pub(crate) enum AxeCatalogState {
    Idle,
    Loading,
    Ready(Esp32Catalog),
    Offline(String),
}

pub(crate) enum FamilyCatalogState {
    Loading,
    Ready(AsicFamilyCatalog),
    Offline(String),
}

pub(crate) enum Event {
    Progress(String),
    Done(Operation, Result<Value>),
    RebootDone(Result<Value>),
    CatalogIndexLoaded {
        generation: u64,
        result: Result<(CatalogIndex, Option<FlashReleases>)>,
    },
    AsicFamilyLoaded {
        generation: u64,
        family: String,
        result: Result<AsicFamilyCatalog>,
    },
    DownloadProgress {
        id: String,
        downloaded: u64,
        total: u64,
    },
    DownloadDone {
        id: String,
        label: String,
        sha256: String,
        result: Result<DownloadOutcome>,
    },
    #[cfg(not(target_os = "android"))]
    SdPrepared {
        dest: PathBuf,
        result: Result<Vec<String>>,
    },
    SelfUpdateProgress {
        downloaded: u64,
        total: u64,
    },
    SelfUpdateDone(Result<DownloadOutcome>),
    AxeCatalogLoaded {
        generation: u64,
        result: Result<Esp32Catalog>,
    },
    #[cfg(not(target_os = "android"))]
    AxePortsLoaded(Result<Vec<SerialPortInfo>>),
    AxeProbeDone(Result<AxeDeviceInfo>),
    #[cfg(not(target_os = "android"))]
    AxeBootloaderDone(Result<()>),
    AxeDownloadProgress {
        id: String,
        downloaded: u64,
        total: u64,
    },
    AxeDownloadDone {
        release_id: String,
        target: AxeDownloadTarget,
        result: Result<AxeDownloadedBundle>,
    },
    AxeFlashProgress {
        stage: String,
        done: u64,
        total: u64,
    },
    AxeOtaDone(Result<AxeOtaReport>),
    #[cfg(not(target_os = "android"))]
    AxeUsbDone(Result<AxeUsbReport>),
}

pub(crate) enum CatalogState {
    Loading,
    Ready(CatalogIndex),
    Offline(String),
}

pub(crate) struct ActiveDownload {
    pub(crate) id: String,
    pub(crate) downloaded: u64,
    pub(crate) total: u64,
}

pub(crate) struct Flasher {
    pub(crate) lang: Lang,
    pub(crate) target_family: TargetFamily,
    pub(crate) form: Form,
    pub(crate) axe: AxeState,
    pub(crate) axe_catalog_state: AxeCatalogState,
    #[cfg(not(target_os = "android"))]
    pub(crate) axe_ports: Vec<SerialPortInfo>,
    pub(crate) axe_download: Option<ActiveDownload>,
    pub(crate) axe_download_error: Option<String>,
    #[cfg(not(target_os = "android"))]
    pub(crate) axe_picker: Option<(AxeFileSlot, desktop::Picker)>,
    pub(crate) tx: Sender<Event>,
    pub(crate) rx: Receiver<Event>,
    pub(crate) busy: bool,
    pub(crate) checked: Option<Checked>,
    pub(crate) confirm: bool,
    pub(crate) status: String,
    pub(crate) error: bool,
    pub(crate) active_stage: Option<usize>,
    pub(crate) stage_completed: bool,
    pub(crate) reboot_available: bool,
    pub(crate) reboot_busy: bool,
    pub(crate) reboot_sent: bool,
    pub(crate) reboot_error: Option<String>,
    pub(crate) log: VecDeque<String>,
    pub(crate) source_mode: SourceMode,
    pub(crate) channel_filter: ChannelFilter,
    pub(crate) selected_model: String,
    pub(crate) catalog_state: CatalogState,
    pub(crate) asic_families: BTreeMap<String, FamilyCatalogState>,
    pub(crate) catalog_generation: u64,
    pub(crate) self_update: Option<SelfUpdateInfo>,
    pub(crate) active_download: Option<ActiveDownload>,
    pub(crate) verified_catalog_id: Option<String>,
    pub(crate) download_error: Option<String>,
    #[cfg(not(target_os = "android"))]
    pub(crate) sd_busy: bool,
    #[cfg(not(target_os = "android"))]
    pub(crate) sd_status: Option<Result<String, String>>,
    #[cfg(not(target_os = "android"))]
    pub(crate) sd_picker: Option<(PathBuf, String, desktop::Picker)>,
    pub(crate) self_update_progress: Option<(u64, u64)>,
    pub(crate) self_update_saved: Option<PathBuf>,
    pub(crate) self_update_error: Option<String>,
    #[cfg(not(target_os = "android"))]
    pub(crate) show_password: bool,
    pub(crate) show_log_drawer: bool,
    pub(crate) show_update_modal: bool,
    pub(crate) show_older_versions: bool,
    pub(crate) show_ota_components: bool,
    pub(crate) show_ssh_advanced: bool,
    pub(crate) generated_ssh_key: Option<GeneratedSshKey>,
    pub(crate) copied_pubkey_at: Option<f64>,
    pub(crate) copied_error_at: Option<f64>,
    #[cfg(not(target_os = "android"))]
    pub(crate) picker: Option<(FileSlot, desktop::Picker)>,
    #[cfg(target_os = "android")]
    pub(crate) mobile: mobile::Mobile,
    #[cfg(target_os = "android")]
    pub(crate) backups: Vec<String>,
    #[cfg(target_os = "android")]
    pub(crate) show_backups: bool,
}

impl Flasher {
    pub(crate) fn new(
        cc: &eframe::CreationContext<'_>,
        #[cfg(target_os = "android")] mobile: mobile::Mobile,
    ) -> Self {
        crate::i18n::setup_fonts(&cc.egui_ctx);
        crate::theme::apply(&cc.egui_ctx);
        let (tx, rx) = mpsc::channel();
        #[cfg(target_os = "android")]
        mobile::register(cc.egui_ctx.clone());
        let mut app = Self {
            lang: Lang::detect_system(),
            target_family: TargetFamily::AntminerZ15,
            #[cfg(not(target_os = "android"))]
            form: Form::default(),
            #[cfg(target_os = "android")]
            form: mobile.load(),
            axe: AxeState::default(),
            axe_catalog_state: AxeCatalogState::Idle,
            #[cfg(not(target_os = "android"))]
            axe_ports: Vec::new(),
            axe_download: None,
            axe_download_error: None,
            #[cfg(not(target_os = "android"))]
            axe_picker: None,
            tx,
            rx,
            busy: false,
            checked: None,
            confirm: false,
            status: String::new(),
            error: false,
            active_stage: None,
            stage_completed: false,
            reboot_available: false,
            reboot_busy: false,
            reboot_sent: false,
            reboot_error: None,
            log: VecDeque::new(),
            source_mode: SourceMode::Catalog,
            channel_filter: ChannelFilter::Stable,
            selected_model: "z15e".into(),
            catalog_state: CatalogState::Loading,
            asic_families: BTreeMap::new(),
            catalog_generation: 0,
            self_update: None,
            active_download: None,
            verified_catalog_id: None,
            download_error: None,
            #[cfg(not(target_os = "android"))]
            sd_busy: false,
            #[cfg(not(target_os = "android"))]
            sd_status: None,
            #[cfg(not(target_os = "android"))]
            sd_picker: None,
            self_update_progress: None,
            self_update_saved: None,
            self_update_error: None,
            #[cfg(not(target_os = "android"))]
            show_password: false,
            show_log_drawer: false,
            show_update_modal: false,
            show_older_versions: true,
            show_ota_components: false,
            show_ssh_advanced: false,
            generated_ssh_key: None,
            copied_pubkey_at: None,
            copied_error_at: None,
            #[cfg(not(target_os = "android"))]
            picker: None,
            #[cfg(target_os = "android")]
            backups: mobile.backups(),
            #[cfg(target_os = "android")]
            mobile,
            #[cfg(target_os = "android")]
            show_backups: false,
        };
        let existing_identity = app.form.identity.location.trim().to_owned();
        if !existing_identity.is_empty() && !existing_identity.starts_with("content://") {
            let candidate = PathBuf::from(&existing_identity);
            if candidate.is_file() && candidate.starts_with(app.ssh_key_dir()) {
                app.generated_ssh_key = ssh::load_existing_ed25519_keypair(&candidate).ok();
            }
        }
        app.refresh_catalog(&cc.egui_ctx);
        #[cfg(not(target_os = "android"))]
        app.refresh_axe_ports(&cc.egui_ctx);
        app
    }

    pub(crate) fn cache_dir(&self) -> PathBuf {
        #[cfg(target_os = "android")]
        {
            self.mobile.catalog_cache_dir()
        }
        #[cfg(not(target_os = "android"))]
        {
            catalog::default_cache_dir()
        }
    }

    pub(crate) fn ssh_key_dir(&self) -> PathBuf {
        #[cfg(target_os = "android")]
        {
            self.mobile.ssh_key_dir()
        }
        #[cfg(not(target_os = "android"))]
        {
            ssh::default_generated_key_dir()
        }
    }

    pub(crate) fn generate_or_load_ssh_key(&mut self, force_regenerate: bool) {
        let dir = self.ssh_key_dir();
        let target = dir.join(DEFAULT_GENERATED_KEY_NAME);
        let result = if !force_regenerate && target.is_file() {
            ssh::load_existing_ed25519_keypair(&target).or_else(|_| {
                ssh::generate_ed25519_keypair(
                    &dir,
                    DEFAULT_GENERATED_KEY_NAME,
                    DEFAULT_GENERATED_KEY_COMMENT,
                    true,
                )
            })
        } else {
            ssh::generate_ed25519_keypair(
                &dir,
                DEFAULT_GENERATED_KEY_NAME,
                DEFAULT_GENERATED_KEY_COMMENT,
                force_regenerate,
            )
        };
        match result {
            Ok(key) => {
                let label = key
                    .private_key_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                self.form.identity = Document {
                    location: key.private_key_path.to_string_lossy().into_owned(),
                    label,
                };
                self.form.passphrase = zeroize::Zeroizing::new(String::new());
                self.generated_ssh_key = Some(key);
                self.copied_pubkey_at = None;
                self.invalidate();
            }
            Err(err) => self.fail(err),
        }
    }

    pub(crate) fn all_models(&self) -> Vec<UiModel> {
        let index = match &self.catalog_state {
            CatalogState::Ready(idx) => Some(idx),
            CatalogState::Loading | CatalogState::Offline(_) => None,
        };
        let axe_models = match &self.axe_catalog_state {
            AxeCatalogState::Ready(cat) => cat.models.as_slice(),
            AxeCatalogState::Idle | AxeCatalogState::Loading | AxeCatalogState::Offline(_) => &[],
        };
        models_from_index(index, axe_models)
    }

    pub(crate) fn active_asic_family(&self) -> Option<String> {
        if let CatalogState::Ready(ref index) = self.catalog_state {
            if let Some(family) = index.family_for_model(&self.selected_model) {
                return Some(family.to_ascii_lowercase());
            }
        }
        infer_asic_family(&self.selected_model)
    }

    pub(crate) fn active_asic_family_state(&self) -> Option<&FamilyCatalogState> {
        let family = self.active_asic_family()?;
        self.asic_families.get(&family)
    }

    pub(crate) fn has_ready_firmware(&self) -> bool {
        !self.form.firmware.location.trim().is_empty() && is_valid_sha256(&self.form.sha256)
    }

    pub(crate) fn fail(&mut self, err: impl std::fmt::Display) {
        self.status = err.to_string();
        self.error = true;
        self.copied_error_at = None;
    }

    pub(crate) fn invalidate(&mut self) {
        self.checked = None;
        self.confirm = false;
        self.status.clear();
        self.error = false;
        self.active_stage = None;
        self.stage_completed = false;
        self.reboot_available = false;
        self.reboot_busy = false;
        self.reboot_sent = false;
        self.reboot_error = None;
        self.copied_error_at = None;
        #[cfg(target_os = "android")]
        if let Err(e) = self.mobile.save(&self.form) {
            self.fail(e);
        }
    }
}
