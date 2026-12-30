use crate::app::{CatalogState, Flasher};
use crate::i18n::{strings, Lang};
use crate::model::{dock_status_summary, Operation};
use crate::theme;
use eframe::egui;
use egui::{Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke, Vec2};
use una_flash_core::catalog::CURRENT_VERSION;

impl Flasher {
    pub(crate) fn top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let s = strings(self.lang);
        ui.spacing_mut().interact_size.y = 28.0;
        ui.spacing_mut().button_padding = Vec2::new(10.0, 4.0);
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;

            // UNA Orange monogram pill (exact 28px height matching right-side controls)
            let mono_galley = ui.painter().layout_no_wrap(
                "UNA".to_owned(),
                egui::FontId::proportional(12.5),
                theme::ORANGE_DARK,
            );
            let mono_w = mono_galley.size().x + 18.0;
            let (mono_rect, _) =
                ui.allocate_exact_size(Vec2::new(mono_w, 28.0), egui::Sense::hover());
            if ui.is_rect_visible(mono_rect) {
                ui.painter()
                    .rect_filled(mono_rect, CornerRadius::same(7), theme::ORANGE);
                let text_pos = egui::pos2(
                    mono_rect.center().x - mono_galley.size().x * 0.5,
                    mono_rect.center().y - mono_galley.size().y * 0.5,
                );
                ui.painter()
                    .galley(text_pos, mono_galley, theme::ORANGE_DARK);
            }

            ui.label(
                RichText::new("UNA Flash")
                    .color(theme::TEXT_PRIMARY)
                    .size(16.0)
                    .strong(),
            );
            theme::badge_pill(
                ui,
                &format!("v{CURRENT_VERSION}"),
                theme::BG_CARD,
                theme::TEXT_MUTED,
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                let loading = matches!(self.catalog_state, CatalogState::Loading);
                if ui
                    .add_enabled(
                        !loading,
                        theme::compact_button_sized(s.refresh, Vec2::new(0.0, 28.0)),
                    )
                    .clicked()
                {
                    self.refresh_catalog(ctx);
                }

                // Compact 6-language selector
                egui::ComboBox::from_id_salt("una_lang_select")
                    .selected_text(self.lang.short_code())
                    .width(64.0)
                    .show_ui(ui, |ui| {
                        for lang in Lang::ALL {
                            let label = format!("{}  {}", lang.short_code(), lang.native_name());
                            ui.selectable_value(&mut self.lang, lang, label);
                        }
                    });

                if let Some(info) = &self.self_update {
                    if info.update_available {
                        if let Some(latest) = &info.latest {
                            let label =
                                format!("{} v{}", s.update_available_prefix, latest.version);
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(label)
                                            .color(theme::ORANGE)
                                            .size(11.5)
                                            .strong(),
                                    )
                                    .fill(theme::ORANGE_TINT)
                                    .stroke(Stroke::new(1.0_f32, theme::ORANGE_BORDER))
                                    .corner_radius(CornerRadius::same(255))
                                    .min_size(Vec2::new(0.0, 28.0)),
                                )
                                .clicked()
                            {
                                self.show_update_modal = true;
                            }
                        }
                    }
                }

                match &self.catalog_state {
                    CatalogState::Loading => {
                        theme::status_dot_pill(
                            ui,
                            theme::AMBER,
                            s.syncing,
                            theme::BG_CARD,
                            theme::TEXT_SECONDARY,
                        );
                    }
                    CatalogState::Ready { .. } => {
                        theme::status_dot_pill(
                            ui,
                            theme::SUCCESS,
                            "unahash.com",
                            theme::BG_CARD,
                            theme::TEXT_PRIMARY,
                        );
                    }
                    CatalogState::Offline(reason) => {
                        theme::status_dot_pill(
                            ui,
                            theme::CRIMSON,
                            s.offline,
                            theme::CRIMSON_TINT,
                            theme::CRIMSON,
                        )
                        .on_hover_text(reason);
                    }
                }
            });
        });
    }

    pub(crate) fn bottom_dock(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        dialog_open: bool,
    ) {
        let s = strings(self.lang);
        let dl_frac = self.active_download.as_ref().map(|dl| {
            if dl.total > 0 {
                (dl.downloaded as f32 / dl.total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            }
        });
        let has_firmware = self.has_ready_firmware();
        let is_checked = self.checked.is_some();

        let (dot_color, bar_color, status_text) = if let Some(dl) = &self.active_download {
            let pct = dl_frac.unwrap_or(0.0) * 100.0;
            (
                theme::ORANGE,
                theme::ORANGE,
                format!(
                    "{} {} / {} ({:.0}%)",
                    s.downloading,
                    theme::human_size(dl.downloaded),
                    theme::human_size(dl.total),
                    pct
                ),
            )
        } else {
            let text = dock_status_summary(
                self.lang,
                self.busy,
                self.error,
                self.stage_completed,
                is_checked,
                has_firmware,
                &self.status,
            )
            .to_owned();
            let dot = if self.error {
                theme::CRIMSON
            } else if self.stage_completed || is_checked {
                theme::SUCCESS
            } else if self.busy {
                theme::ORANGE
            } else if has_firmware {
                theme::SKY
            } else {
                theme::TEXT_MUTED
            };
            let bar = if self.error {
                theme::CRIMSON
            } else {
                theme::ORANGE
            };
            (dot, bar, text)
        };

        let show_bar =
            self.active_download.is_some() || self.busy || self.self_update_progress.is_some();
        let bar_fraction = if self.active_download.is_some() {
            dl_frac
        } else if let Some((done, total)) = self.self_update_progress {
            Some(if total > 0 {
                (done as f32 / total as f32).clamp(0.0, 1.0)
            } else {
                0.0
            })
        } else {
            None
        };

        ui.horizontal(|ui| {
            let right_w = 356.0_f32.min(ui.available_width() * 0.58);
            let left_w = (ui.available_width() - right_w - 12.0).max(120.0);

            ui.allocate_ui_with_layout(
                Vec2::new(left_w, 40.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 7.0;
                        theme::paint_dot(ui, dot_color, 8.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(&status_text)
                                    .color(if self.error {
                                        theme::CRIMSON
                                    } else if self.stage_completed || is_checked {
                                        theme::TEXT_PRIMARY
                                    } else {
                                        theme::TEXT_SECONDARY
                                    })
                                    .size(12.5),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&status_text);
                    });
                    if show_bar {
                        theme::thin_progress_bar(ui, bar_fraction, bar_color, 4.0);
                    }
                },
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                let can_flash = !self.busy && !dialog_open && is_checked;
                if ui
                    .add_enabled(can_flash, theme::primary_button_sized(s.flash_una_os, 36.0))
                    .clicked()
                {
                    self.confirm = true;
                }

                let can_check = !self.busy && !dialog_open;
                if ui
                    .add_enabled(can_check, theme::secondary_button_sized(s.check_asic, 36.0))
                    .clicked()
                {
                    self.start(Operation::Check, ctx);
                }

                let log_label = if self.log.is_empty() {
                    s.log_button.to_owned()
                } else {
                    format!("{} ({})", s.log_button, self.log.len())
                };
                let (log_bg, log_border, log_fg) = if self.show_log_drawer {
                    (theme::ORANGE_TINT, theme::ORANGE_BORDER, theme::ORANGE)
                } else {
                    (Color32::TRANSPARENT, theme::BORDER, theme::TEXT_SECONDARY)
                };
                if ui
                    .add(
                        egui::Button::new(RichText::new(log_label).color(log_fg).size(12.5))
                            .fill(log_bg)
                            .stroke(Stroke::new(1.0_f32, log_border))
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(0.0, 36.0)),
                    )
                    .clicked()
                {
                    self.show_log_drawer = !self.show_log_drawer;
                }
            });
        });
    }

    pub(crate) fn log_drawer(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, dialog_open: bool) {
        let s = strings(self.lang);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(s.log_title)
                    .color(theme::TEXT_PRIMARY)
                    .size(12.0)
                    .strong(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(theme::compact_button(s.close)).clicked() {
                    self.show_log_drawer = false;
                }
                if !self.log.is_empty() && ui.add(theme::compact_button(s.clear)).clicked() {
                    self.log.clear();
                }
                if ui
                    .add_enabled(
                        !self.busy && !dialog_open,
                        theme::compact_button(s.status_asic_btn),
                    )
                    .clicked()
                {
                    self.start(Operation::Status, ctx);
                }
                #[cfg(target_os = "android")]
                if !self.backups.is_empty()
                    && ui.add(theme::compact_button(s.backups_btn)).clicked()
                {
                    self.show_backups = true;
                }
            });
        });
        ui.add_space(4.0);
        egui::Frame::new()
            .fill(theme::BG_INPUT)
            .stroke(Stroke::new(1.0_f32, theme::BORDER_SUB))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .max_height(88.0)
                    .min_scrolled_height(72.0)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if self.log.is_empty() {
                            ui.label(
                                RichText::new(s.log_empty)
                                    .color(theme::TEXT_MUTED)
                                    .monospace()
                                    .size(11.0),
                            );
                        } else {
                            for (idx, line) in self.log.iter().enumerate() {
                                ui.label(
                                    RichText::new(format!("{:02} | {line}", idx + 1))
                                        .color(theme::TEXT_SECONDARY)
                                        .monospace()
                                        .size(11.0),
                                );
                            }
                        }
                    });
            });
    }
}
