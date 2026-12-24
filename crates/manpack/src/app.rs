use crate::settings_page::SettingsPage;
use crate::theme::{self, bold, dim};
use crate::widgets::{icon_button, level_meter, line, person, primary_button, row, wide};
use eframe::egui::{self, Align, Color32, Key, Layout, RichText, Ui};
use egui_phosphor::fill as icon;
use manpack_core::proto::{ChannelInfo, ClientId, MAX_NAME};
use manpack_core::settings::{Bookmark, MicMode};
use manpack_core::{Client, Connection, Manpack, Model, hotkey};
use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

/// How long a name shows when its owner last spoke
const HEARD_FOR: Duration = Duration::from_secs(60);

pub struct App {
    manpack: Manpack,
    name: String,
    address: String,
    password: String,
    settings: SettingsPage,
    /// When each person was last talking
    heard: HashMap<ClientId, Instant>,
    /// The connection is already in the list of recent servers
    remembered: bool,
    /// The channel whose password is being typed
    unlocking: Option<(ChannelInfo, String)>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, manpack: Manpack, connect_to: Option<String>) -> Self {
        theme::apply(&cc.egui_ctx);
        theme::color_title_bar(cc);
        let ctx = cc.egui_ctx.clone();
        let _ = manpack.shared.repaint.set(Box::new(move || ctx.request_repaint()));
        let settings = manpack.shared.settings();
        let mut last = settings.last_server;
        if let Some(address) = &connect_to
            && *address != last.address
        {
            // Never hand one server's password to another
            last = Bookmark { address: address.clone(), password: String::new() };
        }
        let mut app = Self {
            name: settings.name,
            address: last.address,
            password: last.password,
            manpack,
            settings: SettingsPage::default(),
            heard: HashMap::new(),
            remembered: false,
            unlocking: None,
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
        } else if manpack_core::parse_address(&self.address).is_none() {
            Some("Enter the server's address, for example voice.example.com or 192.168.1.20:24800.")
        } else {
            None
        }
    }

    fn connect(&mut self) {
        let (name, address, password) =
            (self.name.trim().to_owned(), self.address.trim().to_owned(), self.password.clone());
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
            Connection::Untrusted { address, fingerprint } => {
                notice(ui, |ui| {
                    ui.label(bold("This server's identity has changed", 14.5).color(theme::ALERT));
                    ui.label(
                        "It may have been reinstalled, or somebody may be intercepting your connection. \
                         Ask the server's owner whether this is its fingerprint:",
                    );
                    ui.add(egui::Label::new(RichText::new(fingerprint).monospace()).wrap());
                    if ui.button("The fingerprint is right, connect").clicked() {
                        self.manpack.trust(address, fingerprint);
                        self.connect();
                    }
                });
            }
            _ => {}
        }
        let mut enter = false;
        for (label, value, secret) in [
            ("Your name", &mut self.name, false),
            ("Server address", &mut self.address, false),
            ("Server password, if it has one", &mut self.password, true),
        ] {
            let label = ui.label(dim(label));
            ui.add_space(-4.0);
            let response = ui.add(field(value, secret)).labelled_by(label.id);
            enter |= response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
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

    fn server_header(&self, ui: &mut Ui, model: &Model) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.set_min_height(44.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icon::SIGN_OUT, "Leave", false).clicked() {
                    self.manpack.disconnect();
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    line(ui, bold(&model.server_name, 19.0));
                    let people = match model.clients.len() {
                        1 => "Only you".to_owned(),
                        n => format!("{n} people"),
                    };
                    let delay = match self.manpack.shared.ping() {
                        None => String::new(),
                        Some(0) => ", under 1 ms away".to_owned(),
                        Some(ms) => format!(", {ms} ms away"),
                    };
                    line(ui, dim(people + &delay).small());
                });
            });
        });
        ui.add_space(4.0);
    }

    fn channel_page(&mut self, ui: &mut Ui, model: &Model) {
        let own_channel = model.own_channel().map(|c| c.id);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for channel in &model.channels {
                let here = own_channel == Some(channel.id);
                let mut members: Vec<_> = model.clients.values().filter(|c| c.info.channel == channel.id).collect();
                members.sort_by_key(|c| c.info.name.to_lowercase());
                let ink = if here || !members.is_empty() { theme::TEXT } else { theme::DIM };
                let label = format!("Join {}", channel.name);
                let fill = if here { theme::CARD } else { Color32::TRANSPARENT };
                let response = row(
                    ui,
                    &label,
                    36.0,
                    fill,
                    |ui| {
                        if !members.is_empty() {
                            ui.label(dim(members.len().to_string()).small());
                        }
                    },
                    |ui| {
                        let symbol = if channel.has_password { icon::LOCK_KEY } else { icon::USERS };
                        ui.label(dim(symbol).size(17.0));
                        line(ui, bold(&channel.name, 15.0).color(ink));
                    },
                );
                if !here {
                    let hint = if channel.has_password { "Click to join, needs a password" } else { "Click to join" };
                    if response.on_hover_text(hint).clicked() {
                        if channel.has_password {
                            self.unlocking = Some((channel.clone(), String::new()));
                        } else {
                            self.manpack.join_channel(channel.id, "");
                        }
                    }
                }
                for client in members {
                    self.client_row(ui, model, client);
                }
                ui.add_space(8.0);
            }
        });
    }

    fn client_row(&self, ui: &mut Ui, model: &Model, client: &Client) {
        let info = &client.info;
        let own = info.id == model.own_id;
        let volume = self.manpack.shared.with_settings(|s| s.volumes.get(&info.uid).copied());
        let state = match (client.talking, info.deafened, info.mic_muted) {
            (true, ..) => ", talking",
            (_, true, _) => ", sound off",
            (_, _, true) => ", mic off",
            _ => "",
        };
        let response = row(
            ui,
            &format!("{}{state}", info.name),
            36.0,
            Color32::TRANSPARENT,
            |ui| {
                if info.deafened {
                    ui.label(RichText::new(icon::SPEAKER_SLASH).size(17.0).color(theme::ALERT));
                } else if info.mic_muted {
                    ui.label(RichText::new(icon::MICROPHONE_SLASH).size(17.0).color(theme::ALERT));
                } else if !client.talking
                    && let Some(ago) = self.heard.get(&info.id).map(Instant::elapsed).filter(|t| *t < HEARD_FOR)
                {
                    ui.label(dim(format!("{} s", ago.as_secs().max(1))).small());
                }
                if let Some(db) = volume {
                    ui.label(dim(format!("{db:+.0} dB")).small());
                }
            },
            |ui| {
                ui.add_space(18.0);
                person(ui, egui::Id::unique(("person", info.id)), &info.name, client.talking, 26.0);
                ui.add_space(2.0);
                if own {
                    line(ui, RichText::new(format!("{} (you)", info.name)));
                } else {
                    line(ui, RichText::new(&info.name));
                }
            },
        );
        let menu = |ui: &mut Ui| {
            ui.set_min_width(240.0);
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
            }
            for (plugin, data) in &info.data {
                let first_line = data.lines().next().unwrap_or_default();
                let short: String = first_line.chars().take(60).collect();
                ui.label(dim(format!("{plugin}: {short}")).small());
            }
            if ui.button("Copy user ID").clicked() {
                ui.ctx().copy_text(info.uid.clone());
                ui.close();
            }
        };
        egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(menu);
    }

    fn own_controls(&mut self, ui: &mut Ui, online: bool) {
        let controls = &self.manpack.shared.controls;
        let (muted, deafened) = (controls.mic_muted.load(Relaxed), controls.deafened.load(Relaxed));
        let live = controls.transmitting.load(Relaxed);
        let level = controls.level();
        let devices = manpack_core::lock(&self.manpack.shared.devices).clone();
        for (what, state) in [("Microphone", devices.input), ("Speakers", devices.output)] {
            if let Err(e) = state {
                ui.label(RichText::new(format!("{what}: {e}")).color(theme::ALERT));
            }
        }
        let (name, mode, key) = self.manpack.shared.with_settings(|s| (s.name.clone(), s.mic_mode, s.push_to_talk_key));
        let (text, color) = if muted {
            ("Microphone off".to_owned(), theme::ALERT)
        } else if live {
            ("Transmitting".to_owned(), theme::LIVE)
        } else if !online {
            ("Not connected".to_owned(), theme::DIM)
        } else {
            let text = match mode {
                MicMode::PushToTalk => format!("Hold {} to talk", hotkey::name(key)),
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

    fn password_window(&mut self, ctx: &egui::Context) {
        let Some((channel, password)) = &mut self.unlocking else { return };
        let mut answer = None;
        let shown = egui::Modal::new(egui::Id::unique("channel password")).show(ctx, |ui| {
            ui.set_width(280.0);
            ui.heading(&channel.name);
            let label = ui.label(dim("Channel password"));
            let field = ui.add(field(password, true)).labelled_by(label.id);
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if !field.has_focus() && !enter {
                field.request_focus();
            }
            if primary_button(ui, true, "Join").clicked() || enter {
                answer = Some(true);
            }
            if wide(ui, egui::Button::new("Cancel"), 36.0).clicked() {
                answer = Some(false);
            }
        });
        if answer == Some(true) {
            self.manpack.join_channel(channel.id, password);
        }
        if answer.is_some() || shown.should_close() {
            self.unlocking = None;
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let model = self.manpack.shared.with_model(Model::clone);
        let online = model.connection == Connection::Online;
        if online && !self.remembered {
            self.manpack.shared.change_settings(|s| s.remember_server(&model.server_name));
        }
        self.remembered = online;
        let now = Instant::now();
        self.heard.retain(|id, _| model.clients.contains_key(id));
        self.heard.extend(model.clients.values().filter(|c| c.talking).map(|c| (c.info.id, now)));

        let bar = egui::Frame::new().fill(theme::CARD).inner_margin(egui::Margin::symmetric(12, 8));
        egui::Panel::bottom("own").frame(bar).show_separator_line(false).show(ui, |ui| self.own_controls(ui, online));
        let page = egui::Frame::new().fill(theme::PANEL).inner_margin(egui::Margin::symmetric(12, 6));
        if self.settings.is_open() {
            egui::CentralPanel::default().frame(page).show(ui, |ui| self.settings.show(ui, &self.manpack));
        } else {
            if online {
                egui::Panel::top("server").frame(page).show(ui, |ui| self.server_header(ui, &model));
            }
            egui::CentralPanel::default().frame(page).show(ui, |ui| match &model.connection {
                Connection::Online => self.channel_page(ui, &model),
                Connection::Connecting { address, lost } => self.connecting_page(ui, address, lost.as_deref()),
                connection => {
                    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.connect_page(ui, connection));
                }
            });
        }
        self.password_window(&ctx);
        // For the level meter; nothing moves while the window is hidden
        if !ctx.input(|i| i.viewport().minimized.unwrap_or(false)) {
            let pace = if ctx.input(|i| i.focused) { 50 } else { 200 };
            ctx.request_repaint_after(Duration::from_millis(pace));
        }
    }
}

fn field(value: &mut String, secret: bool) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(value).password(secret).margin(egui::vec2(10.0, 9.0)).desired_width(f32::INFINITY)
}

/// Something went wrong and the user should read it
fn notice(ui: &mut Ui, content: impl FnOnce(&mut Ui)) {
    egui::Frame::new().fill(theme::ALERT_FILL).corner_radius(8.0).inner_margin(12.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        content(ui);
    });
}
