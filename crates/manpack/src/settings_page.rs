use crate::theme::{self, dim};
use crate::updates::{State, Updates};
use crate::widgets::{choice, group, icon_button, level_meter, switch};
use eframe::egui::{self, RichText, Ui};
use egui_phosphor::fill as icon;
use manpack_core::device::{self, DeviceName};
use manpack_core::settings::{MicMode, Settings};
use manpack_core::{Manpack, file_name, hotkey};
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, Default, PartialEq)]
enum Tab {
    #[default]
    Audio,
    Plugins,
    Identity,
    Log,
    About,
}

#[derive(Default)]
pub struct SettingsPage {
    open: bool,
    /// The page was just opened, so the lists of devices are old
    fresh: bool,
    closing: bool,
    tab: Tab,
    inputs: Vec<DeviceName>,
    outputs: Vec<DeviceName>,
    choosing_key: bool,
}

impl SettingsPage {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Closing takes effect in `show`, which also ends the microphone test.
    pub fn toggle(&mut self) {
        if self.open {
            self.closing = true;
        } else {
            (self.open, self.fresh) = (true, true);
        }
    }

    pub fn show(&mut self, ui: &mut Ui, manpack: &Manpack, updates: &Updates) {
        if std::mem::take(&mut self.fresh) {
            (self.inputs, self.outputs) = device::list();
        }
        let mut close = std::mem::take(&mut self.closing);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            close |= icon_button(ui, icon::ARROW_LEFT, "Back", false).clicked();
            ui.heading("Settings");
        });
        let tabs = [
            (Tab::Audio, "Audio"),
            (Tab::Plugins, "Plugins"),
            (Tab::Identity, "Identity"),
            (Tab::Log, "Log"),
            (Tab::About, "About"),
        ];
        choice(ui, &mut self.tab, &tabs);
        ui.add_space(2.0);
        egui::ScrollArea::vertical().id_salt(self.tab as u8).auto_shrink(false).show(ui, |ui| match self.tab {
            Tab::Audio => self.audio(ui, manpack),
            Tab::Plugins => plugins(ui, manpack),
            Tab::Identity => identity(ui, manpack),
            Tab::Log => log(ui, manpack),
            Tab::About => about(ui, manpack, updates),
        });
        // Escape while choosing a key only ends the choice
        let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if close || (escape && !self.choosing_key) {
            self.open = false;
            manpack.shared.controls.mic_test.store(false, Relaxed);
        }
        if escape || !self.open || self.tab != Tab::Audio {
            self.choosing_key = false;
        }
    }

    fn audio(&mut self, ui: &mut Ui, manpack: &Manpack) {
        let before = manpack.shared.settings();
        let mut s = before.clone();
        let level = manpack.shared.controls.level();
        group(ui, "Devices", |ui| {
            device_choice(ui, "Microphone", &self.inputs, &mut s.input_device);
            device_choice(ui, "Speakers", &self.outputs, &mut s.output_device);
            if ui.button("Search for devices again").clicked() {
                (self.inputs, self.outputs) = device::list();
            }
            gain(ui, "Everyone's volume", &mut s.output_gain_db);
        });
        group(ui, "When to send your voice", |ui| {
            let modes = [
                (MicMode::PushToTalk, "Hold a key"),
                (MicMode::VoiceActivation, "Speak"),
                (MicMode::AlwaysOn, "Always"),
            ];
            choice(ui, &mut s.mic_mode, &modes);
            match s.mic_mode {
                MicMode::PushToTalk => self.key_choice(ui, &mut s),
                MicMode::VoiceActivation => {
                    let label = ui.label("Sensitivity");
                    ui.add_space(-4.0);
                    ui.horizontal(|ui| {
                        let mut sensitivity = 1.0 - s.voice_threshold;
                        let slider = egui::Slider::new(&mut sensitivity, 0.05..=0.95).show_value(false);
                        if ui.add(slider).labelled_by(label.id).changed() {
                            s.voice_threshold = 1.0 - sensitivity;
                        }
                        let speaking = level.speech >= s.voice_threshold;
                        let (text, color) =
                            if speaking { ("hears speech", theme::LIVE) } else { ("hears no speech", theme::DIM) };
                        ui.label(RichText::new(text).color(color));
                    });
                }
                MicMode::AlwaysOn => {
                    ui.label(dim("Everyone in your channel hears your microphone all the time."));
                }
            }
        });
        group(ui, "How you sound", |ui| {
            switch(ui, &mut s.echo_cancellation, "Remove the sound of my speakers");
            switch(ui, &mut s.noise_suppression, "Remove background noise");
            switch(ui, &mut s.auto_gain, "Adjust my volume automatically");
            gain(ui, "Microphone volume", &mut s.mic_gain_db);
            let test = &manpack.shared.controls.mic_test;
            let mut testing = test.load(Relaxed);
            if switch(ui, &mut testing, "Listen to myself").changed() {
                test.store(testing, Relaxed);
            }
            level_meter(ui, ui.available_width(), level.db, theme::LIVE);
        });
        ui.add_space(8.0);
        if s != before {
            manpack.shared.change_settings(|current: &mut Settings| *current = s);
        }
    }

    fn key_choice(&mut self, ui: &mut Ui, s: &mut Settings) {
        ui.horizontal(|ui| {
            ui.label("Key");
            let text = if self.choosing_key {
                "Press a key or mouse button...".into()
            } else {
                hotkey::name(s.push_to_talk_key)
            };
            if ui.button(text).on_hover_text("Click to change").clicked() {
                self.choosing_key = true;
            }
        });
        if self.choosing_key {
            ui.ctx().request_repaint();
            if let Some(key) = hotkey::pressed() {
                s.push_to_talk_key = key;
                self.choosing_key = false;
            }
        }
    }
}

fn gain(ui: &mut Ui, label: &str, db: &mut f32) {
    let label = ui.label(label);
    ui.add_space(-4.0);
    ui.scope(|ui| {
        // Leaves room for the number
        ui.spacing_mut().slider_width = (ui.available_width() - 86.0).max(80.0);
        ui.add(egui::Slider::new(db, -20.0..=20.0).suffix(" dB").fixed_decimals(0)).labelled_by(label.id);
    });
}

fn device_choice(ui: &mut Ui, label: &str, devices: &[DeviceName], chosen: &mut Option<String>) {
    let label_id = ui.label(label).id;
    ui.add_space(-4.0);
    let name = match chosen {
        None => "Windows default",
        Some(id) => devices.iter().find(|d| d.id == *id).map_or("Not connected", |d| &d.name),
    }
    .to_owned();
    let list = egui::ComboBox::from_id_salt(label).selected_text(name).width(ui.available_width()).truncate();
    let shown = list.show_ui(ui, |ui| {
        ui.selectable_value(chosen, None, "Windows default");
        for device in devices {
            ui.selectable_value(chosen, Some(device.id.clone()), &device.name);
        }
    });
    shown.response.labelled_by(label_id);
}

fn plugins(ui: &mut Ui, manpack: &Manpack) {
    ui.add_space(4.0);
    ui.label(dim(
        "Plugins connect Manpack to games. Only switch on plugins you trust: they can do anything on this PC.",
    ));
    let loaded = manpack.loaded_plugins();
    let enabled = manpack.shared.with_settings(|s| s.enabled_plugins.clone());
    let files = manpack.plugin_files();
    group(ui, "Installed", |ui| {
        if files.is_empty() {
            ui.label(dim("No plugins yet. Put their DLL files in the folder below."));
        }
        for path in files {
            let file = file_name(&path);
            let info = loaded.iter().find(|p| p.path == path);
            let mut on = enabled.contains(&file);
            let title = info.map_or(file.clone(), |i| format!("{} {}", i.name, i.version));
            if switch(ui, &mut on, &title).changed() {
                manpack.switch_plugin(&path, on);
            }
            match info {
                Some(info) if !info.author.is_empty() => {
                    ui.label(dim(format!("{file}, by {}", info.author)).small());
                }
                None if on => {
                    ui.label(RichText::new("Not running. The log says why.").small().color(theme::ALERT));
                }
                _ => {}
            }
        }
    });
    group(ui, "Plugin folder", |ui| {
        copyable(ui, &manpack.shared.profile.plugins().display().to_string(), "Copy folder path");
    });
}

fn identity(ui: &mut Ui, manpack: &Manpack) {
    ui.add_space(4.0);
    ui.label(dim("Servers recognise you by a key on this PC. There is no account and no password."));
    group(ui, "Your user ID", |ui| {
        ui.label("Safe to share, for example with a server's owner.");
        copyable(ui, &manpack.uid(), "Copy user ID");
    });
    group(ui, "Moving to another PC", |ui| {
        ui.label("Copy this file there to stay the same user. Never give it to anyone.");
        copyable(ui, &manpack.shared.profile.folder().join("identity.key").display().to_string(), "Copy file path");
    });
}

fn about(ui: &mut Ui, manpack: &Manpack, updates: &Updates) {
    group(ui, &format!("Manpack {}", env!("CARGO_PKG_VERSION")), |ui| {
        let (text, can_check) = match updates.state() {
            State::NotInstalled => ("Updates come only with the installed version.".to_owned(), false),
            State::Off => ("Not checked for updates.".to_owned(), true),
            State::Checking => ("Checking for updates...".to_owned(), false),
            State::Newest => ("This is the newest version.".to_owned(), true),
            State::Downloading(version) => (format!("Downloading version {version}..."), false),
            State::Ready(asset) => (format!("Version {} is ready.", asset.Version), false),
            State::Failed => ("Could not check for updates. The log says why.".to_owned(), true),
        };
        ui.label(text);
        if can_check && ui.button("Check now").clicked() {
            updates.check_now();
        }
        let mut automatic = manpack.shared.with_settings(|s| s.automatic_updates);
        if switch(ui, &mut automatic, "Download updates automatically").changed() {
            manpack.shared.change_settings(|s| s.automatic_updates = automatic);
        }
    });
    group(ui, "Licence", |ui| {
        ui.label("Free software under the Mozilla Public License 2.0.");
        copyable(ui, "https://github.com/ZsombiiHUN/manpack", "Copy address");
    });
}

fn log(ui: &mut Ui, manpack: &Manpack) {
    let text = manpack.shared.log_lines().join("\n");
    if ui.button("Copy the log").clicked() {
        ui.ctx().copy_text(text.clone());
    }
    egui::Frame::new().fill(theme::BACKGROUND).corner_radius(8.0).inner_margin(12.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(RichText::new(text).monospace()).wrap());
    });
}

fn copyable(ui: &mut Ui, text: &str, button: &str) {
    ui.add(egui::Label::new(RichText::new(text).monospace().color(theme::DIM)).wrap());
    if ui.button(button).clicked() {
        ui.ctx().copy_text(text.to_owned());
    }
}
