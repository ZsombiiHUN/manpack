// SPDX-License-Identifier: MPL-2.0
//! Questions in front of the page

use super::App;
use crate::server_page::role_choice;
use crate::theme::dim;
use crate::widgets::{choice, primary_button, question, switch, wide};
use eframe::egui::{self, Align, Layout, Ui};
use manpack_core::proto::{ChannelId, ChannelInfo, ClientInfo, Invite, MAX_NAME, MAX_PASSWORD, MAX_REASON, MAX_TOPIC};
use manpack_core::{Connection, Model, PasswordChange, file_name};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A question in front of the page
pub(super) enum Dialog {
    Password {
        channel: ChannelInfo,
        password: String,
    },
    NewChannel {
        /// The channel we are in, if it can have others inside
        here: Option<ChannelInfo>,
        inside: bool,
        name: String,
        password: String,
    },
    Remove {
        client: ClientInfo,
        ban: bool,
        reason: String,
        /// None for good
        time: Option<Duration>,
    },
    Channel {
        info: ChannelInfo,
        password: String,
        remove_password: bool,
    },
    RemoveChannel(ChannelInfo),
    Move {
        /// Everybody in that channel, and whether to move them
        people: Vec<(ClientInfo, bool)>,
        to: Option<ChannelId>,
    },
    AdminKey(String),
    Welcome,
    /// Somebody clicked this
    Join(Invite),
    NewPlugin(PathBuf),
}

pub(super) const HOUR: Duration = Duration::from_hours(1);

const BAN_TIMES: [(Option<Duration>, &str); 4] = [
    (Some(HOUR), "1 hour"),
    (Some(Duration::from_hours(24)), "1 day"),
    (Some(Duration::from_hours(7 * 24)), "1 week"),
    (None, "For good"),
];

impl App {
    /// Asks about plugins that a mod has put into the folder.
    pub(super) fn look_for_plugins(&mut self) {
        if self.dialog.is_some() || self.plugins_checked.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        self.plugins_checked = Some(Instant::now());
        let new = self.manpack.plugin_files().into_iter().find(|path| {
            let file = file_name(path);
            self.manpack
                .shared
                .with_settings(|s| !s.known_plugins.contains(&file) && !s.enabled_plugins.contains(&file))
        });
        self.dialog = new.map(Dialog::NewPlugin);
    }

    pub(super) fn dialog_window(&mut self, ctx: &egui::Context, model: &Model) {
        let Some(dialog) = &mut self.dialog else { return };
        let mut join = None;
        // Some(true) to go on, Some(false) to give up
        let mut answer = None;
        let shown = egui::Modal::new(egui::Id::unique("dialog")).show(ctx, |ui| {
            ui.set_width(300.0);
            let (ready, action) = match dialog {
                Dialog::Password { channel, password } => {
                    ui.heading(&channel.name);
                    if question(ui, "Channel password", password, true, true) {
                        answer = Some(true);
                    }
                    (true, "Join")
                }
                Dialog::NewChannel { here, inside, name, password } => {
                    ui.heading("New channel");
                    let ready =
                        !name.trim().is_empty() && name.trim().len() <= MAX_NAME && password.len() <= MAX_PASSWORD;
                    let entered = question(ui, "Name", name, false, true)
                        | question(ui, "Password, if it should have one", password, true, false);
                    if entered && ready {
                        answer = Some(true);
                    }
                    if let Some(here) = here {
                        ui.label(dim("Where"));
                        ui.add_space(-4.0);
                        let short: String = here.name.chars().take(14).collect();
                        choice(ui, inside, &[(false, "On its own"), (true, &format!("In {short}"))]);
                    }
                    ui.label(dim("It goes away when the last person leaves.").small());
                    (ready, "Create and join")
                }
                Dialog::Remove { client, ban, reason, time } => {
                    ui.heading(format!("{} {}?", if *ban { "Ban" } else { "Kick" }, client.name));
                    if question(ui, "Reason, which they see", reason, false, true) {
                        answer = Some(true);
                    }
                    if reason.len() > MAX_REASON {
                        reason.truncate(reason.floor_char_boundary(MAX_REASON));
                    }
                    if *ban {
                        choice(ui, time, &BAN_TIMES);
                    } else {
                        ui.label(dim("They may come back."));
                    }
                    (true, if *ban { "Ban" } else { "Kick" })
                }
                Dialog::NewPlugin(path) => {
                    ui.heading("New plugin");
                    ui.label(format!("{} was added to Manpack.", file_name(path)));
                    ui.label(dim(
                        "Switch it on only if you know where it comes from: a plugin can do anything on this PC.",
                    ));
                    (true, "Switch on")
                }
                Dialog::Channel { info, password, remove_password } => {
                    let ready = channel_form(ui, model, info, password, remove_password);
                    (ready, if info.id == 0 { "Create" } else { "Save" })
                }
                Dialog::RemoveChannel(channel) => {
                    ui.heading(format!("Remove {}?", channel.name));
                    ui.label(dim("With all channels inside it. The people there go to the first channel."));
                    (true, "Remove")
                }
                Dialog::Move { people, to } => (move_form(ui, model, people, to), "Move"),
                Dialog::AdminKey(key) => {
                    ui.heading("Become an admin");
                    ui.label(dim("As long as nobody is an admin, the server shows a key when it starts."));
                    if question(ui, "Admin key", key, false, true) && !key.trim().is_empty() {
                        answer = Some(true);
                    }
                    (!key.trim().is_empty(), "Use the key")
                }
                Dialog::Join(invite) => {
                    ui.heading("Join this server?");
                    ui.label(&invite.address);
                    let elsewhere = model.connection != Connection::Offline
                        && !matches!(model.connection, Connection::Failed(_) | Connection::Untrusted { .. });
                    ui.label(dim(match elsewhere {
                        true => "You clicked an invite. Joining takes you off the server where you are now.",
                        false => "You clicked an invite. People there will see your name and hear you when you talk.",
                    }));
                    (true, "Join")
                }
                Dialog::Welcome => {
                    ui.heading(&model.server.name);
                    egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| ui.label(&model.server.welcome));
                    ui.add_space(4.0);
                    if primary_button(ui, true, "Close").clicked() {
                        answer = Some(false);
                    }
                    return;
                }
            };
            if primary_button(ui, ready, action).clicked() {
                answer = Some(true);
            }
            if wide(ui, egui::Button::new("Cancel"), 36.0).clicked() {
                answer = Some(false);
            }
        });
        if answer == Some(true) {
            match dialog {
                Dialog::Password { channel, password } => self.manpack.join_channel(channel.id, password),
                Dialog::NewChannel { here, inside, name, password } => {
                    let parent = here.as_ref().filter(|_| *inside).map_or(0, |c| c.id);
                    self.manpack.create_channel(parent, name.trim(), password);
                }
                Dialog::Remove { client, ban: true, reason, time } => self.manpack.ban(client.id, reason, *time),
                Dialog::Remove { client, reason, .. } => self.manpack.kick(client.id, reason),
                Dialog::Channel { info, password, remove_password } => {
                    let change = match (*remove_password, password.is_empty()) {
                        (true, _) => PasswordChange::Set(String::new()),
                        (false, true) => PasswordChange::Keep,
                        (false, false) => PasswordChange::Set(password.clone()),
                    };
                    self.manpack.edit_channel(info.clone(), change);
                }
                Dialog::RemoveChannel(channel) => self.manpack.remove_channel(channel.id),
                Dialog::Move { people, to } => {
                    let people = people.iter().filter(|(_, on)| *on).map(|(c, _)| c.id).collect();
                    if let Some(to) = to {
                        self.manpack.move_clients(people, *to);
                    }
                }
                Dialog::AdminKey(key) => self.manpack.use_admin_key(key),
                Dialog::Welcome => {}
                Dialog::Join(invite) => join = Some(invite.clone()),
                Dialog::NewPlugin(path) => self.manpack.switch_plugin(path, true),
            }
        }
        if let Dialog::NewPlugin(path) = dialog
            && (answer == Some(false) || shown.should_close())
        {
            let file = file_name(path);
            self.manpack.shared.change_settings(|s| {
                s.known_plugins.insert(file);
            });
        }
        if answer.is_some() || shown.should_close() {
            self.dialog = None;
        }
        if let Some(invite) = join {
            self.address.clone_from(&invite.address);
            self.password.clone_from(&invite.password);
            self.invite = Some(invite);
            // Without a name yet, the page asks for one first
            if self.problem().is_none() {
                self.settings.close();
                self.connect();
            }
        }
    }
}

pub(super) fn new_channel(parent: ChannelId) -> Dialog {
    let info = ChannelInfo { parent, bitrate: 48_000, ..ChannelInfo::default() };
    Dialog::Channel { info, password: String::new(), remove_password: false }
}

/// Everything about a permanent channel. True if it can be saved.
fn channel_form(
    ui: &mut Ui,
    model: &Model,
    info: &mut ChannelInfo,
    password: &mut String,
    remove_password: &mut bool,
) -> bool {
    ui.heading(if info.id == 0 { "New channel" } else { "Edit channel" });
    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .max_height((ui.ctx().content_rect().height() - 280.0).max(160.0))
        .show(ui, |ui| {
            // Beside the bar
            ui.set_width(ui.available_width() - 10.0);
            question(ui, "Name", &mut info.name, false, true);
            question(ui, "Topic", &mut info.topic, false, false);
            let label = if info.has_password {
                "New password (empty: stays as it is)"
            } else {
                "Password, if it should have one"
            };
            question(ui, label, password, true, false);
            if info.has_password {
                switch(ui, remove_password, "Remove the password");
            }
            ui.label(dim("Sound quality"));
            ui.add_space(-4.0);
            choice(ui, &mut info.bitrate, &[(24_000, "Low"), (48_000, "Normal"), (96_000, "High")]);
            let right = |ui: &mut Ui, label: &str, content: &mut dyn FnMut(&mut Ui) -> egui::Response| {
                ui.horizontal(|ui| {
                    let label = ui.label(label);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| content(ui).labelled_by(label.id));
                });
            };
            right(ui, "Places", &mut |ui| {
                let none = |n: f64, _| if n < 1.0 { "no limit".to_owned() } else { format!("{n:.0}") };
                ui.add(egui::DragValue::new(&mut info.max_clients).range(0..=1000).custom_formatter(none))
            });
            right(ui, "Seen by", &mut |ui| {
                role_choice(ui, "seen", model, &mut info.visible_to, Some("Everybody"), false)
            });
            right(ui, "Can talk", &mut |ui| {
                role_choice(ui, "talk", model, &mut info.speak_from, Some("Everybody"), false)
            });
            if info.visible_to != 0 || info.speak_from != 0 {
                ui.label(dim("That role and all above it.").small());
            }
            if info.id != 0 && !info.temporary {
                let own = info.id;
                let mut parent = info.parent;
                right(ui, "Inside", &mut |ui| {
                    let name = model.channels.iter().find(|c| c.id == parent).map_or("Nothing", |c| c.name.as_str());
                    let list = egui::ComboBox::from_id_salt("inside").selected_text(name).width(170.0).truncate();
                    list.show_ui(ui, |ui| {
                        ui.selectable_value(&mut parent, 0, "Nothing");
                        for (depth, c) in model.channel_tree() {
                            if !c.temporary && c.id != own {
                                ui.selectable_value(&mut parent, c.id, format!("{}{}", "   ".repeat(depth), c.name));
                            }
                        }
                    })
                    .response
                });
                info.parent = parent;
            }
            switch(ui, &mut info.push_to_talk, "Push-to-talk only");
            switch(ui, &mut info.away, "For people who are away");
        });
    !info.name.trim().is_empty()
        && info.name.trim().len() <= MAX_NAME
        && info.topic.len() <= MAX_TOPIC
        && password.len() <= MAX_PASSWORD
}

/// Who goes where. True if there is somebody and somewhere.
fn move_form(ui: &mut Ui, model: &Model, people: &mut [(ClientInfo, bool)], to: &mut Option<ChannelId>) -> bool {
    ui.heading("Move people");
    egui::ScrollArea::vertical().id_salt("people").max_height(200.0).show(ui, |ui| {
        for (client, on) in people.iter_mut() {
            switch(ui, on, &client.name);
        }
    });
    let label = ui.label(dim("To"));
    ui.add_space(-4.0);
    let name = model.channels.iter().find(|c| Some(c.id) == *to).map_or("Choose a channel", |c| c.name.as_str());
    let list = egui::ComboBox::from_id_salt("to").selected_text(name).width(ui.available_width()).truncate();
    let shown = list.show_ui(ui, |ui| {
        for (depth, c) in model.channel_tree() {
            ui.selectable_value(to, Some(c.id), format!("{}{}", "   ".repeat(depth), c.name));
        }
    });
    shown.response.labelled_by(label.id);
    to.is_some() && people.iter().any(|(_, on)| *on)
}
