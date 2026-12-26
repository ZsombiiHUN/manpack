// SPDX-License-Identifier: MPL-2.0
//! A small window that stays in front of others and shows who talks. An ordinary window, not an overlay inside the game:
//! that would have to change the game's own program, which anti-cheat software takes for an attack.

use crate::theme;
use crate::widgets::{line, person};
use eframe::egui::{self, RichText, ViewportBuilder, ViewportCommand, ViewportId};
use manpack_core::{Client, Manpack, Model};
use std::time::{Duration, Instant};

/// How long somebody stays in it after they last spoke
const LINGER: Duration = Duration::from_millis(1500);
const SIZE: egui::Vec2 = egui::vec2(210.0, 190.0);
const MAX_SHOWN: usize = 6;

#[derive(Default)]
pub struct TalkWindow {
    /// Who spoke last and when, in the order in which they began
    recent: Vec<(manpack_core::proto::ClientId, Instant)>,
    position: Option<egui::Pos2>,
}

impl TalkWindow {
    pub fn show(&mut self, ctx: &egui::Context, manpack: &Manpack, model: &Model) {
        let (wanted, at) = manpack.shared.with_settings(|s| (s.talk_window, s.talk_window_at));
        if !wanted {
            self.recent.clear();
            self.position = None;
            return;
        }
        let now = Instant::now();
        for client in model.clients.values().filter(|c| c.talking) {
            match self.recent.iter_mut().find(|(id, _)| *id == client.info.id) {
                Some((_, last)) => *last = now,
                None => self.recent.push((client.info.id, now)),
            }
        }
        self.recent.retain(|(id, last)| last.elapsed() < LINGER && model.clients.contains_key(id));
        let people: Vec<&Client> = self.recent.iter().filter_map(|(id, _)| model.clients.get(id)).collect();

        let start = *self.position.get_or_insert_with(|| at.map_or(egui::pos2(40.0, 40.0), egui::Pos2::from));
        let window = ViewportBuilder::default()
            .with_title("Manpack: who talks")
            .with_inner_size(SIZE)
            .with_position(start)
            .with_resizable(false)
            .with_decorations(false)
            .with_transparent(true)
            .with_taskbar(false)
            .with_active(false)
            .with_always_on_top();
        ctx.show_viewport_immediate(ViewportId::from_hash_of("who talks"), window, |ui, _| {
            let ctx = ui.ctx().clone();
            let hovered = ctx.input(|i| i.pointer.hover_pos().is_some());
            egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                if people.is_empty() && hovered {
                    plate(ui, |ui| line(ui, RichText::new("Drag me. Switch me off in Settings.").small()));
                }
                for client in people.iter().take(MAX_SHOWN) {
                    plate(ui, |ui| {
                        let id = egui::Id::unique(("talk window", client.info.id));
                        person(ui, id, &client.info.name, client.talking, 20.0);
                        let text = RichText::new(&client.info.name);
                        line(ui, if client.whispering { text.color(theme::LIVE).italics() } else { text });
                    });
                }
            });
            if ctx.input(|i| i.pointer.primary_pressed()) {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }
            if let Some(place) = ctx.input(|i| i.viewport().outer_rect).map(|r| (r.min.x, r.min.y))
                && at != Some(place)
            {
                manpack.shared.change_settings(|s| s.talk_window_at = Some(place));
            }
            if ctx.input(|i| i.viewport().close_requested()) {
                manpack.shared.change_settings(|s| s.talk_window = false);
            }
        });
        if !self.recent.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }
}

/// Dark behind the text, so that it can be read in front of any game
fn plate(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    let fill = theme::PANEL.gamma_multiply(0.85);
    egui::Frame::new().fill(fill).corner_radius(6.0).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
        ui.horizontal(content);
    });
}
