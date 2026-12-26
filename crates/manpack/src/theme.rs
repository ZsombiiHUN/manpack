// SPDX-License-Identifier: MPL-2.0
//! Flat, dark, and quiet: colour only where something is happening.

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak, RichText, Stroke, TextStyle,
};
use std::sync::Arc;

pub const BACKGROUND: Color32 = Color32::from_rgb(0x15, 0x17, 0x18);
pub const PANEL: Color32 = Color32::from_rgb(0x1D, 0x20, 0x21);
/// Groups of settings, and the bar at the bottom
pub const CARD: Color32 = Color32::from_rgb(0x25, 0x29, 0x2A);
pub const RAISED: Color32 = Color32::from_rgb(0x32, 0x37, 0x38);
pub const HOVER: Color32 = Color32::from_rgb(0x3E, 0x44, 0x45);
pub const TEXT: Color32 = Color32::from_rgb(0xE8, 0xEA, 0xE6);
pub const DIM: Color32 = Color32::from_rgb(0xA2, 0xA9, 0xA6);
/// Transmitting and talking
pub const LIVE: Color32 = Color32::from_rgb(0x8F, 0xC7, 0x4A);
/// Text on LIVE
pub const ON_LIVE: Color32 = Color32::from_rgb(0x14, 0x1A, 0x0C);
/// Muted, failed
pub const ALERT: Color32 = Color32::from_rgb(0xEE, 0x7D, 0x60);
/// Behind an ALERT icon
pub const ALERT_FILL: Color32 = Color32::from_rgb(0x46, 0x2B, 0x25);

const BOLD: &str = "bold";

pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, FontFamily::Name(BOLD.into())))
}

pub fn dim(text: impl Into<String>) -> RichText {
    RichText::new(text).color(DIM)
}

/// Windows' own typeface where there is one, with egui's fonts for whatever it lacks.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    // Moved by eye onto the middle of Segoe UI's letters and of our buttons
    let shift = |y_offset_factor| FontTweak { y_offset_factor, ..Default::default() };
    let icons = egui_phosphor::Variant::Fill.font_data().tweak(shift(0.0));
    fonts.font_data.insert("icons".into(), Arc::new(icons));
    let mut fallback = fonts.families[&FontFamily::Proportional].clone();
    // Never first: the icon font has empty shapes for small letters
    fallback.insert(1, "icons".into());
    let folder = std::env::var_os("WINDIR").map(|w| std::path::Path::new(&w).join("Fonts"));
    for (family, file) in [(FontFamily::Proportional, "segoeui.ttf"), (FontFamily::Name(BOLD.into()), "seguisb.ttf")] {
        let mut names = fallback.clone();
        if let Some(bytes) = folder.as_ref().and_then(|f| std::fs::read(f.join(file)).ok()) {
            fonts.font_data.insert(file.into(), Arc::new(FontData::from_owned(bytes).tweak(shift(-0.05))));
            names.insert(0, file.into());
        }
        fonts.families.insert(family, names);
    }
    fonts
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, FontId::new(20.0, FontFamily::Name(BOLD.into()))),
            (TextStyle::Body, FontId::proportional(14.5)),
            (TextStyle::Button, FontId::proportional(14.5)),
            (TextStyle::Small, FontId::proportional(12.5)),
            (TextStyle::Monospace, FontId::monospace(12.5)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 7.0);
        style.spacing.interact_size.y = 32.0;
        style.spacing.slider_width = 150.0;
        style.spacing.menu_margin = egui::Margin::same(10);
        let v = &mut style.visuals;
        v.panel_fill = PANEL;
        v.window_fill = CARD;
        v.extreme_bg_color = BACKGROUND;
        v.window_stroke = Stroke::new(1.0, HOVER);
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        v.window_shadow = egui::Shadow::NONE;
        v.popup_shadow = egui::Shadow::NONE;
        v.selection.bg_fill = Color32::from_rgb(0x4E, 0x6C, 0x2C);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.override_text_color = Some(TEXT);
        v.slider_trailing_fill = true;
        v.handle_shape = egui::style::HandleShape::Circle;
        for (widget, fill) in [
            (&mut v.widgets.noninteractive, PANEL),
            (&mut v.widgets.inactive, RAISED),
            (&mut v.widgets.hovered, HOVER),
            (&mut v.widgets.active, HOVER),
            (&mut v.widgets.open, HOVER),
        ] {
            widget.corner_radius = CornerRadius::same(6);
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.expansion = 0.0;
        }
        // Sliders must stand out from the panel
        v.widgets.inactive.bg_fill = Color32::from_rgb(0x6B, 0x73, 0x74);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, RAISED);
        v.widgets.inactive.bg_stroke = Stroke::NONE;
        v.widgets.hovered.bg_stroke = Stroke::NONE;
        // Keyboard users must see where they are
        v.widgets.active.bg_stroke = Stroke::new(1.5, TEXT);
    });
}

/// Gives the title bar the window's own colour. Windows 10 only makes it dark.
#[cfg(windows)]
pub fn color_title_bar(window: &impl raw_window_handle::HasWindowHandle) {
    use raw_window_handle::RawWindowHandle;
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };
    let Ok(handle) = window.window_handle() else { return };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return };
    let color = u32::from_le_bytes([PANEL.r(), PANEL.g(), PANEL.b(), 0]);
    for (attribute, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, 1u32), (DWMWA_CAPTION_COLOR, color)] {
        // SAFETY: the window is alive and both attributes are 4 bytes. A failure only leaves the default look.
        unsafe { DwmSetWindowAttribute(handle.hwnd.get() as _, attribute as u32, (&raw const value).cast(), 4) };
    }
}

#[cfg(not(windows))]
pub fn color_title_bar(_: &impl raw_window_handle::HasWindowHandle) {}
