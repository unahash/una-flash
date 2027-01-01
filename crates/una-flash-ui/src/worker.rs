use crate::app::{
    ActiveDownload, AxeCatalogState, AxeDownloadTarget, AxeDownloadedBundle, CatalogState, Event,
    FamilyCatalogState, Flasher,
};
#[cfg(not(target_os = "android"))]
use crate::desktop;
use crate::i18n::{stage_text, strings};
#[cfg(target_os = "android")]
use crate::mobile;
#[cfg(not(target_os = "android"))]
use crate::model::AxeUsbMode;
#[cfg(target_os = "android")]
use crate::model::FileSlot;
use crate::model::{
    detect_asic_family, is_axe_model, stage_index, AxeFileSlot, AxeFlashMethod, Checked, Document,
    Operation, SourceMode, TargetFamily,
};
use anyhow::{Context, Result};
use eframe::egui;
use serde_json::Value;
#[cfg(not(target_os = "android"))]
use std::path::PathBuf;
use una_flash_core::catalog::{
    self, CatalogIndex, Esp32Release, FlashReleaseEntry, FlashReleases, CURRENT_VERSION,
};
use una_flash_core::esp32;

impl Flasher {
    pub(crate) fn refresh_catalog(&mut self, ctx: &egui::Context) {
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        let generation = self.catalog_generation;
        self.catalog_state = CatalogState::Loading;
        self.asic_families.clear();
        self.axe_catalog_state = AxeCatalogState::Idle;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let origin = catalog::catalog_origin();
            catalog::invalidate_catalog_cache(&origin);
            let result = (|| -> Result<(CatalogIndex, Option<FlashReleases>)> {
                let index = catalog::fetch_catalog_index(&origin)?;
                let releases = if index.sections.contains_key("unaflash")
                    || index
                        .sections
                        .values()
                        .any(|s| s.kind.eq_ignore_ascii_case("tool"))
                {
                    catalog::fetch_flash_releases(&origin, Some(&index)).ok()
                } else {
                    None
                };
                Ok((index, releases))
            })();
            let _ = tx.send(Event::CatalogIndexLoaded { generation, result });
            ctx.request_repaint();
        });
    }

    pub(crate) fn ensure_active_catalog_loaded(&mut self, ctx: &egui::Context) {
        match self.target_family {
            TargetFamily::AntminerZ15 => {
                if self.source_mode != SourceMode::Catalog {
                    return;
                }
                if let Some(family) = self.active_asic_family() {
                    self.ensure_asic_family_loaded(&family, ctx);
                }
            }
            TargetFamily::UnaAxe => {
                if self.axe.source_mode != SourceMode::Catalog {
                    return;
                }
                if matches!(self.axe_catalog_state, AxeCatalogState::Idle)
                    && !matches!(self.catalog_state, CatalogState::Loading)
                {
                    self.refresh_axe_catalog(ctx);
                }
            }
        }
    }

    pub(crate) fn ensure_asic_family_loaded(&mut self, family: &str, ctx: &egui::Context) {
        let family_key = family.trim().to_ascii_lowercase();
        if family_key.is_empty() || self.asic_families.contains_key(&family_key) {
            return;
        }
        self.load_asic_family(family_key, ctx);
    }

    pub(crate) fn load_asic_family(&mut self, family: String, ctx: &egui::Context) {
        let CatalogState::Ready(ref index) = self.catalog_state else {
            return;
        };
        let family_key = family.trim().to_ascii_lowercase();
        if family_key.is_empty() {
            return;
        }
        let index = index.clone();
        let generation = self.catalog_generation;
        self.asic_families
            .insert(family_key.clone(), FamilyCatalogState::Loading);
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let origin = catalog::catalog_origin();
            let result = catalog::fetch_asic_family_catalog(&origin, &index, &family_key);
            let _ = tx.send(Event::AsicFamilyLoaded {
                generation,
                family: family_key,
                result,
            });
            ctx.request_repaint();
        });
    }

    pub(crate) fn handle_detected_asic_model(&mut self, detected: &str, ctx: &egui::Context) {
        let detected_family = match &self.catalog_state {
            CatalogState::Ready(index) => detect_asic_family(detected, index),
            CatalogState::Loading | CatalogState::Offline(_) => None,
        };
        if let Some(family) = detected_family {
            self.ensure_asic_family_loaded(&family, ctx);
        }
    }

    pub(crate) fn refresh_axe_catalog(&mut self, ctx: &egui::Context) {
        let generation = self.catalog_generation;
        let index = match &self.catalog_state {
            CatalogState::Ready(idx) => Some(idx.clone()),
            CatalogState::Loading | CatalogState::Offline(_) => None,
        };
        self.axe_catalog_state = AxeCatalogState::Loading;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let origin = catalog::catalog_origin();
            let result = catalog::fetch_esp32_catalog(&origin, index.as_ref());
            let _ = tx.send(Event::AxeCatalogLoaded { generation, result });
            ctx.request_repaint();
        });
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn refresh_axe_ports(&mut self, ctx: &egui::Context) {
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = esp32::list_esp32_ports();
            let _ = tx.send(Event::AxePortsLoaded(result));
            ctx.request_repaint();
        });
    }

    pub(crate) fn start_axe_download(
        &mut self,
        release: Esp32Release,
        target: AxeDownloadTarget,
        ctx: &egui::Context,
    ) {
        if self.axe_download.is_some() || self.axe.busy {
            return;
        }
        let total_size = match target {
            AxeDownloadTarget::App => release.app.size,
            #[cfg(not(target_os = "android"))]
            AxeDownloadTarget::Merged => release.merged.size,
            #[cfg(not(target_os = "android"))]
            AxeDownloadTarget::PreserveNvs => {
                release.app.size
                    + release.bootloader.as_ref().map_or(0, |a| a.size)
                    + release.partition_table.as_ref().map_or(0, |a| a.size)
            }
        };
        self.axe_download_error = None;
        self.axe_download = Some(ActiveDownload {
            id: release.id.clone(),
            downloaded: 0,
            total: total_size,
        });
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let cache_dir = self.cache_dir();
        let release_id = release.id.clone();

        std::thread::spawn(move || {
            let result = (|| -> Result<AxeDownloadedBundle> {
                match target {
                    AxeDownloadTarget::App => {
                        let p_tx = tx.clone();
                        let p_ctx = ctx.clone();
                        let p_id = release_id.clone();
                        let out = catalog::download_esp32_artifact(
                            &release.app,
                            &cache_dir,
                            move |done, total| {
                                let _ = p_tx.send(Event::AxeDownloadProgress {
                                    id: p_id.clone(),
                                    downloaded: done,
                                    total,
                                });
                                p_ctx.request_repaint();
                            },
                        )?;
                        Ok(AxeDownloadedBundle {
                            app: Some((format!("una-axe-v{}-app.bin", release.version), out)),
                            #[cfg(not(target_os = "android"))]
                            merged: None,
                            #[cfg(not(target_os = "android"))]
                            bootloader: None,
                            #[cfg(not(target_os = "android"))]
                            partition_table: None,
                        })
                    }
                    #[cfg(not(target_os = "android"))]
                    AxeDownloadTarget::Merged => {
                        let p_tx = tx.clone();
                        let p_ctx = ctx.clone();
                        let p_id = release_id.clone();
                        let out = catalog::download_esp32_artifact(
                            &release.merged,
                            &cache_dir,
                            move |done, total| {
                                let _ = p_tx.send(Event::AxeDownloadProgress {
                                    id: p_id.clone(),
                                    downloaded: done,
                                    total,
                                });
                                p_ctx.request_repaint();
                            },
                        )?;
                        Ok(AxeDownloadedBundle {
                            app: None,
                            merged: Some((format!("una-axe-v{}-merged.bin", release.version), out)),
                            bootloader: None,
                            partition_table: None,
                        })
                    }
                    #[cfg(not(target_os = "android"))]
                    AxeDownloadTarget::PreserveNvs => {
                        let bl_art = release
                            .bootloader
                            .as_ref()
                            .context("Release is missing bootloader artifact")?;
                        let pt_art = release
                            .partition_table
                            .as_ref()
                            .context("Release is missing partitionTable artifact")?;
                        let mut base_done = 0u64;

                        let bl_out = {
                            let p_tx = tx.clone();
                            let p_ctx = ctx.clone();
                            let p_id = release_id.clone();
                            let out = catalog::download_esp32_artifact(
                                bl_art,
                                &cache_dir,
                                move |done, _| {
                                    let _ = p_tx.send(Event::AxeDownloadProgress {
                                        id: p_id.clone(),
                                        downloaded: base_done + done,
                                        total: total_size,
                                    });
                                    p_ctx.request_repaint();
                                },
                            )?;
                            base_done += bl_art.size;
                            out
                        };
                        let pt_out = {
                            let p_tx = tx.clone();
                            let p_ctx = ctx.clone();
                            let p_id = release_id.clone();
                            let out = catalog::download_esp32_artifact(
                                pt_art,
                                &cache_dir,
                                move |done, _| {
                                    let _ = p_tx.send(Event::AxeDownloadProgress {
                                        id: p_id.clone(),
                                        downloaded: base_done + done,
                                        total: total_size,
                                    });
                                    p_ctx.request_repaint();
                                },
                            )?;
                            base_done += pt_art.size;
                            out
                        };
                        let app_out = {
                            let p_tx = tx.clone();
                            let p_ctx = ctx.clone();
                            let p_id = release_id.clone();
                            catalog::download_esp32_artifact(
                                &release.app,
                                &cache_dir,
                                move |done, _| {
                                    let _ = p_tx.send(Event::AxeDownloadProgress {
                                        id: p_id.clone(),
                                        downloaded: base_done + done,
                                        total: total_size,
                                    });
                                    p_ctx.request_repaint();
                                },
                            )?
                        };
                        Ok(AxeDownloadedBundle {
                            app: Some((format!("una-axe-v{}-app.bin", release.version), app_out)),
                            merged: None,
                            bootloader: Some((
                                format!("una-axe-v{}-bootloader.bin", release.version),
                                bl_out,
                            )),
                            partition_table: Some((
                                format!("una-axe-v{}-partition-table.bin", release.version),
                                pt_out,
                            )),
                        })
                    }
                }
            })();

            let _ = tx.send(Event::AxeDownloadDone {
                release_id,
                target,
                result,
            });
            ctx.request_repaint();
        });
    }

    pub(crate) fn start_axe_probe(&mut self, ctx: &egui::Context) {
        if self.axe.busy {
            return;
        }
        let s = strings(self.lang);
        let host = self.axe.host.trim().to_owned();
        if host.is_empty() {
            return;
        }
        self.axe.busy = true;
        self.axe.error = false;
        self.axe.completed = false;
        self.axe.progress = None;
        self.axe.status = s.axe_probing.into();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let res = esp32::probe_axe_device(&host);
            let _ = tx.send(Event::AxeProbeDone(res));
            ctx.request_repaint();
        });
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn start_axe_bootloader(&mut self, ctx: &egui::Context) {
        if self.axe.busy {
            return;
        }
        let host = self.axe.host.trim().to_owned();
        if host.is_empty() {
            return;
        }
        self.axe.busy = true;
        self.axe.error = false;
        self.axe.completed = false;
        self.axe.progress = None;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let res = esp32::enter_axe_bootloader(&host);
            let _ = tx.send(Event::AxeBootloaderDone(res));
            ctx.request_repaint();
        });
    }

    pub(crate) fn start_axe_ota(&mut self, ctx: &egui::Context) {
        if !self.axe.can_flash() {
            return;
        }
        let s = strings(self.lang);
        let host = self.axe.host.trim().to_owned();
        let location = self.axe.app_file.location.trim().to_owned();
        let expected_sha = self
            .axe
            .app_verified
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map(|v| v.sha256.clone());

        self.axe.busy = true;
        self.axe.error = false;
        self.axe.completed = false;
        self.axe.status = s.axe_flashing_ota.into();
        self.axe.progress = Some(("HTTP OTA".into(), 0, 1));
        self.push_log(format!("UNA Axe OTA -> {host}"));

        #[cfg(target_os = "android")]
        let mobile = {
            let _ = self.mobile.busy(true);
            self.mobile.clone()
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let p_tx = tx.clone();
            let p_ctx = ctx.clone();
            let run_ota = |app_path: &std::path::Path| {
                esp32::ota_flash_axe_device(
                    &host,
                    app_path,
                    expected_sha.as_deref(),
                    move |done, total| {
                        let _ = p_tx.send(Event::AxeFlashProgress {
                            stage: "HTTP OTA".into(),
                            done,
                            total,
                        });
                        p_ctx.request_repaint();
                    },
                )
            };
            #[cfg(target_os = "android")]
            let result = mobile
                .copy_axe_document(&location)
                .and_then(|(_tmp_guard, app_path)| run_ota(&app_path));
            #[cfg(not(target_os = "android"))]
            let result = run_ota(std::path::Path::new(&location));
            let _ = tx.send(Event::AxeOtaDone(result));
            ctx.request_repaint();
        });
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn start_axe_usb(&mut self, ctx: &egui::Context) {
        if !self.axe.can_flash() {
            return;
        }
        let s = strings(self.lang);
        let port = self.axe.selected_port.trim().to_owned();
        let baud = self.axe.baud;
        let plan = match self.axe.usb_mode {
            AxeUsbMode::Merged => esp32::UsbFlashPlan::Merged {
                merged_path: PathBuf::from(self.axe.merged_file.location.trim()),
                expected_sha256: self
                    .axe
                    .merged_verified
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .map(|v| v.sha256.clone()),
            },
            AxeUsbMode::PreserveNvs => esp32::UsbFlashPlan::PreserveNvs {
                bootloader_path: PathBuf::from(self.axe.bootloader_file.location.trim()),
                partition_table_path: PathBuf::from(self.axe.partition_table_file.location.trim()),
                app_path: PathBuf::from(self.axe.app_file.location.trim()),
                expected_app_sha256: self
                    .axe
                    .app_verified
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .map(|v| v.sha256.clone()),
            },
        };

        self.axe.busy = true;
        self.axe.error = false;
        self.axe.completed = false;
        self.axe.status = s.axe_flashing_usb.into();
        self.axe.progress = Some(("USB Serial".into(), 0, 1));
        self.push_log(format!("UNA Axe USB -> {port} @ {baud}"));

        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let p_tx = tx.clone();
            let p_ctx = ctx.clone();
            let result =
                esp32::serial_flash_esp32s3(&port, baud, &plan, move |stage, done, total| {
                    let _ = p_tx.send(Event::AxeFlashProgress {
                        stage: stage.to_owned(),
                        done,
                        total,
                    });
                    p_ctx.request_repaint();
                });
            let _ = tx.send(Event::AxeUsbDone(result));
            ctx.request_repaint();
        });
    }

    fn push_log(&mut self, message: String) {
        if self.log.len() >= 120 {
            self.log.pop_front();
        }
        self.log.push_back(message);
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
        self.reboot_available = false;
        self.reboot_busy = false;
        self.reboot_sent = false;
        self.reboot_error = None;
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

    pub(crate) fn start_reboot(&mut self, ctx: &egui::Context) {
        if self.busy || self.reboot_busy || self.reboot_sent || !self.reboot_available {
            return;
        }
        self.reboot_busy = true;
        self.reboot_error = None;
        #[cfg(target_os = "android")]
        let mobile = {
            let _ = self.mobile.busy(true);
            self.mobile.clone()
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let form = self.form.clone();
        std::thread::spawn(move || {
            #[cfg(not(target_os = "android"))]
            let result = desktop::reboot(form);
            #[cfg(target_os = "android")]
            let result = mobile.reboot(form);
            let _ = tx.send(Event::RebootDone(result));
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
                self.reboot_available = value["mode"] != "recovery";
                self.reboot_sent = false;
                self.reboot_error = None;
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

    pub(crate) fn poll(&mut self, ctx: &egui::Context) {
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
                    } else if op == Operation::Check {
                        if let Some(detected_model) = self.checked.as_ref().map(|c| c.model.clone())
                        {
                            self.handle_detected_asic_model(&detected_model, ctx);
                        }
                    }
                }
                Event::RebootDone(result) => {
                    self.reboot_busy = false;
                    #[cfg(target_os = "android")]
                    {
                        let _ = self.mobile.busy(false);
                    }
                    match result {
                        Ok(_) => {
                            self.reboot_sent = true;
                            self.reboot_error = None;
                            self.status = s.reboot_sent_status.into();
                            if self.log.len() >= 120 {
                                self.log.pop_front();
                            }
                            self.log.push_back(s.reboot_sent_status.into());
                        }
                        Err(err) => {
                            self.reboot_sent = false;
                            self.reboot_error = Some(format!("{err:#}"));
                        }
                    }
                }
                Event::CatalogIndexLoaded { generation, result } => {
                    if generation != self.catalog_generation {
                        continue;
                    }
                    match result {
                        Ok((index, releases)) => {
                            if let Some(releases) = releases {
                                self.self_update = Some(catalog::check_self_update(
                                    CURRENT_VERSION,
                                    catalog::current_platform(),
                                    &releases,
                                ));
                            }
                            self.catalog_state = CatalogState::Ready(index);
                            let models = self.all_models();
                            let has_selected = models
                                .iter()
                                .any(|m| m.id.eq_ignore_ascii_case(&self.selected_model))
                                || is_axe_model(&self.selected_model, &models);
                            if !has_selected {
                                if models.iter().any(|m| m.id.eq_ignore_ascii_case("z15e")) {
                                    self.selected_model = "z15e".into();
                                } else if let Some(first) = models.first() {
                                    self.selected_model = first.id.clone();
                                }
                            }
                            self.target_family = if is_axe_model(&self.selected_model, &models) {
                                TargetFamily::UnaAxe
                            } else {
                                TargetFamily::AntminerZ15
                            };
                            self.ensure_active_catalog_loaded(ctx);
                        }
                        Err(err) => {
                            self.catalog_state = CatalogState::Offline(format!("{err:#}"));
                            self.ensure_active_catalog_loaded(ctx);
                        }
                    }
                }
                Event::AsicFamilyLoaded {
                    generation,
                    family,
                    result,
                } => {
                    if generation != self.catalog_generation {
                        continue;
                    }
                    let state = match result {
                        Ok(cat) => FamilyCatalogState::Ready(cat),
                        Err(err) => FamilyCatalogState::Offline(format!("{err:#}")),
                    };
                    self.asic_families.insert(family, state);
                }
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
                            #[cfg(target_os = "android")]
                            {
                                let ver = self
                                    .self_update
                                    .as_ref()
                                    .and_then(|u| u.latest.as_ref())
                                    .map(|l| l.version.as_str())
                                    .unwrap_or("latest");
                                let apk_name = format!("UNA-Flash-{ver}-Android.apk");
                                if let Err(err) = self.mobile.export_apk(&outcome.path, &apk_name) {
                                    self.self_update_error = Some(format!("{err:#}"));
                                } else {
                                    self.self_update_error = None;
                                }
                            }
                            #[cfg(not(target_os = "android"))]
                            {
                                self.self_update_error = None;
                            }
                            self.self_update_saved = Some(outcome.path);
                        }
                        Err(err) => {
                            self.self_update_error = Some(format!("{err:#}"));
                        }
                    }
                }
                Event::AxeCatalogLoaded { generation, result } => {
                    if generation != self.catalog_generation {
                        continue;
                    }
                    match result {
                        Ok(cat) => {
                            self.axe_catalog_state = AxeCatalogState::Ready(cat);
                        }
                        Err(err) => {
                            self.axe_catalog_state = AxeCatalogState::Offline(format!("{err:#}"));
                        }
                    }
                }
                #[cfg(not(target_os = "android"))]
                Event::AxePortsLoaded(result) => match result {
                    Ok(ports) => {
                        let still_present = !self.axe.selected_port.is_empty()
                            && ports.iter().any(|p| p.port == self.axe.selected_port);
                        if !still_present {
                            self.axe.selected_port = ports
                                .iter()
                                .find(|p| p.likely_esp32)
                                .or_else(|| ports.first())
                                .map(|p| p.port.clone())
                                .unwrap_or_default();
                        }
                        self.axe_ports = ports;
                    }
                    Err(err) => {
                        self.axe.status = format!("{err:#}");
                        self.axe.error = true;
                    }
                },
                Event::AxeProbeDone(result) => {
                    self.axe.busy = false;
                    match result {
                        Ok(info) => {
                            let label = info
                                .board_model
                                .as_deref()
                                .or(info.hostname.as_deref())
                                .unwrap_or("UNA Axe");
                            let ver = info.version.as_deref().unwrap_or("unknown");
                            self.push_log(format!("UNA Axe detected: {label} ({ver})"));
                            self.axe.probed_device = Some(info);
                            self.axe.error = false;
                            self.axe.status.clear();
                        }
                        Err(err) => {
                            self.axe.probed_device = None;
                            self.axe.error = true;
                            self.axe.status = format!("{err:#}");
                            self.push_log(format!("UNA Axe probe failed: {err:#}"));
                        }
                    }
                }
                #[cfg(not(target_os = "android"))]
                Event::AxeBootloaderDone(result) => {
                    self.axe.busy = false;
                    match result {
                        Ok(()) => {
                            self.axe.error = false;
                            self.axe.completed = true;
                            self.axe.status = s.axe_bootloader_sent.into();
                            self.push_log(s.axe_bootloader_sent.into());
                        }
                        Err(err) => {
                            self.axe.error = true;
                            self.axe.status = format!("{err:#}");
                            self.push_log(format!("Bootloader request failed: {err:#}"));
                        }
                    }
                }
                Event::AxeDownloadProgress {
                    id,
                    downloaded,
                    total,
                } => {
                    if let Some(active) = &mut self.axe_download {
                        if active.id == id {
                            active.downloaded = downloaded;
                            active.total = total;
                        }
                    }
                }
                Event::AxeDownloadDone {
                    release_id,
                    target,
                    result,
                } => {
                    self.axe_download = None;
                    match result {
                        Ok(bundle) => {
                            self.axe_download_error = None;
                            if let Some((label, out)) = bundle.app {
                                self.axe.set_file(
                                    AxeFileSlot::App,
                                    Document {
                                        location: out.path.to_string_lossy().into_owned(),
                                        label,
                                    },
                                    Some(&out.sha256),
                                );
                            }
                            #[cfg(not(target_os = "android"))]
                            if let Some((label, out)) = bundle.merged {
                                self.axe.set_file(
                                    AxeFileSlot::Merged,
                                    Document {
                                        location: out.path.to_string_lossy().into_owned(),
                                        label,
                                    },
                                    Some(&out.sha256),
                                );
                            }
                            #[cfg(not(target_os = "android"))]
                            if let Some((label, out)) = bundle.bootloader {
                                self.axe.set_file(
                                    AxeFileSlot::Bootloader,
                                    Document {
                                        location: out.path.to_string_lossy().into_owned(),
                                        label,
                                    },
                                    Some(&out.sha256),
                                );
                            }
                            #[cfg(not(target_os = "android"))]
                            if let Some((label, out)) = bundle.partition_table {
                                self.axe.set_file(
                                    AxeFileSlot::PartitionTable,
                                    Document {
                                        location: out.path.to_string_lossy().into_owned(),
                                        label,
                                    },
                                    Some(&out.sha256),
                                );
                            }
                            self.axe.selected_release_id = Some(release_id);
                            match target {
                                AxeDownloadTarget::App => {
                                    self.axe.method = AxeFlashMethod::HttpOta;
                                }
                                #[cfg(not(target_os = "android"))]
                                AxeDownloadTarget::Merged => {
                                    self.axe.method = AxeFlashMethod::UsbSerial;
                                    self.axe.usb_mode = AxeUsbMode::Merged;
                                }
                                #[cfg(not(target_os = "android"))]
                                AxeDownloadTarget::PreserveNvs => {
                                    self.axe.method = AxeFlashMethod::UsbSerial;
                                    self.axe.usb_mode = AxeUsbMode::PreserveNvs;
                                }
                            }
                        }
                        Err(err) => {
                            self.axe_download_error = Some(format!("{err:#}"));
                        }
                    }
                }
                Event::AxeFlashProgress { stage, done, total } => {
                    self.axe.progress = Some((stage, done, total));
                }
                Event::AxeOtaDone(result) => {
                    self.axe.busy = false;
                    self.axe.progress = None;
                    #[cfg(target_os = "android")]
                    let _ = self.mobile.busy(false);
                    match result {
                        Ok(report) => {
                            self.axe.error = false;
                            self.axe.completed = true;
                            self.axe.probed_device = Some(report.device);
                            self.axe.status = s.axe_ota_done.into();
                            self.push_log(format!(
                                "UNA Axe OTA OK ({} bytes, HTTP {})",
                                report.bytes_sent, report.http_status
                            ));
                        }
                        Err(err) => {
                            self.axe.error = true;
                            self.axe.completed = false;
                            self.axe.status = format!("{err:#}");
                            self.push_log(format!("UNA Axe OTA failed: {err:#}"));
                        }
                    }
                }
                #[cfg(not(target_os = "android"))]
                Event::AxeUsbDone(result) => {
                    self.axe.busy = false;
                    self.axe.progress = None;
                    match result {
                        Ok(report) => {
                            self.axe.error = false;
                            self.axe.completed = true;
                            self.axe.status = s.axe_usb_done.into();
                            self.push_log(format!(
                                "UNA Axe USB OK on {} ({}, {} bytes)",
                                report.port, report.mode, report.bytes_written
                            ));
                        }
                        Err(err) => {
                            self.axe.error = true;
                            self.axe.completed = false;
                            self.axe.status = format!("{err:#}");
                            self.push_log(format!("UNA Axe USB failed: {err:#}"));
                        }
                    }
                }
            }
        }
        #[cfg(target_os = "android")]
        for event in mobile::events() {
            match event {
                mobile::Event::Text(6, value) if !self.axe.busy => {
                    self.axe.host = value;
                    self.axe.invalidate_probe();
                }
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
                mobile::Event::Document(FileSlot::Firmware, document)
                    if self.target_family == TargetFamily::UnaAxe && !self.axe.busy =>
                {
                    self.axe.selected_release_id = None;
                    self.axe.set_file(AxeFileSlot::App, document, None);
                }
                mobile::Event::Document(slot, document) if !self.busy => {
                    *self.form.file_mut(slot) = document;
                    if slot == FileSlot::Firmware {
                        self.verified_catalog_id = None;
                    }
                    if slot == FileSlot::Identity {
                        self.generated_ssh_key = None;
                        self.copied_pubkey_at = None;
                    }
                    self.invalidate();
                }
                mobile::Event::Status(text) => self.status = text,
                _ => {}
            }
        }
    }
}
