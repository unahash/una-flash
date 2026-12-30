use crate::app::Flasher;
use crate::desktop;
use crate::i18n::strings;
use crate::model::{FileSlot, SourceMode};
use crate::theme;
use eframe::egui;
use egui::{CornerRadius, Margin, RichText, Stroke, Vec2};
use std::path::{Path, PathBuf};

fn picker_places_strip(
    ui: &mut egui::Ui,
    picker: &mut desktop::Picker,
    refresh_label: &str,
) -> (Option<PathBuf>, bool) {
    let mut navigate = None;
    let mut refresh = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
        for place in &picker.places {
            let active = picker.directory == place.path;
            let (fill, stroke, text_color) = if active {
                (
                    theme::ORANGE,
                    Stroke::new(1.0_f32, theme::ORANGE),
                    theme::ORANGE_DARK,
                )
            } else if place.external {
                (
                    theme::ORANGE_TINT,
                    Stroke::new(1.0_f32, theme::ORANGE_BORDER),
                    theme::ORANGE,
                )
            } else {
                (
                    theme::BG_SECONDARY_BTN,
                    Stroke::new(1.0_f32, theme::BORDER),
                    theme::TEXT_BTN_SECONDARY,
                )
            };
            let mut rt = RichText::new(&place.label).color(text_color).size(11.5);
            if active || place.external {
                rt = rt.strong();
            }
            let btn = egui::Button::new(rt)
                .fill(fill)
                .stroke(stroke)
                .corner_radius(CornerRadius::same(255))
                .min_size(Vec2::new(0.0, 24.0));
            if ui
                .add(btn)
                .on_hover_text(place.path.to_string_lossy())
                .clicked()
            {
                navigate = Some(place.path.clone());
            }
        }
        if ui
            .add(
                egui::Button::new(
                    RichText::new(refresh_label)
                        .color(theme::TEXT_SECONDARY)
                        .size(11.5),
                )
                .fill(theme::BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, theme::BORDER))
                .corner_radius(CornerRadius::same(255))
                .min_size(Vec2::new(0.0, 24.0)),
            )
            .clicked()
        {
            refresh = true;
        }
    });
    (navigate, refresh)
}

fn picker_nav_bar(
    ui: &mut egui::Ui,
    picker: &mut desktop::Picker,
    up_label: &str,
    go_label: &str,
) -> (Option<PathBuf>, bool) {
    let mut navigate = None;
    let mut submitted = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if ui
            .add_enabled(
                picker.directory.parent().is_some(),
                theme::compact_button_sized(up_label, Vec2::new(0.0, 28.0)),
            )
            .clicked()
        {
            navigate = picker.directory.parent().map(Path::to_path_buf);
        }
        let go_galley = ui.painter().layout_no_wrap(
            go_label.to_owned(),
            egui::FontId::proportional(12.0),
            theme::TEXT_BTN_SECONDARY,
        );
        let go_w = (go_galley.size().x + 20.0).max(52.0);
        let edit_w = (ui.available_width() - go_w - 6.0).max(80.0);
        let line = ui.add_sized(
            Vec2::new(edit_w, 28.0),
            egui::TextEdit::singleline(&mut picker.location).margin(Margin::symmetric(8, 5)),
        );
        if line.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            submitted = true;
        }
        if ui
            .add_sized(
                Vec2::new(go_w, 28.0),
                theme::compact_button_sized(go_label, Vec2::new(go_w, 28.0)),
            )
            .clicked()
        {
            submitted = true;
        }
    });
    (navigate, submitted)
}

fn picker_entry_row(
    ui: &mut egui::Ui,
    is_dir: bool,
    name: &str,
    size: Option<u64>,
) -> egui::Response {
    let desired = Vec2::new(ui.available_width(), 30.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(6), theme::BG_SURFACE_HOVER);
        }
        let mut inner = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(Vec2::new(8.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        inner.spacing_mut().item_spacing.x = 8.0;
        if is_dir {
            theme::paint_folder(&mut inner, theme::ORANGE, 14.0);
        } else {
            theme::paint_file_icon(&mut inner, theme::TEXT_SECONDARY, 14.0);
        }
        let text_color = if is_dir {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_BTN_SECONDARY
        };
        let size_text = size.map(theme::human_size);
        let reserve = if size_text.is_some() { 76.0 } else { 0.0 };
        let name_max = (inner.available_width() - reserve).max(40.0);
        inner.add_sized(
            Vec2::new(name_max, 24.0),
            egui::Label::new(RichText::new(name).color(text_color).size(12.5))
                .selectable(false)
                .truncate(),
        );
        if let Some(sz) = size_text {
            inner.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(sz)
                            .color(theme::TEXT_MUTED)
                            .size(11.5)
                            .monospace(),
                    )
                    .selectable(false),
                );
            });
        }
    }
    resp
}

impl Flasher {
    pub(crate) fn show_picker(&mut self, ctx: &egui::Context) {
        let Some((slot, picker)) = self.picker.as_mut() else {
            return;
        };
        let s = strings(self.lang);
        let selected_slot = *slot;
        let mut open = true;
        let mut selected = None;
        let mut navigate = None;
        let mut cancel = false;
        let mut refresh = false;
        let modal_size =
            (ctx.screen_rect().size() - Vec2::splat(36.0)).min(Vec2::new(560.0, 440.0));
        egui::Window::new(slot.label_for(self.lang))
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .fixed_size(modal_size)
            .constrain(true)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(s.picker_path_label)
                        .color(theme::TEXT_SECONDARY)
                        .size(12.0),
                );
                ui.add_space(6.0);
                let (place_nav, do_refresh) =
                    picker_places_strip(ui, picker, s.picker_drives_refresh);
                if place_nav.is_some() {
                    navigate = place_nav;
                }
                refresh |= do_refresh;

                ui.add_space(6.0);
                let (up_nav, submit_path) = picker_nav_bar(ui, picker, s.picker_up, s.picker_go);
                if up_nav.is_some() {
                    navigate = up_nav;
                }

                if !picker.error.is_empty() {
                    ui.add_space(4.0);
                    ui.colored_label(theme::CRIMSON, &picker.error);
                }
                ui.add_space(6.0);

                let list_h = (ui.available_height() - 48.0).max(120.0);
                theme::surface_frame()
                    .inner_margin(Margin::symmetric(6, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_height(list_h);
                        if picker.entries.is_empty() {
                            if picker.error.is_empty() {
                                ui.centered_and_justified(|ui| {
                                    ui.label(
                                        RichText::new(s.picker_empty_dir)
                                            .color(theme::TEXT_MUTED)
                                            .size(12.5),
                                    );
                                });
                            }
                        } else {
                            egui::ScrollArea::vertical()
                                .max_height(list_h)
                                .auto_shrink([false, false])
                                .show_rows(ui, 30.0, picker.entries.len(), |ui, rows| {
                                    for i in rows {
                                        let (path, dir, size) = &picker.entries[i];
                                        let name =
                                            path.file_name().unwrap_or_default().to_string_lossy();
                                        if picker_entry_row(ui, *dir, &name, *size).clicked() {
                                            if *dir {
                                                navigate = Some(path.clone());
                                            } else {
                                                selected = Some(path.clone());
                                            }
                                        }
                                    }
                                });
                        }
                    });

                ui.add_space(8.0);
                let mut open_clicked = false;
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut picker.show_hidden,
                            RichText::new(s.picker_hidden)
                                .color(theme::TEXT_SECONDARY)
                                .size(12.0),
                        )
                        .changed()
                    {
                        navigate = Some(picker.directory.clone());
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ui
                            .add(theme::primary_button_sized(s.picker_open, 30.0))
                            .clicked()
                        {
                            open_clicked = true;
                        }
                        if ui
                            .add(theme::compact_button_sized(s.cancel, Vec2::new(0.0, 30.0)))
                            .clicked()
                        {
                            cancel = true;
                        }
                    });
                });

                if submit_path || open_clicked {
                    let path = picker.directory.join(picker.location.trim());
                    if path.is_file() {
                        selected = Some(path);
                    } else if path.is_dir() {
                        navigate = Some(path);
                    } else {
                        picker.error = s.picker_not_found.into();
                    }
                }
            });
        if refresh {
            picker.refresh_places();
        } else if let Some(path) = navigate {
            picker.open(path);
        }
        if let Some(path) = selected {
            let doc = self.form.file_mut(selected_slot);
            doc.location = path.to_string_lossy().into_owned();
            doc.label = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if selected_slot == FileSlot::Firmware {
                self.verified_catalog_id = None;
            }
            if selected_slot == FileSlot::Identity {
                let pass =
                    (!self.form.passphrase.is_empty()).then_some(self.form.passphrase.as_str());
                self.generated_ssh_key = una_flash_core::ssh::inspect_ssh_public_key(&path, pass)
                    .ok()
                    .map(|(public_key_openssh, fingerprint_sha256)| {
                        let mut pub_name = path
                            .file_name()
                            .map(|n| n.to_os_string())
                            .unwrap_or_default();
                        pub_name.push(".pub");
                        una_flash_core::ssh::GeneratedSshKey {
                            public_key_path: path.with_file_name(pub_name),
                            private_key_path: path.clone(),
                            public_key_openssh,
                            fingerprint_sha256,
                        }
                    });
                self.copied_pubkey_at = None;
            }
            self.invalidate();
            open = false;
        }
        if !open || cancel {
            self.picker = None;
        }
    }

    pub(crate) fn show_axe_picker(&mut self, ctx: &egui::Context) {
        let Some((slot, picker)) = self.axe_picker.as_mut() else {
            return;
        };
        let s = strings(self.lang);
        let selected_slot = *slot;
        let mut open = true;
        let mut selected = None;
        let mut navigate = None;
        let mut cancel = false;
        let mut refresh = false;
        let modal_size =
            (ctx.screen_rect().size() - Vec2::splat(36.0)).min(Vec2::new(560.0, 440.0));
        egui::Window::new(slot.label_for(self.lang))
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .fixed_size(modal_size)
            .constrain(true)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(s.picker_path_label)
                        .color(theme::TEXT_SECONDARY)
                        .size(12.0),
                );
                ui.add_space(6.0);
                let (place_nav, do_refresh) =
                    picker_places_strip(ui, picker, s.picker_drives_refresh);
                if place_nav.is_some() {
                    navigate = place_nav;
                }
                refresh |= do_refresh;

                ui.add_space(6.0);
                let (up_nav, submit_path) = picker_nav_bar(ui, picker, s.picker_up, s.picker_go);
                if up_nav.is_some() {
                    navigate = up_nav;
                }

                if !picker.error.is_empty() {
                    ui.add_space(4.0);
                    ui.colored_label(theme::CRIMSON, &picker.error);
                }
                ui.add_space(6.0);

                let list_h = (ui.available_height() - 48.0).max(120.0);
                theme::surface_frame()
                    .inner_margin(Margin::symmetric(6, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_height(list_h);
                        if picker.entries.is_empty() {
                            if picker.error.is_empty() {
                                ui.centered_and_justified(|ui| {
                                    ui.label(
                                        RichText::new(s.picker_empty_dir)
                                            .color(theme::TEXT_MUTED)
                                            .size(12.5),
                                    );
                                });
                            }
                        } else {
                            egui::ScrollArea::vertical()
                                .max_height(list_h)
                                .auto_shrink([false, false])
                                .show_rows(ui, 30.0, picker.entries.len(), |ui, rows| {
                                    for i in rows {
                                        let (path, dir, size) = &picker.entries[i];
                                        let name =
                                            path.file_name().unwrap_or_default().to_string_lossy();
                                        if picker_entry_row(ui, *dir, &name, *size).clicked() {
                                            if *dir {
                                                navigate = Some(path.clone());
                                            } else {
                                                selected = Some(path.clone());
                                            }
                                        }
                                    }
                                });
                        }
                    });

                ui.add_space(8.0);
                let mut open_clicked = false;
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut picker.show_hidden,
                            RichText::new(s.picker_hidden)
                                .color(theme::TEXT_SECONDARY)
                                .size(12.0),
                        )
                        .changed()
                    {
                        navigate = Some(picker.directory.clone());
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ui
                            .add(theme::primary_button_sized(s.picker_open, 30.0))
                            .clicked()
                        {
                            open_clicked = true;
                        }
                        if ui
                            .add(theme::compact_button_sized(s.cancel, Vec2::new(0.0, 30.0)))
                            .clicked()
                        {
                            cancel = true;
                        }
                    });
                });

                if submit_path || open_clicked {
                    let path = picker.directory.join(picker.location.trim());
                    if path.is_file() {
                        selected = Some(path);
                    } else if path.is_dir() {
                        navigate = Some(path);
                    } else {
                        picker.error = s.picker_not_found.into();
                    }
                }
            });
        if refresh {
            picker.refresh_places();
        } else if let Some(path) = navigate {
            picker.open(path);
        }
        if let Some(path) = selected {
            let doc = crate::model::Document {
                location: path.to_string_lossy().into_owned(),
                label: path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            };
            self.axe.selected_release_id = None;
            self.axe.set_file(selected_slot, doc, None);
            open = false;
        }
        if !open || cancel {
            self.axe_picker = None;
        }
    }

    pub(crate) fn show_sd_picker(&mut self, ctx: &egui::Context) {
        let Some((firmware, sha256, picker)) = self.sd_picker.as_mut() else {
            return;
        };
        let s = strings(self.lang);
        let fw_path = firmware.clone();
        let fw_sha = sha256.clone();
        let mut open = true;
        let mut chosen_dir: Option<(PathBuf, bool)> = None;
        let mut navigate = None;
        let mut cancel = false;
        let mut refresh = false;
        let modal_size =
            (ctx.screen_rect().size() - Vec2::splat(36.0)).min(Vec2::new(560.0, 440.0));
        egui::Window::new(s.sd_picker_title)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .fixed_size(modal_size)
            .constrain(true)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(s.sd_picker_hint)
                        .color(theme::TEXT_SECONDARY)
                        .size(12.0),
                );
                ui.add_space(6.0);
                let (place_nav, do_refresh) =
                    picker_places_strip(ui, picker, s.picker_drives_refresh);
                if place_nav.is_some() {
                    navigate = place_nav;
                }
                refresh |= do_refresh;

                ui.add_space(6.0);
                let (up_nav, go_clicked) = picker_nav_bar(ui, picker, s.picker_up, s.picker_go);
                if up_nav.is_some() {
                    navigate = up_nav;
                }
                if go_clicked {
                    let path = PathBuf::from(picker.location.trim());
                    if path.is_dir() {
                        navigate = Some(path);
                    } else {
                        picker.error = s.sd_picker_dir_not_found.into();
                    }
                }

                if !picker.error.is_empty() {
                    ui.add_space(4.0);
                    ui.colored_label(theme::CRIMSON, &picker.error);
                }
                ui.add_space(6.0);

                let dirs: Vec<_> = picker
                    .entries
                    .iter()
                    .filter(|(_, dir, _)| *dir)
                    .map(|(path, _, _)| path.clone())
                    .collect();
                let list_h = (ui.available_height() - 48.0).max(120.0);
                theme::surface_frame()
                    .inner_margin(Margin::symmetric(6, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.set_height(list_h);
                        if dirs.is_empty() {
                            if picker.error.is_empty() {
                                let empty_msg = if picker.directory.as_os_str().is_empty() {
                                    s.sd_picker_no_removable
                                } else {
                                    s.sd_picker_empty_ready
                                };
                                ui.centered_and_justified(|ui| {
                                    ui.label(
                                        RichText::new(empty_msg)
                                            .color(theme::TEXT_MUTED)
                                            .size(12.5),
                                    );
                                });
                            }
                        } else {
                            egui::ScrollArea::vertical()
                                .max_height(list_h)
                                .auto_shrink([false, false])
                                .show_rows(ui, 30.0, dirs.len(), |ui, rows| {
                                    for i in rows {
                                        let path = &dirs[i];
                                        let name =
                                            path.file_name().unwrap_or_default().to_string_lossy();
                                        if picker_entry_row(ui, true, &name, None).clicked() {
                                            navigate = Some(path.clone());
                                        }
                                    }
                                });
                        }
                    });

                ui.add_space(6.0);
                ui.checkbox(
                    &mut picker.allow_non_empty,
                    RichText::new(s.sd_picker_allow_non_empty)
                        .color(theme::TEXT_SECONDARY)
                        .size(11.5),
                );

                ui.add_space(6.0);
                let mut write_clicked = false;
                let trimmed_loc = picker.location.trim();
                let can_write = !trimmed_loc.is_empty() && Path::new(trimmed_loc).is_dir();
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(
                            &mut picker.show_hidden,
                            RichText::new(s.picker_hidden)
                                .color(theme::TEXT_SECONDARY)
                                .size(12.0),
                        )
                        .changed()
                        && !picker.directory.as_os_str().is_empty()
                    {
                        navigate = Some(picker.directory.clone());
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ui
                            .add_enabled(
                                can_write,
                                theme::primary_button_sized(s.sd_picker_write, 30.0),
                            )
                            .clicked()
                        {
                            write_clicked = true;
                        }
                        if ui
                            .add(theme::compact_button_sized(s.cancel, Vec2::new(0.0, 30.0)))
                            .clicked()
                        {
                            cancel = true;
                        }
                    });
                });
                if write_clicked {
                    let path = PathBuf::from(picker.location.trim());
                    if path.is_dir() {
                        chosen_dir = Some((path, picker.allow_non_empty));
                    } else {
                        picker.error = s.sd_picker_dir_not_found.into();
                    }
                }
            });
        if refresh {
            picker.refresh_places();
        } else if let Some(path) = navigate {
            picker.open(path);
        }
        if let Some((dest, allow_non_empty)) = chosen_dir {
            let allow_unsigned_local =
                self.source_mode == SourceMode::Local && self.form.allow_unsigned_local;
            self.sd_picker = None;
            self.start_prepare_sd(
                fw_path,
                fw_sha,
                dest,
                allow_non_empty,
                allow_unsigned_local,
                ctx,
            );
            return;
        }
        if !open || cancel {
            self.sd_picker = None;
        }
    }
}
