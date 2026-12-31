// SPDX-License-Identifier: MPL-2.0
//! Clicks through the whole app without a window, a microphone or speakers, but with a real server.
//! With `MANPACK_SHOTS=<folder>`, it also saves a picture of every page there.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test may fail loudly")]

use crate::app::App;
use crate::links::Request;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use manpack_core::proto::{ClientId, Invite, Rights, generate_certificate};
use manpack_core::settings::Profile;
use manpack_core::{Connection, Manpack, Model};
use manpack_server::{Channel, Config, Server};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("manpack-ui-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Window {
    harness: Harness<'static, App>,
    shared: Arc<manpack_core::Shared>,
    /// As if another copy had been started
    requests: mpsc::Sender<Request>,
}

impl Window {
    fn open(folder: &Folder) -> Self {
        let (manpack, _engine) = Manpack::without_devices(Profile::open(&folder.0).unwrap()).unwrap();
        let shared = manpack.shared.clone();
        let ctx = eframe::egui::Context::default();
        let (requests, received) = mpsc::channel();
        let app = App::new(&ctx, manpack, None, received);
        let mut harness =
            Harness::builder().with_size([460.0, 700.0]).with_pixels_per_point(1.5).with_max_steps(8).build_ui_state(
                |ui, app: &mut App| {
                    // Fonts count from the next picture on
                    if ui.ctx().cumulative_frame_nr() == 0 {
                        crate::theme::apply(ui.ctx());
                    } else {
                        app.show(ui);
                    }
                },
                app,
            );
        harness.run_steps(3);
        Self { harness, shared, requests }
    }

    fn settle(&mut self) {
        self.harness.run_steps(4);
    }

    /// Clicks whatever is called that. The last one, since dialogs and menus come after the page.
    fn click(&mut self, label: &str) {
        self.until(&format!("\"{label}\""), |w| w.harness.query_all_by_label(label).next().is_some());
        self.harness.query_all_by_label(label).last().unwrap().scroll_to_me();
        self.settle();
        self.harness.query_all_by_label(label).last().unwrap().click();
        self.settle();
    }

    fn click_right(&mut self, label: &str) {
        self.harness.query_all_by_label_contains(label).next().unwrap().click_secondary();
        self.settle();
    }

    fn write(&mut self, label: &str, text: &str) {
        self.click(label);
        self.harness.query_all_by_label(label).last().unwrap().type_text(text);
        self.settle();
    }

    fn shows(&self, text: &str) -> bool {
        self.harness.query_all_by_label_contains(text).next().is_some()
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            if start.elapsed() > Duration::from_secs(10) {
                self.shot("failed");
                panic!("waited in vain for {what}");
            }
            std::thread::sleep(Duration::from_millis(20));
            self.harness.run_steps(1);
        }
        self.settle();
    }

    fn until_model(&mut self, what: &str, done: impl Fn(&Model) -> bool) {
        self.until(what, |w| w.shared.with_model(|m| done(m)));
    }

    fn shot(&mut self, name: &str) {
        let Some(folder) = std::env::var_os("MANPACK_SHOTS").map(PathBuf::from) else { return };
        std::fs::create_dir_all(&folder).unwrap();
        self.harness.render().unwrap().save(folder.join(format!("{name}.png"))).unwrap();
    }
}

fn id_of(model: &Model, name: &str) -> ClientId {
    model.clients.values().find(|c| c.info.name == name).unwrap().info.id
}

#[test]
fn from_the_first_start_to_running_a_server() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        name: "Task Force Viper".into(),
        welcome: "Operation starts at 20:00.\nBriefing in the Command channel.".into(),
        channels: vec![
            Channel { name: "Lobby".into(), topic: "Say hello".into(), ..Channel::default() },
            Channel { name: "Command".into(), speak_from: "Officer".into(), ..Channel::default() },
            Channel { name: "Staff".into(), visible_to: "Officer".into(), ..Channel::default() },
            Channel { name: "Training".into(), push_to_talk: true, ..Channel::default() },
            Channel { name: "Away".into(), away: true, ..Channel::default() },
        ],
        ..Config::default()
    };
    let (certificate, key) = generate_certificate().unwrap();
    let server = runtime.block_on(async { Server::start(&config, certificate, key) }).unwrap();
    let address = server.address().to_string();
    let admin_key = server.admin_key().unwrap().to_owned();

    let folder = Folder::new("ann");
    let mut ann = Window::open(&folder);
    ann.shot("01-first-start");
    ann.click("Done");
    assert!(ann.shared.with_settings(|s| s.set_up));
    ann.shot("02-connect");
    ann.write("Your name", "Ann");
    ann.write("Server address or invite link", &address);
    ann.click("Connect");
    ann.until_model("the server", |m| m.connection == Connection::Online);
    assert!(ann.shows("Operation starts at 20:00."));
    ann.shot("03-welcome");
    ann.click("Close");
    assert!(!ann.shows("Operation starts at 20:00."));
    assert!(!ann.shows("Staff"), "hidden from members");

    let folders = ["Ben", "Cleo"].map(Folder::new);
    let others: Vec<_> = folders
        .iter()
        .zip(["Ben", "Cleo"])
        .map(|(folder, name)| {
            let (manpack, engine) = Manpack::without_devices(Profile::open(&folder.0).unwrap()).unwrap();
            manpack.shared.change_settings(|s| s.name = name.into());
            manpack.connect(&address, "");
            (manpack, engine)
        })
        .collect();
    ann.until_model("the others", |m| m.clients.len() == 3);

    // Becoming an admin
    ann.click("Server menu");
    ann.click("Use admin key");
    ann.write("Admin key", &admin_key);
    ann.shot("04-admin-key");
    ann.click("Use the key");
    ann.until_model("the role", |m| m.may(Rights::SERVER) && m.channels.len() == 5);
    ann.shot("05-channels");

    // A person's menu: a role, muted for me, kicked with a reason
    ann.click_right("Command");
    ann.shot("06-channel-menu");
    ann.click("Edit...");
    ann.shot("07-channel-form");
    ann.click("Push-to-talk only");
    ann.click("Save");
    ann.until_model("the change", |m| m.channels.iter().any(|c| c.name == "Command" && c.push_to_talk));

    ann.harness.query_all_by_label_contains("Ben").next().unwrap().click();
    ann.settle();
    ann.shot("08-person-menu");
    ann.click("Mute for me");
    assert_eq!(ann.shared.with_settings(|s| s.muted_people.len()), 1);
    ann.click("Mute for everyone");
    ann.until_model("silence", |m| m.clients[&id_of(m, "Ben")].info.silenced);
    ann.harness.query_all_by_label_contains("Cleo").next().unwrap().click();
    ann.settle();
    ann.click("Ban...");
    ann.shot("09-ban");
    ann.write("Reason, which they see", "Team killing");
    ann.click("1 hour");
    ann.click("Ban");
    ann.until_model("the ban", |m| m.clients.len() == 2);
    let refused = |c: Connection| matches!(c, Connection::Failed(why) if why.contains("Team killing"));
    let cleo = &others[1].0;
    ann.until("the reason", |_| refused(cleo.shared.with_model(|m| m.connection.clone())));

    // The server's pages
    ann.click("Server menu");
    ann.click("Manage server");
    ann.shot("10-server");
    ann.write("Password", "door");
    ann.click("Save");
    ann.until_model("the password", |m| m.server.has_password);
    // What is saved next must not undo it
    assert!(ann.shows("Remove the password"), "the page still shows the old settings");
    ann.click("Roles");
    ann.shot("11-roles");
    ann.click("Add a role");
    ann.click("star");
    ann.click("Whisper");
    ann.shot("12-new-role");
    ann.click("Save");
    ann.until_model("the role", |m| m.server.roles.iter().any(|r| r.name == "New role 1" && r.icon == 1));
    ann.click("People");
    ann.shot("13-people");
    ann.click("Bans");
    ann.until("the ban", |w| w.shows("Team killing"));
    ann.shot("14-bans");
    ann.click("Lift ban");
    ann.until_model("no bans", |m| m.bans.is_empty());
    ann.click("Back");

    // Keys and whispers
    ann.click("Settings");
    ann.shot("15-settings-audio");
    ann.click("Keys");
    ann.click("Add a whisper key");
    ann.click("Add whom it reaches");
    ann.shot("16-whisper-targets");
    ann.click("Everybody on the server");
    ann.until("somebody to hear it", |w| w.shared.whisper_reach(1) == 1);
    ann.shot("17-settings-keys");
    // Choosing a key for something that is then removed ends the choice, or the keys would stay without effect
    ann.click("Add a whisper key");
    ann.click("None");
    assert!(ann.shared.chooser.so_far().is_some());
    ann.click("Remove this whisper");
    assert!(ann.shared.chooser.so_far().is_none());
    ann.click("Back");
    ann.shot("18-end");

    // An invite that somebody clicked asks first, and can be refused
    let address = ann.shared.with_settings(|s| s.last_server.address.clone());
    let invite = Invite { address, password: "door".into(), fingerprint: server.fingerprint().to_owned() };
    ann.requests.send(Request::Join(invite.clone())).unwrap();
    ann.settle();
    ann.shot("19-clicked-invite");
    ann.click("Cancel");
    assert!(ann.shared.with_model(|m| m.connection == Connection::Online));
    ann.click("Leave");
    ann.until_model("being offline", |m| m.connection == Connection::Offline);
    ann.requests.send(Request::Join(invite)).unwrap();
    ann.click("Join");
    ann.until_model("the server again", |m| m.connection == Connection::Online && m.may(Rights::SERVER));
    drop(ann);
    drop(others);
    runtime.block_on(server.stop());
}
