use crate::{app::level_meter, theme};
use eframe::egui::{self, RichText, Ui};
use manpack_core::device::{self, DeviceName};
use manpack_core::settings::{MicMode, Settings};
use manpack_core::{Manpack, file_name, hotkey};
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, Default, PartialEq)]
enum Page {
    #[default]
    Audio,
    Plugins,
    Identity,
}

#[derive(Default)]
pub struct SettingsWindow {
    open: bool,
    page: Page,
    inputs: Vec<DeviceName>,
    outputs: Vec<DeviceName>,
    choosing_key: bool,
}

impl SettingsWindow {
    pub fn open(&mut self, _: &Manpack) {
        self.open = true;
        (self.inputs, self.outputs) = device::list();
    }

    pub fn show(&mut self, ctx: &egui::Context, manpack: &Manpack) {
        if !self.open {
            return;
        }
        let mut close = false;
        let shown = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
            ui.set_width(ctx.content_rect().width().min(480.0) - 40.0);
            ui.horizontal(|ui| {
                for (page, name) in [(Page::Audio, "Audio"), (Page::Plugins, "Plugins"), (Page::Identity, "Identity")] {
                    ui.selectable_value(&mut self.page, page, name);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = ui.button("Done").clicked();
                });
            });
            ui.separator();
            let height = ctx.content_rect().height() - 120.0;
            egui::ScrollArea::vertical().max_height(height).min_scrolled_height(height).show(ui, |ui| {
                match self.page {
                    Page::Audio => self.audio(ui, manpack),
                    Page::Plugins => plugins(ui, manpack),
                    Page::Identity => identity(ui, manpack),
                }
            });
        });
        // Escape while choosing a key only ends the choice
        if close || (shown.should_close() && !self.choosing_key) {
            self.open = false;
            manpack.shared.controls.mic_test.store(false, Relaxed);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) || !self.open {
            self.choosing_key = false;
        }
    }

    fn audio(&mut self, ui: &mut Ui, manpack: &Manpack) {
        let before = manpack.shared.settings();
        let mut s = before.clone();
        device_choice(ui, "Microphone", &self.inputs, &mut s.input_device);
        device_choice(ui, "Speakers", &self.outputs, &mut s.output_device);
        if ui.button("Search for devices again").clicked() {
            (self.inputs, self.outputs) = device::list();
        }
        gain(ui, "Everyone's volume", &mut s.output_gain_db);

        ui.separator();
        ui.label(RichText::new("When to send your voice").strong());
        ui.radio_value(&mut s.mic_mode, MicMode::PushToTalk, "While I hold a key");
        if s.mic_mode == MicMode::PushToTalk {
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                let text = if self.choosing_key {
                    "Press a key or mouse button...".into()
                } else {
                    hotkey::name(s.push_to_talk_key)
                };
                if ui.button(text).clicked() {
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
        ui.radio_value(&mut s.mic_mode, MicMode::VoiceActivation, "When I speak");
        let level = manpack.shared.controls.level();
        if s.mic_mode == MicMode::VoiceActivation {
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                ui.label("Sensitivity");
                let mut sensitivity = 1.0 - s.voice_threshold;
                let slider = egui::Slider::new(&mut sensitivity, 0.05..=0.95).show_value(false);
                if ui.add(slider).changed() {
                    s.voice_threshold = 1.0 - sensitivity;
                }
                let speaking = level.speech >= s.voice_threshold;
                let (text, color) =
                    if speaking { ("hears speech", theme::LIVE) } else { ("hears no speech", theme::DIM) };
                ui.label(RichText::new(text).color(color));
            });
        }
        ui.radio_value(&mut s.mic_mode, MicMode::AlwaysOn, "Always");

        ui.separator();
        ui.label(RichText::new("How you sound").strong());
        ui.checkbox(&mut s.noise_suppression, "Remove background noise");
        ui.checkbox(&mut s.auto_gain, "Adjust my volume automatically");
        gain(ui, "Microphone volume", &mut s.mic_gain_db);
        ui.horizontal(|ui| {
            let test = &manpack.shared.controls.mic_test;
            let testing = test.load(Relaxed);
            if ui.button(if testing { "Stop listening to myself" } else { "Listen to myself" }).clicked() {
                test.store(!testing, Relaxed);
            }
            level_meter(ui, level.db, theme::LIVE);
        });
        if s != before {
            manpack.shared.change_settings(|current: &mut Settings| *current = s);
        }
    }
}

fn gain(ui: &mut Ui, label: &str, db: &mut f32) {
    ui.horizontal(|ui| {
        let label = ui.label(label);
        ui.add(egui::Slider::new(db, -20.0..=20.0).suffix(" dB").fixed_decimals(0)).labelled_by(label.id);
    });
}

fn device_choice(ui: &mut Ui, label: &str, devices: &[DeviceName], chosen: &mut Option<String>) {
    let label_id = ui.label(label).id;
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
    ui.label("Plugins connect Manpack to games. Only switch on plugins you trust: they can do anything on this PC.");
    let loaded = manpack.loaded_plugins();
    let enabled = manpack.shared.with_settings(|s| s.enabled_plugins.clone());
    let files = manpack.plugin_files();
    if files.is_empty() {
        ui.label(RichText::new("No plugins installed yet. Put their DLL files in this folder:").color(theme::DIM));
    }
    for path in files {
        let file = file_name(&path);
        let info = loaded.iter().find(|p| p.path == path);
        let mut on = enabled.contains(&file);
        let title = info.map_or(file.clone(), |i| format!("{} {}", i.name, i.version));
        if ui.checkbox(&mut on, title).changed() {
            manpack.shared.change_settings(|s| {
                if on {
                    s.enabled_plugins.insert(file.clone());
                } else {
                    s.enabled_plugins.remove(&file);
                }
            });
            if on {
                manpack.load_plugin(&path);
            } else {
                manpack.unload_plugin(&path);
            }
        }
        match info {
            Some(info) if !info.author.is_empty() => {
                ui.label(RichText::new(format!("{file}, by {}", info.author)).small().color(theme::DIM));
            }
            None if on => {
                ui.label(RichText::new("Not running. The log says why.").small().color(theme::ALERT));
            }
            _ => {}
        }
    }
    let folder = manpack.shared.profile.plugins().display().to_string();
    ui.add(egui::Label::new(RichText::new(&folder).monospace()).wrap());
    if ui.button("Copy folder path").clicked() {
        ui.ctx().copy_text(folder);
    }
}

fn identity(ui: &mut Ui, manpack: &Manpack) {
    ui.label("Servers recognise you by a key on this PC. There is no account and no password.");
    ui.label("Your user ID, safe to share:");
    let uid = manpack.uid();
    ui.add(egui::Label::new(RichText::new(&uid).monospace()).wrap());
    if ui.button("Copy user ID").clicked() {
        ui.ctx().copy_text(uid);
    }
    ui.add_space(8.0);
    ui.label("To stay the same user on another PC, copy this file there. Never give it to anyone:");
    let key = manpack.shared.profile.folder().join("identity.key").display().to_string();
    ui.add(egui::Label::new(RichText::new(key).monospace()).wrap());
}
