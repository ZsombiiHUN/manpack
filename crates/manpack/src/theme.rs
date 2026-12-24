//! Flat, dark, and quiet: colour only where something is happening.

use eframe::egui::{self, Color32, CornerRadius, FontId, Stroke, TextStyle};

pub const BACKGROUND: Color32 = Color32::from_rgb(0x17, 0x19, 0x1A);
pub const PANEL: Color32 = Color32::from_rgb(0x1F, 0x22, 0x23);
pub const RAISED: Color32 = Color32::from_rgb(0x2B, 0x2F, 0x30);
pub const HOVER: Color32 = Color32::from_rgb(0x38, 0x3D, 0x3E);
pub const TEXT: Color32 = Color32::from_rgb(0xE2, 0xE4, 0xE0);
pub const DIM: Color32 = Color32::from_rgb(0x9A, 0xA1, 0x9E);
/// Transmitting and talking
pub const LIVE: Color32 = Color32::from_rgb(0x8F, 0xC7, 0x4A);
/// Muted, failed
pub const ALERT: Color32 = Color32::from_rgb(0xE0, 0x6C, 0x4F);

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, FontId::proportional(20.0)),
            (TextStyle::Body, FontId::proportional(14.5)),
            (TextStyle::Button, FontId::proportional(14.5)),
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Monospace, FontId::monospace(12.5)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 7.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = 28.0;
        let v = &mut style.visuals;
        v.panel_fill = PANEL;
        v.window_fill = PANEL;
        v.extreme_bg_color = BACKGROUND;
        v.window_stroke = Stroke::new(1.0, HOVER);
        v.window_corner_radius = CornerRadius::same(4);
        v.window_shadow = egui::Shadow::NONE;
        v.popup_shadow = egui::Shadow::NONE;
        v.selection.bg_fill = Color32::from_rgb(0x45, 0x5F, 0x2B);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.override_text_color = Some(TEXT);
        for (widget, fill) in [
            (&mut v.widgets.noninteractive, PANEL),
            (&mut v.widgets.inactive, RAISED),
            (&mut v.widgets.hovered, HOVER),
            (&mut v.widgets.active, HOVER),
            (&mut v.widgets.open, HOVER),
        ] {
            widget.corner_radius = CornerRadius::same(3);
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.expansion = 0.0;
        }
        // Checkboxes, radio buttons and sliders must stand out from the panel
        v.widgets.inactive.bg_fill = Color32::from_rgb(0x4C, 0x53, 0x54);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, RAISED);
        v.widgets.inactive.bg_stroke = Stroke::NONE;
        // Keyboard users must see where they are
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, DIM);
        v.widgets.active.bg_stroke = Stroke::new(1.0, LIVE);
    });
}
