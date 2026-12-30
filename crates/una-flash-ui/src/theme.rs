//! UNA Orange obsidian design system, vector icons, and programmatic window icon.
use eframe::egui::{
    self, Align, Color32, CornerRadius, FontFamily, FontId, Frame, IconData, Layout, Margin,
    Response, RichText, Sense, Stroke, StrokeKind, TextStyle, Ui, Vec2,
};

// UNA Orange + Deep Obsidian Graphite palette
pub const BG_CANVAS: Color32 = Color32::from_rgb(0x0B, 0x0D, 0x12);
pub const BG_TOPBAR: Color32 = Color32::from_rgb(0x0D, 0x10, 0x17);
pub const BG_DOCK: Color32 = Color32::from_rgb(0x0D, 0x10, 0x17);
pub const BG_CARD: Color32 = Color32::from_rgb(0x12, 0x16, 0x1F);
pub const BG_SURFACE: Color32 = Color32::from_rgb(0x0D, 0x10, 0x17);
pub const BG_SURFACE_HOVER: Color32 = Color32::from_rgb(0x18, 0x1E, 0x2A);
pub const BG_INPUT: Color32 = Color32::from_rgb(0x0D, 0x10, 0x17);
pub const BG_SECONDARY_BTN: Color32 = Color32::from_rgb(0x18, 0x1E, 0x2A);
pub const BG_SECONDARY_BTN_HOVER: Color32 = Color32::from_rgb(0x20, 0x28, 0x38);

pub const BORDER: Color32 = Color32::from_rgb(0x23, 0x2A, 0x38);
pub const BORDER_SUB: Color32 = Color32::from_rgb(0x1D, 0x24, 0x31);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(0x26, 0x2E, 0x3E);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xF1, 0xF5, 0xF9);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0x94, 0xA3, 0xB8);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x64, 0x74, 0x8B);
pub const TEXT_BTN_SECONDARY: Color32 = Color32::from_rgb(0xE2, 0xE8, 0xF0);

// Primary UNA Orange brand accent
pub const ORANGE: Color32 = Color32::from_rgb(0xFF, 0x7A, 0x1A);
pub const ORANGE_HOVER: Color32 = Color32::from_rgb(0xFF, 0x91, 0x3E);
pub const ORANGE_ACTIVE: Color32 = Color32::from_rgb(0xE3, 0x62, 0x07);
pub const ORANGE_DARK: Color32 = Color32::from_rgb(0x14, 0x0B, 0x04);
pub const ORANGE_TINT: Color32 = Color32::from_rgb(0x1E, 0x15, 0x0F);
pub const ORANGE_BORDER: Color32 = Color32::from_rgb(0xFF, 0x7A, 0x1A);

// Semantic status colors
pub const SUCCESS: Color32 = Color32::from_rgb(0x22, 0xC5, 0x5E);
pub const SUCCESS_DARK: Color32 = Color32::from_rgb(0x05, 0x1D, 0x0F);
pub const SUCCESS_TINT: Color32 = Color32::from_rgb(0x0E, 0x1F, 0x16);
pub const SUCCESS_BORDER: Color32 = Color32::from_rgb(0x22, 0xC5, 0x5E);

pub const AMBER: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);
pub const AMBER_TINT: Color32 = Color32::from_rgb(0x27, 0x1D, 0x0C);

pub const CRIMSON: Color32 = Color32::from_rgb(0xEF, 0x44, 0x44);
pub const CRIMSON_TINT: Color32 = Color32::from_rgb(0x2A, 0x12, 0x14);
pub const CRIMSON_BORDER: Color32 = Color32::from_rgb(0x7F, 0x23, 0x27);

pub const SKY: Color32 = Color32::from_rgb(0x38, 0xBD, 0xF8);
pub const SKY_TINT: Color32 = Color32::from_rgb(0x0E, 0x20, 0x30);

/// Return the embedded official 64×64 RGBA UNA brand icon.
pub fn app_icon() -> IconData {
    const RGBA: &[u8] = include_bytes!("../assets/una-flash-64.rgba");
    IconData {
        rgba: RGBA.to_vec(),
        width: 64,
        height: 64,
    }
}

pub fn apply(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_CANVAS;
    visuals.window_fill = BG_CARD;
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.extreme_bg_color = BG_INPUT;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.code_bg_color = BG_INPUT;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.warn_fg_color = AMBER;
    visuals.error_fg_color = CRIMSON;
    visuals.hyperlink_color = ORANGE;
    visuals.selection.bg_fill = ORANGE_TINT;
    visuals.selection.stroke = Stroke::new(1.5_f32, ORANGE);

    let radius = CornerRadius::same(8);
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.weak_bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_SECONDARY);
    visuals.widgets.noninteractive.corner_radius = radius;

    visuals.widgets.inactive.bg_fill = BG_SECONDARY_BTN;
    visuals.widgets.inactive.weak_bg_fill = BG_SECONDARY_BTN;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_BTN_SECONDARY);
    visuals.widgets.inactive.corner_radius = radius;

    visuals.widgets.hovered.bg_fill = BG_SECONDARY_BTN_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_SECONDARY_BTN_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ORANGE);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = radius;

    visuals.widgets.active.bg_fill = ORANGE_TINT;
    visuals.widgets.active.weak_bg_fill = ORANGE_TINT;
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, ORANGE_ACTIVE);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.active.corner_radius = radius;

    visuals.widgets.open.bg_fill = BG_SECONDARY_BTN_HOVER;
    visuals.widgets.open.weak_bg_fill = BG_SECONDARY_BTN_HOVER;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.open.corner_radius = radius;

    ctx.set_visuals(visuals);

    ctx.style_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 6.0);
        s.spacing.button_padding = Vec2::new(12.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        s.spacing.window_margin = Margin::same(14);
        s.spacing.combo_width = 180.0;
        s.text_styles.insert(
            TextStyle::Heading,
            FontId::new(17.0, FontFamily::Proportional),
        );
        s.text_styles
            .insert(TextStyle::Body, FontId::new(13.0, FontFamily::Proportional));
        s.text_styles.insert(
            TextStyle::Button,
            FontId::new(13.0, FontFamily::Proportional),
        );
        s.text_styles.insert(
            TextStyle::Small,
            FontId::new(11.5, FontFamily::Proportional),
        );
        s.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(11.5, FontFamily::Monospace),
        );
    });
}

pub fn card_frame() -> Frame {
    Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
}

pub fn surface_frame() -> Frame {
    Frame::new()
        .fill(BG_SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER_SUB))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
}

pub fn selected_orange_frame() -> Frame {
    Frame::new()
        .fill(ORANGE_TINT)
        .stroke(Stroke::new(1.5_f32, ORANGE_BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
}

pub fn success_frame() -> Frame {
    Frame::new()
        .fill(SUCCESS_TINT)
        .stroke(Stroke::new(1.5_f32, SUCCESS_BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
}

pub fn banner_frame(fill: Color32, border: Color32) -> Frame {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 9))
}

pub fn badge_pill(ui: &mut Ui, text: &str, bg: Color32, fg: Color32) {
    Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(fg).size(11.0).strong());
        });
}

pub fn status_dot_pill(
    ui: &mut Ui,
    dot_color: Color32,
    text: &str,
    bg: Color32,
    fg: Color32,
) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(11.5), fg);
    let pad_x_left = 10.0_f32;
    let dot_d = 7.0_f32;
    let gap = 6.0_f32;
    let pad_x_right = 10.0_f32;
    let pill_w = pad_x_left + dot_d + gap + galley.size().x + pad_x_right;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(pill_w, 28.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(255), bg);
        painter.rect_stroke(
            rect,
            CornerRadius::same(255),
            Stroke::new(1.0_f32, BORDER),
            StrokeKind::Inside,
        );
        let dot_center = egui::pos2(rect.left() + pad_x_left + dot_d * 0.5, rect.center().y);
        painter.circle_filled(dot_center, dot_d * 0.5, dot_color);
        let text_pos = egui::pos2(
            rect.left() + pad_x_left + dot_d + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, fg);
    }
    response
}

pub fn channel_pill(ui: &mut Ui, channel: &str) {
    let (label, bg, fg) = match channel.to_ascii_lowercase().as_str() {
        "stable" => ("Stable", SUCCESS_TINT, SUCCESS),
        "rc" => ("RC", AMBER_TINT, AMBER),
        "nightly" => ("Nightly", SKY_TINT, SKY),
        _ => (channel, BG_SURFACE_HOVER, TEXT_SECONDARY),
    };
    badge_pill(ui, label, bg, fg);
}

pub fn primary_button_sized(label: &str, height: f32) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(ORANGE_DARK).size(13.0).strong())
        .fill(ORANGE)
        .stroke(Stroke::new(1.0_f32, ORANGE_HOVER))
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(0.0, height))
}

pub fn secondary_button_sized(label: &str, height: f32) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(TEXT_BTN_SECONDARY).size(13.0))
        .fill(BG_SECONDARY_BTN)
        .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(0.0, height))
}

pub fn compact_button(label: &str) -> egui::Button<'_> {
    compact_button_sized(label, Vec2::new(0.0, 26.0))
}

pub fn compact_button_sized(label: &str, min_size: Vec2) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(TEXT_BTN_SECONDARY).size(12.0))
        .fill(BG_SECONDARY_BTN)
        .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
        .corner_radius(CornerRadius::same(7))
        .min_size(min_size)
}

pub fn segmented_tab(ui: &mut Ui, selected: bool, label: &str) -> Response {
    let (fill, fg, stroke) = if selected {
        (ORANGE, ORANGE_DARK, Stroke::new(1.0_f32, ORANGE_HOVER))
    } else {
        (Color32::TRANSPARENT, TEXT_SECONDARY, Stroke::NONE)
    };
    let text = if selected {
        RichText::new(label).color(fg).strong().size(12.0)
    } else {
        RichText::new(label).color(fg).size(12.0)
    };
    ui.add(
        egui::Button::new(text)
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(66.0, 24.0)),
    )
}

pub fn paint_dot(ui: &mut Ui, color: Color32, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    ui.painter().circle_filled(rect.center(), size * 0.5, color);
}

pub fn paint_check(ui: &mut Ui, color: Color32, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let c = rect.center();
    let s = size * 0.36;
    let stroke = Stroke::new(1.9_f32, color);
    ui.painter().line_segment(
        [
            egui::pos2(c.x - s, c.y + s * 0.08),
            egui::pos2(c.x - s * 0.25, c.y + s * 0.8),
        ],
        stroke,
    );
    ui.painter().line_segment(
        [
            egui::pos2(c.x - s * 0.25, c.y + s * 0.8),
            egui::pos2(c.x + s * 1.05, c.y - s * 0.7),
        ],
        stroke,
    );
}

pub fn paint_chevron(ui: &mut Ui, color: Color32, size: f32, expanded: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let c = rect.center();
    let d = size * 0.28;
    let stroke = Stroke::new(1.5_f32, color);
    if expanded {
        ui.painter().line_segment(
            [
                egui::pos2(c.x - d, c.y - d * 0.45),
                egui::pos2(c.x, c.y + d * 0.55),
            ],
            stroke,
        );
        ui.painter().line_segment(
            [
                egui::pos2(c.x, c.y + d * 0.55),
                egui::pos2(c.x + d, c.y - d * 0.45),
            ],
            stroke,
        );
    } else {
        ui.painter().line_segment(
            [
                egui::pos2(c.x - d * 0.45, c.y - d),
                egui::pos2(c.x + d * 0.55, c.y),
            ],
            stroke,
        );
        ui.painter().line_segment(
            [
                egui::pos2(c.x + d * 0.55, c.y),
                egui::pos2(c.x - d * 0.45, c.y + d),
            ],
            stroke,
        );
    }
}

/// Crisp vector folder icon (tab + rounded body) with zero font/emoji dependencies.
pub fn paint_folder(ui: &mut Ui, color: Color32, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter();
    let pad_x = size * 0.06;
    let left = rect.left() + pad_x;
    let right = rect.right() - pad_x;
    let top = rect.top() + size * 0.16;
    let bottom = rect.bottom() - size * 0.14;
    let tab_w = (right - left) * 0.42;
    let tab_h = size * 0.16;
    let tab_rect = egui::Rect::from_min_max(
        egui::pos2(left, top),
        egui::pos2(left + tab_w, top + tab_h + 1.5),
    );
    let body_rect =
        egui::Rect::from_min_max(egui::pos2(left, top + tab_h), egui::pos2(right, bottom));
    painter.rect_filled(
        tab_rect,
        CornerRadius {
            nw: 2,
            ne: 2,
            sw: 0,
            se: 0,
        },
        color,
    );
    painter.rect_filled(
        body_rect,
        CornerRadius {
            nw: 0,
            ne: 2,
            sw: 2,
            se: 2,
        },
        color,
    );
}

/// Crisp vector document outline icon with zero font/emoji dependencies.
pub fn paint_file_icon(ui: &mut Ui, color: Color32, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter();
    let left = rect.left() + size * 0.18;
    let right = rect.right() - size * 0.18;
    let top = rect.top() + size * 0.10;
    let bottom = rect.bottom() - size * 0.10;
    let fold = size * 0.24;
    let stroke = Stroke::new(1.2_f32, color);
    let pts = vec![
        egui::pos2(left, top),
        egui::pos2(right - fold, top),
        egui::pos2(right, top + fold),
        egui::pos2(right, bottom),
        egui::pos2(left, bottom),
    ];
    painter.add(egui::Shape::closed_line(pts, stroke));
    painter.line_segment(
        [
            egui::pos2(right - fold, top),
            egui::pos2(right - fold, top + fold),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(right - fold, top + fold),
            egui::pos2(right, top + fold),
        ],
        stroke,
    );
}

/// Sleek single-line collapsible header painted with a vector chevron (no missing font glyphs).
pub fn drawer_header(ui: &mut Ui, label: &str, expanded: &mut bool) {
    let desired = Vec2::new(ui.available_width(), 30.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.clicked() {
        *expanded = !*expanded;
    }
    let fill = if resp.hovered() {
        BG_SURFACE_HOVER
    } else {
        BG_SURFACE
    };
    let border = if *expanded { ORANGE_BORDER } else { BORDER_SUB };
    ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    let mut inner = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(Vec2::new(10.0, 0.0)))
            .layout(Layout::left_to_right(Align::Center)),
    );
    inner.spacing_mut().item_spacing.x = 6.0;
    let color = if *expanded || resp.hovered() {
        TEXT_PRIMARY
    } else {
        TEXT_SECONDARY
    };
    paint_chevron(&mut inner, color, 12.0, *expanded);
    inner.add(
        egui::Label::new(RichText::new(label).color(color).size(12.0))
            .selectable(false)
            .truncate(),
    );
}

/// Thin rounded progress bar (4px default). `None` renders a smooth animated indeterminate sweep.
pub fn thin_progress_bar(ui: &mut Ui, fraction: Option<f32>, color: Color32, height: f32) {
    let width = ui.available_width().max(40.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let radius = CornerRadius::same((height * 0.5).ceil() as u8);
    ui.painter()
        .rect_filled(rect, radius, Color32::from_rgb(0x1E, 0x25, 0x33));
    match fraction {
        Some(f) => {
            let frac = f.clamp(0.0, 1.0);
            if frac > 0.0 {
                let mut fill_rect = rect;
                fill_rect.set_width((rect.width() * frac).max(height));
                ui.painter().rect_filled(fill_rect, radius, color);
            }
        }
        None => {
            let t = ui.ctx().input(|i| i.time) as f32;
            let phase = (t * 0.65).fract();
            let seg_w = (rect.width() * 0.28).max(24.0);
            let travel = rect.width() + seg_w;
            let start_x = (rect.left() - seg_w + travel * phase).max(rect.left());
            let end_x = (rect.left() - seg_w + travel * phase + seg_w).min(rect.right());
            if end_x > start_x {
                let seg = egui::Rect::from_min_max(
                    egui::pos2(start_x, rect.top()),
                    egui::pos2(end_x, rect.bottom()),
                );
                ui.painter().rect_filled(seg, radius, color);
            }
            ui.ctx().request_repaint();
        }
    }
}

pub fn step_badge(ui: &mut Ui, number: u8) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 11.0, ORANGE_TINT);
    ui.painter()
        .circle_stroke(rect.center(), 11.0, Stroke::new(1.2_f32, ORANGE_BORDER));
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        number.to_string(),
        FontId::new(12.0, FontFamily::Proportional),
        ORANGE,
    );
}

pub fn stage_stepper(
    ui: &mut Ui,
    labels: &[&str; 6],
    active_stage: Option<usize>,
    completed: bool,
    error: bool,
) {
    let avail = ui.available_width().max(220.0);
    let count = labels.len();
    let height = 42.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail, height), Sense::hover());
    let painter = ui.painter();
    let step_w = rect.width() / count as f32;
    let circle_y = rect.top() + 12.0;
    let radius = 8.0;

    for (i, label) in labels.iter().enumerate().take(count) {
        let cx = rect.left() + step_w * (i as f32 + 0.5);
        if i + 1 < count {
            let next_cx = rect.left() + step_w * ((i + 1) as f32 + 0.5);
            let line_done = completed || active_stage.is_some_and(|a| i < a);
            let line_color = if line_done { ORANGE } else { BORDER_STRONG };
            painter.line_segment(
                [
                    egui::pos2(cx + radius + 3.0, circle_y),
                    egui::pos2(next_cx - radius - 3.0, circle_y),
                ],
                Stroke::new(2.0_f32, line_color),
            );
        }

        let is_done = completed || active_stage.is_some_and(|a| i < a);
        let is_current = !completed && active_stage == Some(i);
        let is_err = is_current && error;

        let (fill, stroke, glyph_color, label_color) = if is_err {
            (
                CRIMSON_TINT,
                Stroke::new(1.5_f32, CRIMSON),
                CRIMSON,
                CRIMSON,
            )
        } else if is_done {
            (
                SUCCESS,
                Stroke::new(1.0_f32, SUCCESS_BORDER),
                SUCCESS_DARK,
                TEXT_PRIMARY,
            )
        } else if is_current {
            (ORANGE_TINT, Stroke::new(1.5_f32, ORANGE), ORANGE, ORANGE)
        } else {
            (
                BG_CARD,
                Stroke::new(1.0_f32, BORDER_STRONG),
                TEXT_MUTED,
                TEXT_MUTED,
            )
        };

        let center = egui::pos2(cx, circle_y);
        painter.circle_filled(center, radius, fill);
        painter.circle_stroke(center, radius, stroke);

        if is_done && !is_err {
            let s = Stroke::new(1.6_f32, glyph_color);
            painter.line_segment(
                [
                    egui::pos2(center.x - 3.1, center.y + 0.2),
                    egui::pos2(center.x - 0.8, center.y + 2.5),
                ],
                s,
            );
            painter.line_segment(
                [
                    egui::pos2(center.x - 0.8, center.y + 2.5),
                    egui::pos2(center.x + 3.3, center.y - 2.3),
                ],
                s,
            );
        } else {
            let glyph = if is_err {
                "!"
            } else {
                match i {
                    0 => "1",
                    1 => "2",
                    2 => "3",
                    3 => "4",
                    4 => "5",
                    _ => "6",
                }
            };
            painter.text(
                center,
                egui::Align2::CENTER_CENTER,
                glyph,
                FontId::new(9.5, FontFamily::Proportional),
                glyph_color,
            );
        }

        painter.text(
            egui::pos2(cx, rect.top() + 31.0),
            egui::Align2::CENTER_CENTER,
            label,
            FontId::new(10.5, FontFamily::Proportional),
            label_color,
        );
    }
}

pub fn human_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn short_sha(sha: &str) -> String {
    if sha.len() > 16 {
        format!("{}…{}", &sha[..8], &sha[sha.len() - 8..])
    } else {
        sha.to_owned()
    }
}

pub fn short_fingerprint(fp: &str) -> String {
    if fp.len() > 26 {
        format!("{}…{}", &fp[..16], &fp[fp.len() - 8..])
    } else {
        fp.to_owned()
    }
}

pub fn kv_row(ui: &mut Ui, key: &str, value: &str, mono: bool) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new(key).color(TEXT_MUTED).size(12.0));
        let text = if mono {
            RichText::new(value)
                .color(TEXT_PRIMARY)
                .monospace()
                .size(11.5)
        } else {
            RichText::new(value).color(TEXT_PRIMARY).size(12.0)
        };
        ui.add(egui::Label::new(text).wrap().selectable(mono));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_icon_matches_official_64x64_rgba_asset() {
        let icon = app_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        // Rounded corners are transparent.
        assert_eq!(icon.rgba[3], 0);
        // Center pixel is opaque off-white UNA stroke (#fff5e9).
        let center = (32 * 64 + 32) * 4;
        assert_eq!(icon.rgba[center + 3], 255);
        assert!(icon.rgba[center] > 240);
        assert!(icon.rgba[center + 1] > 230);
        assert!(icon.rgba[center + 2] > 220);
        // Top-middle background pixel is opaque UNA tile (#be3f1c).
        let bg = (4 * 64 + 32) * 4;
        assert_eq!(icon.rgba[bg + 3], 255);
        assert_eq!(&icon.rgba[bg..bg + 3], &[0xbe, 0x3f, 0x1c]);
    }
}
