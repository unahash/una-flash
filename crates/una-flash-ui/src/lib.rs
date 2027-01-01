mod app;
mod chrome;
#[cfg(not(target_os = "android"))]
mod desktop;
mod i18n;
#[cfg(target_os = "android")]
mod mobile;
mod modals;
mod model;
#[cfg(not(target_os = "android"))]
mod picker;
mod theme;
mod views;
mod worker;

use app::{AxeCatalogState, CatalogState, FamilyCatalogState, Flasher};
use eframe::egui;
use egui::{Align, Layout, Margin, Stroke, Vec2};
use i18n::strings;
use model::{is_two_column_layout, TargetFamily};
#[cfg(not(target_os = "android"))]
use std::sync::Arc;
use std::time::Duration;

const WORKSPACE_MAX_WIDTH: f32 = 1280.0;

#[cfg(not(target_os = "android"))]
pub fn run() -> eframe::Result {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 620.0])
            .with_min_inner_size([820.0, 560.0])
            .with_icon(Arc::new(theme::app_icon())),
        ..Default::default()
    };
    eframe::run_native(
        "UNA Flash",
        opts,
        Box::new(|cc| Ok(Box::new(Flasher::new(cc)))),
    )
}

#[cfg(target_os = "android")]
#[no_mangle]
pub fn android_main(app: android_activity::AndroidApp) {
    let opts = eframe::NativeOptions {
        android_app: Some(app.clone()),
        ..Default::default()
    };
    if let Err(error) = eframe::run_native(
        "UNA Flash",
        opts,
        Box::new(move |cc| {
            let mobile = mobile::Mobile::new(&app)?;
            Ok(Box::new(Flasher::new(cc, mobile)))
        }),
    ) {
        eprintln!("UNA Flash startup failed: {error}");
    }
}

impl eframe::App for Flasher {
    #[cfg(target_os = "android")]
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let Some(screen) = input.screen_rect else {
            return;
        };
        let content = self.mobile.content_rect();
        let scale = input.viewport().native_pixels_per_point.unwrap_or(1.0) * ctx.zoom_factor();
        let visible = screen.intersect(egui::Rect::from_min_max(
            egui::pos2(content.left as f32, content.top as f32) / scale,
            egui::pos2(content.right as f32, content.bottom as f32) / scale,
        ));
        if visible.is_positive() {
            input.screen_rect = Some(visible);
        }
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll(ctx);
        let s = strings(self.lang);
        #[cfg(not(target_os = "android"))]
        let busy_bg = self.sd_busy;
        #[cfg(target_os = "android")]
        let busy_bg = false;
        let any_family_loading = self
            .asic_families
            .values()
            .any(|state| matches!(state, FamilyCatalogState::Loading));
        if self.busy
            || self.reboot_busy
            || self.axe.busy
            || busy_bg
            || self.active_download.is_some()
            || self.axe_download.is_some()
            || self.self_update_progress.is_some()
            || matches!(self.catalog_state, CatalogState::Loading)
            || any_family_loading
            || matches!(self.axe_catalog_state, AxeCatalogState::Loading)
            || self.copied_error_at.is_some()
            || self.copied_pubkey_at.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(160));
        }
        if (self.busy || self.reboot_busy || self.axe.busy)
            && ctx.input(|i| i.viewport().close_requested())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.status = s.status_wait_close.into();
        }
        let dialog_open = self.confirm || self.show_update_modal;
        #[cfg(not(target_os = "android"))]
        let dialog_open = dialog_open
            || self.picker.is_some()
            || self.axe_picker.is_some()
            || self.sd_picker.is_some();
        #[cfg(target_os = "android")]
        let dialog_open = dialog_open || self.show_backups;

        // 1. Fixed Top Bar (52px outer, 28px inner row height)
        egui::TopBottomPanel::top("una_top_bar")
            .exact_height(52.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_TOPBAR)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER))
                    .inner_margin(Margin::symmetric(18, 12)),
            )
            .show(ctx, |ui| {
                self.top_bar(ui, ctx);
            });

        // 2. Fixed Bottom Action Dock (~64px)
        egui::TopBottomPanel::bottom("una_bottom_dock")
            .exact_height(64.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_DOCK)
                    .stroke(Stroke::new(1.0_f32, theme::BORDER))
                    .inner_margin(Margin::symmetric(18, 12)),
            )
            .show(ctx, |ui| {
                self.bottom_dock(ui, ctx, dialog_open);
            });

        // 3. Optional Bottom Log Drawer
        if self.show_log_drawer {
            egui::TopBottomPanel::bottom("una_log_drawer")
                .exact_height(132.0)
                .frame(
                    egui::Frame::new()
                        .fill(theme::BG_CARD)
                        .stroke(Stroke::new(1.0_f32, theme::BORDER))
                        .inner_margin(Margin::symmetric(18, 10)),
                )
                .show(ctx, |ui| {
                    self.log_drawer(ui, ctx, dialog_open);
                });
        }

        // 4. Centered Single-Screen 2-Column Central Workspace (max 1280px wide)
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_CANVAS)
                    .inner_margin(Margin::symmetric(18, 14)),
            )
            .show(ctx, |ui| {
                let avail_w = ui.available_width();
                let avail_h = ui.available_height();
                let ui_locked = self.busy || self.axe.busy || dialog_open;
                ui.add_enabled_ui(!ui_locked, |ui| {
                    if is_two_column_layout(avail_w) {
                        let container_w = avail_w.min(WORKSPACE_MAX_WIDTH);
                        let pad_x = ((avail_w - container_w) * 0.5).max(0.0);
                        let gap = 14.0;
                        let left_w = ((container_w - gap) * 0.50).floor();
                        let right_w = container_w - gap - left_w;
                        let card_h = avail_h.max(300.0);
                        ui.horizontal(|ui| {
                            if pad_x > 0.0 {
                                ui.add_space(pad_x);
                            }
                            ui.spacing_mut().item_spacing.x = gap;
                            ui.allocate_ui_with_layout(
                                Vec2::new(left_w, card_h),
                                Layout::top_down(Align::Min),
                                |ui| match self.target_family {
                                    TargetFamily::AntminerZ15 => {
                                        self.card_firmware(ui, ctx, Some(card_h))
                                    }
                                    TargetFamily::UnaAxe => {
                                        self.card_axe_firmware(ui, ctx, Some(card_h))
                                    }
                                },
                            );
                            ui.allocate_ui_with_layout(
                                Vec2::new(right_w, card_h),
                                Layout::top_down(Align::Min),
                                |ui| match self.target_family {
                                    TargetFamily::AntminerZ15 => {
                                        self.card_device(ui, ctx, Some(card_h))
                                    }
                                    TargetFamily::UnaAxe => {
                                        self.card_axe_device(ui, ctx, Some(card_h))
                                    }
                                },
                            );
                        });
                    } else {
                        egui::ScrollArea::vertical().show(ui, |ui| match self.target_family {
                            TargetFamily::AntminerZ15 => {
                                self.card_firmware(ui, ctx, None);
                                ui.add_space(12.0);
                                self.card_device(ui, ctx, None);
                            }
                            TargetFamily::UnaAxe => {
                                self.card_axe_firmware(ui, ctx, None);
                                ui.add_space(12.0);
                                self.card_axe_device(ui, ctx, None);
                            }
                        });
                    }
                });
            });

        self.show_update_window(ctx);

        #[cfg(not(target_os = "android"))]
        self.show_picker(ctx);

        #[cfg(not(target_os = "android"))]
        self.show_axe_picker(ctx);

        #[cfg(not(target_os = "android"))]
        self.show_sd_picker(ctx);

        #[cfg(target_os = "android")]
        self.show_backups_modal(ctx);

        self.show_confirm_modal(ctx);
    }
}
