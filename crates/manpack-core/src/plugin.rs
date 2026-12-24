//! Loads plugins and carries calls between them and Manpack.

use crate::dsp::{Resampler, to_f32};
use crate::shared::{AudioEvent, Connection, Shared, lock};
use libloading::Library;
use manpack_plugin_api as api;
use manpack_plugin_api::{ManpackHost, ManpackPlugin};
use manpack_proto::*;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, PoisonError, RwLock, mpsc};
use std::time::{Duration, SystemTime};

/// How long nobody may have written to a plugin before it is loaded again
const SETTLED: Duration = Duration::from_secs(1);

/// Work for the plugin thread.
pub enum Task {
    Load(PathBuf),
    Unload(PathBuf),
    /// Load plugins again whose files were replaced
    CheckFiles,
    Connected(ClientId),
    Disconnected,
    Joined(ClientId),
    Left(ClientId),
    Moved(ClientId, ChannelId, ChannelId),
    Talking(ClientId, bool),
    Data(ClientId, String),
    Message(ClientId, String, Vec<u8>),
    /// Unload everything and end the thread
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PluginInfo {
    pub path: PathBuf,
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
}

struct Context {
    shared: Arc<Shared>,
    id: Mutex<String>,
}

struct Loaded {
    info: PluginInfo,
    /// Copied from the plugin, with callbacks its version lacks left empty
    plugin: ManpackPlugin,
    /// Whether it has been told about the current connection
    told_connected: Mutex<bool>,
    host: Box<ManpackHost>,
    context: *mut Context,
    library: Option<Library>,
}

// SAFETY: the raw pointers lead to the plugin's constant strings and to our own Context, which is Sync.
// The header tells plugins that their callbacks run on two threads.
unsafe impl Send for Loaded {}
unsafe impl Sync for Loaded {}

impl Drop for Loaded {
    fn drop(&mut self) {
        // The library goes first: its unloading code may still use the host
        drop(self.library.take());
        // SAFETY: made by Box::into_raw in load(), and nothing can call the host any more
        drop(unsafe { Box::from_raw(self.context) });
        let _ = &self.host;
    }
}

pub struct Plugins {
    shared: Arc<Shared>,
    /// Held for reading during audio callbacks, so that taking a plugin off the list waits for them
    loaded: RwLock<Vec<Arc<Loaded>>>,
    /// Files that should run, and when each was last written at the time it was loaded
    wanted: Mutex<BTreeMap<PathBuf, Option<SystemTime>>>,
}

fn written(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

impl Plugins {
    /// Starts the plugin thread.
    pub fn start(shared: Arc<Shared>, tasks: mpsc::Receiver<Task>) -> (Arc<Self>, std::thread::JoinHandle<()>) {
        let plugins = Arc::new(Self { shared, loaded: RwLock::default(), wanted: Mutex::default() });
        let own = plugins.clone();
        let thread = std::thread::Builder::new()
            .name("plugins".into())
            .spawn(move || {
                for task in tasks {
                    if matches!(task, Task::Quit) {
                        break;
                    }
                    own.handle(task);
                }
                for plugin in own.list() {
                    own.unload(&plugin.path);
                }
            })
            .expect("the system can start a thread");
        (plugins, thread)
    }

    fn all(&self) -> Vec<Arc<Loaded>> {
        self.loaded.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn list(&self) -> Vec<PluginInfo> {
        self.all().iter().map(|p| p.info.clone()).collect()
    }

    fn handle(&self, task: Task) {
        // SAFETY (all callbacks below): the plugin is in the list, so it is initialized and not shut down,
        // and this is the plugin thread.
        match task {
            Task::Load(path) => self.start_plugin(&path),
            Task::Unload(path) => {
                lock(&self.wanted).remove(&path);
                self.unload(&path);
            }
            Task::CheckFiles => {
                let changed = |path: &Path, before: &Option<SystemTime>| {
                    let now = written(path);
                    // Somebody may still be writing to it
                    let finished = now.and_then(|t| t.elapsed().ok()).is_some_and(|age| age > SETTLED);
                    now != *before && (finished || now.is_some_and(|t| t > SystemTime::now()))
                };
                let changed: Vec<_> =
                    lock(&self.wanted).iter().filter(|(p, t)| changed(p, t)).map(|(p, _)| p.clone()).collect();
                for path in changed {
                    self.shared.log(format!("{} has changed", path.display()));
                    self.unload(&path);
                    self.start_plugin(&path);
                }
            }
            Task::Quit => {}
            Task::Connected(own) => self.all().iter().for_each(|p| tell_connected(p, own)),
            Task::Disconnected => {
                for p in self.all() {
                    if std::mem::take(&mut *lock(&p.told_connected))
                        && let Some(f) = p.plugin.on_disconnected
                    {
                        unsafe { f() }
                    }
                }
            }
            Task::Joined(id) => self.each(|p| p.on_client_joined, |f| unsafe { f(id.into()) }),
            Task::Left(id) => self.each(|p| p.on_client_left, |f| unsafe { f(id.into()) }),
            Task::Moved(id, from, to) => self.each(|p| p.on_client_moved, |f| unsafe { f(id.into(), from, to) }),
            Task::Talking(id, talking) => self.each(|p| p.on_talking, |f| unsafe { f(id.into(), talking.into()) }),
            Task::Data(id, plugin) => {
                for p in self.all().iter().filter(|p| p.info.id == plugin && *lock(&p.told_connected)) {
                    if let Some(f) = p.plugin.on_client_data {
                        unsafe { f(id.into()) }
                    }
                }
            }
            Task::Message(from, plugin, data) => {
                for p in self.all().iter().filter(|p| p.info.id == plugin && *lock(&p.told_connected)) {
                    if let Some(f) = p.plugin.on_message {
                        unsafe { f(from.into(), data.as_ptr().cast(), data.len()) }
                    }
                }
            }
        }
    }

    fn each<F: Copy>(&self, pick: impl Fn(&ManpackPlugin) -> Option<F>, call: impl Fn(F)) {
        for p in self.all() {
            // Events from before a plugin heard of the connection would only confuse it
            let connected = *lock(&p.told_connected);
            if connected && let Some(f) = pick(&p.plugin) {
                call(f);
            }
        }
    }

    fn start_plugin(&self, path: &Path) {
        lock(&self.wanted).insert(path.to_owned(), written(path));
        match self.load(path) {
            Ok(info) => self.shared.log(format!("Plugin {} {} loaded", info.name, info.version)),
            Err(e) => self.shared.log(format!("Could not load {}: {e}", path.display())),
        }
    }

    fn load(&self, path: &Path) -> Result<PluginInfo, String> {
        if self.all().iter().any(|p| p.info.path == path) {
            return Err("it is loaded already".into());
        }
        // SAFETY: running a plugin's code is the point; the user switched it on
        let library = unsafe { Library::new(path) }.map_err(|e| e.to_string())?;
        // SAFETY: the header defines this symbol's type
        let entry = *unsafe { library.get::<api::EntryFn>(api::ENTRY) }.map_err(|_| "it is not a Manpack plugin")?;
        let context = Box::into_raw(Box::new(Context { shared: self.shared.clone(), id: Mutex::new(String::new()) }));
        let mut loaded = Loaded {
            info: PluginInfo {
                path: path.to_owned(),
                id: String::new(),
                name: String::new(),
                version: String::new(),
                author: String::new(),
            },
            plugin: EMPTY,
            told_connected: Mutex::new(false),
            host: Box::new(host(context.cast())),
            context,
            library: Some(library),
        };
        // SAFETY: the host lives in a box as long as the library does
        let given = unsafe { entry(&*loaded.host) };
        if given.is_null() {
            return Err("it refused to start".into());
        }
        // SAFETY: the first two members are in every version; copying no more than the plugin says it has
        unsafe {
            let size = (*given).size as usize;
            if (*given).api_version == 0 || (*given).api_version > api::API_VERSION {
                return Err("it needs another version of Manpack".into());
            }
            if size < std::mem::offset_of!(ManpackPlugin, init) {
                return Err("its description is damaged".into());
            }
            let size = size.min(size_of::<ManpackPlugin>());
            std::ptr::copy_nonoverlapping(given.cast::<u8>(), (&raw mut loaded.plugin).cast::<u8>(), size);
        }
        // SAFETY: the header demands terminated strings that stay valid
        let text = |p: *const c_char| match p.is_null() {
            true => String::new(),
            false => unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned(),
        };
        let id = text(loaded.plugin.id);
        let id_ok = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
        if id.is_empty() || id.len() > MAX_PLUGIN_ID || !id.bytes().all(id_ok) {
            return Err(format!("its ID {id:?} is not valid"));
        }
        if self.all().iter().any(|p| p.info.id == id) {
            return Err(format!("another plugin with the ID {id} is loaded"));
        }
        if !(1..=2).contains(&loaded.plugin.voice_channels) {
            return Err("it asks for an unsupported number of voice channels".into());
        }
        loaded.info.name = Some(text(loaded.plugin.name)).filter(|n| !n.is_empty()).unwrap_or_else(|| id.clone());
        loaded.info.version = text(loaded.plugin.version);
        loaded.info.author = text(loaded.plugin.author);
        loaded.info.id = id.clone();
        // SAFETY: context was made above and is freed only in Loaded::drop
        *lock(&unsafe { &*context }.id) = id.clone();
        std::fs::create_dir_all(self.shared.profile.plugin_data(&id)).map_err(|e| e.to_string())?;
        // SAFETY: called once, on the plugin thread, before any other callback
        if let Some(init) = loaded.plugin.init
            && unsafe { init() } == 0
        {
            self.shared.drop_wishes(&id);
            return Err("it could not initialize".into());
        }
        let info = loaded.info.clone();
        let loaded = Arc::new(loaded);
        self.loaded.write().unwrap_or_else(PoisonError::into_inner).push(loaded.clone());
        let own = self.shared.with_model(|m| (m.connection == Connection::Online).then_some(m.own_id));
        if let Some(own) = own {
            tell_connected(&loaded, own);
        }
        Ok(info)
    }

    fn unload(&self, path: &Path) {
        let mut list = self.loaded.write().unwrap_or_else(PoisonError::into_inner);
        let Some(index) = list.iter().position(|p| p.info.path == path) else { return };
        let plugin = list.remove(index);
        // From here on no audio callback runs in it
        drop(list);
        if let Some(shutdown) = plugin.plugin.shutdown {
            // SAFETY: called once, on the plugin thread, after the last other callback
            unsafe { shutdown() }
        }
        self.shared.drop_wishes(&plugin.info.id);
        self.shared.log(format!("Plugin {} unloaded", plugin.info.name));
    }

    // ------------------------------------------------------------ audio thread

    fn for_audio(&self, mut call: impl FnMut(&ManpackPlugin)) {
        for p in self.loaded.read().unwrap_or_else(PoisonError::into_inner).iter() {
            call(&p.plugin);
        }
    }

    /// The microphone. Returns whether to send it.
    pub fn mic(&self, samples: &mut [i16; FRAME], transmit: bool) -> bool {
        let mut transmit = transmit as i32;
        self.for_audio(|p| {
            if let Some(f) = p.on_mic_audio {
                let before = transmit;
                // SAFETY: valid buffers of the stated size; the read lock keeps the plugin loaded
                unsafe { f(samples.as_mut_ptr(), FRAME, &mut transmit) };
                // A plugin may stop a block, but not open a microphone the user closed
                transmit = (before != 0 && transmit != 0) as i32;
            }
        });
        transmit != 0
    }

    /// One client's voice: mono in, stereo out.
    pub fn voice(&self, client: ClientId, mono: &[i16; FRAME]) -> [i16; FRAME * 2] {
        let mut stereo = widen(mono);
        self.for_audio(|p| {
            if let Some(f) = p.on_voice_audio {
                // SAFETY: as in mic()
                if p.voice_channels == 2 {
                    unsafe { f(client.into(), stereo.as_mut_ptr(), FRAME, 2) };
                } else {
                    let mut mono: [i16; FRAME] =
                        std::array::from_fn(|i| ((stereo[2 * i] as i32 + stereo[2 * i + 1] as i32) / 2) as i16);
                    unsafe { f(client.into(), mono.as_mut_ptr(), FRAME, 1) };
                    stereo = widen(&mono);
                }
            }
        });
        stereo
    }

    pub fn mix(&self, samples: &mut [i16], channels: u32, speaker_mask: u32) {
        self.for_audio(|p| {
            if let Some(f) = p.on_mix_audio {
                // SAFETY: as in mic()
                unsafe { f(samples.as_mut_ptr(), samples.len() / channels as usize, channels, speaker_mask) };
            }
        });
    }
}

fn widen(mono: &[i16; FRAME]) -> [i16; FRAME * 2] {
    std::array::from_fn(|i| mono[i / 2])
}

fn tell_connected(p: &Loaded, own: ClientId) {
    if !std::mem::replace(&mut *lock(&p.told_connected), true)
        && let Some(f) = p.plugin.on_connected
    {
        // SAFETY: on the plugin thread, after init
        unsafe { f(own.into()) }
    }
}

const EMPTY: ManpackPlugin = ManpackPlugin {
    size: 0,
    api_version: 0,
    id: std::ptr::null(),
    name: std::ptr::null(),
    version: std::ptr::null(),
    author: std::ptr::null(),
    voice_channels: 1,
    init: None,
    shutdown: None,
    on_connected: None,
    on_disconnected: None,
    on_client_joined: None,
    on_client_left: None,
    on_client_moved: None,
    on_talking: None,
    on_client_data: None,
    on_message: None,
    on_mic_audio: None,
    on_voice_audio: None,
    on_mix_audio: None,
};

// ---------------------------------------------------------------- functions for plugins

type H = *const ManpackHost;

fn host(context: *mut c_void) -> ManpackHost {
    ManpackHost {
        size: size_of::<ManpackHost>() as u32,
        api_version: api::API_VERSION,
        context,
        log,
        get_data_folder,
        get_own_client,
        get_clients,
        get_client_int,
        get_client_string,
        get_server_string,
        get_channels,
        get_channel_int,
        get_channel_string,
        join_channel,
        get_client_data,
        set_own_data,
        send_message,
        set_clients_muted,
        set_mic_blocked,
        set_mic_open,
        get_local_int,
        play_sound,
    }
}

/// SAFETY for this whole section: plugins pass the host pointer they were given, and buffers and strings
/// as the header describes them. Null pointers are tolerated.
unsafe fn context<'a>(host: H) -> (&'a Shared, String) {
    let context = unsafe { &*(*host).context.cast::<Context>() };
    (&context.shared, lock(&context.id).clone())
}

unsafe fn string(text: *const c_char) -> String {
    if text.is_null() { String::new() } else { unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned() }
}

unsafe fn put_string(text: Option<String>, buffer: *mut c_char, capacity: usize) -> usize {
    let Some(text) = text else { return 0 };
    let text = CString::new(text.replace('\0', "")).unwrap_or_default();
    let bytes = text.as_bytes_with_nul();
    if !buffer.is_null() && capacity > 0 {
        // Cut between characters
        let mut fits = bytes.len().min(capacity) - 1;
        while fits > 0 && bytes[fits] & 0xC0 == 0x80 {
            fits -= 1;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr().cast(), buffer, fits);
            *buffer.add(fits) = 0;
        }
    }
    bytes.len()
}

unsafe fn put_ids(ids: &[u32], buffer: *mut u32, capacity: usize) -> usize {
    if !buffer.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(ids.as_ptr(), buffer, ids.len().min(capacity)) };
    }
    ids.len()
}

unsafe fn take_ids(ids: *const u32, count: usize) -> Vec<ClientId> {
    if ids.is_null() || count == 0 {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(ids, count) }.iter().filter_map(|id| ClientId::try_from(*id).ok()).collect()
}

unsafe extern "C" fn log(host: H, level: i32, text: *const c_char) {
    let (shared, id) = unsafe { context(host) };
    let level = match level {
        api::LOG_WARNING => "warning: ",
        api::LOG_ERROR => "error: ",
        _ => "",
    };
    shared.log(format!("[{id}] {level}{}", unsafe { string(text) }));
}

unsafe extern "C" fn get_data_folder(host: H, buffer: *mut c_char, capacity: usize) -> usize {
    let (shared, id) = unsafe { context(host) };
    let folder = shared.profile.plugin_data(&id).to_string_lossy().into_owned();
    unsafe { put_string(Some(folder), buffer, capacity) }
}

unsafe extern "C" fn get_own_client(host: H) -> u32 {
    unsafe { context(host) }.0.with_model(|m| m.own_id.into())
}

unsafe extern "C" fn get_clients(host: H, channel: u32, ids: *mut u32, capacity: usize) -> usize {
    let found: Vec<u32> = unsafe { context(host) }.0.with_model(|m| {
        let wanted = |c: &&crate::shared::Client| channel == 0 || c.info.channel == channel;
        m.clients.values().filter(wanted).map(|c| c.info.id.into()).collect()
    });
    unsafe { put_ids(&found, ids, capacity) }
}

unsafe extern "C" fn get_client_int(host: H, client: u32, field: i32) -> i32 {
    let (shared, plugin) = unsafe { context(host) };
    let Ok(client) = ClientId::try_from(client) else { return -1 };
    if field == api::CLIENT_MUTED_BY_PLUGIN {
        return shared.with_wishes(&plugin, |w| w.muted.contains(&client)) as i32;
    }
    shared.with_model(|m| {
        let Some(c) = m.clients.get(&client) else { return -1 };
        match field {
            api::CLIENT_CHANNEL => c.info.channel as i32,
            api::CLIENT_TALKING => c.talking as i32,
            api::CLIENT_MIC_MUTED => c.info.mic_muted as i32,
            api::CLIENT_DEAFENED => c.info.deafened as i32,
            _ => -1,
        }
    })
}

unsafe extern "C" fn get_client_string(
    host: H,
    client: u32,
    field: i32,
    buffer: *mut c_char,
    capacity: usize,
) -> usize {
    let text = unsafe { context(host) }.0.with_model(|m| {
        let c = m.clients.get(&ClientId::try_from(client).ok()?)?;
        match field {
            api::CLIENT_NAME => Some(c.info.name.clone()),
            api::CLIENT_UID => Some(c.info.uid.clone()),
            _ => None,
        }
    });
    unsafe { put_string(text, buffer, capacity) }
}

unsafe extern "C" fn get_server_string(host: H, field: i32, buffer: *mut c_char, capacity: usize) -> usize {
    let text = unsafe { context(host) }.0.with_model(|m| match field {
        _ if m.own_id == 0 => None,
        api::SERVER_NAME => Some(m.server_name.clone()),
        api::SERVER_UID => Some(m.server_uid.clone()),
        _ => None,
    });
    unsafe { put_string(text, buffer, capacity) }
}

unsafe extern "C" fn get_channels(host: H, ids: *mut u32, capacity: usize) -> usize {
    let found: Vec<u32> = unsafe { context(host) }.0.with_model(|m| m.channels.iter().map(|c| c.id).collect());
    unsafe { put_ids(&found, ids, capacity) }
}

unsafe extern "C" fn get_channel_int(host: H, channel: u32, field: i32) -> i32 {
    unsafe { context(host) }.0.with_model(|m| {
        let Some(c) = m.channels.iter().find(|c| c.id == channel) else { return -1 };
        match field {
            api::CHANNEL_BITRATE => c.bitrate as i32,
            api::CHANNEL_HAS_PASSWORD => c.has_password as i32,
            api::CHANNEL_PARENT => c.parent as i32,
            api::CHANNEL_MAX_CLIENTS => c.max_clients as i32,
            api::CHANNEL_TEMPORARY => c.temporary as i32,
            _ => -1,
        }
    })
}

unsafe extern "C" fn get_channel_string(
    host: H,
    channel: u32,
    field: i32,
    buffer: *mut c_char,
    capacity: usize,
) -> usize {
    let text = unsafe { context(host) }.0.with_model(|m| {
        let c = m.channels.iter().find(|c| c.id == channel)?;
        match field {
            api::CHANNEL_NAME => Some(c.name.clone()),
            api::CHANNEL_TOPIC => Some(c.topic.clone()),
            _ => None,
        }
    });
    unsafe { put_string(text, buffer, capacity) }
}

unsafe extern "C" fn join_channel(host: H, channel: u32, password: *const c_char) {
    unsafe { context(host) }.0.join_channel(channel, &unsafe { string(password) });
}

unsafe extern "C" fn get_client_data(host: H, client: u32, buffer: *mut c_char, capacity: usize) -> usize {
    let (shared, plugin) = unsafe { context(host) };
    let text = shared.with_model(|m| m.clients.get(&ClientId::try_from(client).ok()?)?.info.data.get(&plugin).cloned());
    unsafe { put_string(text, buffer, capacity) }
}

unsafe extern "C" fn set_own_data(host: H, text: *const c_char) -> i32 {
    let (shared, plugin) = unsafe { context(host) };
    let value = unsafe { string(text) };
    if value.len() > MAX_CLIENT_DATA {
        return 0;
    }
    let changed = shared.with_wishes(&plugin, |w| std::mem::replace(&mut w.data, value.clone()) != value);
    if changed {
        shared.send(ClientMessage::SetData { plugin, value });
    }
    1
}

unsafe extern "C" fn send_message(host: H, ids: *const u32, count: usize, data: *const c_void, length: usize) -> i32 {
    let (shared, plugin) = unsafe { context(host) };
    if length > MAX_PLUGIN_MESSAGE || (data.is_null() && length > 0) || count > ClientId::MAX as usize {
        return 0;
    }
    let data = if length == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(data.cast::<u8>(), length) }.to_vec()
    };
    let target = if ids.is_null() { Target::Channel } else { Target::Clients(unsafe { take_ids(ids, count) }) };
    shared.send(ClientMessage::PluginMessage { plugin, target, data }) as i32
}

unsafe extern "C" fn set_clients_muted(host: H, ids: *const u32, count: usize, muted: i32) {
    let (shared, plugin) = unsafe { context(host) };
    shared.set_muted(&plugin, &unsafe { take_ids(ids, count) }, muted != 0);
}

unsafe extern "C" fn set_mic_blocked(host: H, blocked: i32) {
    let (shared, plugin) = unsafe { context(host) };
    shared.with_wishes(&plugin, |w| w.mic_blocked = blocked != 0);
}

unsafe extern "C" fn set_mic_open(host: H, open: i32) {
    let (shared, plugin) = unsafe { context(host) };
    shared.with_wishes(&plugin, |w| w.mic_open = open != 0);
}

unsafe extern "C" fn get_local_int(host: H, field: i32) -> i32 {
    let (shared, _) = unsafe { context(host) };
    match field {
        api::LOCAL_VOICE_ACTIVATION => (shared.view().mic_mode != crate::settings::MicMode::PushToTalk) as i32,
        api::LOCAL_USER_MIC_MUTED => shared.controls.mic_muted.load(Relaxed) as i32,
        api::LOCAL_DEAFENED => shared.controls.deafened.load(Relaxed) as i32,
        api::LOCAL_USER_TALKING => shared.controls.user_talking.load(Relaxed) as i32,
        _ => -1,
    }
}

unsafe extern "C" fn play_sound(
    host: H,
    samples: *const i16,
    frames: usize,
    channels: u32,
    sample_rate: u32,
    gain: f32,
) -> i32 {
    let (shared, _) = unsafe { context(host) };
    let valid = !samples.is_null()
        && (1..=2).contains(&channels)
        && (8_000..=192_000).contains(&sample_rate)
        && frames <= sample_rate as usize * 600
        && gain.is_finite();
    if !valid {
        return 0;
    }
    let samples = unsafe { std::slice::from_raw_parts(samples, frames * channels as usize) };
    let stereo: Vec<f32> = if channels == 1 {
        samples.iter().flat_map(|s| [to_f32(*s) * gain; 2]).collect()
    } else {
        samples.iter().map(|s| to_f32(*s) * gain).collect()
    };
    match Resampler::convert(sample_rate, SAMPLE_RATE, 2, &stereo) {
        Ok(sound) => shared.audio.send(AudioEvent::Sound(sound)).is_ok() as i32,
        Err(_) => 0,
    }
}
