// SPDX-License-Identifier: MPL-2.0
//! State shared by the window, the network, the audio thread and the plugins.

use crate::crypto::VoiceCrypto;
use crate::cue::{Cue, Kind};
use crate::hotkey::Chooser;
use crate::jitter::Frame;
use crate::plugin::Task;
use crate::settings::{MAX_RELEASE_DELAY, MicMode, Profile, Settings};
use crate::whisper::{OWN_WHISPERS, REPLY, WhisperTarget};
use manpack_proto::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock, mpsc};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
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
    /// What they say is not for the channel
    pub whispering: bool,
}

impl From<ClientInfo> for Client {
    fn from(info: ClientInfo) -> Self {
        Self { info, talking: false, whispering: false }
    }
}

/// What the window shows and plugins ask about.
#[derive(Clone, Debug, Default)]
pub struct Model {
    pub connection: Connection,
    pub own_id: ClientId,
    pub server: ServerInfo,
    pub server_uid: String,
    /// For admins, once asked for
    pub bans: Vec<BanInfo>,
    /// For those who may give roles, once asked for
    pub people: Vec<PersonInfo>,
    pub channels: Vec<ChannelInfo>,
    pub clients: BTreeMap<ClientId, Client>,
}

impl Model {
    pub fn own_channel(&self) -> Option<&ChannelInfo> {
        let own = self.clients.get(&self.own_id)?;
        self.channels.iter().find(|c| c.id == own.info.channel)
    }

    pub fn own(&self) -> Option<&ClientInfo> {
        self.clients.get(&self.own_id).map(|c| &c.info)
    }

    pub fn may(&self, right: Rights) -> bool {
        self.own().is_some_and(|c| self.server.rights(c.role).has(right))
    }

    /// Whether we may do something to somebody that needs a higher role than theirs
    pub fn may_to(&self, right: Rights, other: &ClientInfo) -> bool {
        self.may(right) && self.own().is_some_and(|c| self.server.outranks(c.role, other.role))
    }

    /// Why nobody hears us in this channel
    pub fn speechless(&self) -> Option<&'static str> {
        let (own, channel) = (self.own()?, self.own_channel()?);
        if own.silenced {
            Some("Muted for everyone")
        } else if channel.away {
            Some("Nobody can talk here")
        } else if !self.server.reaches(own.role, channel.speak_from) {
            Some("You can only listen here")
        } else {
            None
        }
    }

    pub fn others_in_own_channel(&self) -> Vec<ClientId> {
        let Some(own) = self.clients.get(&self.own_id) else { return Vec::new() };
        let here = self.clients.values().filter(|c| c.info.channel == own.info.channel && c.info.id != own.info.id);
        here.map(|c| c.info.id).collect()
    }

    /// Every channel below its parent, with its depth.
    pub fn channel_tree(&self) -> Vec<(usize, &ChannelInfo)> {
        let mut children: BTreeMap<ChannelId, Vec<&ChannelInfo>> = BTreeMap::new();
        for channel in &self.channels {
            children.entry(channel.parent).or_default().push(channel);
        }
        children.values_mut().for_each(|c| c.sort_by_key(|c| std::cmp::Reverse((c.position, c.id))));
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
    /// The stream of the whisper key that is held, or 0
    pub whisper: AtomicU8,
    /// How many people hear each whisper
    whisper_reach: [AtomicU32; WHISPERS as usize],
    /// The user has not touched the PC for as long as the server wants to know
    away: AtomicBool,
    /// Plays the processed microphone back to the user
    pub mic_test: AtomicBool,
    /// Changed whenever the audio devices must be opened again
    pub device_generation: AtomicU32,
    mic_db: AtomicU32,
    speech: AtomicU32,
    pub transmitting: AtomicBool,
    /// It goes to people and not to the channel
    pub whispering: AtomicBool,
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
    /// By the user, who does not want to hear them whisper either
    pub unwanted: HashSet<ClientId>,
    /// Nobody would hear us in the channel
    pub speechless: bool,
    /// The others get quieter while one of these talks
    pub priority: HashSet<ClientId>,
    /// Linear gain; 1 if missing
    pub gains: HashMap<ClientId, f32>,
    pub echo_cancellation: bool,
    pub mic: crate::dsp::MicOptions,
    pub mic_mode: MicMode,
    /// How many blocks push-to-talk goes on after the key was let go
    pub release_blocks: u32,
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
    /// Its game is running
    pub in_game: bool,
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
    /// The same, but one of our own, which plugins do not change and which is heard even with the sound off
    Cue(Vec<f32>),
}

/// Where to go back to after a lost connection
#[derive(Default)]
struct Home {
    /// 0 if it is not there any more
    channel: ChannelId,
    /// Its name, the name of the one it is in, and so on. A server may number its channels anew when it restarts.
    path: Vec<String>,
    /// What the passwords became that opened channels in this session
    keys: HashMap<ChannelId, PasswordKey>,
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
    /// Whose voices the server knows that we do not want. Locked before all others.
    refused: Mutex<HashSet<ClientId>>,
    home: Arc<Mutex<Home>>,
    pub chooser: Chooser,
    /// Whoever whispered to us last
    whispered: Mutex<Option<ClientId>>,
    /// Somebody may have become a listener of our whispers, or no longer be one
    pub whispers_changed: Notify,
    log: Mutex<VecDeque<String>>,
    /// Lines ever written to it
    logged: AtomicUsize,
    notice: Mutex<Option<(Instant, String)>>,
    pub audio: mpsc::Sender<AudioEvent>,
    pub plugin_tasks: mpsc::Sender<Task>,
    pub repaint: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

/// What to do with a password that somebody may have typed
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasswordChange {
    Keep,
    /// Empty for none
    Set(String),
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
            refused: Mutex::default(),
            home: Arc::default(),
            chooser: Chooser::default(),
            whispered: Mutex::default(),
            whispers_changed: Notify::new(),
            log: Mutex::default(),
            logged: AtomicUsize::new(0),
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
        self.logged.fetch_add(1, Relaxed);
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

    /// What was logged after so many lines, as far as it is still there, and how many there were until now.
    pub fn log_after(&self, lines: usize) -> (Vec<String>, usize) {
        let log = lock(&self.log);
        let logged = self.logged.load(Relaxed);
        let new = logged.saturating_sub(lines).min(log.len());
        (log.iter().skip(log.len() - new).cloned().collect(), logged)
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
        self.whispers_changed.notify_one();
        self.repaint();
        result
    }

    /// Cheaper than `change_model`, for the audio thread, which calls it only when something changed.
    /// False if there is no such client.
    pub fn set_talking(&self, client: ClientId, talking: bool, whisper: bool) -> bool {
        let mut model = lock(&self.model);
        let own = client == model.own_id;
        let whispering = talking && whisper;
        let before = match model.clients.get(&client) {
            None => return false,
            Some(c) if (c.talking, c.whispering) == (talking, whispering) => return true,
            Some(c) => c.talking && !c.whispering,
        };
        if let Some(c) = Arc::make_mut(&mut model).clients.get_mut(&client) {
            (c.talking, c.whispering) = (talking, whispering);
        }
        drop(model);
        self.repaint();
        if whispering && !own {
            *lock(&self.whispered) = Some(client);
            self.whispers_changed.notify_one();
            self.cue(Cue::Whisper);
        }
        // Plugins work with what is said in the channel
        let after = talking && !whispering;
        if before != after {
            let _ = self.plugin_tasks.send(Task::Talking(client, after));
        }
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
        if before.muted_people != after.muted_people {
            self.tell_mutes();
        }
        if before.accept_whispers != after.accept_whispers {
            self.send_status();
        }
        self.whispers_changed.notify_one();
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
        let mut refused = lock(&self.refused);
        refused.clear();
        *lock(&self.link) = link;
        *lock(&self.whispered) = None;
    }

    /// False while offline.
    pub fn send(&self, message: ClientMessage) -> bool {
        lock(&self.link).as_ref().is_some_and(|link| link.sender.send(message).is_ok())
    }

    /// Encrypts and sends one Opus frame of our own voice. `first` starts a transmission.
    pub fn send_voice(&self, stream: u8, sequence: u32, first: bool, last: bool, opus: &[u8]) {
        if let Some(link) = &*lock(&self.link) {
            // Lost voice is not worth reporting
            if let Some(packet) = link.crypto.seal(stream, sequence, first, last, opus) {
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

    pub fn join_channel(self: &Arc<Self>, channel: ChannelId, password: &str) {
        let home = self.home.clone();
        self.send_with_password(password, move |key, binding| {
            if let Some(key) = key {
                lock(&home).keys.insert(channel, key);
            }
            ClientMessage::JoinChannel { channel, password_proof: key.map(|k| k.prove(binding)) }
        });
    }

    /// For a new session, which starts wherever the server puts us.
    pub fn forget_home(&self) {
        *lock(&self.home) = Home::default();
    }

    /// Notes the channel we are in now. Not the one for people who are away, if that is why we are there: the server
    /// brings us back from it.
    pub fn remember_home(&self) {
        let channel = self.with_model(|m| m.own_channel().map(|c| (c.id, c.away)));
        if let Some((id, away)) = channel
            && !(away && self.controls.away.load(Relaxed))
        {
            lock(&self.home).channel = id;
            self.refresh_home();
        }
    }

    /// Somebody may have renamed or moved the channel, or one it is in.
    pub fn refresh_home(&self) {
        let channel = lock(&self.home).channel;
        let path = self.with_model(|m| path(&m.channels, channel));
        if !path.is_empty() {
            lock(&self.home).path = path;
        }
    }

    /// Asks for the channel we were in when the connection was lost, if it is still there.
    pub fn go_home(&self, channels: &[ChannelInfo], current: ChannelId) {
        let message = {
            let mut home = lock(&self.home);
            let same = |c: &&ChannelInfo| home.path.first() == Some(&c.name) && home.path == path(channels, c.id);
            let channel = channels.iter().find(same).map_or(0, |c| c.id);
            let old = std::mem::replace(&mut home.channel, channel);
            // The others belong to numbers that may mean something else now
            let key = home.keys.remove(&old);
            home.keys = key.into_iter().map(|key| (channel, key)).collect();
            if channel == 0 || channel == current {
                return;
            }
            let binding = lock(&self.link).as_ref().map(|l| l.binding);
            let password_proof = key.zip(binding).map(|(key, binding)| key.prove(&binding));
            ClientMessage::JoinChannel { channel, password_proof }
        };
        self.send(message);
    }

    pub fn create_channel(self: &Arc<Self>, parent: ChannelId, name: &str, password: &str) {
        let name = name.to_owned();
        self.send_with_password(password, move |password, _| ClientMessage::CreateChannel { parent, name, password });
    }

    pub fn change_with_password(
        self: &Arc<Self>,
        password: PasswordChange,
        message: impl FnOnce(NewPassword) -> ClientMessage + Send + 'static,
    ) {
        match password {
            PasswordChange::Keep => drop(self.send(message(NewPassword::Keep))),
            PasswordChange::Set(password) => self.send_with_password(&password, move |key, _| {
                message(key.map_or(NewPassword::Remove, NewPassword::Set))
            }),
        }
    }

    /// Working on a password takes a moment, and neither the window nor a plugin may wait for it.
    fn send_with_password(
        self: &Arc<Self>,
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
        let (password, shared) = (password.to_owned(), self.clone());
        // Without a key nothing is sent: a message without one would remove the password
        let work = move || match PasswordKey::new(&password, &server) {
            Ok(key) => drop(sender.send(message(key, &binding))),
            Err(e) => shared.notify(format!("Nothing was changed: {e}")),
        };
        if let Err(e) = std::thread::Builder::new().name("password".into()).spawn(work) {
            self.notify(format!("Could not send the password: {e}"));
        }
    }

    pub fn set_mic_muted(&self, muted: bool) {
        if self.controls.mic_muted.swap(muted, Relaxed) != muted {
            self.cue(if muted { Cue::MicOff } else { Cue::MicOn });
            self.send_status();
            self.repaint();
        }
    }

    pub fn set_deafened(&self, deafened: bool) {
        if self.controls.deafened.swap(deafened, Relaxed) != deafened {
            self.cue(if deafened { Cue::SoundOff } else { Cue::SoundOn });
            self.send_status();
            self.repaint();
        }
    }

    /// Plays a sound for something that happened, if the user wants it.
    pub fn cue(&self, cue: Cue) {
        let cues = self.with_settings(|s| s.cues.clone());
        let wanted = match cue.kind() {
            Kind::People => cues.people && !(cues.quiet_in_game && self.in_game()),
            Kind::Own => cues.own,
            Kind::Talking => cues.talking,
        };
        if wanted {
            let _ = self.audio.send(AudioEvent::Cue(cue.sound(cues.volume_db)));
        }
    }

    /// A plugin says that its game is running.
    pub fn in_game(&self) -> bool {
        lock(&self.wishes).values().any(|w| w.in_game)
    }

    pub fn send_status(&self) {
        self.send(ClientMessage::SetStatus(Status {
            mic_muted: self.controls.mic_muted.load(Relaxed),
            deafened: self.controls.deafened.load(Relaxed),
            away: self.controls.away.load(Relaxed),
            whispers: self.with_settings(|s| s.accept_whispers),
        }));
    }

    /// Tells the server when the user leaves the PC and returns, if it wants to know.
    pub fn set_idle(&self, time: Duration) {
        let limit = self.with_model(|m| u64::from(m.server.away_minutes) * 60);
        let away = limit > 0 && time.as_secs() >= limit;
        if self.controls.away.swap(away, Relaxed) != away {
            self.send_status();
        }
    }

    /// Who should hear each whisper now
    pub fn whisper_listeners(&self) -> Vec<(u8, BTreeSet<ClientId>)> {
        let model = self.model();
        let whispers = self.with_settings(|s| s.whispers.clone());
        let mut targets: Vec<_> =
            whispers.into_iter().take(OWN_WHISPERS).zip(1..).map(|(w, n)| (n, w.targets)).collect();
        // Those that were removed
        targets.extend((targets.len() as u8 + 1..REPLY).map(|n| (n, Vec::new())));
        let last = *lock(&self.whispered);
        let person = |c: &Client| WhisperTarget::Person { uid: c.info.uid.clone(), name: String::new() };
        targets.push((REPLY, last.and_then(|id| model.clients.get(&id)).map(person).into_iter().collect()));
        let found: Vec<_> = targets.into_iter().map(|(n, t)| (n, model.whisper_listeners(&t))).collect();
        for (n, listeners) in &found {
            self.controls.whisper_reach[usize::from(n - 1)].store(listeners.len() as u32, Relaxed);
        }
        found
    }

    /// How many people hear this whisper
    pub fn whisper_reach(&self, stream: u8) -> u32 {
        self.controls.whisper_reach.get(usize::from(stream).wrapping_sub(1)).map_or(0, |n| n.load(Relaxed))
    }

    /// Whoever an answer goes to
    pub fn last_whisper(&self) -> Option<ClientId> {
        *lock(&self.whispered)
    }

    // ------------------------------------------------------------ plugins

    /// Changes what a plugin wants, creating its entry if needed.
    pub fn with_wishes<T>(&self, plugin: &str, change: impl FnOnce(&mut PluginWishes) -> T) -> T {
        let mut wishes = lock(&self.wishes);
        let entry = wishes.entry(plugin.to_owned()).or_default();
        let before = (entry.mic_blocked, entry.mic_open, entry.in_game);
        let result = change(entry);
        let changed = before != (entry.mic_blocked, entry.mic_open, entry.in_game);
        drop(wishes);
        if changed {
            self.refresh_view();
        }
        result
    }

    /// Tells everybody something about our client on behalf of a plugin. False if that is too much.
    pub fn publish(&self, plugin: &str, value: String) -> bool {
        if value.len() > MAX_CLIENT_DATA {
            return false;
        }
        // The server would end the connection
        let others = lock(&self.wishes).iter().filter(|(id, w)| *id != plugin && !w.data.is_empty()).count();
        if !value.is_empty() && others >= MAX_CLIENT_DATA_ENTRIES {
            return false;
        }
        if self.with_wishes(plugin, |w| std::mem::replace(&mut w.data, value.clone()) != value) {
            self.send(ClientMessage::SetData { plugin: plugin.to_owned(), value });
        }
        true
    }

    /// To these people, or to everybody in the channel.
    pub fn send_plugin_message(&self, plugin: String, clients: Option<Vec<ClientId>>, data: Vec<u8>) -> bool {
        let target = clients.map_or(Target::Channel, |mut ids| {
            // Any longer list could be more than the server reads
            ids.sort_unstable();
            ids.dedup();
            self.with_model(|m| ids.retain(|id| m.clients.contains_key(id)));
            Target::Clients(ids)
        });
        self.send(ClientMessage::PluginMessage { plugin, target, data })
    }

    /// By a plugin, or by the user
    fn all_muted(&self) -> HashSet<ClientId> {
        let model = self.model();
        let people = self.with_settings(|s| s.muted_people.clone());
        let by_user = model.clients.values().filter(|c| people.contains(&c.info.uid)).map(|c| c.info.id);
        by_user.chain(lock(&self.wishes).values().flat_map(|w| w.muted.iter().copied())).collect()
    }

    pub fn set_muted(&self, plugin: &str, clients: &[ClientId], muted: bool) {
        self.with_wishes(plugin, |w| {
            for client in clients {
                if muted {
                    w.muted.insert(*client);
                } else {
                    w.muted.remove(client);
                }
            }
        });
        self.tell_mutes();
    }

    /// Asks the server for exactly the voices that we want to hear.
    pub fn tell_mutes(&self) {
        // Kept until the end, so that two changes at once reach the server in the right order
        let mut refused = lock(&self.refused);
        let after = self.all_muted();
        let mut changed = false;
        for (clients, muted) in [(&after - &refused, true), (&*refused - &after, false)] {
            if !clients.is_empty() {
                changed = true;
                // A plugin may name any number of them, but the server reads only so much at once
                for part in clients.into_iter().collect::<Vec<_>>().chunks(MAX_MOVED) {
                    self.send(ClientMessage::MuteClients { clients: part.to_vec(), muted });
                }
            }
        }
        *refused = after;
        drop(refused);
        if changed {
            self.refresh_view();
        }
    }

    /// After a plugin is gone, nothing it asked for may stay behind.
    pub fn drop_wishes(&self, plugin: &str) {
        let had = lock(&self.wishes).remove(plugin);
        self.tell_mutes();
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
        lock(&self.whispered).take_if(|c| *c == client);
        lock(&self.wishes).values_mut().for_each(|w| {
            w.muted.remove(&client);
        });
        // Somebody else may get this number. And whoever only went where we cannot see them keeps theirs, so the server
        // must forget the mute like we do, or they would stay silent after coming back.
        let mut refused = lock(&self.refused);
        if refused.remove(&client) {
            self.send(ClientMessage::MuteClients { clients: vec![client], muted: false });
        }
        drop(refused);
    }

    pub fn published_data(&self) -> Vec<(String, String)> {
        let wishes = lock(&self.wishes);
        wishes.iter().filter(|(_, w)| !w.data.is_empty()).map(|(id, w)| (id.clone(), w.data.clone())).collect()
    }
}

/// The names of a channel, of the one it is in, and so on. Empty if there is no such channel.
fn path(channels: &[ChannelInfo], channel: ChannelId) -> Vec<String> {
    let find = |id: ChannelId| channels.iter().find(|c| c.id == id);
    // A hostile server could put channels into each other in a circle
    std::iter::successors(find(channel), |c| find(c.parent)).take(MAX_DEPTH).map(|c| c.name.clone()).collect()
}

fn build_view(model: &Model, settings: &Settings, wishes: &BTreeMap<String, PluginWishes>) -> AudioView {
    let own_channel = model.own_channel();
    let unwanted: HashSet<ClientId> =
        model.clients.values().filter(|c| settings.muted_people.contains(&c.info.uid)).map(|c| c.info.id).collect();
    let in_game = wishes.values().any(|w| w.in_game);
    AudioView {
        online: model.connection == Connection::Online,
        own_id: model.own_id,
        bitrate: own_channel.map_or(48_000, |c| c.bitrate.clamp(16_000, 128_000) as i32),
        muted: wishes.values().flat_map(|w| w.muted.iter().copied()).chain(unwanted.iter().copied()).collect(),
        unwanted,
        speechless: model.speechless().is_some(),
        priority: model
            .clients
            .values()
            // In a game, a plugin decides how loud everybody is
            .filter(|c| !in_game && model.server.rights(c.info.role).has(Rights::PRIORITY))
            .map(|c| c.info.id)
            .collect(),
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
        mic_mode: if own_channel.is_some_and(|c| c.push_to_talk) { MicMode::PushToTalk } else { settings.mic_mode },
        release_blocks: settings.release_delay.min(MAX_RELEASE_DELAY) / 10,
        mic_blocked: wishes.values().any(|w| w.mic_blocked),
        mic_open: wishes.values().any(|w| w.mic_open),
        voice_threshold: settings.voice_threshold,
        output_gain: crate::dsp::db_to_gain(settings.output_gain_db),
    }
}
