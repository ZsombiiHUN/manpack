// SPDX-License-Identifier: MPL-2.0
use crate::links::Request;
use crate::server_page::{self, ServerPage, role_choice};
use crate::settings_page::SettingsPage;
use crate::talk_window::TalkWindow;
use crate::theme::{self, bold, dim};
use crate::updates::{State, Updates};
use crate::widgets::{
    caret, choice, field, icon_button, level_meter, line, no_caret, person, primary_button, question, role_icon, row,
    switch, wide,
};
use eframe::egui::{self, Align, Color32, Key, Layout, RichText, Ui};
use egui_phosphor::fill as icon;
use manpack_core::proto::{
    ChannelId, ChannelInfo, ClientId, ClientInfo, Invite, MAX_NAME, MAX_PASSWORD, MAX_REASON, MAX_TOPIC, Rights, spaced,
};
use manpack_core::settings::{Bookmark, MicMode};
use manpack_core::{Client, Connection, Manpack, Model, PasswordChange, file_name};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// How long a name shows when its owner last spoke
const HEARD_FOR: Duration = Duration::from_secs(60);

/// How long the button says that it copied something
const COPIED_FOR: Duration = Duration::from_secs(2);

/// From this many channels and people on, the list has a search field.
const SEARCH_FROM: usize = 16;

/// A question in front of the page
enum Dialog {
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

const HOUR: Duration = Duration::from_hours(1);
const BAN_TIMES: [(Option<Duration>, &str); 4] = [
    (Some(HOUR), "1 hour"),
    (Some(Duration::from_hours(24)), "1 day"),
    (Some(Duration::from_hours(7 * 24)), "1 week"),
    (None, "For good"),
];

/// Per level, in points
const INDENT: f32 = 18.0;

/// Where a channel's row stands in the list
struct Place {
    depth: usize,
    /// Some channel in the list has an arrow, so all rows leave room for one
    arrows: bool,
    /// It has channels inside, so it can be folded
    folds: bool,
    folded: bool,
    /// People in the channels folded away
    hidden: usize,
}

pub struct App {
    manpack: Manpack,
    name: String,
    address: String,
    password: String,
    /// The invite that the address and the password come from
    invite: Option<Invite>,
    /// From other copies that were started, for example by clicking an invite
    requests: Receiver<Request>,
    /// When an invite was last copied
    copied: Option<Instant>,
    settings: SettingsPage,
    server: ServerPage,
    talk_window: TalkWindow,
    /// When each person was last talking
    heard: HashMap<ClientId, Instant>,
    /// The connection is already in the list of recent servers
    remembered: bool,
    dialog: Option<Dialog>,
    /// Channels whose inner channels are hidden
    folded: HashSet<ChannelId>,
    search: String,
    updates: Updates,
    plugins_checked: Option<Instant>,
}

impl App {
    pub fn new(ctx: &egui::Context, manpack: Manpack, connect_to: Option<&str>, requests: Receiver<Request>) -> Self {
        theme::apply(ctx);
        let ctx = ctx.clone();
        let _ = manpack.shared.repaint.set(Box::new(move || ctx.request_repaint()));
        let updates = Updates::start(manpack.shared.clone());
        let settings = manpack.shared.settings();
        let mut last = settings.last_server;
        if let Some(address) = connect_to
            && address != last.address
        {
            // Never hand one server's password to another
            last = Bookmark { address: address.to_owned(), password: String::new() };
        }
        let invite = connect_to.and_then(Invite::parse);
        if let Some(Invite { address, password, .. }) = invite.clone() {
            last = Bookmark { address, password };
        }
        let mut app = Self {
            name: settings.name,
            address: last.address,
            password: last.password,
            invite,
            requests,
            copied: None,
            manpack,
            settings: SettingsPage::default(),
            server: ServerPage::default(),
            talk_window: TalkWindow::default(),
            heard: HashMap::new(),
            remembered: false,
            dialog: None,
            folded: HashSet::new(),
            search: String::new(),
            updates,
            plugins_checked: None,
        };
        // Without a name yet, the page asks for one first
        if connect_to.is_some() && app.problem().is_none() {
            app.connect();
        }
        app
    }

    /// What is still missing before connecting
    fn problem(&self) -> Option<&'static str> {
        if self.name.trim().is_empty() {
            Some("Enter the name others will see.")
        } else if self.name.trim().len() > MAX_NAME {
            Some("That name is too long.")
        } else if self.address.contains("://") {
            Some("That invite link is not complete. Copy all of it, from manpack:// to the end.")
        } else if manpack_core::parse_address(&self.address).is_none() {
            Some("Paste an invite link, or enter an address such as voice.example.com or 192.168.1.20:24800.")
        } else {
            None
        }
    }

    fn connect(&mut self) {
        let (name, address, password) =
            (self.name.trim().to_owned(), self.address.trim().to_owned(), self.password.clone());
        if let Some(invite) = self.invite.as_ref().filter(|i| i.address == address) {
            self.manpack.expect(invite);
        }
        self.manpack.shared.change_settings(|s| {
            s.name = name;
            s.last_server = Bookmark { address: address.clone(), password: password.clone() };
        });
        self.manpack.connect(&address, &password);
    }

    fn connect_page(&mut self, ui: &mut Ui, connection: &Connection) {
        ui.add_space(16.0);
        ui.label(bold("Join a server", 24.0));
        ui.add_space(4.0);
        match connection {
            Connection::Failed(reason) => {
                notice(ui, |ui| {
                    ui.label(bold("Could not stay connected", 14.5).color(theme::ALERT));
                    ui.label(reason);
                });
            }
            Connection::Untrusted { address, remembered, fingerprint } => {
                self.changed_server(ui, address, remembered, fingerprint);
            }
            _ => {}
        }
        let mut enter = false;
        for (label, value, secret) in [
            ("Your name", &mut self.name, false),
            ("Server address or invite link", &mut self.address, false),
            ("Server password, if it has one", &mut self.password, true),
        ] {
            let label = ui.label(dim(label));
            ui.add_space(-4.0);
            let response = ui.add(field(value, secret)).labelled_by(label.id);
            enter |= response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        }
        if let Some(invite) = Invite::parse(&self.address) {
            self.address.clone_from(&invite.address);
            self.password.clone_from(&invite.password);
            self.invite = Some(invite);
        }
        ui.add_space(4.0);
        let problem = self.problem();
        let clicked = primary_button(ui, problem.is_none(), "Connect").clicked();
        if (clicked || enter) && problem.is_none() {
            self.connect();
        }
        if let Some(problem) = problem {
            ui.label(dim(problem));
        }
        self.recent_servers(ui);
    }

    /// Another server answered than the one we know. Stands above the fields.
    fn changed_server(&mut self, ui: &mut Ui, address: &str, remembered: &str, fingerprint: &str) {
        notice(ui, |ui| {
            ui.label(bold("This is not the server you know", 14.5).color(theme::ALERT));
            ui.label(format!("Manpack remembers another server at {address} and has not connected."));
            if manpack_core::is_this_pc(address) {
                ui.label("This address is your own PC, so that is normal if you started another server here.");
                ui.label("Compare the fingerprint with the one your server shows when it starts.");
            } else {
                ui.label(
                    "That is normal if its owner set it up again. If not, somebody may be pretending to be the server.",
                );
                ui.label("Ask the owner for the fingerprint. The server shows it when it starts.");
            }
            ui.columns_const(|columns: &mut [Ui; 2]| {
                for (ui, (title, value)) in columns.iter_mut().zip([("Remembered", remembered), ("Now", fingerprint)]) {
                    ui.label(dim(title));
                    ui.add_space(-4.0);
                    ui.add(egui::Label::new(RichText::new(four_lines(value)).monospace()).extend());
                }
            });
            if wide(ui, egui::Button::new("Do not connect"), 36.0).clicked() {
                self.manpack.disconnect();
            }
            if wide(ui, egui::Button::new("\"Now\" is right, connect"), 36.0).clicked() {
                self.manpack.trust(address, fingerprint);
                self.connect();
            }
        });
    }

    fn recent_servers(&mut self, ui: &mut Ui) {
        let recent = self.manpack.shared.with_settings(|s| s.recent_servers.clone());
        if recent.is_empty() {
            return;
        }
        ui.add_space(14.0);
        ui.label(bold("Recent servers", 14.5));
        ui.spacing_mut().item_spacing.y = 4.0;
        for server in recent {
            let mut forget = false;
            let label = format!("Join {}, {}", server.name, server.server.address);
            let response = row(
                ui,
                &label,
                50.0,
                theme::CARD,
                |ui| forget = icon_button(ui, icon::TRASH, &format!("Forget {}", server.name), false).clicked(),
                |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.add_space(6.0);
                        line(ui, bold(&server.name, 14.5));
                        line(ui, dim(&server.server.address).small());
                    });
                },
            );
            if forget {
                self.manpack
                    .shared
                    .change_settings(|s| s.recent_servers.retain(|r| r.server.address != server.server.address));
            } else if response.clicked() {
                self.address = server.server.address;
                self.password = server.server.password;
                if self.problem().is_none() {
                    self.connect();
                }
            }
        }
    }

    fn connecting_page(&mut self, ui: &mut Ui, address: &str, lost: Option<&str>) {
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() / 2.0 - 100.0).max(24.0));
            ui.add(egui::Spinner::new().size(32.0).color(theme::DIM));
            ui.add_space(8.0);
            ui.heading(if lost.is_some() { "Reconnecting" } else { "Connecting" });
            ui.label(dim(address));
            if let Some(reason) = lost {
                ui.label(RichText::new(reason).color(theme::ALERT));
            }
            ui.add_space(8.0);
            if ui.button("Cancel").clicked() {
                self.manpack.disconnect();
            }
        });
    }

    fn server_header(&mut self, ui: &mut Ui, model: &Model) {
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

    fn channel_page(&mut self, ui: &mut Ui, model: &Model) {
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

    fn client_row(&mut self, ui: &mut Ui, model: &Model, client: &Client, place: &Place) {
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

    fn own_controls(&mut self, ui: &mut Ui, model: &Model, online: bool) {
        let controls = &self.manpack.shared.controls;
        let (muted, deafened) = (controls.mic_muted.load(Relaxed), controls.deafened.load(Relaxed));
        let live = controls.transmitting.load(Relaxed);
        let level = controls.level();
        let devices = manpack_core::lock(&self.manpack.shared.devices).clone();
        if let State::Ready(asset) = self.updates.state() {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Restart").clicked() && self.updates.install(&self.manpack.shared) {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        line(ui, RichText::new(format!("Version {} is ready", asset.Version)));
                    });
                });
            });
        }
        if let Some(text) = self.manpack.shared.notice() {
            let fill = if text.starts_with("Warning") { theme::ALERT_FILL } else { theme::RAISED };
            egui::Frame::new().fill(fill).corner_radius(8.0).inner_margin(10.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(text);
            });
        }
        for (what, state) in [("Microphone", devices.input), ("Speakers", devices.output)] {
            if let Err(e) = state {
                ui.label(RichText::new(format!("{what}: {e}")).color(theme::ALERT));
            }
        }
        let (name, key) = self.manpack.shared.with_settings(|s| (s.name.clone(), s.hotkeys.talk.clone()));
        let mode = self.manpack.shared.view().mic_mode;
        let whisper = controls.whispering.load(Relaxed);
        let (text, color) = if muted {
            ("Microphone off".to_owned(), theme::ALERT)
        } else if live && whisper {
            let count = self.manpack.shared.whisper_reach(controls.whisper.load(Relaxed));
            let people = if count == 1 { "1 person".to_owned() } else { format!("{count} people") };
            (format!("Whispering to {people}"), theme::LIVE)
        } else if live {
            ("Transmitting".to_owned(), theme::LIVE)
        } else if !online {
            ("Not connected".to_owned(), theme::DIM)
        } else if let Some(reason) = model.speechless() {
            (reason.to_owned(), theme::ALERT)
        } else {
            let text = match mode {
                MicMode::PushToTalk if key.0.is_empty() => "No talk key yet, see Settings, Keys".to_owned(),
                MicMode::PushToTalk => format!("Hold {key} to talk"),
                MicMode::VoiceActivation => "Speak to talk".to_owned(),
                MicMode::AlwaysOn => "Always on".to_owned(),
            };
            (text, theme::DIM)
        };
        ui.horizontal(|ui| {
            ui.set_min_height(44.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if icon_button(ui, icon::GEAR_SIX, "Settings", false).clicked() {
                    self.settings.toggle();
                }
                let (symbol, label) = match deafened {
                    true => (icon::SPEAKER_SLASH, "Sound on"),
                    false => (icon::SPEAKER_HIGH, "Sound off"),
                };
                if icon_button(ui, symbol, label, deafened).clicked() {
                    self.manpack.set_deafened(!deafened);
                }
                let (symbol, label) = match muted {
                    true => (icon::MICROPHONE_SLASH, "Unmute mic"),
                    false => (icon::MICROPHONE, "Mute mic"),
                };
                if icon_button(ui, symbol, label, muted).clicked() {
                    self.manpack.set_mic_muted(!muted);
                }
                ui.add_space(8.0);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    person(ui, egui::Id::unique("own person"), &name, live, 36.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.add_space(2.0);
                        line(ui, bold(if name.is_empty() { "No name yet" } else { &name }, 14.5));
                        line(ui, RichText::new(text).small().color(color));
                        ui.add_space(3.0);
                        let ink = if live { theme::LIVE } else { theme::DIM };
                        level_meter(ui, ui.available_width(), level.db, ink);
                    });
                });
            });
        });
    }

    /// Asks about plugins that a mod has put into the folder.
    fn look_for_plugins(&mut self) {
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

    fn dialog_window(&mut self, ctx: &egui::Context, model: &Model) {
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

fn new_channel(parent: ChannelId) -> Dialog {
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

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.show(ui);
    }
}

impl App {
    /// Everything in the window
    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        while let Ok(request) = self.requests.try_recv() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            if let Request::Join(invite) = request {
                self.dialog = Some(Dialog::Join(invite));
            }
        }
        let model = self.manpack.shared.model();
        let online = model.connection == Connection::Online;
        if online && !self.remembered {
            let uid = model.server_uid.clone();
            // Again only when there is something new in it
            let seen = self.manpack.shared.with_settings(|s| s.welcomes.get(&uid) == Some(&model.server.welcome));
            if !seen && !model.server.welcome.is_empty() {
                self.dialog = Some(Dialog::Welcome);
                self.manpack.shared.change_settings(|s| drop(s.welcomes.insert(uid, model.server.welcome.clone())));
            }
            self.manpack.shared.change_settings(|s| s.remember_server(&model.server.name));
        }
        self.remembered = online;
        let now = Instant::now();
        self.heard.retain(|id, _| model.clients.contains_key(id));
        self.heard.extend(model.clients.values().filter(|c| c.talking).map(|c| (c.info.id, now)));

        // Whoever has a name was here before
        let setup = model.connection == Connection::Offline
            && !self.settings.is_open()
            && !self.manpack.shared.with_settings(|s| s.set_up || !s.name.is_empty());
        let bar = egui::Frame::new().fill(theme::CARD).inner_margin(egui::Margin::symmetric(12, 8));
        egui::Panel::bottom("own").frame(bar).show_separator_line(false).show(ui, |ui| {
            if !setup {
                self.own_controls(ui, &model, online);
            } else if primary_button(ui, true, "Done").clicked() {
                self.settings.finish_setup(&self.manpack);
            }
        });
        let page = egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::symmetric(12, 6));
        if self.settings.is_open() {
            egui::CentralPanel::default()
                .frame(page)
                .show(ui, |ui| self.settings.show(ui, &self.manpack, &self.updates));
        } else if self.server.is_open() && online {
            egui::CentralPanel::default().frame(page).show(ui, |ui| self.server.show(ui, &self.manpack, &model));
        } else {
            if online {
                egui::Panel::top("server").frame(page).show(ui, |ui| self.server_header(ui, &model));
            }
            egui::CentralPanel::default().frame(page).show(ui, |ui| match &model.connection {
                Connection::Online => self.channel_page(ui, &model),
                Connection::Connecting { address, lost } => self.connecting_page(ui, address, lost.as_deref()),
                Connection::Offline if setup => {
                    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                        self.settings.first_setup(ui, &self.manpack);
                    });
                }
                connection => {
                    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.connect_page(ui, connection));
                }
            });
        }
        if !online {
            if !matches!(self.dialog, Some(Dialog::NewPlugin(_) | Dialog::Join(_))) {
                self.dialog = None;
            }
            self.folded.clear();
            self.server.close();
        }
        self.look_for_plugins();
        self.dialog_window(&ctx, &model);
        self.talk_window.show(&ctx, &self.manpack, &model);
        // For the level meter. Behind a game only the seconds since somebody spoke move on; whatever else changes
        // asks for a new picture itself.
        if !ctx.input(|i| i.viewport().minimized.unwrap_or(false)) {
            let pace = if ctx.input(|i| i.focused) { 50 } else { 1000 };
            ctx.request_repaint_after(Duration::from_millis(pace));
        }
    }
}

/// A fingerprint in a narrow column
fn four_lines(fingerprint: &str) -> String {
    let groups = spaced(fingerprint);
    let groups: Vec<_> = groups.split(' ').collect();
    groups.chunks(4).map(|line| line.join(" ")).collect::<Vec<_>>().join("\n")
}

/// Something went wrong and the user should read it
fn notice<T>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> T) {
    egui::Frame::new().fill(theme::ALERT_FILL).corner_radius(8.0).inner_margin(12.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        content(ui);
    });
}
