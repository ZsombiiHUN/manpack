// SPDX-License-Identifier: MPL-2.0
//! For people with rights: the server's settings, its roles, who has them, and who is banned.

use crate::theme::{self, bold, dim};
use crate::widgets::{
    choice, field, group, icon_button, line, primary_button, question, role_icon, role_label, switch,
};
use eframe::egui::{self, Align, Layout, RichText, Ui};
use egui_phosphor::fill as icon;
use manpack_core::proto::{
    BanInfo, MAX_PASSWORD, MAX_ROLES, MAX_WELCOME, PersonInfo, ROLE_ICONS, Rights, RoleId, RoleInfo, ServerInfo,
    duration_text, unix_time,
};
use manpack_core::{Manpack, Model, PasswordChange};

#[derive(Clone, Copy, Default, PartialEq)]
enum Tab {
    #[default]
    Server,
    Roles,
    People,
    Bans,
}

#[derive(Default)]
pub struct ServerPage {
    open: bool,
    tab: Tab,
    /// The server's settings as they were when somebody began to change them, and as they are to be
    draft: Option<(ServerInfo, ServerInfo)>,
    password: String,
    remove_password: bool,
    /// The same for roles
    roles: Option<(Vec<RoleInfo>, Vec<RoleInfo>)>,
    /// The one whose rights are shown
    chosen: usize,
}

/// What each right is called in the window, and what it means
const RIGHTS: [(Rights, &str, &str); 11] = [
    (Rights::KICK, "Kick people", ""),
    (Rights::BAN, "Ban people", ""),
    (Rights::MOVE, "Move people", "Into another channel. Others also without its password"),
    (Rights::MUTE, "Mute people for everyone", ""),
    (Rights::CHANNELS, "Manage channels", "Make, change and remove them"),
    (Rights::ENTER, "Join every channel", "Also full ones and those with a password"),
    (Rights::CREATE, "Make temporary channels", "They go away when the last person leaves"),
    (Rights::WHISPER, "Whisper", "Talk to people in other channels"),
    (Rights::PRIORITY, "Priority speaker", "The others get quieter while they talk"),
    (Rights::ROLES, "Give roles", "Only those below their own"),
    (Rights::SERVER, "Server settings", "Also changes the roles below their own"),
];

impl ServerPage {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// Whether there is anything on this page for us
    pub fn is_for(model: &Model) -> bool {
        [Rights::SERVER, Rights::ROLES, Rights::BAN].iter().any(|r| model.may(*r))
    }

    pub fn open(&mut self, manpack: &Manpack, model: &Model) {
        self.close();
        self.open = true;
        if model.may(Rights::ROLES) {
            manpack.list_people();
        }
        if model.may(Rights::BAN) {
            manpack.list_bans();
        }
    }

    pub fn show(&mut self, ui: &mut Ui, manpack: &Manpack, model: &Model) {
        let mut close = ui.input(|i| i.key_pressed(egui::Key::Escape));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            close |= icon_button(ui, icon::ARROW_LEFT, "Back", false).clicked();
            ui.heading("Server");
        });
        let tabs = [
            (Tab::Server, "Settings", Rights::SERVER),
            (Tab::Roles, "Roles", Rights::SERVER),
            (Tab::People, "People", Rights::ROLES),
            (Tab::Bans, "Bans", Rights::BAN),
        ];
        let tabs: Vec<_> =
            tabs.into_iter().filter(|(.., right)| model.may(*right)).map(|(t, name, _)| (t, name)).collect();
        // Somebody may have taken the right away meanwhile
        let Some((first, _)) = tabs.first() else { return self.close() };
        if !tabs.iter().any(|(t, _)| *t == self.tab) {
            self.tab = *first;
        }
        choice(ui, &mut self.tab, &tabs);
        ui.add_space(2.0);
        egui::ScrollArea::vertical().id_salt(("server", self.tab as u8)).auto_shrink(false).show(ui, |ui| {
            match self.tab {
                Tab::Server => self.settings(ui, manpack, model),
                Tab::Roles => self.roles(ui, manpack, model),
                Tab::People => people(ui, manpack, model),
                Tab::Bans => bans(ui, manpack, &model.bans),
            }
            ui.add_space(8.0);
        });
        if close {
            self.close();
        }
    }

    fn settings(&mut self, ui: &mut Ui, manpack: &Manpack, model: &Model) {
        let (before, info) = self.draft.get_or_insert_with(|| (model.server.clone(), model.server.clone()));
        group(ui, "What people see", |ui| {
            question(ui, "Name", &mut info.name, false, false);
            let label = ui.label(dim("Welcome message"));
            ui.add_space(-4.0);
            let text = egui::TextEdit::multiline(&mut info.welcome).desired_rows(3).desired_width(f32::INFINITY);
            ui.add(text.char_limit(MAX_WELCOME / 2).margin(egui::vec2(10.0, 9.0))).labelled_by(label.id);
        });
        group(ui, "Who can come in", |ui| {
            let label = if info.has_password { "New password (empty: stays as it is)" } else { "Password" };
            question(ui, label, &mut self.password, true, false);
            if info.has_password {
                switch(ui, &mut self.remove_password, "Remove the password");
            }
            number(ui, "Places", &mut info.max_clients, 1..=1000, "");
        });
        group(ui, "Channels", |ui| {
            switch(ui, &mut info.temporary_channels, "People can make temporary channels");
            number(ui, "Move people who are away after", &mut info.away_minutes, 0..=600, " min");
            let there = model.channels.iter().any(|c| c.away);
            ui.label(
                dim(match (info.away_minutes, there) {
                    (0, _) => "0 switches this off.",
                    (_, true) => "Nobody is moved while a game uses Manpack.",
                    (_, false) => "No channel is marked for people who are away yet. Right-click one to edit it.",
                })
                .small(),
            );
        });
        let password = match (self.remove_password, self.password.is_empty()) {
            (true, _) => PasswordChange::Set(String::new()),
            (false, true) => PasswordChange::Keep,
            (false, false) => PasswordChange::Set(self.password.clone()),
        };
        let changed = before != info || password != PasswordChange::Keep;
        let ready = changed && !info.name.trim().is_empty() && self.password.len() <= MAX_PASSWORD;
        ui.add_space(8.0);
        if primary_button(ui, ready, "Save").clicked() {
            manpack.edit_server(info.clone(), password);
            (self.draft, self.remove_password) = (None, false);
            self.password.clear();
        } else if !changed && *before != model.server {
            // Saved, or changed by somebody else
            self.draft = None;
        }
        if changed {
            ui.label(dim("Everybody who is here now stays, also with a new password.").small());
        }
    }

    fn roles(&mut self, ui: &mut Ui, manpack: &Manpack, model: &Model) {
        let (before, roles) =
            self.roles.get_or_insert_with(|| (model.server.roles.clone(), model.server.roles.clone()));
        let own = model.own().map_or(usize::MAX, |c| model.server.rank(c.role));
        // Only what is below; the highest role can change the names of all, itself included
        let editable = |n: usize| own == 0 || n > own;
        self.chosen = self.chosen.min(roles.len().saturating_sub(1));
        group(ui, "Highest first", |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            for (n, role) in roles.iter().enumerate() {
                let fill = if n == self.chosen { ui.visuals().selection.bg_fill } else { theme::RAISED };
                let button =
                    egui::Button::new(role_label(role)).fill(fill).min_size(egui::vec2(ui.available_width(), 32.0));
                if ui.add(button).clicked() {
                    self.chosen = n;
                }
            }
            let room = roles.len() < MAX_ROLES && own < roles.len() - 1;
            if ui.add_enabled(room, egui::Button::new("Add a role")).clicked() {
                let at = roles.len() - 1;
                let name =
                    (1..=MAX_ROLES).map(|n| format!("New role {n}")).find(|name| roles.iter().all(|r| r.name != *name));
                let rights = roles.last().map_or(Rights::NONE, |r| r.rights);
                roles.insert(at, RoleInfo { id: 0, name: name.unwrap_or_default(), icon: 0, rights });
                self.chosen = at;
            }
        });
        let (chosen, last) = (self.chosen, roles.len() - 1);
        let mut act = None;
        if let Some(role) = roles.get_mut(chosen) {
            let title = role.name.clone();
            group(ui, &title, |ui| {
                ui.add_enabled_ui(editable(chosen), |ui| {
                    question(ui, "Name", &mut role.name, false, false);
                    ui.horizontal_wrapped(|ui| {
                        for (n, name) in ROLE_ICONS.iter().enumerate() {
                            let n = n as u8;
                            let symbol = if n == 0 { icon::PROHIBIT } else { role_icon(n) };
                            let button = egui::Button::new(RichText::new(symbol).size(17.0)).selected(role.icon == n);
                            let response = ui.add(button).on_hover_text(*name);
                            response.widget_info(|| {
                                egui::WidgetInfo::selected(egui::accesskit::Role::Button, true, role.icon == n, *name)
                            });
                            if response.clicked() {
                                role.icon = n;
                            }
                        }
                    });
                    if chosen == last {
                        ui.label(dim("For everybody who has no other role.").small());
                    }
                    if chosen == 0 {
                        ui.label(dim("May do everything.").small());
                        return;
                    }
                    for (right, name, hint) in RIGHTS {
                        ui.add_enabled_ui(model.may(right), |ui| {
                            let mut on = role.rights.has(right);
                            let response = switch(ui, &mut on, name);
                            if response.changed() {
                                role.rights = if on { role.rights.with(right) } else { role.rights.without(right) };
                            }
                            if !hint.is_empty() {
                                response.on_hover_text(hint);
                            }
                        });
                    }
                    if chosen != last {
                        ui.horizontal(|ui| {
                            let up = chosen > 1 && editable(chosen - 1);
                            if ui.add_enabled(up, egui::Button::new("Move up")).clicked() {
                                act = Some(Act::Swap(chosen - 1));
                            }
                            if ui.add_enabled(chosen + 1 < last, egui::Button::new("Move down")).clicked() {
                                act = Some(Act::Swap(chosen + 1));
                            }
                            if ui.button("Remove").clicked() {
                                act = Some(Act::Remove);
                            }
                        });
                    }
                });
            });
        }
        match act {
            Some(Act::Swap(with)) => {
                roles.swap(chosen, with);
                self.chosen = with;
            }
            Some(Act::Remove) => drop(roles.remove(chosen)),
            None => {}
        }
        ui.add_space(8.0);
        let changed = before != roles;
        if primary_button(ui, changed && roles.iter().all(|r| !r.name.trim().is_empty()), "Save").clicked() {
            manpack.edit_roles(roles.clone());
            self.roles = None;
        } else if !changed && *before != model.server.roles {
            // Somebody else changed them, or the server has answered
            self.roles = None;
        }
    }
}

enum Act {
    Swap(usize),
    Remove,
}

fn number(ui: &mut Ui, label: &str, value: &mut u16, range: std::ops::RangeInclusive<u16>, unit: &str) {
    ui.horizontal(|ui| {
        let label = ui.label(label);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(egui::DragValue::new(value).range(range).suffix(unit)).labelled_by(label.id);
        });
    });
}

/// A list of roles to choose from. `none` is what 0 is called, if there is such a choice.
pub fn role_choice(
    ui: &mut Ui,
    id: &str,
    model: &Model,
    role: &mut RoleId,
    none: Option<&str>,
    only_lower: bool,
) -> egui::Response {
    let name = match (*role, none) {
        (0, Some(none)) => none.to_owned(),
        _ => model.server.role(*role).map_or_default(|r| r.name.clone()),
    };
    let own = model.own().map_or(0, |c| c.role);
    let list = egui::ComboBox::from_id_salt(id).selected_text(name).width(170.0).truncate();
    list.show_ui(ui, |ui| {
        if let Some(none) = none {
            ui.selectable_value(role, 0, none);
        }
        for r in &model.server.roles {
            if !only_lower || model.server.rank(own) == 0 || model.server.outranks(own, r.id) {
                ui.selectable_value(role, r.id, role_label(r));
            }
        }
    })
    .response
}

fn people(ui: &mut Ui, manpack: &Manpack, model: &Model) {
    ui.add_space(4.0);
    ui.label(dim("To give somebody a role, click them in the channel list."));
    let mut people: Vec<&PersonInfo> = model.people.iter().collect();
    people.sort_by_cached_key(|p| (model.server.rank(p.role), p.name.to_lowercase()));
    group(ui, "People with a role", |ui| {
        if people.is_empty() {
            ui.label(dim("Nobody."));
        }
        for person in people {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let own = model.own();
                    let own_rank = own.map_or(usize::MAX, |c| model.server.rank(c.role));
                    let lower = own_rank == 0 || model.server.rank(person.role) > own_rank;
                    let me = own.is_some_and(|c| c.uid == person.uid);
                    let mut role = person.role;
                    ui.add_enabled_ui(lower && !me, |ui| role_choice(ui, &person.uid, model, &mut role, None, true));
                    if role != person.role {
                        manpack.set_role(&person.uid, role);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let short = person.uid.get(..12).unwrap_or_default();
                        line(ui, RichText::new(if person.name.is_empty() { short } else { &person.name }));
                    });
                });
            });
        }
    });
}

fn bans(ui: &mut Ui, manpack: &Manpack, bans: &[BanInfo]) {
    group(ui, "Banned people", |ui| {
        if bans.is_empty() {
            ui.label(dim("Nobody is banned."));
        }
        for ban in bans {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Lift ban").clicked() {
                        manpack.unban(&ban.uid);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            line(ui, bold(&ban.name, 14.5));
                            let time = ban.until.map_or("for good".to_owned(), |until| {
                                format!("for another {}", duration_text(until.saturating_sub(unix_time())))
                            });
                            let by = if ban.by.is_empty() { String::new() } else { format!(", by {}", ban.by) };
                            line(ui, dim(format!("{time}{by}")).small());
                            if !ban.reason.is_empty() {
                                line(ui, dim(&ban.reason).small());
                            }
                        });
                    });
                });
            });
        }
    });
}

/// A search field for long lists
pub fn search(ui: &mut Ui, text: &mut String) {
    ui.add(field(text, false).hint_text("Find a channel or a person"));
}
