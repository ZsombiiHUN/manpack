// SPDX-License-Identifier: MPL-2.0
use crate::theme::{self, bold, dim};
use crate::updates::{State, Updates};
use crate::widgets::{choice, field, group, icon_button, level_meter, line, role_icon, switch};
use eframe::egui::{self, Align, Layout, RichText, Ui};
use egui_phosphor::fill as icon;
use manpack_core::device::{self, DeviceName};
use manpack_core::hotkey::Binding;
use manpack_core::proto::{MAX_NAME, Rights};
use manpack_core::settings::{MAX_RELEASE_DELAY, MicMode, Settings};
use manpack_core::whisper::{OWN_WHISPERS, Whisper, WhisperTarget};
use manpack_core::{Manpack, Model, file_name};
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, Default, PartialEq)]
enum Tab {
    #[default]
    Audio,
    Keys,
    Plugins,
    Identity,
    About,
}

/// What a key is being chosen for
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Talk,
    Mute,
    Deafen,
    Mode,
    Reply,
    Whisper(usize),
}

fn slot(settings: &mut Settings, slot: Slot) -> Option<&mut Binding> {
    let keys = &mut settings.hotkeys;
    match slot {
        Slot::Talk => Some(&mut keys.talk),
        Slot::Mute => Some(&mut keys.mute),
        Slot::Deafen => Some(&mut keys.deafen),
        Slot::Mode => Some(&mut keys.mode),
        Slot::Reply => Some(&mut keys.reply),
        Slot::Whisper(n) => settings.whispers.get_mut(n).map(|w| &mut w.key),
    }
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
    choosing: Option<Slot>,
    new_profile: String,
}

impl SettingsPage {
    /// Takes effect in `show`, which also ends the microphone test.
    pub fn close(&mut self) {
        self.closing = self.open;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn toggle(&mut self) {
        if self.open {
            self.close();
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
            (Tab::Keys, "Keys"),
            (Tab::Plugins, "Plugins"),
            (Tab::Identity, "Identity"),
            (Tab::About, "About"),
        ];
        choice(ui, &mut self.tab, &tabs);
        ui.add_space(2.0);
        egui::ScrollArea::vertical().id_salt(self.tab as u8).auto_shrink(false).show(ui, |ui| match self.tab {
            Tab::Audio => self.audio(ui, manpack),
            Tab::Keys => self.keys(ui, manpack),
            Tab::Plugins => plugins(ui, manpack),
            Tab::Identity => identity(ui, manpack),
            Tab::About => about(ui, manpack, updates),
        });
        // Escape while choosing a key only ends the choice
        let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if close || (escape && self.choosing.is_none()) {
            self.open = false;
            manpack.shared.controls.mic_test.store(false, Relaxed);
        }
        let shows_keys = matches!(self.tab, Tab::Audio | Tab::Keys);
        if self.choosing.is_some() && (escape || !self.open || !shows_keys) {
            self.choosing = None;
            manpack.shared.chooser.stop();
        }
    }

    /// The first start: what one needs before talking to anybody
    pub fn first_setup(&mut self, ui: &mut Ui, manpack: &Manpack) {
        if self.inputs.is_empty() && self.outputs.is_empty() && !self.fresh {
            (self.inputs, self.outputs) = device::list();
            self.fresh = true;
        }
        let before = manpack.shared.settings();
        let mut s = before.clone();
        ui.add_space(16.0);
        ui.label(bold("Set up your sound", 24.0));
        ui.label(dim("You can change all of this later in the settings."));
        group(ui, "1. Devices", |ui| {
            device_choice(ui, "Microphone", &self.inputs, &mut s.input_device);
            device_choice(ui, "Speakers", &self.outputs, &mut s.output_device);
        });
        group(ui, "2. Say something", |ui| {
            let level = manpack.shared.controls.level();
            level_meter(ui, ui.available_width(), level.db, theme::LIVE);
            let (text, color) = if level.speech >= s.voice_threshold {
                ("Manpack hears you.", theme::LIVE)
            } else {
                ("The bar should move when you speak. If not, choose another microphone.", theme::DIM)
            };
            ui.label(RichText::new(text).color(color));
            listen_to_myself(ui, manpack);
        });
        group(ui, "3. How you want to talk", |ui| self.mode(ui, manpack, &mut s));
        ui.add_space(8.0);
        if s != before {
            manpack.shared.change_settings(|current: &mut Settings| *current = s);
        }
    }

    pub fn finish_setup(&mut self, manpack: &Manpack) {
        manpack.shared.controls.mic_test.store(false, Relaxed);
        manpack.shared.chooser.stop();
        (self.choosing, self.fresh) = (None, false);
        manpack.shared.change_settings(|s| s.set_up = true);
    }

    fn mode(&mut self, ui: &mut Ui, manpack: &Manpack, s: &mut Settings) {
        let modes =
            [(MicMode::PushToTalk, "Hold a key"), (MicMode::VoiceActivation, "Speak"), (MicMode::AlwaysOn, "Always")];
        choice(ui, &mut s.mic_mode, &modes);
        match s.mic_mode {
            MicMode::PushToTalk => {
                self.key(ui, manpack, s, Slot::Talk, "Talk");
                let label = ui.label("Keep sending after you let go");
                ui.add_space(-4.0);
                let slider = egui::Slider::new(&mut s.release_delay, 0..=MAX_RELEASE_DELAY).step_by(10.0).suffix(" ms");
                ui.add(slider).labelled_by(label.id).on_hover_text("So that the end of the last word is not cut off");
            }
            MicMode::VoiceActivation => {
                let label = ui.label("Sensitivity");
                ui.add_space(-4.0);
                ui.horizontal(|ui| {
                    let mut sensitivity = 1.0 - s.voice_threshold;
                    let slider = egui::Slider::new(&mut sensitivity, 0.05..=0.95).show_value(false);
                    if ui.add(slider).labelled_by(label.id).changed() {
                        s.voice_threshold = 1.0 - sensitivity;
                    }
                    let speaking = manpack.shared.controls.level().speech >= s.voice_threshold;
                    let (text, color) =
                        if speaking { ("hears speech", theme::LIVE) } else { ("hears no speech", theme::DIM) };
                    ui.label(RichText::new(text).color(color));
                });
            }
            MicMode::AlwaysOn => {
                ui.label(dim("Everyone in your channel hears your microphone all the time."));
            }
        }
    }

    fn audio(&mut self, ui: &mut Ui, manpack: &Manpack) {
        let before = manpack.shared.settings();
        let mut s = before.clone();
        group(ui, "Devices", |ui| {
            device_choice(ui, "Microphone", &self.inputs, &mut s.input_device);
            device_choice(ui, "Speakers", &self.outputs, &mut s.output_device);
            if ui.button("Search for devices again").clicked() {
                (self.inputs, self.outputs) = device::list();
            }
            gain(ui, "Everyone's volume", &mut s.output_gain_db);
        });
        group(ui, "When to send your voice", |ui| self.mode(ui, manpack, &mut s));
        group(ui, "How you sound", |ui| {
            switch(ui, &mut s.echo_cancellation, "Remove the sound of my speakers");
            switch(ui, &mut s.noise_suppression, "Remove background noise");
            switch(ui, &mut s.auto_gain, "Adjust my volume automatically");
            gain(ui, "Microphone volume", &mut s.mic_gain_db);
            listen_to_myself(ui, manpack);
            level_meter(ui, ui.available_width(), manpack.shared.controls.level().db, theme::LIVE);
        });
        group(ui, "Short sounds", |ui| {
            switch(ui, &mut s.cues.people, "When people come and go");
            switch(ui, &mut s.cues.quiet_in_game, "Not for people while a game uses Manpack");
            switch(ui, &mut s.cues.own, "When I mute, connect or get a whisper");
            switch(ui, &mut s.cues.talking, "When I start and stop talking");
            gain(ui, "Their volume", &mut s.cues.volume_db);
        });
        group(ui, "Audio profiles", |ui| self.profiles(ui, &mut s));
        ui.add_space(8.0);
        if s != before {
            manpack.shared.change_settings(|current: &mut Settings| *current = s);
        }
    }

    fn profiles(&mut self, ui: &mut Ui, s: &mut Settings) {
        ui.label(dim("Devices and sound settings to switch between, such as headset and speakers.").small());
        let names: Vec<_> = s.profiles.keys().cloned().collect();
        for name in names {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, icon::TRASH, &format!("Remove {name}"), false).clicked() {
                        s.remove_profile(&name);
                    }
                    let fill = if s.profile == name { ui.visuals().selection.bg_fill } else { theme::RAISED };
                    let button = egui::Button::new(&name).fill(fill).truncate();
                    if ui.add_sized(egui::vec2(ui.available_width(), 32.0), button).clicked() {
                        s.use_profile(&name);
                    }
                });
            });
        }
        let name = self.new_profile.trim().to_owned();
        ui.add(field(&mut self.new_profile, false).hint_text("Name for a new profile"));
        let ready = !name.is_empty() && name.len() <= MAX_NAME && !s.profiles.contains_key(&name);
        if ui.add_enabled(ready, egui::Button::new("Save what is set now")).clicked() {
            s.add_profile(&name);
            self.new_profile.clear();
        }
    }

    fn keys(&mut self, ui: &mut Ui, manpack: &Manpack) {
        let before = manpack.shared.settings();
        let mut s = before.clone();
        ui.add_space(4.0);
        ui.label(dim("They work while a game has the focus. Hold several for a combination. Joysticks work, too."));
        group(ui, "Keys", |ui| {
            for (slot, label) in [
                (Slot::Talk, "Talk"),
                (Slot::Mute, "Microphone on or off"),
                (Slot::Deafen, "Sound on or off"),
                (Slot::Mode, "Hold a key or just speak"),
            ] {
                self.key(ui, manpack, &mut s, slot, label);
            }
        });
        let model = manpack.shared.model();
        group(ui, "Whisper", |ui| {
            ui.label(
                dim("A second talk key, for people wherever they are on the server. Nobody else can hear it.").small(),
            );
            self.key(ui, manpack, &mut s, Slot::Reply, "Answer the last whisper");
            switch(ui, &mut s.accept_whispers, "Let others whisper to me");
            if model.own().is_some() && !model.may(Rights::WHISPER) {
                ui.label(RichText::new("Your role on this server does not allow you to whisper.").color(theme::ALERT));
            }
        });
        let mut remove = None;
        for n in 0..s.whispers.len() {
            group(ui, &format!("Whisper {}", n + 1), |ui| {
                self.key(ui, manpack, &mut s, Slot::Whisper(n), "Hold to whisper");
                if let Some(whisper) = s.whispers.get_mut(n) {
                    targets(ui, n, &model, whisper);
                }
                if model.own().is_some() {
                    let text = match manpack.shared.whisper_reach(n as u8 + 1) {
                        1 => "Reaches 1 person now.".to_owned(),
                        count => format!("Reaches {count} people now."),
                    };
                    ui.label(dim(text).small());
                }
                if ui.button("Remove this whisper").clicked() {
                    remove = Some(n);
                }
            });
        }
        if let Some(n) = remove {
            s.whispers.remove(n);
            // The one whose key is being chosen may be gone, or have another number
            if self.choosing.take().is_some() {
                manpack.shared.chooser.stop();
            }
        }
        ui.add_space(8.0);
        if s.whispers.len() < OWN_WHISPERS && ui.button("Add a whisper key").clicked() {
            s.whispers.push(Whisper::default());
        }
        ui.add_space(8.0);
        if s != before {
            manpack.shared.change_settings(|current: &mut Settings| *current = s);
        }
    }

    fn key(&mut self, ui: &mut Ui, manpack: &Manpack, s: &mut Settings, which: Slot, label: &str) {
        let chooser = &manpack.shared.chooser;
        if self.choosing == Some(which)
            && let Some(keys) = chooser.take()
        {
            self.choosing = None;
            if let Some(binding) = slot(s, which) {
                *binding = keys;
            }
        }
        let Some(binding) = slot(s, which) else { return };
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let clear = !binding.0.is_empty() && self.choosing != Some(which);
                if clear && icon_button(ui, icon::X_CIRCLE, &format!("No key for: {label}"), false).clicked() {
                    *binding = Binding::default();
                }
                let text = match (self.choosing == Some(which)).then(|| chooser.so_far()).flatten() {
                    Some(keys) if keys.0.is_empty() => "Press a key...".to_owned(),
                    Some(keys) => format!("{keys} ..."),
                    None => binding.to_string(),
                };
                let button = ui.add(egui::Button::new(text).truncate());
                if button.on_hover_text("Click, then press a key, a mouse button or a joystick button").clicked() {
                    self.choosing = Some(which);
                    chooser.start();
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| line(ui, RichText::new(label)));
            });
        });
    }
}

fn listen_to_myself(ui: &mut Ui, manpack: &Manpack) {
    let test = &manpack.shared.controls.mic_test;
    let mut testing = test.load(Relaxed);
    if switch(ui, &mut testing, "Listen to myself").changed() {
        test.store(testing, Relaxed);
    }
}

/// Whom a whisper reaches, with a list of who and what is on the server to add from.
fn targets(ui: &mut Ui, number: usize, model: &Model, whisper: &mut Whisper) {
    let describe = |target: &WhisperTarget| match target {
        WhisperTarget::Everyone => "Everybody on the server".to_owned(),
        WhisperTarget::Role(name) => format!("{name} and above"),
        WhisperTarget::Channel(name) => format!("Channel {name}"),
        WhisperTarget::Person { name, .. } => name.clone(),
    };
    let mut remove = None;
    for (n, target) in whisper.targets.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let text = describe(target);
                if icon_button(ui, icon::X_CIRCLE, &format!("Not to {text}"), false).clicked() {
                    remove = Some(n);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| line(ui, RichText::new(text)));
            });
        });
    }
    if let Some(n) = remove {
        whisper.targets.remove(n);
    }
    if model.own().is_none() {
        ui.label(dim("Join a server to choose people and channels.").small());
        return;
    }
    let add = ui.button("Add whom it reaches");
    let menu = egui::Popup::menu(&add).id(egui::Id::unique(("targets", number)));
    let content = |ui: &mut Ui| {
        ui.set_width(260.0);
        let mut offer = |ui: &mut Ui, text: String, target: WhisperTarget| {
            if !whisper.targets.contains(&target) && ui.selectable_label(false, text).clicked() {
                whisper.targets.push(target);
            }
        };
        offer(ui, "Everybody on the server".into(), WhisperTarget::Everyone);
        // The last role would be everybody
        for role in model.server.roles.iter().rev().skip(1).rev() {
            let text = format!("{} {} and above", role_icon(role.icon), role.name);
            offer(ui, text.trim().to_owned(), WhisperTarget::Role(role.name.clone()));
        }
        ui.separator();
        for (depth, channel) in model.channel_tree() {
            offer(ui, "   ".repeat(depth) + &channel.name, WhisperTarget::Channel(channel.name.clone()));
        }
        ui.separator();
        for client in model.clients.values().filter(|c| c.info.id != model.own_id) {
            let (uid, name) = (client.info.uid.clone(), client.info.name.clone());
            offer(ui, name.clone(), WhisperTarget::Person { uid, name });
        }
    };
    menu.show(|ui| egui::ScrollArea::vertical().max_height(320.0).show(ui, content));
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
        None => "System default",
        Some(id) => devices.iter().find(|d| d.id == *id).map_or("Not connected", |d| &d.name),
    }
    .to_owned();
    let list = egui::ComboBox::from_id_salt(label).selected_text(name).width(ui.available_width()).truncate();
    let shown = list.show_ui(ui, |ui| {
        ui.selectable_value(chosen, None, "System default");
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
            ui.label(dim(format!(
                "No plugins yet. Put their .{} files in the folder below.",
                std::env::consts::DLL_EXTENSION
            )));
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
            State::Failed => ("Could not check for updates. The log below says why.".to_owned(), true),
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
    group(ui, "Window", |ui| {
        let mut small = manpack.shared.with_settings(|s| s.talk_window);
        if switch(ui, &mut small, "Small window that shows who talks").changed() {
            manpack.shared.change_settings(|s| s.talk_window = small);
        }
        ui.label(dim("It stays in front of games in a window or in borderless mode.").small());
    });
    group(ui, "Licence", |ui| {
        ui.label("Free software under the Mozilla Public License 2.0.");
        copyable(ui, "https://github.com/ZsombiiHUN/manpack", "Copy address");
    });
    group(ui, "Log", |ui| log(ui, manpack));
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
