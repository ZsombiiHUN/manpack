// SPDX-License-Identifier: MPL-2.0
//! The Manpack client without its window.

mod crypto;
pub mod cue;
#[cfg(feature = "devices")]
pub mod device;
mod dns;
pub mod dsp;
pub mod echo;
pub mod engine;
#[cfg(any(test, fuzzing))]
pub mod fuzz;
pub mod hotkey;
pub mod jitter;
mod net;
pub mod plugin;
mod secret;
pub mod settings;
mod shared;
pub mod whisper;

pub use manpack_proto as proto;
pub use net::parse_address;
pub use shared::*;

use engine::Engine;
use manpack_proto::{ChannelId, ChannelInfo, ClientId, ClientMessage, Identity, Invite, RoleId, RoleInfo, ServerInfo};
use plugin::{PluginInfo, Plugins, Task};
use settings::{Bookmark, Profile};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

pub struct Manpack {
    pub shared: Arc<Shared>,
    identity: Arc<Identity>,
    plugins: Arc<Plugins>,
    runtime: Option<tokio::runtime::Runtime>,
    session: Mutex<Option<tokio::task::JoinHandle<()>>>,
    quit: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

/// Whether the address leads to a server on this PC, whoever uses it
pub fn is_this_pc(address: &str) -> bool {
    parse_address(address)
        .is_some_and(|(host, _)| host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()))
}

impl Manpack {
    /// Starts everything, with this PC's audio devices.
    #[cfg(feature = "devices")]
    pub fn start(profile: Profile) -> Result<Self, Error> {
        // COM first and for good. Otherwise the audio thread starts it, and if a plugin does the same while Windows is
        // still loading its DLL, both wait for each other for ever.
        #[cfg(windows)]
        let mut cookie = std::ptr::null_mut();
        // SAFETY: only writes the cookie, which would be needed to undo it
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::System::Com::CoIncrementMTAUsage(&raw mut cookie)
        };
        let (mut manpack, engine) = Self::without_devices(profile)?;
        let (shared, quit) = (manpack.shared.clone(), manpack.quit.clone());
        manpack
            .threads
            .push(std::thread::Builder::new().name("audio".into()).spawn(move || device::run(&shared, engine, &quit))?);
        let (shared, quit) = (manpack.shared.clone(), manpack.quit.clone());
        manpack.threads.push(std::thread::Builder::new().name("hotkey".into()).spawn(move || {
            hotkey::run(&shared, &quit);
        })?);
        for path in manpack.plugin_files() {
            if manpack.shared.settings().enabled_plugins.contains(&file_name(&path)) {
                manpack.load_plugin(&path);
            }
        }
        Ok(manpack)
    }

    /// For tests and tools that feed the engine themselves.
    pub fn without_devices(profile: Profile) -> Result<(Self, Engine), Error> {
        let identity = Arc::new(profile.identity()?);
        let settings = profile.load_settings()?;
        let (audio, audio_events) = mpsc::channel();
        let (plugin_tasks, tasks) = mpsc::channel();
        let shared = Shared::new(profile, settings, audio, plugin_tasks);
        let (plugins, plugin_thread) = Plugins::start(shared.clone(), tasks);
        let engine = Engine::new(shared.clone(), plugins.clone(), audio_events)?;
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let manpack = Self {
            shared,
            identity,
            plugins,
            runtime: Some(runtime),
            session: Mutex::new(None),
            quit: Arc::default(),
            threads: vec![plugin_thread],
        };
        Ok((manpack, engine))
    }

    pub fn uid(&self) -> String {
        self.identity.uid()
    }

    pub fn connect(&self, address: &str, password: &str) {
        self.disconnect();
        let task = net::run(self.shared.clone(), self.identity.clone(), address.to_owned(), password.to_owned());
        if let Some(runtime) = &self.runtime {
            *lock(&self.session) = Some(runtime.spawn(task));
        }
    }

    pub fn disconnect(&self) {
        if let Some(task) = lock(&self.session).take() {
            task.abort();
            // Wait for it to be gone, or it could still change the model after we cleared it
            if let Some(runtime) = &self.runtime {
                let _ = runtime.block_on(task);
            }
        }
        self.shared.close_link();
        net::clear(&self.shared);
        self.shared.change_model(|m| m.connection = Connection::Offline);
    }

    /// Accepts a server's new certificate.
    pub fn trust(&self, address: &str, fingerprint: &str) {
        self.shared.change_settings(|s| {
            s.known_servers.insert(address.to_owned(), fingerprint.to_owned());
        });
    }

    /// Notes the fingerprint from an invite, so that even the first visit is safe. Does not replace what an earlier
    /// visit taught us: an invite may come from anybody.
    pub fn expect(&self, invite: &Invite) {
        if let Some(known) = net::known_as(&invite.address) {
            self.shared.change_settings(|s| {
                s.known_servers.entry(known).or_insert_with(|| invite.fingerprint.clone());
            });
        }
    }

    /// An invite to the server we last connected to. None if others would end up on their own PC with it.
    pub fn invite(&self) -> Option<Invite> {
        self.shared.with_settings(|s| {
            let Bookmark { address, password } = s.last_server.clone();
            let fingerprint = s.known_servers.get(&net::known_as(&address)?)?.clone();
            (!is_this_pc(&address)).then_some(Invite { address, password, fingerprint })
        })
    }

    pub fn join_channel(&self, channel: ChannelId, password: &str) {
        self.shared.join_channel(channel, password);
    }

    /// Makes a temporary channel inside `parent` (0 for the top level) and joins it.
    pub fn create_channel(&self, parent: ChannelId, name: &str, password: &str) {
        self.shared.create_channel(parent, name, password);
    }

    // ------------------------------------------------------------ for people with rights; the server refuses the others

    pub fn move_clients(&self, clients: Vec<ClientId>, channel: ChannelId) {
        self.shared.send(ClientMessage::Move { clients, channel });
    }

    /// Mutes somebody for everyone.
    pub fn silence(&self, client: ClientId, silenced: bool) {
        self.shared.send(ClientMessage::Silence { client, silenced });
    }

    pub fn kick(&self, client: ClientId, reason: &str) {
        self.shared.send(ClientMessage::Kick { client, reason: reason.to_owned() });
    }

    /// Without a time, for good
    pub fn ban(&self, client: ClientId, reason: &str, time: Option<Duration>) {
        let seconds = time.map(|t| t.as_secs());
        self.shared.send(ClientMessage::Ban { client, reason: reason.to_owned(), seconds });
    }

    /// The list arrives in the model.
    pub fn list_bans(&self) {
        self.shared.send(ClientMessage::ListBans);
    }

    pub fn unban(&self, uid: &str) {
        self.shared.send(ClientMessage::Unban(uid.to_owned()));
    }

    /// Changes a permanent channel, or makes one if the ID is 0.
    pub fn edit_channel(&self, info: ChannelInfo, password: PasswordChange) {
        self.shared.change_with_password(password, |password| ClientMessage::EditChannel { info, password });
    }

    pub fn remove_channel(&self, channel: ChannelId) {
        self.shared.send(ClientMessage::RemoveChannel(channel));
    }

    pub fn shift_channel(&self, channel: ChannelId, up: bool) {
        self.shared.send(ClientMessage::ShiftChannel { channel, up });
    }

    pub fn edit_server(&self, info: ServerInfo, password: PasswordChange) {
        self.shared.change_with_password(password, |password| ClientMessage::EditServer { info, password });
    }

    pub fn edit_roles(&self, roles: Vec<RoleInfo>) {
        self.shared.send(ClientMessage::EditRoles(roles));
    }

    /// The list arrives in the model.
    pub fn list_people(&self) {
        self.shared.send(ClientMessage::ListPeople);
    }

    pub fn set_role(&self, uid: &str, role: RoleId) {
        self.shared.send(ClientMessage::SetRole { uid: uid.to_owned(), role });
    }

    pub fn use_admin_key(&self, key: &str) {
        self.shared.send(ClientMessage::UseAdminKey(key.trim().to_owned()));
    }

    // ------------------------------------------------------------ microphone and sound

    pub fn set_mic_muted(&self, muted: bool) {
        self.shared.set_mic_muted(muted);
    }

    pub fn set_deafened(&self, deafened: bool) {
        self.shared.set_deafened(deafened);
    }

    // ------------------------------------------------------------ plugins

    pub fn plugin_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(self.shared.profile.plugins())
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.extension().is_some_and(|e| e.eq_ignore_ascii_case(std::env::consts::DLL_EXTENSION)))
            .collect();
        files.sort();
        files
    }

    pub fn loaded_plugins(&self) -> Vec<PluginInfo> {
        self.plugins.list()
    }

    /// The result shows up in the log and in `loaded_plugins()`.
    pub fn load_plugin(&self, path: &Path) {
        let _ = self.shared.plugin_tasks.send(Task::Load(path.to_owned()));
    }

    /// Loads plugins again whose files were replaced; `start` does this every second.
    pub fn check_plugin_files(&self) {
        let _ = self.shared.plugin_tasks.send(Task::CheckFiles);
    }

    /// Remembers the choice, too.
    pub fn switch_plugin(&self, path: &Path, on: bool) {
        let file = file_name(path);
        self.shared.change_settings(|s| {
            s.known_plugins.insert(file.clone());
            if on {
                s.enabled_plugins.insert(file);
            } else {
                s.enabled_plugins.remove(&file);
            }
        });
        if on {
            self.load_plugin(path);
        } else {
            self.unload_plugin(path);
        }
    }

    pub fn unload_plugin(&self, path: &Path) {
        let _ = self.shared.plugin_tasks.send(Task::Unload(path.to_owned()));
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

impl Drop for Manpack {
    fn drop(&mut self) {
        self.shared.save_settings();
        self.disconnect();
        self.quit.store(true, Relaxed);
        let _ = self.shared.plugin_tasks.send(Task::Quit);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        if let Some(runtime) = self.runtime.take() {
            // Gives the goodbye packet a moment to leave
            std::thread::sleep(Duration::from_millis(50));
            runtime.shutdown_timeout(Duration::from_secs(1));
        }
    }
}
