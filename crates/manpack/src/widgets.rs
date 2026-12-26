// SPDX-License-Identifier: MPL-2.0
//! The few controls egui does not have the way we want them.

use crate::theme;
use eframe::egui::{
    self, Align, Align2, Color32, FontFamily, FontId, Layout, Response, RichText, Role, Sense, Stroke, StrokeKind, Ui,
    WidgetInfo,
};

/// Shows keyboard users where they are.
fn focus_ring(ui: &Ui, response: &Response, radius: f32) {
    if response.has_focus() {
        ui.painter().rect_stroke(response.rect, radius, Stroke::new(1.5, theme::TEXT), StrokeKind::Inside);
    }
}

/// A full-width row that lights up under the mouse. `right` is laid out first, so a long name on the left is cut
/// short instead of running into it.
pub fn row(
    ui: &mut Ui,
    label: &str,
    height: f32,
    fill: Color32,
    right: impl FnOnce(&mut Ui),
    left: impl FnOnce(&mut Ui),
) -> Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    // On a large server most rows are scrolled away
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let hover = ui.ctx().animate_bool_with_time(response.id, response.hovered(), 0.08);
    ui.painter().rect_filled(rect, 6.0, fill.lerp_to_gamma(theme::RAISED, hover));
    focus_ring(ui, &response, 6.0);
    let inner = egui::UiBuilder::new()
        .max_rect(rect.shrink2(egui::vec2(10.0, 0.0)))
        .layout(Layout::right_to_left(Align::Center));
    let mut child = ui.new_child(inner);
    // The row itself takes the clicks
    child.style_mut().interaction.selectable_labels = false;
    right(&mut child);
    child.with_layout(Layout::left_to_right(Align::Center), left);
    response
}

const CARET: egui::Vec2 = egui::vec2(18.0, 28.0);

/// The room a caret would take, so that rows with and without one line up.
pub fn no_caret(ui: &mut Ui) {
    ui.allocate_exact_size(CARET, Sense::hover());
}

/// Folds a row's children away.
pub fn caret(ui: &mut Ui, open: bool, label: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(CARET, Sense::click());
    let symbol = if open { egui_phosphor::fill::CARET_DOWN } else { egui_phosphor::fill::CARET_RIGHT };
    let ink = if response.hovered() { theme::TEXT } else { theme::DIM };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, symbol, FontId::proportional(13.0), ink);
    focus_ring(ui, &response, 4.0);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    response
}

/// One line that ends in "..." where the space does
pub fn line(ui: &mut Ui, text: RichText) {
    ui.add(egui::Label::new(text).truncate());
}

/// `alert` marks something the user switched off.
pub fn icon_button(ui: &mut Ui, icon: &str, label: &str, alert: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(36.0, 36.0), Sense::click());
    let (fill, ink) = match (alert, response.hovered()) {
        (true, _) => (theme::ALERT_FILL, theme::ALERT),
        (false, true) => (theme::HOVER, theme::TEXT),
        (false, false) => (Color32::TRANSPARENT, theme::DIM),
    };
    ui.painter().rect_filled(rect, 8.0, fill);
    focus_ring(ui, &response, 8.0);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, FontId::proportional(20.0), ink);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    response.on_hover_text(label)
}

/// The one thing to do on a page
pub fn primary_button(ui: &mut Ui, enabled: bool, text: &str) -> Response {
    let (ink, fill) = if enabled { (theme::ON_LIVE, theme::LIVE) } else { (theme::DIM, theme::RAISED) };
    let button = egui::Button::new(theme::bold(text, 15.0).color(ink)).fill(fill);
    ui.add_enabled_ui(enabled, |ui| wide(ui, button, 40.0)).inner
}

/// As wide as the page, with the text in the middle
pub fn wide(ui: &mut Ui, button: egui::Button<'_>, height: f32) -> Response {
    ui.add_sized(egui::vec2(ui.available_width(), height), button)
}

/// First letters of the first two words
fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|word| word.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

/// A disc with the person's initials, green while they talk
pub fn person(ui: &mut Ui, id: egui::Id, name: &str, talking: bool, size: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), Sense::hover());
    let live = ui.ctx().animate_bool_with_time(id, talking, 0.12);
    ui.painter().circle_filled(rect.center(), size / 2.0, theme::RAISED.lerp_to_gamma(theme::LIVE, live));
    let font = FontId::new(size * 0.42, FontFamily::Name("bold".into()));
    let ink = theme::TEXT.lerp_to_gamma(theme::ON_LIVE, live);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, initials(name), font, ink);
}

/// From -60 to 0 dB
pub fn level_meter(ui: &mut Ui, width: f32, db: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 4.0), Sense::hover());
    ui.painter().rect_filled(rect, 2.0, theme::RAISED);
    let share = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let filled = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * share, rect.height()));
    ui.painter().rect_filled(filled, 2.0, color);
}

/// A titled group of settings
pub fn group(ui: &mut Ui, title: &str, content: impl FnOnce(&mut Ui)) {
    ui.add_space(6.0);
    ui.label(theme::bold(title, 14.5));
    egui::Frame::new().fill(theme::CARD).corner_radius(8.0).inner_margin(12.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        content(ui);
    });
}

/// Text on the left, an on/off switch on the right; the whole line can be clicked
pub fn switch(ui: &mut Ui, on: &mut bool, text: &str) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let t = ui.ctx().animate_bool_with_time(response.id, *on, 0.1);
    let track = egui::Rect::from_center_size(egui::pos2(rect.right() - 19.0, rect.center().y), egui::vec2(38.0, 22.0));
    ui.painter().rect_filled(track, 11.0, theme::HOVER.lerp_to_gamma(theme::LIVE, t));
    let knob = egui::pos2(egui::lerp(track.left() + 11.0..=track.right() - 11.0, t), track.center().y);
    ui.painter().circle_filled(knob, 8.0, theme::TEXT.lerp_to_gamma(theme::ON_LIVE, t));
    let space = rect.with_max_x(track.left() - 10.0);
    let text_ui = egui::UiBuilder::new().max_rect(space).layout(Layout::left_to_right(Align::Center));
    let mut child = ui.new_child(text_ui);
    child.style_mut().interaction.selectable_labels = false;
    line(&mut child, RichText::new(text));
    focus_ring(ui, &response, 6.0);
    response.widget_info(|| WidgetInfo::selected(Role::Switch, true, *on, text));
    response
}

/// Equal buttons side by side, one of them chosen
pub fn choice<T: PartialEq + Copy>(ui: &mut Ui, chosen: &mut T, options: &[(T, &str)]) {
    let gap = 4.0;
    let width = (ui.available_width() - gap * (options.len() - 1) as f32) / options.len() as f32;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (value, text) in options {
            let on = chosen == value;
            let fill = if on { ui.visuals().selection.bg_fill } else { theme::RAISED };
            let button = egui::Button::new(*text).fill(fill).min_size(egui::vec2(width, 34.0));
            let response = ui.add(button);
            response.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, on, *text));
            if response.clicked() {
                *chosen = *value;
            }
        }
    });
}

/// A labelled field in a dialog. True when the user pressed Enter in it.
pub fn question(ui: &mut Ui, label: &str, value: &mut String, secret: bool, first: bool) -> bool {
    let label = ui.label(theme::dim(label));
    ui.add_space(-4.0);
    let field = ui.add(field(value, secret)).labelled_by(label.id);
    let nothing_focused = ui.memory(|m| m.focused().is_none());
    let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if first && nothing_focused && !entered {
        field.request_focus();
    }
    entered
}

pub fn field(value: &mut String, secret: bool) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(value).password(secret).margin(egui::vec2(10.0, 9.0)).desired_width(f32::INFINITY)
}

/// For the pictures in [`manpack_core::proto::ROLE_ICONS`]
pub fn role_icon(number: u8) -> &'static str {
    use egui_phosphor::fill as icon;
    let icons = [
        "",
        icon::STAR,
        icon::SHIELD,
        icon::CROWN,
        icon::MEDAL,
        icon::FLAG,
        icon::WRENCH,
        icon::HEADSET,
        icon::AIRPLANE_TILT,
        icon::FIRST_AID,
        icon::JEEP,
        icon::ROBOT,
    ];
    icons.get(usize::from(number)).copied().unwrap_or_default()
}

pub fn role_label(role: &manpack_core::proto::RoleInfo) -> String {
    match role_icon(role.icon) {
        "" => role.name.clone(),
        icon => format!("{icon}  {}", role.name),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn initials_come_from_the_first_two_words() {
        for (name, expected) in
            [("Kestrel", "K"), ("Sgt Halloran", "SH"), ("[1RB] éva Kiss", "1É"), ("--", ""), ("Bot 1", "B1")]
        {
            assert_eq!(super::initials(name), expected, "{name}");
        }
    }
}
