//! State shared by the window, the network, the audio thread and the plugins.

use crate::crypto::VoiceCrypto;
use crate::jitter::Frame;
use crate::plugin::Task;
use crate::settings::{MicMode, Profile, Settings};
use manpack_proto::*;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, mpsc};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Connection {
    #[default]
    Offline,
    Connecting {
        address: String,
        /// Set while reconnecting after a lost connection
        lost: Option<String>,
    },
    Online,
    Failed(String),
    /// The server's certificate is not the one we know. Either it was reinstalled, or somebody is in between.
    Untrusted {
        /// The fingerprint we expected
        remembered: String,
        address: String,
        fingerprint: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Client {
    pub info: ClientInfo,
    pub talking: bool,
}

/// What the window shows and plugins ask about.
#[derive(Clone, Debug, Default)]
pub struct Model {
    pub connection: Connection,
    pub own_id: ClientId,
    pub server_name: String,
    pub server_uid: String,
    /// For admins, once asked for
    pub bans: Vec<BanInfo>,
    /// Whether users may make channels here
    pub may_create_channels: bool,
    pub channels: Vec<ChannelInfo>,
    pub clients: BTreeMap<ClientId, Client>,
}

impl Model {
    pub fn own_channel(&self) -> Option<&ChannelInfo> {
        let own = self.clients.get(&self.own_id)?;
        self.channels.iter().find(|c| c.id == own.info.channel)
    }

    pub fn is_admin(&self) -> bool {
        self.clients.get(&self.own_id).is_some_and(|c| c.info.admin)
    }

    pub fn others_in_own_channel(&self) -> Vec<ClientId> {
        let Some(own) = self.clients.get(&self.own_id) else { return Vec::new() };
        let here = self.clients.values().filter(|c| c.info.channel == own.info.channel && c.info.id != own.info.id);
        here.map(|c| c.info.id).collect()
    }

    /// Every channel below its parent, with its depth.
    pub fn channel_tree(&self) -> Vec<(usize, &ChannelInfo)> {
        let mut children: BTreeMap<ChannelId, Vec<&ChannelInfo>> = BTreeMap::new();
        for channel in self.channels.iter().rev() {
            children.entry(channel.parent).or_default().push(channel);
        }
        let mut tree = Vec::with_capacity(self.channels.len());
        // Last one first
        let mut waiting: Vec<_> = children.remove(&0).unwrap_or_default().into_iter().map(|c| (0, c)).collect();
        while let Some((depth, channel)) = waiting.pop() {
            tree.push((depth, channel));
            waiting.extend(children.remove(&channel.id).unwrap_or_default().into_iter().map(|c| (depth + 1, c)));
        }
        tree
    }
}

/// Switches and meters the audio thread reads and writes without waiting for anyone.
#[derive(Default)]
pub struct Controls {
    pub mic_muted: AtomicBool,
    pub deafened: AtomicBool,
    pub push_to_talk: AtomicBool,
    /// Plays the processed microphone back to the user
    pub mic_test: AtomicBool,
    /// Changed whenever the audio devices must be opened again
    pub device_generation: AtomicU32,
    mic_db: AtomicU32,
    speech: AtomicU32,
    pub transmitting: AtomicBool,
    /// The user's own push-to-talk or voice activation is open, whatever plugins hold open
    pub user_talking: AtomicBool,
}

impl Controls {
    pub fn set_level(&self, level: crate::dsp::MicLevel) {
        self.mic_db.store(level.db.to_bits(), Relaxed);
        self.speech.store(level.speech.to_bits(), Relaxed);
    }

    pub fn level(&self) -> crate::dsp::MicLevel {
        crate::dsp::MicLevel {
            db: f32::from_bits(self.mic_db.load(Relaxed)),
            speech: f32::from_bits(self.speech.load(Relaxed)),
        }
    }
}

/// What the audio thread needs to know; replaced as a whole when something changes.
#[derive(Clone, Debug)]
pub struct AudioView {
    pub online: bool,
    pub own_id: ClientId,
    pub bitrate: i32,
    pub muted: HashSet<ClientId>,
    /// Linear gain; 1 if missing
    pub gains: HashMap<ClientId, f32>,
    pub echo_cancellation: bool,
    pub mic: crate::dsp::MicOptions,
    pub mic_mode: MicMode,
    /// By a plugin
    pub mic_blocked: bool,
    pub mic_open: bool,
    pub voice_threshold: f32,
    pub output_gain: f32,
}

/// What one plugin asked for. Kept while the plugin is loaded.
#[derive(Default)]
pub struct PluginWishes {
    pub muted: HashSet<ClientId>,
    pub mic_blocked: bool,
    pub mic_open: bool,
    pub data: String,
}

pub struct Link {
    pub sender: UnboundedSender<ClientMessage>,
    pub connection: quinn::Connection,
    pub binding: [u8; 32],
    /// Of the server
    pub fingerprint: String,
    pub crypto: Arc<VoiceCrypto>,
}

/// Input to the audio engine.
pub enum AudioEvent {
    Voice(ClientId, Frame),
    Left(ClientId),
    /// Forget all voices
    Reset,
    /// Stereo, 48 kHz
    Sound(Vec<f32>),
}

pub struct Shared {
    pub profile: Profile,
    pub controls: Controls,
    pub devices: Mutex<DeviceStatus>,
    model: Mutex<Arc<Model>>,
    settings: Mutex<Settings>,
    unsaved: AtomicBool,
    view: RwLock<Arc<AudioView>>,
    wishes: Mutex<BTreeMap<String, PluginWishes>>,
    link: Mutex<Option<Link>>,
    log: Mutex<VecDeque<String>>,
    notice: Mutex<Option<(Instant, String)>>,
    pub audio: mpsc::Sender<AudioEvent>,
    pub plugin_tasks: mpsc::Sender<Task>,
    pub repaint: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

const NOTICE_TIME: Duration = Duration::from_secs(6);

/// The name of each open device, or why there is none.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceStatus {
    pub input: Result<String, String>,
    pub output: Result<String, String>,
}

impl Default for DeviceStatus {
    fn default() -> Self {
        Self { input: Err("not opened yet".into()), output: Err("not opened yet".into()) }
    }
}

/// The data behind our locks stays usable after a panic elsewhere, so keep talking.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    pub fn new(
        profile: Profile,
        settings: Settings,
        audio: mpsc::Sender<AudioEvent>,
        plugin_tasks: mpsc::Sender<Task>,
    ) -> Arc<Self> {
        let view = RwLock::new(Arc::new(build_view(&Model::default(), &settings, &BTreeMap::new())));
        Arc::new(Self {
            profile,
            controls: Controls::default(),
            devices: Mutex::default(),
            model: Mutex::default(),
            settings: Mutex::new(settings),
            unsaved: AtomicBool::new(false),
            view,
            wishes: Mutex::default(),
            link: Mutex::new(None),
            log: Mutex::default(),
            notice: Mutex::default(),
            audio,
            plugin_tasks,
            repaint: OnceLock::new(),
        })
    }

    pub fn repaint(&self) {
        if let Some(repaint) = self.repaint.get() {
            repaint();
        }
    }

    /// Adds a line to the log in the window.
    pub fn log(&self, line: impl Into<String>) {
        let mut log = lock(&self.log);
        if log.len() >= 500 {
            log.pop_front();
        }
        log.push_back(line.into());
        drop(log);
        self.repaint();
    }

    /// Logs something the user should see right now.
    pub fn notify(&self, text: impl Into<String>) {
        let text = text.into();
        *lock(&self.notice) = Some((Instant::now(), text.clone()));
        self.log(text);
    }

    /// The latest thing the user should see, for a few seconds.
    pub fn notice(&self) -> Option<String> {
        lock(&self.notice).as_ref().filter(|(at, _)| at.elapsed() < NOTICE_TIME).map(|(_, text)| text.clone())
    }

    pub fn log_lines(&self) -> Vec<String> {
        lock(&self.log).iter().cloned().collect()
    }

    /// Never call out of this module's functions, or into a plugin, from inside `read`.
    pub fn with_model<T>(&self, read: impl FnOnce(&Model) -> T) -> T {
        read(&lock(&self.model))
    }

    /// The model as it is now; costs next to nothing.
    pub fn model(&self) -> Arc<Model> {
        lock(&self.model).clone()
    }

    pub fn change_model<T>(&self, change: impl FnOnce(&mut Model) -> T) -> T {
        let result = change(Arc::make_mut(&mut lock(&self.model)));
        self.refresh_view();
        self.repaint();
        result
    }

    /// Cheaper than `change_model`, for the audio thread, which calls it only when something changed.
    /// False if there is no such client.
    pub fn set_talking(&self, client: ClientId, talking: bool) -> bool {
        let mut model = lock(&self.model);
        match model.clients.get(&client) {
            None => return false,
            Some(c) if c.talking == talking => return true,
            Some(_) => {}
        }
        if let Some(c) = Arc::make_mut(&mut model).clients.get_mut(&client) {
            c.talking = talking;
        }
        drop(model);
        self.repaint();
        let _ = self.plugin_tasks.send(Task::Talking(client, talking));
        true
    }

    pub fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }

    pub fn with_settings<T>(&self, read: impl FnOnce(&Settings) -> T) -> T {
        read(&lock(&self.settings))
    }

    pub fn change_settings(&self, change: impl FnOnce(&mut Settings)) {
        let mut settings = lock(&self.settings);
        let before = settings.clone();
        change(&mut settings);
        if *settings == before {
            return;
        }
        let after = settings.clone();
        drop(settings);
        if (&before.input_device, &before.output_device) != (&after.input_device, &after.output_device) {
            self.controls.device_generation.fetch_add(1, Relaxed);
        }
        self.unsaved.store(true, Relaxed);
        self.refresh_view();
    }

    /// Writes changed settings to disk. Separate from changing them, because a slider changes them often.
    pub fn save_settings(&self) {
        if self.unsaved.swap(false, Relaxed)
            && let Err(e) = self.profile.save_settings(&self.settings())
        {
            self.log(format!("Could not save the settings: {e}"));
        }
    }

    pub fn view(&self) -> Arc<AudioView> {
        self.view.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn refresh_view(&self) {
        // Holding the target first keeps two refreshes from finishing in the wrong order
        let mut target = self.view.write().unwrap_or_else(PoisonError::into_inner);
        let model = lock(&self.model);
        let settings = lock(&self.settings);
        let wishes = lock(&self.wishes);
        *target = Arc::new(build_view(&model, &settings, &wishes));
    }

    // ------------------------------------------------------------ connection

    pub fn set_link(&self, link: Option<Link>) {
        *lock(&self.link) = link;
    }

    /// False while offline.
    pub fn send(&self, message: ClientMessage) -> bool {
        lock(&self.link).as_ref().is_some_and(|link| link.sender.send(message).is_ok())
    }

    /// Encrypts and sends one Opus frame of our own voice. `first` starts a transmission.
    pub fn send_voice(&self, sequence: u32, first: bool, last: bool, opus: &[u8]) {
        if let Some(link) = &*lock(&self.link) {
            // Lost voice is not worth reporting
            if let Some(packet) = link.crypto.seal(sequence, first, last, opus) {
                let _ = link.connection.send_datagram(packet.encode().into());
            }
        }
    }

    /// Round trip in milliseconds
    pub fn ping(&self) -> Option<u128> {
        lock(&self.link).as_ref().map(|l| l.connection.rtt().as_millis())
    }

    pub fn close_link(&self) {
        if let Some(link) = &*lock(&self.link) {
            link.connection.close(0u32.into(), b"bye");
        }
    }

    pub fn join_channel(&self, channel: ChannelId, password: &str) {
        self.send_with_password(password, move |key, binding| ClientMessage::JoinChannel {
            channel,
            password_proof: key.map(|k| k.prove(binding)),
        });
    }

    pub fn create_channel(&self, parent: ChannelId, name: &str, password: &str) {
        let name = name.to_owned();
        self.send_with_password(password, move |password, _| ClientMessage::CreateChannel { parent, name, password });
    }

    /// Working on a password takes a moment, and neither the window nor a plugin may wait for it.
    fn send_with_password(
        &self,
        password: &str,
        message: impl FnOnce(Option<PasswordKey>, &[u8; 32]) -> ClientMessage + Send + 'static,
    ) {
        let Some((sender, binding, server)) =
            lock(&self.link).as_ref().map(|l| (l.sender.clone(), l.binding, l.fingerprint.clone()))
        else {
            return;
        };
        if password.is_empty() {
            let _ = sender.send(message(None, &binding));
            return;
        }
        let password = password.to_owned();
        let work = move || {
            let _ = sender.send(message(PasswordKey::new(&password, &server), &binding));
        };
        if let Err(e) = std::thread::Builder::new().name("password".into()).spawn(work) {
            self.notify(format!("Could not send the password: {e}"));
        }
    }

    pub fn send_status(&self) {
        self.send(ClientMessage::SetStatus {
            mic_muted: self.controls.mic_muted.load(Relaxed),
            deafened: self.controls.deafened.load(Relaxed),
        });
    }

    // ------------------------------------------------------------ plugins

    /// Changes what a plugin wants, creating its entry if needed.
    pub fn with_wishes<T>(&self, plugin: &str, change: impl FnOnce(&mut PluginWishes) -> T) -> T {
        let mut wishes = lock(&self.wishes);
        let entry = wishes.entry(plugin.to_owned()).or_default();
        let before = (entry.mic_blocked, entry.mic_open);
        let result = change(entry);
        let changed = before != (entry.mic_blocked, entry.mic_open);
        drop(wishes);
        if changed {
            self.refresh_view();
        }
        result
    }

    fn all_muted(&self) -> HashSet<ClientId> {
        lock(&self.wishes).values().flat_map(|w| w.muted.iter().copied()).collect()
    }

    pub fn set_muted(&self, plugin: &str, clients: &[ClientId], muted: bool) {
        let before = self.all_muted();
        self.with_wishes(plugin, |w| {
            for client in clients {
                if muted {
                    w.muted.insert(*client);
                } else {
                    w.muted.remove(client);
                }
            }
        });
        self.tell_mutes(&before);
    }

    fn tell_mutes(&self, before: &HashSet<ClientId>) {
        let after = self.all_muted();
        for (changed, muted) in [(&after - before, true), (before - &after, false)] {
            if !changed.is_empty() {
                self.send(ClientMessage::MuteClients { clients: changed.into_iter().collect(), muted });
            }
        }
        if after != *before {
            self.refresh_view();
        }
    }

    /// After a plugin is gone, nothing it asked for may stay behind.
    pub fn drop_wishes(&self, plugin: &str) {
        let before = self.all_muted();
        let had = lock(&self.wishes).remove(plugin);
        self.tell_mutes(&before);
        // It may have held the microphone
        self.refresh_view();
        if had.is_some_and(|w| !w.data.is_empty()) {
            self.send(ClientMessage::SetData { plugin: plugin.to_owned(), value: String::new() });
        }
    }

    pub fn forget_mutes(&self) {
        lock(&self.wishes).values_mut().for_each(|w| w.muted.clear());
        self.refresh_view();
    }

    pub fn forget_client(&self, client: ClientId) {
        lock(&self.wishes).values_mut().for_each(|w| {
            w.muted.remove(&client);
        });
    }

    pub fn published_data(&self) -> Vec<(String, String)> {
        let wishes = lock(&self.wishes);
        wishes.iter().filter(|(_, w)| !w.data.is_empty()).map(|(id, w)| (id.clone(), w.data.clone())).collect()
    }
}

fn build_view(model: &Model, settings: &Settings, wishes: &BTreeMap<String, PluginWishes>) -> AudioView {
    AudioView {
        online: model.connection == Connection::Online,
        own_id: model.own_id,
        bitrate: model.own_channel().map_or(48_000, |c| c.bitrate.clamp(16_000, 128_000) as i32),
        muted: wishes.values().flat_map(|w| w.muted.iter().copied()).collect(),
        gains: model
            .clients
            .iter()
            .filter_map(|(id, c)| Some((*id, crate::dsp::db_to_gain(*settings.volumes.get(&c.info.uid)?))))
            .collect(),
        echo_cancellation: settings.echo_cancellation,
        mic: crate::dsp::MicOptions {
            noise_suppression: settings.noise_suppression,
            auto_gain: settings.auto_gain,
            gain_db: settings.mic_gain_db,
        },
        mic_mode: settings.mic_mode,
        mic_blocked: wishes.values().any(|w| w.mic_blocked),
        mic_open: wishes.values().any(|w| w.mic_open),
        voice_threshold: settings.voice_threshold,
        output_gain: crate::dsp::db_to_gain(settings.output_gain_db),
    }
}
