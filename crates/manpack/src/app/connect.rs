// SPDX-License-Identifier: MPL-2.0
//! Joining a server: the page before one is connected, and what may go wrong there

use super::App;
use crate::theme::{self, bold, dim};
use crate::widgets::{field, icon_button, line, primary_button, row, wide};
use eframe::egui::{self, Key, RichText, Ui};
use egui_phosphor::fill as icon;
use manpack_core::Connection;
use manpack_core::proto::{Invite, MAX_NAME, spaced};
use manpack_core::settings::Bookmark;

impl App {
    /// What is still missing before connecting
    pub(super) fn problem(&self) -> Option<&'static str> {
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

    pub(super) fn connect(&mut self) {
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

    pub(super) fn connect_page(&mut self, ui: &mut Ui, connection: &Connection) {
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

    pub(super) fn connecting_page(&mut self, ui: &mut Ui, address: &str, lost: Option<&str>) {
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
