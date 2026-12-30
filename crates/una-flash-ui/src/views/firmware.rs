use crate::app::Flasher;
#[cfg(not(target_os = "android"))]
use crate::desktop;
use crate::i18n::strings;
use crate::model::{is_valid_sha256, FileSlot, SourceMode};
use crate::theme;
use eframe::egui;
use egui::{Align, CornerRadius, Layout, Margin, RichText, Stroke};
#[cfg(not(target_os = "android"))]
use std::path::PathBuf;

impl Flasher {
    pub(crate) fn card_firmware(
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
                self.firmware_card_header(ui);
                ui.add_space(10.0);
                let scroll_h = ui.available_height().max(80.0);
                egui::ScrollArea::vertical()
                    .id_salt("una_left_card_scroll")
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        match self.source_mode {
                            SourceMode::Catalog => self.catalog_section(ui, ctx),
                            SourceMode::Local => self.local_firmware_section(ui, ctx),
                        }
                    });
            });
        } else {
            frame.show(ui, |ui| {
                self.firmware_card_header(ui);
                ui.add_space(10.0);
                match self.source_mode {
                    SourceMode::Catalog => self.catalog_section(ui, ctx),
                    SourceMode::Local => self.local_firmware_section(ui, ctx),
                }
            });
        }
    }

    fn firmware_card_header(&mut self, ui: &mut egui::Ui) {
        let s = strings(self.lang);
        ui.horizontal(|ui| {
            theme::step_badge(ui, 1);
            ui.label(
                RichText::new(s.firmware_title)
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
                                self.source_mode == SourceMode::Local,
                                s.tab_local_zip,
                            )
                            .clicked()
                            {
                                self.source_mode = SourceMode::Local;
                            }
                            if theme::segmented_tab(
                                ui,
                                self.source_mode == SourceMode::Catalog,
                                s.tab_catalog,
                            )
                            .clicked()
                            {
                                self.source_mode = SourceMode::Catalog;
                                self.form.allow_unsigned_local = false;
                            }
                        });
                    });
            });
        });
    }

    #[cfg(not(target_os = "android"))]
    pub(super) fn render_sd_status_inline(&self, ui: &mut egui::Ui) {
        let s = strings(self.lang);
        if self.sd_busy {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(s.writing_sd)
                        .color(theme::TEXT_SECONDARY)
                        .size(11.5),
                );
            });
        } else if let Some(sd_msg) = &self.sd_status {
            ui.add_space(6.0);
            match sd_msg {
                Ok(text) => {
                    theme::banner_frame(theme::SUCCESS_TINT, theme::SUCCESS_BORDER).show(
                        ui,
                        |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(text).color(theme::SUCCESS).size(11.5),
                                )
                                .wrap(),
                            );
                        },
                    );
                }
                Err(err) => {
                    theme::banner_frame(theme::CRIMSON_TINT, theme::CRIMSON_BORDER).show(
                        ui,
                        |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(err).color(theme::CRIMSON).size(11.5),
                                )
                                .wrap(),
                            );
                        },
                    );
                }
            }
        }
    }

    fn local_firmware_section(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let s = strings(self.lang);
        let inner_w = ui.available_width();
        self.model_selector_combo(ui, ctx, inner_w);
        ui.add_space(10.0);
        self.document_row_width(ui, FileSlot::Firmware, inner_w);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(s.firmware_sha256)
                    .color(theme::TEXT_SECONDARY)
                    .size(12.0),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let sha = self.form.sha256.trim();
                if is_valid_sha256(sha) {
                    theme::badge_pill(ui, "64 hex", theme::SUCCESS_TINT, theme::SUCCESS);
                } else if !sha.is_empty() {
                    theme::badge_pill(
                        ui,
                        &format!("{}/64 hex", sha.len()),
                        theme::AMBER_TINT,
                        theme::AMBER,
                    );
                }
            });
        });
        self.input_field_width(ui, 2, s.firmware_sha256, s.sha256_hint, inner_w);
        ui.add_space(8.0);
        if ui
            .checkbox(
                &mut self.form.allow_unsigned_local,
                RichText::new(s.local_allow_unsigned)
                    .color(theme::TEXT_SECONDARY)
                    .size(11.5),
            )
            .changed()
        {
            self.invalidate();
        }
        if self.form.allow_unsigned_local {
            ui.add_space(4.0);
            theme::banner_frame(theme::AMBER_TINT, theme::AMBER).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.add(
                    egui::Label::new(
                        RichText::new(s.local_allow_unsigned_warning)
                            .color(theme::AMBER)
                            .size(11.0),
                    )
                    .wrap(),
                );
            });
        }

        #[cfg(not(target_os = "android"))]
        {
            ui.add_space(10.0);
            let can_sd = !self.sd_busy && self.has_ready_firmware();
            if ui
                .add_enabled(can_sd, theme::secondary_button_sized(s.prepare_sd, 32.0))
                .clicked()
            {
                self.sd_picker = Some((
                    PathBuf::from(&self.form.firmware.location),
                    self.form.sha256.trim().to_owned(),
                    desktop::Picker::new_for_sd(),
                ));
            }
            self.render_sd_status_inline(ui);
        }
    }
}
