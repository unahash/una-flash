use crate::app::{AxeCatalogState, AxeDownloadTarget, Flasher};
#[cfg(not(target_os = "android"))]
use crate::desktop;
use crate::i18n::strings;
#[cfg(not(target_os = "android"))]
use crate::model::AxeUsbMode;
#[cfg(target_os = "android")]
use crate::model::FileSlot;
use crate::model::{
    compare_esp32_releases_desc, AxeFileSlot, AxeFlashMethod, ChannelFilter, SourceMode,
};
use crate::theme;
use eframe::egui;
use egui::{Align, CornerRadius, Layout, Margin, RichText, Stroke, Vec2};
use una_flash_core::catalog::Esp32Release;
use una_flash_core::esp32::DEFAULT_AXE_HOST;

impl Flasher {
    pub(crate) fn card_axe_firmware(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        target_height: Option<f32>,
    ) {
        let frame = theme::card_frame();
        if let Some(h) = target_height {
            let inner_h = (h - 34.0).max(160.0);
            frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(inner_h);
                self.axe_firmware_header(ui);
                ui.add_space(10.0);
                let scroll_h = ui.available_height().max(80.0);
                egui::ScrollArea::vertical()
                    .id_salt("una_axe_left_card_scroll")
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        match self.axe.source_mode {
                            SourceMode::Catalog => self.axe_catalog_section(ui, ctx),
                            SourceMode::Local => self.axe_local_bin_section(ui, ctx),
                        }
                    });
            });
        } else {
            frame.show(ui, |ui| {
                self.axe_firmware_header(ui);
                ui.add_space(10.0);
                match self.axe.source_mode {
                    SourceMode::Catalog => self.axe_catalog_section(ui, ctx),
                    SourceMode::Local => self.axe_local_bin_section(ui, ctx),
                }
            });
        }
    }

    fn axe_firmware_header(&mut self, ui: &mut egui::Ui) {
        let s = strings(self.lang);
        ui.horizontal(|ui| {
            theme::step_badge(ui, 1);
            ui.label(
                RichText::new(s.axe_firmware_title)
                    .color(theme::TEXT_PRIMARY)
                    .size(15.0)
                    .strong(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                egui::Frame::new()
                    .fill(theme::BG_INPUT)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER_SUB))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(2))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if theme::segmented_tab(
                                ui,
                                self.axe.source_mode == SourceMode::Local,
                                s.axe_tab_local_bin,
                            )
                            .clicked()
                            {
                                self.axe.source_mode = SourceMode::Local;
                            }
                            if theme::segmented_tab(
                                ui,
                                self.axe.source_mode == SourceMode::Catalog,
                                s.tab_catalog,
                            )
                            .clicked()
                            {
                                self.axe.source_mode = SourceMode::Catalog;
                            }
                        });
                    });
            });
        });
    }

    fn axe_catalog_section(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let s = strings(self.lang);

        // Single compact filter row matching Z15: shared Model dropdown + All | Stable | RC pills
        self.model_filter_row(ui, ctx);
        ui.add_space(8.0);

        if matches!(self.axe_catalog_state, AxeCatalogState::Idle) {
            self.ensure_active_catalog_loaded(ctx);
        }

        let catalog = match &self.axe_catalog_state {
            AxeCatalogState::Idle | AxeCatalogState::Loading => {
                theme::surface_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(s.loading_catalog)
                                .color(theme::TEXT_SECONDARY)
                                .size(12.5),
                        );
                    });
                });
                return;
            }
            AxeCatalogState::Offline(err) => {
                let err_msg = err.clone();
                let mut retry = false;
                let mut switch_local = false;
                theme::banner_frame(theme::CRIMSON_TINT, theme::CRIMSON_BORDER).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(s.catalog_unavailable)
                            .color(theme::TEXT_PRIMARY)
                            .strong(),
                    );
                    ui.label(
                        RichText::new(&err_msg)
                            .color(theme::TEXT_SECONDARY)
                            .size(11.5),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.add(theme::compact_button(s.retry)).clicked() {
                            retry = true;
                        }
                        if ui.add(theme::compact_button(s.axe_tab_local_bin)).clicked() {
                            switch_local = true;
                        }
                    });
                });
                if retry {
                    self.refresh_axe_catalog(ctx);
                }
                if switch_local {
                    self.axe.source_mode = SourceMode::Local;
                }
                return;
            }
            AxeCatalogState::Ready(cat) => cat.clone(),
        };

        if let Some(err) = &self.axe_download_error {
            theme::banner_frame(theme::CRIMSON_TINT, theme::CRIMSON_BORDER).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(
                    RichText::new(format!("{}: {err}", s.download_error_prefix))
                        .color(theme::CRIMSON)
                        .size(11.5),
                );
            });
            ui.add_space(8.0);
        }

        let mut releases: Vec<_> = catalog
            .releases
            .iter()
            .filter(|r| self.channel_filter.matches(&r.channel))
            .cloned()
            .collect();
        releases.sort_by(compare_esp32_releases_desc);

        if releases.is_empty() {
            let filtered_out = !catalog.releases.is_empty();
            theme::surface_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(
                    RichText::new(if filtered_out {
                        s.axe_no_channel_releases
                    } else {
                        s.axe_no_releases
                    })
                    .color(theme::TEXT_SECONDARY)
                    .size(12.5),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if filtered_out && ui.add(theme::compact_button(s.filter_all)).clicked() {
                        self.channel_filter = ChannelFilter::All;
                    }
                    if ui.add(theme::compact_button(s.axe_tab_local_bin)).clicked() {
                        self.axe.source_mode = SourceMode::Local;
                    }
                });
            });
            return;
        }

        let mut download_req: Option<(Esp32Release, AxeDownloadTarget)> = None;
        for (idx, release) in releases.iter().enumerate() {
            let is_selected = self.axe.selected_release_id.as_deref() == Some(release.id.as_str());
            let is_recommended = idx == 0 && release.channel.eq_ignore_ascii_case("stable");
            let frame = if is_selected && self.axe.has_ready_firmware() {
                theme::success_frame()
            } else if is_recommended {
                theme::selected_orange_frame()
            } else {
                theme::surface_frame()
            };

            frame.show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("UNA Axe v{}", release.version))
                            .color(theme::TEXT_PRIMARY)
                            .size(14.0)
                            .strong(),
                    );
                    theme::channel_pill(ui, &release.channel);
                    if is_recommended {
                        theme::badge_pill(ui, s.recommended, theme::ORANGE_TINT, theme::ORANGE);
                    }
                    if is_selected && self.axe.has_ready_firmware() {
                        theme::badge_pill(
                            ui,
                            s.ready_to_flash,
                            theme::SUCCESS_TINT,
                            theme::SUCCESS,
                        );
                    }
                });

                if !release.boards.is_empty() {
                    ui.add_space(3.0);
                    let board_names: Vec<String> = release
                        .boards
                        .iter()
                        .map(|b| {
                            catalog
                                .models
                                .iter()
                                .find(|m| m.id.eq_ignore_ascii_case(b))
                                .map(|m| m.name.clone())
                                .unwrap_or_else(|| b.clone())
                        })
                        .collect();
                    ui.label(
                        RichText::new(board_names.join(" · "))
                            .color(theme::TEXT_SECONDARY)
                            .size(11.5),
                    );
                }

                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "ESP32-S3 · OTA {} · Merged {}",
                        theme::human_size(release.app.size),
                        theme::human_size(release.merged.size)
                    ))
                    .color(theme::TEXT_MUTED)
                    .size(11.5)
                    .monospace(),
                );

                if let Some(dl) = &self.axe_download {
                    if dl.id == release.id {
                        ui.add_space(6.0);
                        let frac = if dl.total > 0 {
                            (dl.downloaded as f32 / dl.total as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        theme::thin_progress_bar(ui, Some(frac), theme::ORANGE, 5.0);
                        ui.label(
                            RichText::new(format!(
                                "{} {} / {} ({:.0}%)",
                                s.downloading,
                                theme::human_size(dl.downloaded),
                                theme::human_size(dl.total),
                                frac * 100.0
                            ))
                            .color(theme::TEXT_SECONDARY)
                            .size(11.5),
                        );
                    }
                }

                ui.add_space(8.0);
                let busy = self.axe_download.is_some() || self.axe.busy;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                    if ui
                        .add_enabled(!busy, theme::primary_button_sized(s.axe_download_ota, 28.0))
                        .clicked()
                    {
                        download_req = Some((release.clone(), AxeDownloadTarget::App));
                    }
                    #[cfg(not(target_os = "android"))]
                    {
                        if ui
                            .add_enabled(
                                !busy,
                                theme::secondary_button_sized(s.axe_download_merged, 28.0),
                            )
                            .clicked()
                        {
                            download_req = Some((release.clone(), AxeDownloadTarget::Merged));
                        }
                        if release.bootloader.is_some()
                            && release.partition_table.is_some()
                            && ui
                                .add_enabled(
                                    !busy,
                                    theme::secondary_button_sized(
                                        s.axe_download_preserve_nvs,
                                        28.0,
                                    ),
                                )
                                .clicked()
                        {
                            download_req = Some((release.clone(), AxeDownloadTarget::PreserveNvs));
                        }
                    }
                });
            });
            ui.add_space(8.0);
        }

        if let Some((release, target)) = download_req {
            self.start_axe_download(release, target, ctx);
        }

        self.axe_verification_summary(ui);
    }

    fn axe_local_bin_section(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let width = ui.available_width();
        self.model_selector_combo(ui, ctx, width);
        ui.add_space(10.0);
        match self.axe.method {
            AxeFlashMethod::HttpOta => {
                self.axe_file_row(ui, AxeFileSlot::App, width);
            }
            #[cfg(not(target_os = "android"))]
            AxeFlashMethod::UsbSerial => match self.axe.usb_mode {
                AxeUsbMode::Merged => {
                    self.axe_file_row(ui, AxeFileSlot::Merged, width);
                }
                AxeUsbMode::PreserveNvs => {
                    self.axe_file_row(ui, AxeFileSlot::Bootloader, width);
                    ui.add_space(8.0);
                    self.axe_file_row(ui, AxeFileSlot::PartitionTable, width);
                    ui.add_space(8.0);
                    self.axe_file_row(ui, AxeFileSlot::App, width);
                }
            },
        }
    }

    fn axe_file_row(&mut self, ui: &mut egui::Ui, slot: AxeFileSlot, width: f32) {
        let s = strings(self.lang);
        ui.label(
            RichText::new(slot.label_for(self.lang))
                .color(theme::TEXT_SECONDARY)
                .size(11.5),
        );
        let file = self.axe.file(slot).clone();
        let has_file = !file.label.is_empty();
        let display = if has_file {
            file.label.as_str()
        } else {
            s.choose_file
        };
        let verified = self.axe.verified(slot).cloned();
        let border = match &verified {
            Some(Ok(_)) => theme::SUCCESS_BORDER,
            Some(Err(_)) => theme::CRIMSON_BORDER,
            None if has_file => theme::ORANGE_BORDER,
            None => theme::BORDER_STRONG,
        };
        let btn_text = if has_file {
            RichText::new(display).color(theme::TEXT_PRIMARY).size(12.0)
        } else {
            RichText::new(display).color(theme::TEXT_MUTED).size(12.0)
        };
        if ui
            .add_sized(
                [width, 30.0],
                egui::Button::new(btn_text)
                    .fill(theme::BG_INPUT)
                    .stroke(Stroke::new(1.0_f32, border))
                    .corner_radius(CornerRadius::same(8))
                    .truncate(),
            )
            .on_hover_text(&file.location)
            .clicked()
        {
            #[cfg(not(target_os = "android"))]
            {
                self.axe_picker = Some((
                    slot,
                    desktop::Picker::new_for_slot(&file.location, crate::model::FileSlot::Firmware),
                ));
            }
            #[cfg(target_os = "android")]
            if let Err(e) = self.mobile.pick(FileSlot::Firmware) {
                self.axe.status = e.to_string();
                self.axe.error = true;
            }
        }
        if let Some(res) = verified {
            ui.add_space(3.0);
            match res {
                Ok(info) => {
                    let short_sha = &info.sha256[..12.min(info.sha256.len())];
                    ui.horizontal(|ui| {
                        theme::paint_check(ui, theme::SUCCESS, 12.0);
                        ui.label(
                            RichText::new(format!(
                                "{} · {} · {}…",
                                s.axe_verified_badge,
                                theme::human_size(info.size),
                                short_sha
                            ))
                            .color(theme::SUCCESS)
                            .size(11.0)
                            .monospace(),
                        );
                    });
                }
                Err(err) => {
                    ui.add(
                        egui::Label::new(RichText::new(err).color(theme::CRIMSON).size(11.0))
                            .wrap(),
                    );
                }
            }
        }
    }

    fn axe_verification_summary(&self, ui: &mut egui::Ui) {
        let s = strings(self.lang);
        let active_slots: &[AxeFileSlot] = match self.axe.method {
            AxeFlashMethod::HttpOta => &[AxeFileSlot::App],
            #[cfg(not(target_os = "android"))]
            AxeFlashMethod::UsbSerial => match self.axe.usb_mode {
                AxeUsbMode::Merged => &[AxeFileSlot::Merged],
                AxeUsbMode::PreserveNvs => &[
                    AxeFileSlot::Bootloader,
                    AxeFileSlot::PartitionTable,
                    AxeFileSlot::App,
                ],
            },
        };
        let verified_items: Vec<_> = active_slots
            .iter()
            .filter_map(|&slot| self.axe.verified(slot).map(|res| (slot, res)))
            .collect();
        if verified_items.is_empty() {
            return;
        }
        theme::surface_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            for (slot, res) in verified_items {
                match res {
                    Ok(info) => {
                        let short_sha = &info.sha256[..12.min(info.sha256.len())];
                        ui.horizontal(|ui| {
                            theme::paint_check(ui, theme::SUCCESS, 12.0);
                            ui.label(
                                RichText::new(format!(
                                    "{}: {} ({}, {}…)",
                                    slot.label_for(self.lang),
                                    s.axe_verified_badge,
                                    theme::human_size(info.size),
                                    short_sha
                                ))
                                .color(theme::SUCCESS)
                                .size(11.0),
                            );
                        });
                    }
                    Err(err) => {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("{}: {err}", slot.label_for(self.lang)))
                                    .color(theme::CRIMSON)
                                    .size(11.0),
                            )
                            .wrap(),
                        );
                    }
                }
            }
        });
    }

    pub(crate) fn card_axe_device(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        target_height: Option<f32>,
    ) {
        let frame = theme::card_frame();
        if let Some(h) = target_height {
            let inner_h = (h - 34.0).max(160.0);
            frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(inner_h);
                self.axe_device_header(ui);
                ui.add_space(10.0);
                let scroll_h = ui.available_height().max(80.0);
                egui::ScrollArea::vertical()
                    .id_salt("una_axe_right_card_scroll")
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let inner_w = ui.available_width();
                        self.axe_device_body(ui, ctx, inner_w);
                    });
            });
        } else {
            frame.show(ui, |ui| {
                self.axe_device_header(ui);
                ui.add_space(10.0);
                let inner_w = ui.available_width();
                self.axe_device_body(ui, ctx, inner_w);
            });
        }
    }

    fn axe_device_header(&self, ui: &mut egui::Ui) {
        let s = strings(self.lang);
        ui.horizontal(|ui| {
            theme::step_badge(ui, 2);
            ui.label(
                RichText::new(s.axe_device_title)
                    .color(theme::TEXT_PRIMARY)
                    .size(15.0)
                    .strong(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let transport = match self.axe.method {
                    #[cfg(not(target_os = "android"))]
                    AxeFlashMethod::UsbSerial => "COM / USB",
                    AxeFlashMethod::HttpOta => "HTTP OTA",
                };
                ui.label(
                    RichText::new(transport)
                        .color(theme::TEXT_MUTED)
                        .size(11.5)
                        .strong(),
                );
            });
        });
    }

    fn axe_device_body(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, inner_w: f32) {
        let s = strings(self.lang);

        // Method switcher: COM / USB (Desktop default) | Wi-Fi OTA (HTTP)
        egui::Frame::new()
            .fill(theme::BG_INPUT)
            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUB))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(3))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    #[cfg(not(target_os = "android"))]
                    if theme::segmented_tab(
                        ui,
                        self.axe.method == AxeFlashMethod::UsbSerial,
                        s.axe_method_usb_serial,
                    )
                    .clicked()
                    {
                        self.axe.method = AxeFlashMethod::UsbSerial;
                        if self.axe_ports.is_empty() {
                            self.refresh_axe_ports(ctx);
                        }
                    }
                    if theme::segmented_tab(
                        ui,
                        self.axe.method == AxeFlashMethod::HttpOta,
                        s.axe_method_http_ota,
                    )
                    .clicked()
                    {
                        self.axe.method = AxeFlashMethod::HttpOta;
                    }
                });
            });

        ui.add_space(12.0);

        match self.axe.method {
            AxeFlashMethod::HttpOta => self.axe_http_ota_panel(ui, ctx, inner_w),
            #[cfg(not(target_os = "android"))]
            AxeFlashMethod::UsbSerial => self.axe_usb_serial_panel(ui, ctx, inner_w),
        }

        // Live progress bar during OTA or USB flashing
        if let Some((stage, done, total)) = &self.axe.progress {
            ui.add_space(10.0);
            let frac = if *total > 0 {
                (*done as f32 / *total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            theme::surface_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(format!(
                            "{stage} — {} / {} ({:.0}%)",
                            theme::human_size(*done),
                            theme::human_size(*total),
                            frac * 100.0
                        ))
                        .color(theme::TEXT_PRIMARY)
                        .size(12.0),
                    );
                });
                ui.add_space(4.0);
                theme::thin_progress_bar(ui, Some(frac), theme::ORANGE, 5.0);
            });
        }

        // Status / error banner
        if !self.axe.status.is_empty() && !self.axe.busy {
            ui.add_space(10.0);
            let (fill, border, fg) = if self.axe.error {
                (theme::CRIMSON_TINT, theme::CRIMSON_BORDER, theme::CRIMSON)
            } else if self.axe.completed {
                (theme::SUCCESS_TINT, theme::SUCCESS_BORDER, theme::SUCCESS)
            } else {
                (theme::BG_SURFACE, theme::BORDER, theme::TEXT_SECONDARY)
            };
            theme::banner_frame(fill, border).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.add(
                    egui::Label::new(RichText::new(&self.axe.status).color(fg).size(12.0)).wrap(),
                );
            });
        }
    }

    fn axe_http_ota_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, inner_w: f32) {
        let s = strings(self.lang);
        ui.label(
            RichText::new(s.axe_host_label)
                .color(theme::TEXT_SECONDARY)
                .size(12.0),
        );
        ui.add_space(4.0);

        #[cfg(not(target_os = "android"))]
        {
            let edit = egui::TextEdit::singleline(&mut self.axe.host)
                .hint_text(DEFAULT_AXE_HOST)
                .desired_width(inner_w)
                .margin(Margin::symmetric(9, 6));
            if ui.add_sized([inner_w, 30.0], edit).changed() {
                self.axe.invalidate_probe();
            }
        }
        #[cfg(target_os = "android")]
        {
            let display = if self.axe.host.is_empty() {
                DEFAULT_AXE_HOST
            } else {
                self.axe.host.as_str()
            };
            if ui
                .add_sized([inner_w, 30.0], egui::Button::new(display).truncate())
                .clicked()
            {
                if let Err(e) = self.mobile.edit(6, s.axe_host_label, &self.axe.host) {
                    self.axe.status = e.to_string();
                    self.axe.error = true;
                }
            }
        }

        ui.add_space(8.0);
        let can_probe = !self.axe.busy && !self.axe.host.trim().is_empty();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
            if ui
                .add_enabled(
                    can_probe,
                    theme::secondary_button_sized(s.axe_check_device, 32.0),
                )
                .clicked()
            {
                self.start_axe_probe(ctx);
            }
            #[cfg(not(target_os = "android"))]
            if self.axe.probed_device.is_some()
                && ui
                    .add_enabled(
                        can_probe,
                        theme::compact_button_sized(s.axe_enter_bootloader, Vec2::new(0.0, 32.0)),
                    )
                    .clicked()
            {
                self.start_axe_bootloader(ctx);
            }
        });

        if let Some(info) = &self.axe.probed_device {
            ui.add_space(10.0);
            theme::success_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    theme::paint_check(ui, theme::SUCCESS, 14.0);
                    let title = info
                        .board_model
                        .as_deref()
                        .or(info.hostname.as_deref())
                        .unwrap_or("UNA Axe (ESP32-S3)");
                    ui.label(
                        RichText::new(title)
                            .color(theme::TEXT_PRIMARY)
                            .size(13.5)
                            .strong(),
                    );
                    if let Some(ver) = &info.version {
                        theme::badge_pill(ui, ver, theme::BG_CARD, theme::TEXT_SECONDARY);
                    }
                });
                ui.add_space(4.0);
                let mut details = Vec::new();
                if let Some(hn) = &info.hostname {
                    details.push(format!("Host: {hn}"));
                }
                if let Some(asic) = &info.asic_model {
                    details.push(format!("ASIC: {asic}"));
                }
                if let Some(temp) = info.temp_c {
                    details.push(format!("Temp: {temp:.1} °C"));
                }
                if let Some(freq) = info.frequency_mhz {
                    details.push(format!("Freq: {freq:.0} MHz"));
                }
                if !details.is_empty() {
                    ui.label(
                        RichText::new(details.join(" · "))
                            .color(theme::TEXT_SECONDARY)
                            .size(11.5),
                    );
                }
            });
        } else if !self.axe.busy && self.axe.status.is_empty() && !self.axe.completed {
            ui.add_space(12.0);
            theme::surface_frame().show(ui, |ui| {
                ui.set_width((inner_w - 26.0).max(100.0));
                ui.label(
                    RichText::new(s.guide_title)
                        .color(theme::TEXT_PRIMARY)
                        .size(12.5)
                        .strong(),
                );
                ui.add_space(6.0);
                for line in [
                    s.axe_guide_step_1,
                    s.axe_ota_guide_step_2,
                    s.axe_guide_step_3,
                ] {
                    ui.add(
                        egui::Label::new(
                            RichText::new(line).color(theme::TEXT_SECONDARY).size(12.0),
                        )
                        .wrap(),
                    );
                }
            });
        }
    }

    #[cfg(not(target_os = "android"))]
    fn axe_usb_serial_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, inner_w: f32) {
        let s = strings(self.lang);
        ui.label(
            RichText::new(s.axe_port_label)
                .color(theme::TEXT_SECONDARY)
                .size(12.0),
        );
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            let refresh_w = 88.0;
            let combo_w = (inner_w - refresh_w - 8.0).max(140.0);
            let selected_text = if self.axe.selected_port.is_empty() {
                s.axe_no_ports.to_owned()
            } else {
                self.axe_ports
                    .iter()
                    .find(|p| p.port == self.axe.selected_port)
                    .map(format_port_label)
                    .unwrap_or_else(|| self.axe.selected_port.clone())
            };
            egui::ComboBox::from_id_salt("una_axe_port_select")
                .selected_text(selected_text)
                .width(combo_w)
                .show_ui(ui, |ui| {
                    for p in &self.axe_ports {
                        let label = format_port_label(p);
                        ui.selectable_value(&mut self.axe.selected_port, p.port.clone(), label);
                    }
                });

            if ui
                .add_enabled(
                    !self.axe.busy,
                    theme::compact_button_sized(s.refresh, Vec2::new(refresh_w, 28.0)),
                )
                .clicked()
            {
                self.refresh_axe_ports(ctx);
            }
        });

        ui.add_space(10.0);
        ui.label(
            RichText::new(s.axe_usb_mode_label)
                .color(theme::TEXT_SECONDARY)
                .size(12.0),
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
            if theme::segmented_tab(
                ui,
                self.axe.usb_mode == AxeUsbMode::Merged,
                s.axe_usb_mode_merged,
            )
            .clicked()
            {
                self.axe.usb_mode = AxeUsbMode::Merged;
            }
            if theme::segmented_tab(
                ui,
                self.axe.usb_mode == AxeUsbMode::PreserveNvs,
                s.axe_usb_mode_preserve_nvs,
            )
            .clicked()
            {
                self.axe.usb_mode = AxeUsbMode::PreserveNvs;
            }
        });

        ui.add_space(4.0);
        let mode_hint = match self.axe.usb_mode {
            AxeUsbMode::Merged => s.axe_usb_mode_merged_hint,
            AxeUsbMode::PreserveNvs => s.axe_usb_mode_preserve_nvs_hint,
        };
        ui.add(
            egui::Label::new(RichText::new(mode_hint).color(theme::TEXT_MUTED).size(11.5)).wrap(),
        );

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(s.axe_baud_label)
                    .color(theme::TEXT_SECONDARY)
                    .size(12.0),
            );
            egui::ComboBox::from_id_salt("una_axe_baud_select")
                .selected_text(self.axe.baud.to_string())
                .width(110.0)
                .show_ui(ui, |ui| {
                    for baud in [115_200u32, 460_800, 921_600] {
                        ui.selectable_value(&mut self.axe.baud, baud, baud.to_string());
                    }
                });
        });

        if !self.axe.busy && self.axe.status.is_empty() && !self.axe.completed {
            ui.add_space(12.0);
            theme::surface_frame().show(ui, |ui| {
                ui.set_width((inner_w - 26.0).max(100.0));
                ui.label(
                    RichText::new(s.guide_title)
                        .color(theme::TEXT_PRIMARY)
                        .size(12.5)
                        .strong(),
                );
                ui.add_space(6.0);
                for line in [s.axe_guide_step_1, s.axe_guide_step_2, s.axe_guide_step_3] {
                    ui.add(
                        egui::Label::new(
                            RichText::new(line).color(theme::TEXT_SECONDARY).size(12.0),
                        )
                        .wrap(),
                    );
                }
            });
        }
    }
}

#[cfg(not(target_os = "android"))]
fn format_port_label(p: &una_flash_core::esp32::SerialPortInfo) -> String {
    let mut parts = Vec::new();
    if p.likely_esp32 {
        parts.push("[ESP32-S3]".to_owned());
    }
    parts.push(p.port.clone());
    if let (Some(vid), Some(pid)) = (p.vid, p.pid) {
        parts.push(format!("{vid:04X}:{pid:04X}"));
    }
    if let Some(prod) = &p.product {
        if !prod.trim().is_empty() {
            parts.push(prod.trim().to_owned());
        }
    }
    parts.join(" ")
}
