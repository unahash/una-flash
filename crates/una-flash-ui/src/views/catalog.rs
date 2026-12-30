use crate::app::{CatalogState, Flasher};
#[cfg(not(target_os = "android"))]
use crate::desktop;
use crate::i18n::strings;
use crate::model::{self, ChannelFilter, FileSlot, SourceMode};
use crate::theme;
use eframe::egui;
use egui::{Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke, Vec2};
#[cfg(not(target_os = "android"))]
use std::path::PathBuf;
use una_flash_core::catalog::{CatalogModel, CatalogV1, ManualNandRelease};

impl Flasher {
    pub(super) fn catalog_section(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let s = strings(self.lang);
        let (catalog_v1, catalog_v2) = match &self.catalog_state {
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
            CatalogState::Ready { v1, v2 } => (v1.clone(), v2.clone()),
        };

        let mut sorted_models: Vec<CatalogModel> = Vec::new();
        for m in &catalog_v1.models {
            if !sorted_models
                .iter()
                .any(|x| x.id.eq_ignore_ascii_case(&m.id))
            {
                sorted_models.push(CatalogModel {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    family_id: "z15".into(),
                });
            }
        }
        for m in &catalog_v2.models {
            if !sorted_models
                .iter()
                .any(|x| x.id.eq_ignore_ascii_case(&m.id))
            {
                sorted_models.push(m.clone());
            }
        }
        sorted_models.sort_by(|a, b| {
            let rank = |m: &CatalogModel| match m.id.as_str() {
                "z15e" => 0,
                "z15" => 1,
                "z15j" => 2,
                "z15-pro" | "z15k" => 3,
                _ => 4,
            };
            rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name))
        });

        let selected_label = sorted_models
            .iter()
            .find(|m| m.id == self.selected_model)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| self.selected_model.clone());

        // Single compact filter row: Model dropdown + All | Stable | RC pills
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let combo_w = (ui.available_width() - 180.0).clamp(130.0, 220.0);
            egui::ComboBox::from_id_salt("una_model_select")
                .selected_text(selected_label)
                .width(combo_w)
                .show_ui(ui, |ui| {
                    for model in &sorted_models {
                        ui.selectable_value(
                            &mut self.selected_model,
                            model.id.clone(),
                            &model.name,
                        );
                    }
                });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (ch, label) in [
                    (ChannelFilter::Rc, s.filter_rc),
                    (ChannelFilter::Stable, s.filter_stable),
                    (ChannelFilter::All, s.filter_all),
                ] {
                    let active = self.channel_filter == ch;
                    let (bg, fg, stroke) = if active {
                        (
                            theme::ORANGE_TINT,
                            theme::ORANGE,
                            Stroke::new(1.0_f32, theme::ORANGE_BORDER),
                        )
                    } else {
                        (
                            theme::BG_SURFACE,
                            theme::TEXT_SECONDARY,
                            Stroke::new(1.0_f32, theme::BORDER_SUB),
                        )
                    };
                    if ui
                        .add(
                            egui::Button::new(RichText::new(label).color(fg).size(11.5))
                                .fill(bg)
                                .stroke(stroke)
                                .corner_radius(CornerRadius::same(255))
                                .min_size(Vec2::new(0.0, 24.0)),
                        )
                        .clicked()
                    {
                        self.channel_filter = ch;
                    }
                }
            });
        });

        ui.add_space(8.0);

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

        let mut matching_v1: Vec<_> = catalog_v1
            .releases
            .iter()
            .filter(|r| {
                r.matches_model(&self.selected_model)
                    && self.channel_filter.matches(&r.channel)
                    && (r.kind.eq_ignore_ascii_case("manual-nand")
                        || r.url.to_ascii_lowercase().ends_with(".zip"))
            })
            .collect();
        matching_v1.sort_by(|a, b| model::compare_releases_desc(a, b));

        let matching_ota_firmwares: Vec<_> = catalog_v2
            .firmwares
            .iter()
            .filter(|fw| {
                fw.matches_model(&self.selected_model, &catalog_v2.models)
                    && self.channel_filter.matches(&fw.channel)
            })
            .collect();

        let mut download_trigger = None;
        #[cfg(not(target_os = "android"))]
        let mut prepare_sd_trigger: Option<(PathBuf, String)> = None;

        if let Some((latest, older)) = matching_v1.split_first() {
            self.render_featured_release_card(
                ui,
                latest,
                &catalog_v1,
                true,
                &mut download_trigger,
                #[cfg(not(target_os = "android"))]
                &mut prepare_sd_trigger,
            );

            #[cfg(not(target_os = "android"))]
            self.render_sd_status_inline(ui);

            ui.add_space(8.0);

            if !older.is_empty() {
                let title = format!("{} ({})", s.older_versions_label, older.len());
                theme::drawer_header(ui, &title, &mut self.show_older_versions);
                if self.show_older_versions {
                    ui.add_space(6.0);
                    for r in older {
                        self.render_compact_release_row(ui, r, &catalog_v1, &mut download_trigger);
                        ui.add_space(4.0);
                    }
                    ui.add_space(4.0);
                } else {
                    ui.add_space(6.0);
                }
            }
        } else {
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
            ui.add_space(8.0);
        }

        let matching_modules: Vec<_> = catalog_v2
            .modules
            .iter()
            .filter(|m| {
                m.matches_model(&self.selected_model, &catalog_v2.models)
                    && self.channel_filter.matches(&m.artifact.channel)
            })
            .collect();
        let matching_cores: Vec<_> = catalog_v2
            .core_versions
            .iter()
            .filter(|c| self.channel_filter.matches(&c.artifact.channel))
            .collect();

        if !matching_cores.is_empty()
            || !matching_modules.is_empty()
            || !matching_ota_firmwares.is_empty()
        {
            theme::drawer_header(ui, s.ota_components_title, &mut self.show_v2_components);
            if self.show_v2_components {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(s.ota_components_note)
                        .color(theme::TEXT_MUTED)
                        .size(11.0),
                );
                ui.add_space(4.0);
                for fw in &matching_ota_firmwares {
                    Self::ota_component_row(
                        ui,
                        "OTA .tar",
                        theme::SKY_TINT,
                        theme::SKY,
                        &format!("{} · v{}", fw.target_label(&catalog_v2.models), fw.version),
                        &fw.channel,
                        fw.size,
                    );
                }
                for core in &matching_cores {
                    Self::ota_component_row(
                        ui,
                        "Core",
                        theme::ORANGE_TINT,
                        theme::ORANGE,
                        &format!("{} · v{}", core.id, core.version),
                        &core.artifact.channel,
                        core.artifact.size,
                    );
                }
                for module in &matching_modules {
                    Self::ota_component_row(
                        ui,
                        "Module",
                        theme::BG_CARD,
                        theme::TEXT_SECONDARY,
                        &format!("{} · v{}", module.name, module.version),
                        &module.artifact.channel,
                        module.artifact.size,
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

    fn render_featured_release_card(
        &self,
        ui: &mut egui::Ui,
        r: &ManualNandRelease,
        catalog_v1: &CatalogV1,
        is_recommended: bool,
        dl_out: &mut Option<(String, String, String, String, u64)>,
        #[cfg(not(target_os = "android"))] sd_out: &mut Option<(PathBuf, String)>,
    ) {
        let s = strings(self.lang);
        let is_selected = self.verified_catalog_id.as_deref() == Some(r.id.as_str())
            && self.form.sha256.eq_ignore_ascii_case(&r.sha256)
            && !self.form.firmware.location.is_empty();
        let active_dl = self.active_download.as_ref().filter(|d| d.id == r.id);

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
                    RichText::new(format!(
                        "{} · v{}",
                        r.model_label(&catalog_v1.models),
                        r.version
                    ))
                    .color(theme::TEXT_PRIMARY)
                    .size(14.5)
                    .strong(),
                );
                theme::channel_pill(ui, &r.channel);
                if is_recommended {
                    theme::badge_pill(ui, s.recommended, theme::ORANGE_TINT, theme::ORANGE);
                }
            });
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "{} · {}",
                    s.full_install_subtitle,
                    theme::human_size(r.size)
                ))
                .color(theme::TEXT_SECONDARY)
                .size(12.0),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!("SHA-256: {}", theme::short_sha(&r.sha256)))
                    .color(theme::TEXT_MUTED)
                    .monospace()
                    .size(11.5),
            )
            .on_hover_text(&r.sha256);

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
                        r.id.clone(),
                        format!(
                            "{} v{} ({})",
                            r.model_label(&catalog_v1.models),
                            r.version,
                            r.channel
                        ),
                        r.url.clone(),
                        r.sha256.clone(),
                        r.size,
                    ));
                }
            }
        });
    }

    fn render_compact_release_row(
        &self,
        ui: &mut egui::Ui,
        r: &ManualNandRelease,
        catalog_v1: &CatalogV1,
        dl_out: &mut Option<(String, String, String, String, u64)>,
    ) {
        let s = strings(self.lang);
        let is_selected = self.verified_catalog_id.as_deref() == Some(r.id.as_str())
            && self.form.sha256.eq_ignore_ascii_case(&r.sha256)
            && !self.form.firmware.location.is_empty();
        let active_dl = self.active_download.as_ref().filter(|d| d.id == r.id);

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
                    theme::channel_pill(ui, &r.channel);
                    ui.label(
                        RichText::new(theme::human_size(r.size))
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
                                r.id.clone(),
                                format!(
                                    "{} v{} ({})",
                                    r.model_label(&catalog_v1.models),
                                    r.version,
                                    r.channel
                                ),
                                r.url.clone(),
                                r.sha256.clone(),
                                r.size,
                            ));
                        }
                    });
                });
            });
    }
}
