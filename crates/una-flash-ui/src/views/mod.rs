mod axe;
mod catalog;
mod device;
mod firmware;

use crate::app::Flasher;
#[cfg(not(target_os = "android"))]
use crate::desktop;
use crate::i18n::strings;
use crate::model::{is_axe_model, ChannelFilter, FileSlot, SourceMode, TargetFamily};
use crate::theme;
use eframe::egui;
#[cfg(not(target_os = "android"))]
use egui::Margin;
use egui::{Align, CornerRadius, Layout, RichText, Stroke, Vec2};

impl Flasher {
    pub(super) fn model_filter_row(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let s = strings(self.lang);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let combo_w = (ui.available_width() - 180.0).clamp(130.0, 220.0);
            self.model_selector_combo(ui, ctx, combo_w);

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
    }

    pub(super) fn model_selector_combo(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        combo_w: f32,
    ) {
        let s = strings(self.lang);
        let models = self.all_models();
        let selected_label = models
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(&self.selected_model))
            .map(|m| m.name.clone())
            .unwrap_or_else(|| self.selected_model.clone());
        let prev_model = self.selected_model.clone();

        egui::ComboBox::from_id_salt("una_model_select")
            .selected_text(selected_label)
            .width(combo_w)
            .show_ui(ui, |ui| {
                let antminer: Vec<_> = models
                    .iter()
                    .filter(|m| !is_axe_model(&m.id, &models))
                    .collect();
                let axe: Vec<_> = models
                    .iter()
                    .filter(|m| is_axe_model(&m.id, &models))
                    .collect();

                let has_antminer = !antminer.is_empty();
                let has_axe = !axe.is_empty();

                if has_antminer {
                    ui.label(
                        RichText::new(s.group_antminer_ssh)
                            .color(theme::TEXT_MUTED)
                            .size(11.0)
                            .strong(),
                    );
                    let mut seen_families: Vec<String> = Vec::new();
                    for model in &antminer {
                        if !seen_families
                            .iter()
                            .any(|f| f.eq_ignore_ascii_case(&model.family_id))
                        {
                            seen_families.push(model.family_id.clone());
                        }
                    }
                    for family in &seen_families {
                        let family_models: Vec<_> = antminer
                            .iter()
                            .copied()
                            .filter(|m| m.family_id.eq_ignore_ascii_case(family))
                            .collect();
                        if let Some(first) = family_models.first() {
                            if !first.channels.is_empty() {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    ui.label(
                                        RichText::new(family.to_ascii_uppercase())
                                            .color(theme::TEXT_MUTED)
                                            .size(10.5)
                                            .strong(),
                                    );
                                    if let Some(ver) = first.channels.get("stable") {
                                        theme::badge_pill(
                                            ui,
                                            &format!("v{ver}"),
                                            theme::SUCCESS_TINT,
                                            theme::SUCCESS,
                                        );
                                    }
                                    if let Some(ver) = first.channels.get("rc") {
                                        theme::badge_pill(
                                            ui,
                                            &format!("rc {ver}"),
                                            theme::AMBER_TINT,
                                            theme::AMBER,
                                        );
                                    }
                                });
                            }
                        }
                        for model in family_models {
                            ui.selectable_value(
                                &mut self.selected_model,
                                model.id.clone(),
                                &model.name,
                            );
                        }
                    }
                }

                if has_antminer && has_axe {
                    ui.separator();
                }

                if has_axe {
                    ui.label(
                        RichText::new(s.group_axe_com_wifi)
                            .color(theme::TEXT_MUTED)
                            .size(11.0)
                            .strong(),
                    );
                    for model in axe {
                        ui.selectable_value(
                            &mut self.selected_model,
                            model.id.clone(),
                            &model.name,
                        );
                    }
                }
            });

        if self.selected_model != prev_model {
            let next_family = if is_axe_model(&self.selected_model, &models) {
                TargetFamily::UnaAxe
            } else {
                TargetFamily::AntminerZ15
            };
            if next_family != self.target_family {
                self.target_family = next_family;
                match next_family {
                    TargetFamily::UnaAxe => {
                        self.axe.source_mode = self.source_mode;
                        #[cfg(not(target_os = "android"))]
                        if self.axe_ports.is_empty() {
                            self.refresh_axe_ports(ctx);
                        }
                    }
                    TargetFamily::AntminerZ15 => {
                        self.source_mode = self.axe.source_mode;
                        if self.source_mode == SourceMode::Catalog {
                            self.form.allow_unsigned_local = false;
                        }
                    }
                }
            }
            self.ensure_active_catalog_loaded(ctx);
        }
    }

    pub(super) fn input_field_width(
        &mut self,
        ui: &mut egui::Ui,
        id: i32,
        _label: &str,
        hint: &str,
        width: f32,
    ) {
        let value: &mut String = match id {
            0 => &mut self.form.host,
            1 => &mut self.form.port,
            2 => &mut self.form.sha256,
            4 => &mut self.form.username,
            5 => &mut self.form.password,
            _ => &mut self.form.passphrase,
        };
        #[cfg(not(target_os = "android"))]
        {
            let mut edit = egui::TextEdit::singleline(value)
                .hint_text(hint)
                .password(id == 3 || id == 5)
                .desired_width(width)
                .margin(Margin::symmetric(9, 6));
            if id == 2 {
                edit = edit.font(egui::TextStyle::Monospace);
            }
            if ui.add_sized([width, 30.0], edit).changed() {
                if id == 2 {
                    self.verified_catalog_id = None;
                }
                self.invalidate();
            }
        }
        #[cfg(target_os = "android")]
        {
            let display = if value.is_empty() {
                hint
            } else if id == 3 || id == 5 {
                "••••••••"
            } else {
                value.as_str()
            };
            if ui
                .add_sized([width, 30.0], egui::Button::new(display).truncate())
                .clicked()
            {
                if let Err(e) = self.mobile.edit(id, _label, value) {
                    self.fail(e);
                }
            }
        }
    }

    pub(super) fn document_row_width(&mut self, ui: &mut egui::Ui, slot: FileSlot, width: f32) {
        let s = strings(self.lang);
        ui.label(
            RichText::new(slot.label_for(self.lang))
                .color(theme::TEXT_SECONDARY)
                .size(11.5),
        );
        let file = self.form.file(slot);
        let has_file = !file.label.is_empty();
        let display = if has_file {
            file.label.as_str()
        } else {
            s.choose_file
        };
        let btn_text = if has_file {
            RichText::new(display).color(theme::TEXT_PRIMARY).size(12.0)
        } else {
            RichText::new(display).color(theme::TEXT_MUTED).size(12.0)
        };
        let border = if has_file {
            theme::ORANGE_BORDER
        } else {
            theme::BORDER_STRONG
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
                self.picker = Some((slot, desktop::Picker::new_for_slot(&file.location, slot)));
            }
            #[cfg(target_os = "android")]
            if let Err(e) = self.mobile.pick(slot) {
                self.fail(e);
            }
        }
    }
}
