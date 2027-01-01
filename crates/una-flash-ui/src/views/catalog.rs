use crate::app::{CatalogState, FamilyCatalogState, Flasher};
#[cfg(not(target_os = "android"))]
use crate::desktop;
use crate::i18n::strings;
use crate::model::{self, ChannelFilter, FileSlot, SourceMode};
use crate::theme;
use eframe::egui;
use egui::{Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke};
#[cfg(not(target_os = "android"))]
use std::path::PathBuf;
use una_flash_core::catalog::AsicChannelRelease;

impl Flasher {
    pub(super) fn catalog_section(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let s = strings(self.lang);

        // Always render the unified Model dropdown + channel filter row so users can switch
        // to Bitaxe / NerdQAxe++ even while Antminer catalog is loading or offline.
        self.model_filter_row(ui, ctx);
        ui.add_space(8.0);

        let index = match &self.catalog_state {
            CatalogState::Loading => {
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
            CatalogState::Offline(err) => {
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
                        if ui.add(theme::compact_button(s.local_zip)).clicked() {
                            switch_local = true;
                        }
                    });
                });
                if retry {
                    self.refresh_catalog(ctx);
                }
                if switch_local {
                    self.source_mode = SourceMode::Local;
                }
                return;
            }
            CatalogState::Ready(index) => index.clone(),
        };

        let Some(family) = index
            .family_for_model(&self.selected_model)
            .map(str::to_ascii_lowercase)
            .or_else(|| model::infer_asic_family(&self.selected_model))
        else {
            self.render_no_zip_card(ui, false);
            return;
        };

        self.ensure_asic_family_loaded(&family, ctx);

        let family_catalog = match self.asic_families.get(&family) {
            None | Some(FamilyCatalogState::Loading) => {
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
            Some(FamilyCatalogState::Offline(err)) => {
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
                        if ui.add(theme::compact_button(s.local_zip)).clicked() {
                            switch_local = true;
                        }
                    });
                });
                if retry {
                    self.load_asic_family(family, ctx);
                }
                if switch_local {
                    self.source_mode = SourceMode::Local;
                }
                return;
            }
            Some(FamilyCatalogState::Ready(cat)) => cat.clone(),
        };

        if let Some(err) = &self.download_error {
            theme::banner_frame(theme::CRIMSON_TINT, theme::CRIMSON_BORDER).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{}: {err}", s.download_error_prefix))
                            .color(theme::CRIMSON)
                            .size(11.5),
                    )
                    .wrap(),
                );
            });
            ui.add_space(6.0);
        }

        let model_label = model::format_asic_model_name(&self.selected_model);
        let matching_releases: Vec<(&str, &AsicChannelRelease)> = family_catalog
            .ordered_releases()
            .into_iter()
            .filter(|(channel, _)| self.channel_filter.matches(channel))
            .collect();

        let mut download_trigger = None;
        #[cfg(not(target_os = "android"))]
        let mut prepare_sd_trigger: Option<(PathBuf, String)> = None;

        if let Some(((featured_ch, featured_rel), others)) = matching_releases.split_first() {
            let is_recommended = featured_ch.eq_ignore_ascii_case("stable");
            self.render_featured_release_card(
                ui,
                &family_catalog.family,
                &model_label,
                featured_ch,
                featured_rel,
                is_recommended,
                &mut download_trigger,
                #[cfg(not(target_os = "android"))]
                &mut prepare_sd_trigger,
            );

            #[cfg(not(target_os = "android"))]
            self.render_sd_status_inline(ui);

            ui.add_space(8.0);

            if !others.is_empty() {
                let title = format!("{} ({})", s.older_versions_label, others.len());
                theme::drawer_header(ui, &title, &mut self.show_older_versions);
                if self.show_older_versions {
                    ui.add_space(6.0);
                    for (ch, rel) in others {
                        self.render_compact_release_row(
                            ui,
                            &family_catalog.family,
                            &model_label,
                            ch,
                            rel,
                            &mut download_trigger,
                        );
                        ui.add_space(4.0);
                    }
                    ui.add_space(4.0);
                } else {
                    ui.add_space(6.0);
                }
            }
        } else {
            let has_other_channels =
                self.channel_filter != ChannelFilter::All && !family_catalog.channels.is_empty();
            self.render_no_zip_card(ui, has_other_channels);
            ui.add_space(8.0);
        }

        let matching_rootfs: Vec<(&str, &AsicChannelRelease, u64)> = matching_releases
            .iter()
            .filter_map(|(ch, rel)| rel.rootfs.as_ref().map(|rf| (*ch, *rel, rf.size)))
            .collect();

        if !matching_rootfs.is_empty() {
            theme::drawer_header(ui, s.ota_components_title, &mut self.show_ota_components);
            if self.show_ota_components {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(s.ota_components_note)
                        .color(theme::TEXT_MUTED)
                        .size(11.0),
                );
                ui.add_space(4.0);
                for (channel, rel, size) in matching_rootfs {
                    Self::ota_component_row(
                        ui,
                        "OTA rootfs",
                        theme::SKY_TINT,
                        theme::SKY,
                        &format!("{model_label} · v{}", rel.version),
                        channel,
                        size,
                    );
                }
            }
        }

        if let Some((id, label, url, sha256, size)) = download_trigger {
            self.start_firmware_download(id, label, url, sha256, size, ctx);
        }
        #[cfg(not(target_os = "android"))]
        if let Some((firmware, sha256)) = prepare_sd_trigger {
            self.sd_picker = Some((firmware, sha256, desktop::Picker::new_for_sd()));
        }
    }

    fn render_no_zip_card(&mut self, ui: &mut egui::Ui, has_other_channels: bool) {
        let s = strings(self.lang);
        theme::surface_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(s.no_zip_title)
                    .color(theme::TEXT_PRIMARY)
                    .strong()
                    .size(13.0),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new(s.no_zip_body)
                    .color(theme::TEXT_SECONDARY)
                    .size(12.0),
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if has_other_channels
                    && ui.add(theme::compact_button(s.show_all_channels)).clicked()
                {
                    self.channel_filter = ChannelFilter::All;
                }
                if ui
                    .add(theme::secondary_button_sized(s.choose_local_zip, 30.0))
                    .clicked()
                {
                    self.source_mode = SourceMode::Local;
                    #[cfg(not(target_os = "android"))]
                    {
                        self.picker = Some((
                            FileSlot::Firmware,
                            desktop::Picker::new_for_slot(
                                &self.form.firmware.location,
                                FileSlot::Firmware,
                            ),
                        ));
                    }
                    #[cfg(target_os = "android")]
                    if let Err(e) = self.mobile.pick(FileSlot::Firmware) {
                        self.fail(e);
                    }
                }
            });
        });
    }

    fn ota_component_row(
        ui: &mut egui::Ui,
        badge: &str,
        bg: Color32,
        fg: Color32,
        title: &str,
        channel: &str,
        size: u64,
    ) {
        egui::Frame::new()
            .fill(theme::BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUB))
            .corner_radius(CornerRadius::same(7))
            .inner_margin(Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    theme::badge_pill(ui, badge, bg, fg);
                    ui.add(
                        egui::Label::new(
                            RichText::new(title).color(theme::TEXT_PRIMARY).size(11.5),
                        )
                        .truncate(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(theme::human_size(size))
                                .color(theme::TEXT_MUTED)
                                .monospace()
                                .size(11.0),
                        );
                        theme::channel_pill(ui, channel);
                    });
                });
            });
        ui.add_space(3.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_featured_release_card(
        &self,
        ui: &mut egui::Ui,
        family: &str,
        model_label: &str,
        channel: &str,
        r: &AsicChannelRelease,
        is_recommended: bool,
        dl_out: &mut Option<(String, String, String, String, u64)>,
        #[cfg(not(target_os = "android"))] sd_out: &mut Option<(PathBuf, String)>,
    ) {
        let s = strings(self.lang);
        let release_id = format!("{family}-{channel}-{}", r.version);
        let nand = &r.manual_nand;
        let is_selected = self.verified_catalog_id.as_deref() == Some(release_id.as_str())
            && self.form.sha256.eq_ignore_ascii_case(&nand.sha256)
            && !self.form.firmware.location.is_empty();
        let active_dl = self.active_download.as_ref().filter(|d| d.id == release_id);

        let frame = if is_selected {
            theme::selected_orange_frame()
        } else {
            theme::surface_frame()
        };
        frame.show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new(format!("{model_label} · v{}", r.version))
                        .color(theme::TEXT_PRIMARY)
                        .size(14.5)
                        .strong(),
                );
                theme::channel_pill(ui, channel);
                if is_recommended {
                    theme::badge_pill(ui, s.recommended, theme::ORANGE_TINT, theme::ORANGE);
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "{} · {}",
                    s.full_install_subtitle,
                    theme::human_size(nand.size)
                ))
                .color(theme::TEXT_SECONDARY)
                .size(12.0),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!("SHA-256: {}", theme::short_sha(&nand.sha256)))
                    .color(theme::TEXT_MUTED)
                    .monospace()
                    .size(11.5),
            )
            .on_hover_text(&nand.sha256);

            ui.add_space(10.0);

            if let Some(dl) = active_dl {
                let frac = if dl.total > 0 {
                    (dl.downloaded as f32 / dl.total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                theme::thin_progress_bar(ui, Some(frac), theme::ORANGE, 6.0);
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "{} {} / {} ({:.0}%)",
                        s.downloading,
                        theme::human_size(dl.downloaded),
                        theme::human_size(dl.total),
                        frac * 100.0
                    ))
                    .color(theme::ORANGE)
                    .size(11.5),
                );
            } else if is_selected {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    egui::Frame::new()
                        .fill(theme::SUCCESS_TINT)
                        .stroke(Stroke::new(1.0_f32, theme::SUCCESS_BORDER))
                        .corner_radius(CornerRadius::same(255))
                        .inner_margin(Margin::symmetric(9, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                theme::paint_check(ui, theme::SUCCESS, 12.0);
                                ui.label(
                                    RichText::new(s.ready_to_flash)
                                        .color(theme::SUCCESS)
                                        .size(11.5)
                                        .strong(),
                                );
                            });
                        });
                    #[cfg(not(target_os = "android"))]
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !self.sd_busy,
                                theme::secondary_button_sized(s.prepare_sd, 30.0),
                            )
                            .clicked()
                        {
                            *sd_out = Some((
                                PathBuf::from(&self.form.firmware.location),
                                self.form.sha256.trim().to_owned(),
                            ));
                        }
                    });
                });
            } else {
                let busy_dl = self.active_download.is_some();
                if ui
                    .add_enabled(
                        !busy_dl,
                        theme::primary_button_sized(s.download_firmware, 34.0),
                    )
                    .clicked()
                {
                    *dl_out = Some((
                        release_id,
                        format!("{model_label} v{} ({channel})", r.version),
                        nand.url.clone(),
                        nand.sha256.clone(),
                        nand.size,
                    ));
                }
            }
        });
    }

    fn render_compact_release_row(
        &self,
        ui: &mut egui::Ui,
        family: &str,
        model_label: &str,
        channel: &str,
        r: &AsicChannelRelease,
        dl_out: &mut Option<(String, String, String, String, u64)>,
    ) {
        let s = strings(self.lang);
        let release_id = format!("{family}-{channel}-{}", r.version);
        let nand = &r.manual_nand;
        let is_selected = self.verified_catalog_id.as_deref() == Some(release_id.as_str())
            && self.form.sha256.eq_ignore_ascii_case(&nand.sha256)
            && !self.form.firmware.location.is_empty();
        let active_dl = self.active_download.as_ref().filter(|d| d.id == release_id);

        let bg = if is_selected {
            theme::ORANGE_TINT
        } else {
            theme::BG_SURFACE
        };
        let border = if is_selected {
            theme::ORANGE_BORDER
        } else {
            theme::BORDER_SUB
        };
        egui::Frame::new()
            .fill(bg)
            .stroke(Stroke::new(1.0_f32, border))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(9, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        RichText::new(format!("v{}", r.version))
                            .color(theme::TEXT_PRIMARY)
                            .strong()
                            .size(12.0),
                    );
                    theme::channel_pill(ui, channel);
                    ui.label(
                        RichText::new(theme::human_size(nand.size))
                            .color(theme::TEXT_MUTED)
                            .monospace()
                            .size(11.0),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if is_selected {
                            theme::badge_pill(ui, s.selected, theme::ORANGE, theme::ORANGE_DARK);
                        } else if active_dl.is_some() {
                            ui.label(RichText::new(s.downloading).color(theme::ORANGE).size(11.0));
                        } else if ui
                            .add_enabled(
                                self.active_download.is_none(),
                                theme::compact_button(s.download_short),
                            )
                            .clicked()
                        {
                            *dl_out = Some((
                                release_id,
                                format!("{model_label} v{} ({channel})", r.version),
                                nand.url.clone(),
                                nand.sha256.clone(),
                                nand.size,
                            ));
                        }
                    });
                });
            });
    }
}
