//! Visual theme for the native Windows client: dark slate palette, CJK font
//! loading from the Windows font directory, readable spacing.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle,
};

pub const BG: Color32 = Color32::from_rgb(0x0E, 0x13, 0x1A);
pub const PANEL: Color32 = Color32::from_rgb(0x14, 0x1C, 0x26);
pub const CARD: Color32 = Color32::from_rgb(0x1A, 0x24, 0x30);
pub const CARD_HI: Color32 = Color32::from_rgb(0x21, 0x2E, 0x3D);
pub const BORDER: Color32 = Color32::from_rgb(0x2A, 0x38, 0x48);
pub const TEXT: Color32 = Color32::from_rgb(0xE8, 0xEF, 0xF6);
pub const MUTED: Color32 = Color32::from_rgb(0x93, 0xA4, 0xB6);
pub const ACCENT: Color32 = Color32::from_rgb(0x3B, 0x82, 0xF6);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0x5B, 0x9B, 0xFF);
pub const SUCCESS: Color32 = Color32::from_rgb(0x2E, 0xC4, 0x8A);
pub const WARNING: Color32 = Color32::from_rgb(0xF2, 0xB1, 0x4A);
pub const DANGER: Color32 = Color32::from_rgb(0xEF, 0x5E, 0x5E);
pub const OK_BG: Color32 = Color32::from_rgb(0x12, 0x33, 0x2B);
pub const WARN_BG: Color32 = Color32::from_rgb(0x3A, 0x2E, 0x15);
pub const ERR_BG: Color32 = Color32::from_rgb(0x3B, 0x1E, 0x22);
pub const INFO_BG: Color32 = Color32::from_rgb(0x16, 0x2A, 0x47);

/// Load a Chinese-capable font from the stock Windows font directory.
///
/// Returns the path used, or `None` when no candidate exists (the UI then
/// falls back to egui's Latin default fonts).
pub fn install_fonts(ctx: &egui::Context) -> Option<String> {
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\Deng.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
    ];
    let mut defs = FontDefinitions::default();
    let mut used = None;
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            if bytes.len() < 1024 {
                continue;
            }
            let mut data = FontData::from_owned(bytes);
            data.index = 0; // first face of a .ttc collection
            defs.font_data.insert("cjk".to_owned(), Arc::new(data));
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                defs.families
                    .entry(family)
                    .or_default()
                    .insert(0, "cjk".to_owned());
            }
            used = Some(path.to_string());
            break;
        }
    }
    ctx.set_fonts(defs);
    used
}

/// Install colors and typography once at startup.
pub fn install(ctx: &egui::Context, pixels_per_point: f32) {
    let _ = install_fonts(ctx);
    let mut style = (*ctx.style()).clone();
    style.text_styles = [
        (TextStyle::Small, FontId::new(12.0, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(15.0, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(15.0, FontFamily::Proportional)),
        (TextStyle::Heading, FontId::new(24.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
    ]
    .into();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.interact_size.y = 32.0;
    style.spacing.scroll.bar_width = 8.0;

    let mut v = egui::Visuals::dark();
    v.override_text_color = Some(TEXT);
    v.panel_fill = PANEL;
    v.window_fill = PANEL;
    v.extreme_bg_color = Color32::from_rgb(0x0A, 0x0F, 0x15);
    v.faint_bg_color = CARD;
    v.code_bg_color = Color32::from_rgb(0x0A, 0x0F, 0x15);
    v.hyperlink_color = ACCENT_HOVER;
    v.selection.bg_fill = Color32::from_rgb(0x2B, 0x4F, 0x8A);
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT_HOVER);
    v.window_stroke = Stroke::new(1.0_f32, BORDER);
    v.window_corner_radius = CornerRadius::same(10);

    let radius = CornerRadius::same(7);
    // Inactive controls: subtle raised fill on the dark panel.
    v.widgets.noninteractive.bg_fill = CARD;
    v.widgets.noninteractive.weak_bg_fill = CARD;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.noninteractive.corner_radius = radius;

    v.widgets.inactive.bg_fill = CARD_HI;
    v.widgets.inactive.weak_bg_fill = CARD_HI;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.corner_radius = radius;

    v.widgets.hovered.bg_fill = Color32::from_rgb(0x2B, 0x3C, 0x50);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x2B, 0x3C, 0x50);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.hovered.corner_radius = radius;

    v.widgets.active.bg_fill = Color32::from_rgb(0x33, 0x4A, 0x63);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(0x33, 0x4A, 0x63);
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT_HOVER);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.active.corner_radius = radius;

    v.widgets.open.bg_fill = CARD_HI;
    v.widgets.open.weak_bg_fill = CARD_HI;
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.open.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.open.corner_radius = radius;

    style.visuals = v;
    ctx.set_style(style);

    // Scale fonts/spacing for the current monitor DPI (Windows 125%/150%).
    let scale = pixels_per_point.clamp(1.0, 2.0);
    ctx.set_pixels_per_point(scale);
}

/// A rounded card container.
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(14))
}

/// Primary (accent) button.
pub fn primary_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text.to_owned()).color(Color32::WHITE).strong())
        .fill(ACCENT)
        .stroke(Stroke::new(1.0_f32, ACCENT))
        .corner_radius(CornerRadius::same(7))
}

/// Danger button (disconnect / unpair).
pub fn danger_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text.to_owned()).color(Color32::WHITE))
        .fill(Color32::from_rgb(0x8C, 0x2F, 0x35))
        .stroke(Stroke::new(1.0_f32, DANGER))
        .corner_radius(CornerRadius::same(7))
}

/// Small status pill with a colored dot. `tone` selects background.
pub fn badge(ui: &mut egui::Ui, text: &str, color: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.6)))
        .corner_radius(CornerRadius::same(20))
        .inner_margin(egui::Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), 4.0, color);
                ui.label(egui::RichText::new(text).color(color).size(13.0).strong());
            });
        });
}

/// Dim section caption above a group of controls.
pub fn caption(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .color(MUTED)
            .size(12.0)
            .strong(),
    );
}

/// Section heading inside a card.
pub fn heading(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).color(TEXT).size(17.0).strong());
}

/// Horizontal rule.
pub fn separator(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, BORDER);
    ui.add_space(4.0);
}
