use crate::app::Flasher;
use crate::i18n::{strings, Lang};
use crate::model::{Checked, FileSlot};
use crate::theme;
use eframe::egui;
use egui::{Align, Layout, RichText};
#[cfg(not(target_os = "android"))]
use egui::{Margin, Vec2};

impl Flasher {
    pub(crate) fn card_device(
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
                self.device_card_header(ui);
                ui.add_space(10.0);
                let scroll_h = ui.available_height().max(80.0);
                egui::ScrollArea::vertical()
                    .id_salt("una_right_card_scroll")
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let inner_w = ui.available_width();
                        self.device_card_body(ui, ctx, inner_w);
                    });
            });
        } else {
            frame.show(ui, |ui| {
                self.device_card_header(ui);
                ui.add_space(10.0);
                let inner_w = ui.available_width();
                self.device_card_body(ui, ctx, inner_w);
            });
        }
    }

    fn device_card_header(&self, ui: &mut egui::Ui) {
        let s = strings(self.lang);
        ui.horizontal(|ui| {
            theme::step_badge(ui, 2);
            ui.label(
                RichText::new(s.device_title)
                    .color(theme::TEXT_PRIMARY)
                    .size(15.0)
                    .strong(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new("SSH")
                        .color(theme::TEXT_MUTED)
                        .size(11.5)
                        .strong(),
                );
            });
        });
    }

    fn device_card_body(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, inner_w: f32) {
        let s = strings(self.lang);
        let gap = 10.0;

        // Row 1: IP/host + Port (exact widths summing to inner_w)
        let port_w = 92.0;
        let host_w = (inner_w - port_w - gap).max(120.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.set_width(host_w);
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.label(
                    RichText::new(s.host_label)
                        .color(theme::TEXT_SECONDARY)
                        .size(12.0),
                );
                self.input_field_width(ui, 0, s.host_label, "192.168.1.50", host_w);
            });
            ui.vertical(|ui| {
                ui.set_width(port_w);
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.label(
                    RichText::new(s.port_label)
                        .color(theme::TEXT_SECONDARY)
                        .size(12.0),
                );
                self.input_field_width(ui, 1, s.port_label, "22", port_w);
            });
        });

        ui.add_space(8.0);

        // Row 2: Login + Password + Show/Hide toggle (exact widths summing to inner_w)
        let user_w = (inner_w * 0.30).clamp(96.0, 160.0);
        #[cfg(not(target_os = "android"))]
        let toggle_w = 92.0;
        #[cfg(not(target_os = "android"))]
        let pass_w = (inner_w - user_w - toggle_w - 2.0 * gap).max(100.0);
        #[cfg(target_os = "android")]
        let pass_w = (inner_w - user_w - gap).max(100.0);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.set_width(user_w);
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.label(
                    RichText::new(s.login_label)
                        .color(theme::TEXT_SECONDARY)
                        .size(12.0),
                );
                self.input_field_width(ui, 4, s.login_label, "root", user_w);
            });
            #[cfg(not(target_os = "android"))]
            {
                let pass_group_w = pass_w + gap + toggle_w;
                ui.vertical(|ui| {
                    ui.set_width(pass_group_w);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(
                        RichText::new(s.password_label)
                            .color(theme::TEXT_SECONDARY)
                            .size(12.0),
                    );
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        let edit = egui::TextEdit::singleline(&mut *self.form.password)
                            .hint_text("root")
                            .password(!self.show_password)
                            .desired_width(pass_w)
                            .margin(Margin::symmetric(9, 6));
                        if ui.add_sized([pass_w, 30.0], edit).changed() {
                            self.invalidate();
                        }
                        let btn_label = if self.show_password { s.hide } else { s.show };
                        if ui
                            .add_sized(
                                [toggle_w, 30.0],
                                theme::compact_button_sized(btn_label, Vec2::new(toggle_w, 30.0)),
                            )
                            .clicked()
                        {
                            self.show_password = !self.show_password;
                        }
                    });
                });
            }
            #[cfg(target_os = "android")]
            {
                ui.vertical(|ui| {
                    ui.set_width(pass_w);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(
                        RichText::new(s.password_label)
                            .color(theme::TEXT_SECONDARY)
                            .size(12.0),
                    );
                    self.input_field_width(ui, 5, s.password_label, "root", pass_w);
                });
            }
        });

        ui.add_space(10.0);

        // Collapsible advanced SSH key & known_hosts (normal vertical flow — zero clipping!)
        theme::drawer_header(ui, s.ssh_advanced, &mut self.show_ssh_advanced);
        if self.show_ssh_advanced {
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    RichText::new(s.ssh_advanced_hint)
                        .color(theme::TEXT_MUTED)
                        .size(11.5),
                )
                .wrap(),
            );
            ui.add_space(6.0);
            let half_w = ((inner_w - gap) / 2.0).max(100.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.vertical(|ui| {
                    ui.set_width(half_w);
                    self.document_row_width(ui, FileSlot::Identity, half_w);
                });
                ui.vertical(|ui| {
                    ui.set_width(half_w);
                    self.document_row_width(ui, FileSlot::HostKeys, half_w);
                });
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let has_key = self.generated_ssh_key.is_some();
                let btn_label = if has_key {
                    s.regenerate_ssh_key
                } else {
                    s.generate_ssh_key
                };
                if ui.add(theme::compact_button(btn_label)).clicked() {
                    self.generate_or_load_ssh_key(has_key);
                }
            });
            if let Some(key) = self.generated_ssh_key.clone() {
                ui.add_space(6.0);
                let now = ctx.input(|i| i.time);
                let just_copied = if let Some(t) = self.copied_pubkey_at {
                    if now - t < 2.0 {
                        true
                    } else {
                        self.copied_pubkey_at = None;
                        false
                    }
                } else {
                    false
                };
                theme::surface_frame().show(ui, |ui| {
                    ui.set_width((inner_w - 26.0).max(100.0));
                    ui.horizontal(|ui| {
                        theme::paint_dot(ui, theme::SUCCESS, 7.0);
                        ui.label(
                            RichText::new(s.ssh_key_ready)
                                .color(theme::SUCCESS)
                                .size(12.0)
                                .strong(),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let copy_label = if just_copied {
                                s.public_key_copied
                            } else {
                                s.copy_public_key
                            };
                            if ui.add(theme::compact_button(copy_label)).clicked() {
                                ctx.copy_text(key.public_key_openssh.clone());
                                self.copied_pubkey_at = Some(now);
                            }
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&key.fingerprint_sha256)
                            .color(theme::TEXT_SECONDARY)
                            .monospace()
                            .size(11.0),
                    );
                    ui.add_space(4.0);
                    let mut pub_preview = key.public_key_openssh.as_str();
                    ui.add_sized(
                        [ui.available_width().max(80.0), 28.0],
                        egui::TextEdit::singleline(&mut pub_preview)
                            .font(egui::TextStyle::Monospace),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(s.ssh_key_hint_install)
                                .color(theme::TEXT_MUTED)
                                .size(11.0),
                        )
                        .wrap(),
                    );
                });
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new(s.key_passphrase_label)
                    .color(theme::TEXT_SECONDARY)
                    .size(12.0),
            );
            self.input_field_width(
                ui,
                3,
                s.key_passphrase_label,
                s.key_passphrase_hint,
                inner_w,
            );
            ui.add_space(6.0);
        }

        ui.add_space(10.0);

        // Live Device Readiness Box (aligned strictly to inner_w)
        self.readiness_box(ui, ctx, inner_w);
    }

    fn readiness_box(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, inner_w: f32) {
        let s = strings(self.lang);
        let avail_h = ui.available_height().max(96.0);
        if self.error && !self.status.is_empty() {
            let err_text = self.status.clone();
            let now = ctx.input(|i| i.time);
            let just_copied = self.copied_error_at.is_some_and(|t| now - t < 2.0);
            theme::banner_frame(theme::CRIMSON_TINT, theme::CRIMSON_BORDER).show(ui, |ui| {
                ui.set_width((inner_w - 26.0).max(100.0));
                ui.horizontal(|ui| {
                    theme::paint_dot(ui, theme::CRIMSON, 7.0);
                    ui.label(
                        RichText::new(s.error_title)
                            .color(theme::CRIMSON)
                            .size(12.5)
                            .strong(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let lbl = if just_copied { s.copied } else { s.copy_error };
                        if ui.add(theme::compact_button(lbl)).clicked() {
                            ctx.copy_text(err_text.clone());
                            self.copied_error_at = Some(now);
                        }
                    });
                });
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(&err_text)
                            .color(theme::TEXT_PRIMARY)
                            .size(12.0),
                    )
                    .wrap(),
                );
            });
        } else if let Some(checked) = &self.checked {
            theme::success_frame().show(ui, |ui| {
                ui.set_width((inner_w - 27.0).max(100.0));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    theme::paint_check(ui, theme::SUCCESS, 13.0);
                    ui.label(
                        RichText::new(&checked.model)
                            .color(theme::TEXT_PRIMARY)
                            .size(13.5)
                            .strong(),
                    );
                    theme::badge_pill(
                        ui,
                        checked.mode_label(self.lang),
                        theme::BG_CARD,
                        theme::TEXT_SECONDARY,
                    );
                });
                ui.add_space(6.0);
                Self::details_compact(ui, self.lang, checked);
            });
        } else if self.stage_completed {
            theme::success_frame().show(ui, |ui| {
                ui.set_width((inner_w - 27.0).max(100.0));
                ui.horizontal(|ui| {
                    theme::paint_check(ui, theme::SUCCESS, 14.0);
                    ui.label(
                        RichText::new(s.flash_done_title)
                            .color(theme::SUCCESS)
                            .size(13.5)
                            .strong(),
                    );
                });
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(&self.status)
                            .color(theme::TEXT_PRIMARY)
                            .size(12.0),
                    )
                    .wrap(),
                );
                if self.reboot_available {
                    ui.add_space(10.0);
                    let mut trigger_reboot = false;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if self.reboot_busy {
                            ui.spinner();
                            ui.add_enabled(
                                false,
                                theme::primary_button_sized(s.rebooting_asic, 30.0),
                            );
                        } else if self.reboot_sent {
                            ui.add_enabled(false, theme::compact_button(s.reboot_sent_btn));
                        } else if ui
                            .add(theme::primary_button_sized(s.reboot_asic, 30.0))
                            .clicked()
                        {
                            trigger_reboot = true;
                        }
                    });
                    if let Some(ref err) = self.reboot_error {
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(RichText::new(err).color(theme::CRIMSON).size(11.5))
                                .wrap(),
                        );
                    }
                    if trigger_reboot {
                        self.start_reboot(ctx);
                    }
                }
            });
        } else if self.busy {
            theme::surface_frame().show(ui, |ui| {
                ui.set_width((inner_w - 26.0).max(100.0));
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add(
                        egui::Label::new(
                            RichText::new(&self.status)
                                .color(theme::TEXT_PRIMARY)
                                .size(12.5)
                                .strong(),
                        )
                        .wrap(),
                    );
                });
                ui.add_space(8.0);
                theme::stage_stepper(
                    ui,
                    &s.stages,
                    self.active_stage,
                    self.stage_completed,
                    self.error,
                );
            });
        } else {
            theme::surface_frame().show(ui, |ui| {
                ui.set_width((inner_w - 26.0).max(100.0));
                ui.set_min_height((avail_h - 24.0).max(80.0));
                ui.label(
                    RichText::new(s.guide_title)
                        .color(theme::TEXT_PRIMARY)
                        .size(12.5)
                        .strong(),
                );
                ui.add_space(6.0);
                for line in [s.guide_step_1, s.guide_step_2, s.guide_step_3] {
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

    fn details_compact(ui: &mut egui::Ui, lang: Lang, c: &Checked) {
        let s = strings(lang);
        theme::kv_row(ui, "MAC:", &c.mac, true);
        if let Some(fp) = &c.host_key_fingerprint {
            let mode = match c.host_key_mode.as_deref() {
                Some("tofu") => " (TOFU)",
                Some("pinned") => " (known_hosts)",
                _ => "",
            };
            theme::kv_row(
                ui,
                "SSH:",
                &format!("{}{mode}", theme::short_fingerprint(fp)),
                true,
            );
        }
        theme::kv_row(
            ui,
            s.nand_label,
            if c.reuse {
                s.nand_reuse_short
            } else {
                s.nand_program_short
            },
            false,
        );
    }
}
