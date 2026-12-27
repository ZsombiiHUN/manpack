// SPDX-License-Identifier: MPL-2.0
//! The window: what is in it, and which page shows

mod channels;
mod connect;
mod controls;
mod dialogs;
mod people;

use crate::links::Request;
use crate::server_page::ServerPage;
use crate::settings_page::SettingsPage;
use crate::talk_window::TalkWindow;
use crate::theme::{self};
use crate::updates::Updates;
use crate::widgets::primary_button;
use dialogs::Dialog;
use eframe::egui::{self, Ui};
use manpack_core::proto::{ChannelId, ClientId, Invite};
use manpack_core::settings::Bookmark;
use manpack_core::{Connection, Manpack};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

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

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.show(ui);
    }
}
