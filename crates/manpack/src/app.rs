use crate::settings_window::SettingsWindow;
use crate::theme;
use eframe::egui::{self, Align, Color32, Key, Layout, RichText, Sense, Ui};
use manpack_core::proto::{ChannelInfo, MAX_NAME};
use manpack_core::settings::{Bookmark, MicMode};
use manpack_core::{Connection, Manpack, Model, hotkey};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

pub struct App {
    manpack: Manpack,
    name: String,
    address: String,
    password: String,
    settings: SettingsWindow,
    show_log: bool,
    /// The channel whose password is being typed
    unlocking: Option<(ChannelInfo, String)>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, manpack: Manpack, connect_to: Option<String>) -> Self {
        theme::apply(&cc.egui_ctx);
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
            settings: SettingsWindow::default(),
            show_log: false,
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
        ui.add_space(24.0);
        ui.heading("Join a server");
        ui.add_space(8.0);
        let mut enter = false;
        for (label, value, secret) in [
            ("Your name", &mut self.name, false),
            ("Server address", &mut self.address, false),
            ("Server password, if it has one", &mut self.password, true),
        ] {
            let label = ui.label(RichText::new(label).color(theme::DIM));
            let field = egui::TextEdit::singleline(value)
                .password(secret)
                .margin(egui::vec2(8.0, 7.0))
                .desired_width(f32::INFINITY);
            let response = ui.add(field).labelled_by(label.id);
            enter |= response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        }
        ui.add_space(6.0);
        let problem = self.problem();
        let button = egui::Button::new(RichText::new("Connect").strong()).min_size(egui::vec2(120.0, 34.0));
        let clicked = ui.add_enabled(problem.is_none(), button).clicked();
        if (clicked || enter) && problem.is_none() {
            self.connect();
        }
        if let Some(problem) = problem {
            ui.label(RichText::new(problem).color(theme::DIM));
        }
        ui.add_space(8.0);
        match connection {
            Connection::Failed(reason) => {
                ui.label(RichText::new(format!("Could not stay connected: {reason}")).color(theme::ALERT));
            }
            Connection::Untrusted { address, fingerprint } => {
                ui.label(RichText::new("This server's identity has changed").strong().color(theme::ALERT));
                ui.label(
                    "It may have been reinstalled, or somebody may be intercepting your connection. \
                     Ask the server's owner whether this is its fingerprint:",
                );
                ui.add(egui::Label::new(RichText::new(fingerprint).monospace()).wrap());
                if ui.button("The fingerprint is right, connect").clicked() {
                    self.manpack.trust(address, fingerprint);
                    self.connect();
                }
            }
            _ => {}
        }
    }

    fn channel_page(&mut self, ui: &mut Ui, model: &Model) {
        let own_channel = model.own_channel().map(|c| c.id);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for channel in &model.channels {
                let here = own_channel == Some(channel.id);
                let mut members: Vec<_> = model.clients.values().filter(|c| c.info.channel == channel.id).collect();
                members.sort_by_key(|c| c.info.name.to_lowercase());
                let mut title = RichText::new(&channel.name).size(16.0);
                if here {
                    title = title.strong();
                }
                let count = match (members.len(), channel.has_password) {
                    (0, false) => String::new(),
                    (0, true) => "password".into(),
                    (n, false) => n.to_string(),
                    (n, true) => format!("password, {n}"),
                };
                let row = row(ui, here, Sense::click(), |ui| {
                    ui.label(title);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(count).color(theme::DIM));
                    });
                });
                row.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Join {}", channel.name))
                });
                if !here && row.on_hover_text("Click to join").clicked() {
                    if channel.has_password {
                        self.unlocking = Some((channel.clone(), String::new()));
                    } else {
                        self.manpack.join_channel(channel.id, "");
                    }
                }
                for client in members {
                    self.client_row(ui, model, client);
                }
                ui.add_space(6.0);
            }
        });
    }

    fn client_row(&self, ui: &mut Ui, model: &Model, client: &manpack_core::Client) {
        let own = client.info.id == model.own_id;
        let response = row(ui, false, Sense::click(), |ui| {
            ui.add_space(14.0);
            let (dot, _) = ui.allocate_exact_size(egui::vec2(10.0, 18.0), Sense::hover());
            if client.talking {
                ui.painter().circle_filled(dot.center(), 5.0, theme::LIVE);
            } else {
                ui.painter().circle_stroke(dot.center(), 4.0, egui::Stroke::new(1.5, theme::HOVER));
            }
            let mut name = RichText::new(&client.info.name);
            if client.talking {
                name = name.color(theme::LIVE);
            }
            ui.label(name);
            if own {
                ui.label(RichText::new("you").small().color(theme::DIM));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if client.info.deafened {
                    ui.label(RichText::new("sound off").small().color(theme::ALERT));
                } else if client.info.mic_muted {
                    ui.label(RichText::new("mic off").small().color(theme::ALERT));
                }
                if let Some(db) = self.manpack.shared.with_settings(|s| s.volumes.get(&client.info.uid).copied()) {
                    ui.label(RichText::new(format!("{db:+.0} dB")).small().color(theme::DIM));
                }
            });
        });
        response.widget_info(|| {
            let state = if client.talking { ", talking" } else { "" };
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{}{state}", client.info.name))
        });
        let menu = |ui: &mut Ui| {
            ui.set_min_width(230.0);
            if !own {
                let mut db = self.manpack.shared.with_settings(|s| s.volumes.get(&client.info.uid).copied());
                let mut value = db.unwrap_or(0.0);
                ui.label("Volume for you");
                if ui.add(egui::Slider::new(&mut value, -40.0..=20.0).suffix(" dB").fixed_decimals(0)).changed() {
                    db = Some(value.round()).filter(|v| *v != 0.0);
                    self.manpack.shared.change_settings(|s| {
                        match db {
                            Some(db) => s.volumes.insert(client.info.uid.clone(), db),
                            None => s.volumes.remove(&client.info.uid),
                        };
                    });
                }
                ui.separator();
            }
            for (plugin, data) in &client.info.data {
                let first_line = data.lines().next().unwrap_or_default();
                let short: String = first_line.chars().take(60).collect();
                ui.label(RichText::new(format!("{plugin}: {short}")).small().color(theme::DIM));
            }
            if ui.button("Copy user ID").clicked() {
                ui.ctx().copy_text(client.info.uid.clone());
                ui.close();
            }
        };
        egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(menu);
    }

    fn own_controls(&mut self, ui: &mut Ui) {
        let controls = &self.manpack.shared.controls;
        let (muted, deafened) = (controls.mic_muted.load(Relaxed), controls.deafened.load(Relaxed));
        let live = controls.transmitting.load(Relaxed);
        let level = controls.level();
        ui.add_space(8.0);
        let (mode, key) = self.manpack.shared.with_settings(|s| (s.mic_mode, s.push_to_talk_key));
        let (text, color) = if muted {
            ("Microphone off".to_owned(), theme::ALERT)
        } else if live {
            ("Transmitting".to_owned(), theme::LIVE)
        } else {
            let text = match mode {
                MicMode::PushToTalk => format!("Hold {} to talk", hotkey::name(key)),
                MicMode::VoiceActivation => "Speak to talk".to_owned(),
                MicMode::AlwaysOn => "Always on".to_owned(),
            };
            (text, theme::DIM)
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(text).color(color));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                level_meter(ui, level.db, if live { theme::LIVE } else { theme::DIM });
            });
        });
        ui.horizontal(|ui| {
            if toggle(ui, muted, "Mute mic", "Unmute mic").clicked() {
                self.manpack.set_mic_muted(!muted);
            }
            if toggle(ui, deafened, "Sound off", "Sound on").clicked() {
                self.manpack.set_deafened(!deafened);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Settings").clicked() {
                    self.settings.open(&self.manpack);
                }
                if ui.selectable_label(self.show_log, "Log").clicked() {
                    self.show_log = !self.show_log;
                }
            });
        });
        let devices = manpack_core::lock(&self.manpack.shared.devices).clone();
        for (what, state) in [("Microphone", devices.input), ("Speakers", devices.output)] {
            if let Err(e) = state {
                ui.label(RichText::new(format!("{what}: {e}")).color(theme::ALERT));
            }
        }
        ui.add_space(6.0);
    }

    fn password_window(&mut self, ctx: &egui::Context) {
        let Some((channel, password)) = &mut self.unlocking else { return };
        let mut answer = None;
        let shown = egui::Modal::new(egui::Id::unique("channel password")).show(ctx, |ui| {
            ui.set_width(280.0);
            ui.heading(&channel.name);
            let label = ui.label("Channel password");
            let field = ui.add(egui::TextEdit::singleline(password).password(true)).labelled_by(label.id);
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if !field.has_focus() && !enter {
                field.request_focus();
            }
            ui.horizontal(|ui| {
                if ui.button("Join").clicked() || enter {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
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
        egui::Panel::bottom("own").show(ui, |ui| self.own_controls(ui));
        if self.show_log {
            egui::Panel::bottom("log").resizable(true).default_size(140.0).show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
                    let text = self.manpack.shared.log_lines().join("\n");
                    ui.add(egui::Label::new(RichText::new(text).monospace()).wrap());
                });
            });
        }
        if model.connection == Connection::Online {
            egui::Panel::top("server").show(ui, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.heading(&model.server_name);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Leave").clicked() {
                            self.manpack.disconnect();
                        }
                        if let Some(ping) = self.manpack.shared.ping() {
                            ui.label(RichText::new(format!("{ping} ms")).color(theme::DIM));
                        }
                    });
                });
                ui.add_space(4.0);
            });
        }
        egui::CentralPanel::default().show(ui, |ui| match &model.connection {
            Connection::Online => self.channel_page(ui, &model),
            Connection::Connecting { address, lost } => {
                ui.add_space(24.0);
                ui.heading(if lost.is_some() { "Reconnecting" } else { "Connecting" });
                ui.label(address);
                if let Some(reason) = lost {
                    ui.label(RichText::new(reason).color(theme::ALERT));
                }
                ui.spinner();
                if ui.button("Cancel").clicked() {
                    self.manpack.disconnect();
                }
            }
            connection => self.connect_page(ui, connection),
        });
        self.password_window(&ctx);
        self.settings.show(&ctx, &self.manpack);
        // For the level meter; nothing moves while the window is hidden
        if !ctx.input(|i| i.viewport().minimized.unwrap_or(false)) {
            let pace = if ctx.input(|i| i.focused) { 50 } else { 200 };
            ctx.request_repaint_after(Duration::from_millis(pace));
        }
    }
}

/// A full-width row that lights up under the mouse.
fn row(ui: &mut Ui, marked: bool, sense: Sense, content: impl FnOnce(&mut Ui)) -> egui::Response {
    let size = egui::vec2(ui.available_width(), 28.0);
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let fill = if response.hovered() || response.has_focus() {
        theme::HOVER
    } else if marked {
        theme::RAISED
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 3.0, fill);
    let inner = egui::UiBuilder::new()
        .max_rect(rect.shrink2(egui::vec2(8.0, 0.0)))
        .layout(Layout::left_to_right(Align::Center));
    let mut child = ui.new_child(inner);
    // The row itself takes the clicks
    child.style_mut().interaction.selectable_labels = false;
    content(&mut child);
    response
}

fn toggle(ui: &mut Ui, active: bool, off: &str, on: &str) -> egui::Response {
    let text = RichText::new(if active { on } else { off });
    ui.button(if active { text.color(theme::ALERT) } else { text })
}

/// From -60 to 0 dB
pub fn level_meter(ui: &mut Ui, db: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(120.0, 8.0), Sense::hover());
    ui.painter().rect_filled(rect, 2.0, theme::BACKGROUND);
    let share = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let filled = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * share, rect.height()));
    ui.painter().rect_filled(filled, 2.0, color);
}
