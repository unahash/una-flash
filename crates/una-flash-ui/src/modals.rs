use crate::app::Flasher;
use crate::i18n::{strings, Lang};
use crate::model::{Checked, Operation};
use crate::theme;
use eframe::egui;
use egui::{Align, Layout, RichText, Vec2};

impl Flasher {
    fn details_modal(ui: &mut egui::Ui, lang: Lang, c: &Checked) {
        let s = strings(lang);
        theme::kv_row(
            ui,
            s.addr_label,
            &format!("{} · SSH {}", c.host, c.port),
            false,
        );
        theme::kv_row(ui, "MAC:", &c.mac, true);
        if let Some(fp) = &c.host_key_fingerprint {
            let mode = match c.host_key_mode.as_deref() {
                Some("tofu") => " (TOFU)",
                Some("pinned") => " (known_hosts)",
                _ => "",
            };
            theme::kv_row(ui, "SSH:", &format!("{fp}{mode}"), true);
        }
        theme::kv_row(
            ui,
            s.nand_label,
            if c.reuse {
                s.nand_reuse_modal
            } else {
                s.nand_program_modal
            },
            false,
        );
        theme::kv_row(ui, "SHA-256:", &c.digest, true);
    }

    pub(crate) fn show_update_window(&mut self, ctx: &egui::Context) {
        if !self.show_update_modal {
            return;
        }
        let Some(latest) = self.self_update.as_ref().and_then(|i| i.latest.clone()) else {
            self.show_update_modal = false;
            return;
        };
        let s = strings(self.lang);
        let mut open = true;
        let mut start_dl = false;
        #[cfg(target_os = "android")]
        let mut open_external_url = false;
        egui::Window::new(format!("{} v{}", s.update_modal_title, latest.version))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .max_width((ctx.screen_rect().width() - 32.0).clamp(280.0, 480.0))
            .show(ctx, |ui| {
                theme::surface_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        RichText::new(format!("{} v{}", s.update_modal_body, latest.version))
                            .color(theme::TEXT_PRIMARY)
                            .strong(),
                    );
                    ui.label(
                        RichText::new(format!(
                            "{}: {} · SHA-256: {}",
                            s.size_label,
                            theme::human_size(latest.size),
                            theme::short_sha(&latest.sha256)
                        ))
                        .color(theme::TEXT_MUTED)
                        .monospace()
                        .size(11.5),
                    );
                });
                if let Some((done, total)) = self.self_update_progress {
                    ui.add_space(6.0);
                    let frac = if total > 0 {
                        (done as f32 / total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    theme::thin_progress_bar(ui, Some(frac), theme::ORANGE, 5.0);
                    ui.label(
                        RichText::new(format!(
                            "{} {} / {}",
                            s.downloading,
                            theme::human_size(done),
                            theme::human_size(total)
                        ))
                        .color(theme::TEXT_SECONDARY)
                        .size(11.5),
                    );
                }
                if let Some(saved) = &self.self_update_saved {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("{}: {}", s.update_saved_prefix, saved.display()))
                            .color(theme::SUCCESS)
                            .size(12.0),
                    );
                }
                if let Some(err) = &self.self_update_error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(err).color(theme::CRIMSON).size(12.0));
                }
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let downloading = self.self_update_progress.is_some();
                    if ui
                        .add_enabled(
                            !downloading,
                            theme::primary_button_sized(s.download_update, 32.0),
                        )
                        .clicked()
                    {
                        start_dl = true;
                    }
                    #[cfg(not(target_os = "android"))]
                    ui.hyperlink_to(
                        RichText::new(s.open_link).size(12.0).color(theme::ORANGE),
                        &latest.url,
                    );
                    #[cfg(target_os = "android")]
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(s.open_link).size(12.0).color(theme::ORANGE),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        open_external_url = true;
                    }
                });
            });
        #[cfg(target_os = "android")]
        if open_external_url {
            if let Err(err) = self.mobile.open_url(&latest.url) {
                self.self_update_error = Some(format!("{err:#}"));
            }
        }
        if start_dl {
            self.start_self_update_download(latest, ctx);
        }
        if !open {
            self.show_update_modal = false;
        }
    }

    #[cfg(target_os = "android")]
    pub(crate) fn show_backups_modal(&mut self, ctx: &egui::Context) {
        if !self.show_backups {
            return;
        }
        let s = strings(self.lang);
        let mut selected = None;
        let mut open = true;
        egui::Window::new(s.backups_title)
            .collapsible(false)
            .open(&mut open)
            .show(ctx, |ui| {
                for name in &self.backups {
                    if ui.add(theme::secondary_button_sized(name, 34.0)).clicked() {
                        selected = Some(name.clone());
                    }
                }
            });
        if let Some(name) = selected {
            if let Err(e) = self.mobile.export(&name) {
                self.fail(e);
            }
            open = false;
        }
        self.show_backups = open;
    }

    pub(crate) fn show_confirm_modal(&mut self, ctx: &egui::Context) {
        if !self.confirm {
            return;
        }
        let s = strings(self.lang);
        let mut install = false;
        let mut cancel = false;
        if let Some(checked) = &self.checked {
            egui::Window::new(s.confirm_title)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .max_width((ctx.screen_rect().width() - 24.0).clamp(280.0, 500.0))
                .show(ctx, |ui| {
                    theme::surface_frame().show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(
                            RichText::new(&checked.model)
                                .color(theme::TEXT_PRIMARY)
                                .size(14.5)
                                .strong(),
                        );
                        ui.add_space(4.0);
                        Self::details_modal(ui, self.lang, checked);
                    });
                    ui.add_space(8.0);
                    theme::banner_frame(theme::ORANGE_TINT, theme::ORANGE_BORDER).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(
                            RichText::new(if checked.reuse {
                                s.confirm_reuse_q
                            } else {
                                s.confirm_program_q
                            })
                            .color(theme::TEXT_PRIMARY)
                            .strong(),
                        );
                        ui.label(
                            RichText::new(s.confirm_power_warn)
                                .color(theme::ORANGE)
                                .size(12.0),
                        );
                    });
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        install = ui
                            .add(theme::primary_button_sized(s.confirm_btn, 34.0))
                            .clicked();
                        cancel = ui
                            .add(theme::secondary_button_sized(s.cancel, 34.0))
                            .clicked();
                    });
                });
        }
        if cancel {
            self.confirm = false;
        }
        if install {
            self.start(Operation::Install, ctx);
        }
    }
}
