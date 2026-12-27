// SPDX-License-Identifier: MPL-2.0
//! The server we are on: its name, its menu and its channels

use super::App;
use super::dialogs::{Dialog, new_channel};
use crate::server_page::{self, ServerPage};
use crate::theme::{self, bold, dim};
use crate::widgets::{caret, icon_button, line, no_caret, row};
use eframe::egui::{self, Align, Color32, Layout, RichText, Ui};
use egui_phosphor::fill as icon;
use manpack_core::proto::{ChannelId, ChannelInfo, ClientId, Rights};
use manpack_core::{Client, Model};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long the button says that it copied something
const COPIED_FOR: Duration = Duration::from_secs(2);

/// From this many channels and people on, the list has a search field.
const SEARCH_FROM: usize = 16;

/// Per level, in points
pub(super) const INDENT: f32 = 18.0;

/// Where a channel's row stands in the list
pub(super) struct Place {
    pub(super) depth: usize,
    /// Some channel in the list has an arrow, so all rows leave room for one
    pub(super) arrows: bool,
    /// It has channels inside, so it can be folded
    folds: bool,
    folded: bool,
    /// People in the channels folded away
    hidden: usize,
}

impl App {
    pub(super) fn server_header(&mut self, ui: &mut Ui, model: &Model) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.set_min_height(44.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icon::SIGN_OUT, "Leave", false).clicked() {
                    self.manpack.disconnect();
                }
                if let Some(invite) = self.manpack.invite() {
                    let copied = self.copied.is_some_and(|at| at.elapsed() < COPIED_FOR);
                    let (symbol, text) = match (copied, invite.password.is_empty()) {
                        (true, _) => (icon::CHECK, "Copied"),
                        (false, true) => (icon::LINK, "Copy invite link"),
                        (false, false) => (icon::LINK, "Copy invite link, with the password in it"),
                    };
                    if icon_button(ui, symbol, text, false).clicked() {
                        ui.ctx().copy_text(invite.to_string());
                        self.copied = Some(Instant::now());
                    }
                }
                if model.server.temporary_channels
                    && model.may(Rights::CREATE)
                    && icon_button(ui, icon::PLUS, "New temporary channel", false).clicked()
                {
                    // Temporary channels cannot contain others
                    let here = model.own_channel().filter(|c| !c.temporary).cloned();
                    self.dialog =
                        Some(Dialog::NewChannel { here, inside: false, name: String::new(), password: String::new() });
                }
                self.server_menu(ui, model);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    line(ui, bold(&model.server.name, 19.0));
                    let people = match model.clients.len() {
                        1 => "Only you".to_owned(),
                        n => format!("{n} people"),
                    };
                    let delay = match self.manpack.shared.ping() {
                        None => String::new(),
                        Some(0) => ", under 1 ms away".to_owned(),
                        Some(ms) => format!(", {ms} ms away"),
                    };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        ui.label(RichText::new(icon::SHIELD_CHECK).small().color(theme::LIVE))
                            .on_hover_text("Voices are encrypted from person to person. The server cannot listen.");
                        line(ui, dim(people + &delay).small());
                    });
                });
            });
        });
        if model.channels.len() + model.clients.len() >= SEARCH_FROM {
            server_page::search(ui, &mut self.search);
        } else {
            self.search.clear();
        }
        ui.add_space(4.0);
    }

    /// What is needed only now and then
    fn server_menu(&mut self, ui: &mut Ui, model: &Model) {
        let admins = model.clients.values().any(|c| model.server.rank(c.info.role) == 0);
        let manage = ServerPage::is_for(model);
        let channels = model.may(Rights::CHANNELS);
        let welcome = !model.server.welcome.is_empty();
        if admins && !manage && !channels && !welcome {
            return;
        }
        let button = icon_button(ui, icon::DOTS_THREE_VERTICAL, "Server menu", false);
        egui::Popup::menu(&button).show(|ui| {
            ui.set_min_width(190.0);
            if manage && ui.button("Manage server").clicked() {
                self.server.open(&self.manpack, model);
            }
            if channels && ui.button("New permanent channel").clicked() {
                self.dialog = Some(new_channel(0));
            }
            if welcome && ui.button("Welcome message").clicked() {
                self.dialog = Some(Dialog::Welcome);
            }
            if !admins && ui.button("Use admin key").clicked() {
                self.dialog = Some(Dialog::AdminKey(String::new()));
            }
        });
    }

    pub(super) fn channel_page(&mut self, ui: &mut Ui, model: &Model) {
        let mut members: HashMap<ChannelId, Vec<&Client>> = HashMap::new();
        for client in model.clients.values() {
            members.entry(client.info.channel).or_default().push(client);
        }
        members.values_mut().for_each(|m| m.sort_by_cached_key(|c| c.info.name.to_lowercase()));
        let tree = model.channel_tree();
        let wanted = self.search.trim().to_lowercase();
        let arrows = wanted.is_empty() && tree.iter().any(|(depth, _)| *depth > 0);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let mut shown = 0;
            let mut at = 0;
            while let Some(&(depth, channel)) = tree.get(at) {
                let inner = tree[at + 1..].iter().take_while(|(d, _)| *d > depth).count();
                let folded = self.folded.contains(&channel.id) && wanted.is_empty();
                let mut people = members.get(&channel.id).cloned().unwrap_or_default();
                let below = &tree[at + 1..=at + inner];
                let hidden = match folded {
                    true => below.iter().filter_map(|(_, c)| members.get(&c.id)).map(Vec::len).sum(),
                    false => 0,
                };
                at += if folded { inner + 1 } else { 1 };
                if !wanted.is_empty() && !channel.name.to_lowercase().contains(&wanted) {
                    people.retain(|c| c.info.name.to_lowercase().contains(&wanted));
                    if people.is_empty() {
                        continue;
                    }
                }
                let depth = if wanted.is_empty() { depth } else { 0 };
                let place = Place { depth, arrows, folds: inner > 0 && wanted.is_empty(), folded, hidden };
                self.channel_row(ui, model, channel, &people, &place);
                for client in people {
                    self.client_row(ui, model, client, &place);
                }
                shown += 1;
                ui.add_space(4.0);
            }
            if shown == 0 {
                ui.label(dim("Nothing found."));
            }
        });
    }

    fn channel_row(&mut self, ui: &mut Ui, model: &Model, channel: &ChannelInfo, people: &[&Client], place: &Place) {
        let here = model.clients.get(&model.own_id).is_some_and(|c| c.info.channel == channel.id);
        let count = people.len() + place.hidden;
        let limit = channel.max_clients as usize;
        let ink = if here || count > 0 { theme::TEXT } else { theme::DIM };
        let fill = if here { theme::CARD } else { Color32::TRANSPARENT };
        let mut fold = false;
        let response = row(
            ui,
            &format!("Join {}", channel.name),
            36.0,
            fill,
            |ui| {
                if limit > 0 {
                    ui.label(dim(format!("{count}/{limit}")).small());
                } else if count > 0 {
                    ui.label(dim(count.to_string()).small());
                }
            },
            |ui| {
                ui.add_space(place.depth as f32 * INDENT);
                if place.folds {
                    let label = format!("{} {}", if place.folded { "Unfold" } else { "Fold" }, channel.name);
                    fold = caret(ui, !place.folded, &label).clicked();
                } else if place.arrows {
                    no_caret(ui);
                }
                let symbol = match channel {
                    c if c.has_password => icon::LOCK_KEY,
                    c if c.away => icon::MOON,
                    c if c.visible_to != 0 => icon::EYE_SLASH,
                    c if c.temporary => icon::CLOCK,
                    c if c.speak_from != 0 => icon::MEGAPHONE,
                    _ => icon::USERS,
                };
                ui.label(dim(symbol).size(17.0));
                ui.label(bold(&channel.name, 15.0).color(ink));
                if !channel.topic.is_empty() {
                    line(ui, dim(&channel.topic).small());
                }
            },
        );
        if fold {
            if !self.folded.remove(&channel.id) {
                self.folded.insert(channel.id);
            }
            return;
        }
        let mut hint = channel.topic.clone();
        if !hint.is_empty() {
            hint.push('\n');
        }
        let locked = channel.has_password && !model.may(Rights::ENTER);
        hint += match (here, locked) {
            (true, _) => "You are here",
            (_, true) => "Click to join, needs a password",
            _ => "Click to join",
        };
        let role = |id| model.server.role(id).map_or("?", |r| r.name.as_str());
        if channel.visible_to != 0 {
            hint.push_str("\nHidden from everybody below ");
            hint.push_str(role(channel.visible_to));
        }
        if channel.speak_from != 0 {
            hint.push_str("\nOnly this role and above can talk here: ");
            hint.push_str(role(channel.speak_from));
        }
        if channel.push_to_talk {
            hint += "\nPush-to-talk only";
        }
        if channel.away {
            hint += "\nNobody can talk here";
        }
        if channel.temporary {
            hint += "\nGoes away when the last person leaves";
        }
        let (may_edit, may_move) = (model.may(Rights::CHANNELS), model.may(Rights::MOVE));
        if may_edit {
            hint += "\nRight-click to change it";
        }
        if may_move && let Some(client) = response.dnd_release_payload::<ClientId>() {
            self.manpack.move_clients(vec![*client], channel.id);
        }
        if may_move && response.dnd_hover_payload::<ClientId>().is_some() {
            let stroke = egui::Stroke::new(1.5, theme::LIVE);
            ui.painter().rect_stroke(response.rect, 6.0, stroke, egui::StrokeKind::Inside);
        }
        if may_edit || (may_move && !people.is_empty()) {
            egui::Popup::context_menu(&response).show(|ui| {
                ui.set_min_width(190.0);
                if may_move && !people.is_empty() && ui.button("Move the people here...").clicked() {
                    let people = people.iter().map(|c| (c.info.clone(), true)).collect();
                    self.dialog = Some(Dialog::Move { people, to: None });
                }
                if !may_edit {
                    return;
                }
                if ui.button("Edit...").clicked() {
                    self.dialog = Some(Dialog::Channel {
                        info: channel.clone(),
                        password: String::new(),
                        remove_password: false,
                    });
                }
                if !channel.temporary && ui.button("New channel inside...").clicked() {
                    self.dialog = Some(new_channel(channel.id));
                }
                for (text, up) in [("Move up", true), ("Move down", false)] {
                    if ui.button(text).clicked() {
                        self.manpack.shift_channel(channel.id, up);
                    }
                }
                if ui.button("Remove...").clicked() {
                    self.dialog = Some(Dialog::RemoveChannel(channel.clone()));
                }
            });
        }
        if response.on_hover_text(hint).clicked() && !here {
            if locked {
                self.dialog = Some(Dialog::Password { channel: channel.clone(), password: String::new() });
            } else {
                self.manpack.join_channel(channel.id, "");
            }
        }
    }
}
