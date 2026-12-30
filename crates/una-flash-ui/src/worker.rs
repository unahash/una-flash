use crate::app::{ActiveDownload, CatalogState, Event, Flasher};
#[cfg(not(target_os = "android"))]
use crate::desktop;
use crate::i18n::{stage_text, strings};
#[cfg(target_os = "android")]
use crate::mobile;
#[cfg(target_os = "android")]
use crate::model::FileSlot;
use crate::model::{stage_index, Checked, Document, Operation};
use anyhow::{Context, Result};
use eframe::egui;
use serde_json::Value;
#[cfg(not(target_os = "android"))]
use std::path::PathBuf;
use una_flash_core::catalog::{
    self, CatalogV1, CatalogV2, FlashReleaseEntry, FlashReleases, CURRENT_VERSION,
};

impl Flasher {
    pub(crate) fn refresh_catalog(&mut self, ctx: &egui::Context) {
        self.catalog_state = CatalogState::Loading;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let origin = catalog::catalog_origin();
            let result = (|| -> Result<(CatalogV1, CatalogV2, FlashReleases)> {
                let v1_res = catalog::fetch_manual_nand_catalog(&origin);
                let v2_res = catalog::fetch_catalog(&origin);
                let (v1, v2) = match (v1_res, v2_res) {
                    (Ok(v1), Ok(v2)) => (v1, v2),
                    (Ok(v1), Err(_)) => (
                        v1,
                        CatalogV2 {
                            schema_version: 2,
                            models: Vec::new(),
                            core_versions: Vec::new(),
                            firmwares: Vec::new(),
                            modules: Vec::new(),
                        },
                    ),
                    (Err(_), Ok(v2)) => (
                        CatalogV1 {
                            schema_version: 1,
                            models: Vec::new(),
                            releases: Vec::new(),
                        },
                        v2,
                    ),
                    (Err(e1), Err(_)) => return Err(e1),
                };
                let releases = catalog::fetch_flash_releases(&origin).unwrap_or_default();
                Ok((v1, v2, releases))
            })();
            let _ = tx.send(Event::CatalogLoaded(result));
            ctx.request_repaint();
        });
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn start_prepare_sd(
        &mut self,
        firmware: PathBuf,
        sha256: String,
        dest: PathBuf,
        allow_non_empty: bool,
        allow_unsigned_local: bool,
        ctx: &egui::Context,
    ) {
        if self.sd_busy {
            return;
        }
        self.sd_busy = true;
        self.sd_status = None;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = una_flash_core::prepare_sd_dir_with_options(
                &firmware,
                &sha256,
                &dest,
                una_flash_core::SdPrepareOptions {
                    allow_non_empty,
                    allow_unsigned_local,
                },
            );
            let _ = tx.send(Event::SdPrepared { dest, result });
            ctx.request_repaint();
        });
    }

    pub(crate) fn start_firmware_download(
        &mut self,
        id: String,
        label: String,
        url: String,
        sha256: String,
        size: u64,
        ctx: &egui::Context,
    ) {
        if self.active_download.is_some() {
            return;
        }
        self.download_error = None;
        self.active_download = Some(ActiveDownload {
            id: id.clone(),
            downloaded: 0,
            total: size,
        });
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let cache_dir = self.cache_dir();
        std::thread::spawn(move || {
            let progress_tx = tx.clone();
            let progress_ctx = ctx.clone();
            let progress_id = id.clone();
            let result = catalog::download_verified_detailed(
                &url,
                &sha256,
                size,
                &cache_dir,
                move |downloaded, total| {
                    let _ = progress_tx.send(Event::DownloadProgress {
                        id: progress_id.clone(),
                        downloaded,
                        total,
                    });
                    progress_ctx.request_repaint();
                },
            );
            let _ = tx.send(Event::DownloadDone {
                id,
                label,
                sha256,
                result,
            });
            ctx.request_repaint();
        });
    }

    pub(crate) fn start_self_update_download(
        &mut self,
        entry: FlashReleaseEntry,
        ctx: &egui::Context,
    ) {
        if self.self_update_progress.is_some() {
            return;
        }
        self.self_update_error = None;
        self.self_update_saved = None;
        self.self_update_progress = Some((0, entry.size));
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let cache_dir = self.cache_dir().join("updates");
        std::thread::spawn(move || {
            let p_tx = tx.clone();
            let p_ctx = ctx.clone();
            let result = catalog::download_verified_detailed(
                &entry.url,
                &entry.sha256,
                entry.size,
                &cache_dir,
                move |downloaded, total| {
                    let _ = p_tx.send(Event::SelfUpdateProgress { downloaded, total });
                    p_ctx.request_repaint();
                },
            );
            let _ = tx.send(Event::SelfUpdateDone(result));
            ctx.request_repaint();
        });
    }

    pub(crate) fn start(&mut self, op: Operation, ctx: &egui::Context) {
        if self.busy {
            return;
        }
        let s = strings(self.lang);
        if let Err(e) = self.form.validate_for(self.lang) {
            self.fail(e);
            return;
        }
        let token = if op == Operation::Install {
            let Some(checked) = self.checked.take() else {
                return;
            };
            Some(checked.token)
        } else {
            None
        };
        self.checked = None;
        self.confirm = false;
        self.error = false;
        self.copied_error_at = None;
        self.stage_completed = false;
        self.active_stage = match op {
            Operation::Check => Some(1),
            Operation::Install | Operation::Status => Some(0),
        };
        self.log.clear();
        self.busy = true;
        self.status = match op {
            Operation::Check => s.status_checking,
            Operation::Install => s.status_installing,
            Operation::Status => s.status_querying,
        }
        .into();
        #[cfg(target_os = "android")]
        let mobile = {
            let _ = self.mobile.busy(true);
            self.mobile.clone()
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let form = self.form.clone();
        std::thread::spawn(move || {
            let progress = |line: &str| {
                let _ = tx.send(Event::Progress(line.to_owned()));
                ctx.request_repaint();
            };
            #[cfg(not(target_os = "android"))]
            let result = desktop::run(op, form, token, progress);
            #[cfg(target_os = "android")]
            let result = mobile.run(op, form, token, progress);
            let _ = tx.send(Event::Done(op, result));
            ctx.request_repaint();
        });
    }

    fn finished(&mut self, op: Operation, value: Value) -> Result<()> {
        let s = strings(self.lang);
        self.status = match op {
            Operation::Check => {
                let checked = Checked::parse(&value)?;
                let status = if checked.reuse {
                    s.status_checked_reuse
                } else {
                    s.status_checked_ready
                };
                self.active_stage = Some(2);
                self.checked = Some(checked);
                status.into()
            }
            Operation::Install => {
                anyhow::ensure!(value["status"] == "verified", "{}", s.stage_install_failed);
                let next = if value["mode"] == "recovery" {
                    s.next_sd
                } else {
                    s.next_reboot
                };
                if let Some(path) = value["backup_dir"].as_str() {
                    self.log.push_back(format!("{} {path}", s.backup_dir_log));
                }
                self.active_stage = Some(5);
                self.stage_completed = true;
                format!("{} {next}", s.status_completed)
            }
            Operation::Status => {
                let raw = value["status"]
                    .as_str()
                    .context("Missing status in response.")?;
                if let Some(idx) = stage_index(raw) {
                    self.active_stage = Some(idx);
                    self.stage_completed = raw == "verified";
                }
                stage_text(self.lang, raw)
            }
        };
        Ok(())
    }

    pub(crate) fn poll(&mut self) {
        #[cfg(not(target_os = "android"))]
        let s = strings(self.lang);
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Progress(raw) => {
                    if let Some(idx) = stage_index(&raw) {
                        self.active_stage = Some(idx);
                        if raw == "verified" {
                            self.stage_completed = true;
                        }
                    }
                    let message = stage_text(self.lang, &raw);
                    self.status.clone_from(&message);
                    if self.log.len() >= 120 {
                        self.log.pop_front();
                    }
                    self.log.push_back(message);
                }
                Event::Done(op, result) => {
                    self.busy = false;
                    #[cfg(target_os = "android")]
                    {
                        let _ = self.mobile.busy(false);
                        self.backups = self.mobile.backups();
                    }
                    if let Err(err) = result.and_then(|v| self.finished(op, v)) {
                        self.fail(format!("{err:#}"));
                    }
                }
                Event::CatalogLoaded(result) => match result {
                    Ok((v1, v2, releases)) => {
                        let has_selected = v1.models.iter().any(|m| m.id == self.selected_model)
                            || v2.models.iter().any(|m| m.id == self.selected_model);
                        if !has_selected {
                            let find = |id: &str| {
                                v1.models.iter().any(|m| m.id == id)
                                    || v2.models.iter().any(|m| m.id == id)
                            };
                            if find("z15e") {
                                self.selected_model = "z15e".into();
                            } else if let Some(first) = v1.models.first() {
                                self.selected_model = first.id.clone();
                            } else if let Some(first) = v2.models.first() {
                                self.selected_model = first.id.clone();
                            }
                        }
                        self.self_update = Some(catalog::check_self_update(
                            CURRENT_VERSION,
                            catalog::current_platform(),
                            &releases,
                        ));
                        self.catalog_state = CatalogState::Ready { v1, v2 };
                    }
                    Err(err) => {
                        self.catalog_state = CatalogState::Offline(format!("{err:#}"));
                    }
                },
                #[cfg(not(target_os = "android"))]
                Event::SdPrepared { dest, result } => {
                    self.sd_busy = false;
                    self.sd_status = Some(match result {
                        Ok(files) => Ok(format!(
                            "{}: {} ({})",
                            s.sd_ready_prefix,
                            dest.display(),
                            files.join(", ")
                        )),
                        Err(err) => Err(format!("{}: {err:#}", s.sd_error_prefix)),
                    });
                }
                Event::DownloadProgress {
                    id,
                    downloaded,
                    total,
                } => {
                    if let Some(active) = &mut self.active_download {
                        if active.id == id {
                            active.downloaded = downloaded;
                            active.total = total;
                        }
                    }
                }
                Event::DownloadDone {
                    id,
                    label,
                    sha256,
                    result,
                } => {
                    self.active_download = None;
                    match result {
                        Ok(outcome) => {
                            self.form.firmware = Document {
                                location: outcome.path.to_string_lossy().into_owned(),
                                label,
                            };
                            self.form.sha256 = sha256;
                            self.verified_catalog_id = Some(id);
                            self.download_error = None;
                            self.invalidate();
                        }
                        Err(err) => {
                            self.download_error = Some(format!("{err:#}"));
                        }
                    }
                }
                Event::SelfUpdateProgress { downloaded, total } => {
                    self.self_update_progress = Some((downloaded, total));
                }
                Event::SelfUpdateDone(result) => {
                    self.self_update_progress = None;
                    match result {
                        Ok(outcome) => {
                            self.self_update_saved = Some(outcome.path);
                            self.self_update_error = None;
                        }
                        Err(err) => {
                            self.self_update_error = Some(format!("{err:#}"));
                        }
                    }
                }
            }
        }
        #[cfg(target_os = "android")]
        for event in mobile::events() {
            match event {
                mobile::Event::Text(id, value) if !self.busy => {
                    match id {
                        0 => self.form.host = value,
                        1 => self.form.port = value,
                        2 => {
                            self.form.sha256 = value;
                            self.verified_catalog_id = None;
                        }
                        3 => self.form.passphrase = zeroize::Zeroizing::new(value),
                        4 => self.form.username = value,
                        5 => self.form.password = zeroize::Zeroizing::new(value),
                        _ => continue,
                    }
                    self.invalidate();
                }
                mobile::Event::Document(slot, document) if !self.busy => {
                    *self.form.file_mut(slot) = document;
                    if slot == FileSlot::Firmware {
                        self.verified_catalog_id = None;
                    }
                    self.invalidate();
                }
                mobile::Event::Status(text) => self.status = text,
                _ => {}
            }
        }
    }
}
