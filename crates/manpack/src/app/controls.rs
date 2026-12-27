// SPDX-License-Identifier: MPL-2.0
//! The bar at the bottom: our own microphone, sound and settings

use super::App;
use crate::theme::{self, bold};
use crate::updates::State;
use crate::widgets::{icon_button, level_meter, line, person};
use eframe::egui::{self, Align, Layout, RichText, Ui};
use egui_phosphor::fill as icon;
use manpack_core::Model;
use manpack_core::settings::MicMode;
use std::sync::atomic::Ordering::Relaxed;

impl App {
    pub(super) fn own_controls(&mut self, ui: &mut Ui, model: &Model, online: bool) {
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
}
