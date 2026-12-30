mod axe;
mod catalog;
mod device;
mod firmware;

use crate::app::Flasher;
#[cfg(not(target_os = "android"))]
use crate::desktop;
use crate::i18n::strings;
use crate::model::FileSlot;
use crate::theme;
use eframe::egui;
#[cfg(not(target_os = "android"))]
use egui::Margin;
use egui::{CornerRadius, RichText, Stroke};

impl Flasher {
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
