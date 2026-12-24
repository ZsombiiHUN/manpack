//! The Manpack client without its window.

mod crypto;
pub mod device;
pub mod dsp;
pub mod echo;
pub mod engine;
pub mod hotkey;
pub mod jitter;
mod net;
pub mod plugin;
mod secret;
pub mod settings;
mod shared;

pub use manpack_proto as proto;
pub use net::parse_address;
pub use shared::*;

use engine::Engine;
use manpack_proto::{ChannelId, ClientId, ClientMessage, Identity, Invite};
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
    pub fn start(profile: Profile) -> Result<Self, Error> {
        // COM first and for good. Otherwise the audio thread starts it, and if a plugin does the same while Windows is
        // still loading its DLL, both wait for each other for ever.
        let mut cookie = std::ptr::null_mut();
        // SAFETY: only writes the cookie, which would be needed to undo it
        unsafe { windows_sys::Win32::System::Com::CoIncrementMTAUsage(&raw mut cookie) };
        let (mut manpack, engine) = Self::without_devices(profile)?;
        let (shared, quit) = (manpack.shared.clone(), manpack.quit.clone());
        manpack
            .threads
            .push(std::thread::Builder::new().name("audio".into()).spawn(move || device::run(&shared, engine, &quit))?);
        let (shared, quit) = (manpack.shared.clone(), manpack.quit.clone());
        manpack.threads.push(std::thread::Builder::new().name("hotkey".into()).spawn(move || {
            for round in 0u32.. {
                if quit.load(Relaxed) {
                    break;
                }
                let down = hotkey::is_down(shared.with_settings(|s| s.push_to_talk_key));
                shared.controls.push_to_talk.store(down, Relaxed);
                if round % 200 == 0 {
                    shared.save_settings();
                    let _ = shared.plugin_tasks.send(Task::CheckFiles);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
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

    /// For admins: kicks somebody, or bans them.
    pub fn remove_client(&self, client: ClientId, ban: bool) {
        self.shared.send(ClientMessage::Remove { client, ban });
    }

    /// For admins: asks for the list, which arrives in the model.
    pub fn list_bans(&self) {
        self.shared.send(ClientMessage::ListBans);
    }

    pub fn unban(&self, uid: &str) {
        self.shared.send(ClientMessage::Unban(uid.to_owned()));
    }

    pub fn set_mic_muted(&self, muted: bool) {
        self.shared.controls.mic_muted.store(muted, Relaxed);
        self.shared.send_status();
    }

    pub fn set_deafened(&self, deafened: bool) {
        self.shared.controls.deafened.store(deafened, Relaxed);
        self.shared.send_status();
    }

    // ------------------------------------------------------------ plugins

    pub fn plugin_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(self.shared.profile.plugins())
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")))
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
