// SPDX-License-Identifier: MPL-2.0
//! One person in the list, and the menu behind them

use super::App;
use super::channels::{INDENT, Place};
use super::dialogs::{Dialog, HOUR};
use crate::server_page::role_choice;
use crate::theme::{self, bold, dim};
use crate::widgets::{line, no_caret, person, role_icon, row, switch};
use eframe::egui::{self, Color32, RichText, Ui};
use egui_phosphor::fill as icon;
use manpack_core::proto::Rights;
use manpack_core::{Client, Model};
use std::time::{Duration, Instant};

/// How long a name shows when its owner last spoke
const HEARD_FOR: Duration = Duration::from_secs(60);

impl App {
    pub(super) fn client_row(&mut self, ui: &mut Ui, model: &Model, client: &Client, place: &Place) {
        let info = &client.info;
        let own = info.id == model.own_id;
        let (volume, unwanted) = self
            .manpack
            .shared
            .with_settings(|s| (s.volumes.get(&info.uid).copied(), s.muted_people.contains(&info.uid)));
        let state = match client {
            c if c.whispering && !own => ", whispers to you",
            c if c.talking => ", talking",
            _ if info.silenced => ", muted for everyone",
            _ if unwanted => ", muted for you",
            _ if info.status.deafened => ", sound off",
            _ if info.status.mic_muted => ", mic off",
            _ if info.status.away => ", away",
            _ => "",
        };
        // Whoever shares our channel in a game needs the plugins we use
        let ours = model.clients.get(&model.own_id).map(|c| &c.info);
        let missing: Vec<&String> = ours
            .filter(|o| o.channel == info.channel)
            .map_or_default(|o| o.data.keys().filter(|plugin| !info.data.contains_key(*plugin)).collect());
        let response = row(
            ui,
            &format!("{}{state}", info.name),
            36.0,
            Color32::TRANSPARENT,
            |ui| {
                if unwanted {
                    ui.label(RichText::new(icon::EAR_SLASH).size(17.0).color(theme::ALERT))
                        .on_hover_text("Muted for you");
                }
                if info.silenced {
                    let text = RichText::new(icon::PROHIBIT).size(17.0).color(theme::ALERT);
                    ui.label(text).on_hover_text("Muted for everyone");
                }
                if client.whispering && !own {
                    ui.label(RichText::new("whispers to you").small().color(theme::LIVE));
                }
                if info.status.away {
                    ui.label(dim(icon::MOON).size(15.0)).on_hover_text("Away");
                }
                if info.status.deafened {
                    ui.label(RichText::new(icon::SPEAKER_SLASH).size(17.0).color(theme::ALERT));
                } else if info.status.mic_muted {
                    ui.label(RichText::new(icon::MICROPHONE_SLASH).size(17.0).color(theme::ALERT));
                } else if !client.talking
                    && let Some(ago) = self.heard.get(&info.id).map(Instant::elapsed).filter(|t| *t < HEARD_FOR)
                {
                    ui.label(dim(format!("{} s", ago.as_secs().max(1))).small());
                }
                for plugin in missing {
                    let name = self.plugin_name(plugin);
                    let hint = format!("{} does not use {name}, or it is not running.", info.name);
                    ui.label(RichText::new(format!("no {name}")).small().color(theme::ALERT)).on_hover_text(hint);
                }
                if let Some(db) = volume {
                    ui.label(dim(format!("{db:+.0} dB")).small());
                }
            },
            |ui| {
                ui.add_space((place.depth + 1) as f32 * INDENT);
                if place.arrows {
                    no_caret(ui);
                }
                person(ui, egui::Id::unique(("person", info.id)), &info.name, client.talking, 26.0);
                ui.add_space(2.0);
                let role = model.server.role(info.role).filter(|r| r.icon != 0);
                if let Some(role) = role {
                    ui.label(dim(role_icon(role.icon)).size(14.0)).on_hover_text(&role.name);
                }
                if own {
                    line(ui, RichText::new(format!("{} (you)", info.name)));
                } else {
                    line(ui, RichText::new(&info.name));
                }
            },
        );
        let may_move = model.may(Rights::MOVE);
        if may_move {
            response.interact(egui::Sense::drag()).dnd_set_drag_payload(info.id);
        }
        let highest = model.own().is_some_and(|c| model.server.rank(c.role) == 0);
        let may_give = !own && model.may(Rights::ROLES) && (highest || model.may_to(Rights::ROLES, info));
        let mut dialog = None;
        let menu = |ui: &mut Ui| {
            ui.set_width(260.0);
            line(ui, bold(&info.name, 15.0));
            if !own {
                let mut value = volume.unwrap_or(0.0);
                let label = ui.label(dim("Volume for you"));
                let slider = egui::Slider::new(&mut value, -40.0..=20.0).suffix(" dB").fixed_decimals(0);
                if ui.add(slider).labelled_by(label.id).changed() {
                    let db = Some(value.round()).filter(|v| *v != 0.0);
                    self.manpack.shared.change_settings(|s| {
                        match db {
                            Some(db) => s.volumes.insert(info.uid.clone(), db),
                            None => s.volumes.remove(&info.uid),
                        };
                    });
                }
                let mut muted = unwanted;
                if switch(ui, &mut muted, "Mute for me").changed() {
                    self.manpack.shared.change_settings(|s| {
                        if muted {
                            s.muted_people.insert(info.uid.clone());
                        } else {
                            s.muted_people.remove(&info.uid);
                        }
                    });
                }
            }
            if may_give {
                let label = ui.label(dim("Role"));
                ui.add_space(-4.0);
                let mut role = info.role;
                role_choice(ui, "role", model, &mut role, None, true).labelled_by(label.id);
                if role != info.role {
                    self.manpack.set_role(&info.uid, role);
                }
            }
            for (plugin, data) in &info.data {
                ui.label(dim(self.plugin_name(plugin)));
                ui.add_space(-4.0);
                for text in data.lines().take(8) {
                    // Without markers such as <NAME>, which plugins put around their text
                    let text = text.split(['<', '>']).max_by_key(|part| part.len()).unwrap_or_default();
                    line(ui, RichText::new(text.chars().take(60).collect::<String>()).small());
                }
            }
            if ui.button("Copy user ID").clicked() {
                ui.ctx().copy_text(info.uid.clone());
                ui.close();
            }
            if may_move && ui.button("Move...").clicked() {
                let here = model.clients.values().filter(|c| c.info.channel == info.channel);
                let people = here.map(|c| (c.info.clone(), c.info.id == info.id)).collect();
                dialog = Some(Dialog::Move { people, to: None });
                ui.close();
            }
            if model.may_to(Rights::MUTE, info) {
                let text = if info.silenced { "Let everyone hear them" } else { "Mute for everyone" };
                if ui.button(text).clicked() {
                    self.manpack.silence(info.id, !info.silenced);
                    ui.close();
                }
            }
            for (text, right, ban) in [("Kick...", Rights::KICK, false), ("Ban...", Rights::BAN, true)] {
                if model.may_to(right, info) && ui.button(text).clicked() {
                    let (client, reason, time) = (info.clone(), String::new(), Some(HOUR * 24));
                    dialog = Some(Dialog::Remove { client, ban, reason, time });
                    ui.close();
                }
            }
        };
        egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(menu);
        if dialog.is_some() {
            self.dialog = dialog;
        }
    }

    fn plugin_name(&self, id: &str) -> String {
        self.manpack.loaded_plugins().into_iter().find(|p| p.id == id).map_or_else(|| id.to_owned(), |p| p.name)
    }
}
