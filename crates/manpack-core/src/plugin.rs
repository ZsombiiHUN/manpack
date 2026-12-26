// SPDX-License-Identifier: MPL-2.0
//! Loads plugins and carries calls between them and Manpack.

mod host;

use crate::shared::{Connection, Shared, lock};
use libloading::Library;
use manpack_plugin_api as api;
use manpack_plugin_api::{ManpackHost, ManpackPlugin};
use manpack_proto::*;
use std::collections::BTreeMap;
use std::ffi::{CStr, c_char};
use std::path::{Path, PathBuf};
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
// SAFETY: as above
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

/// Windows then looks for the DLLs a plugin needs next to it and in its own folder, but not in the current folder,
/// where a download could lie.
#[cfg(windows)]
fn open_library(path: &Path) -> Result<Library, String> {
    use libloading::os::windows::{LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library as Dll};
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let places = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;
    // SAFETY: running a plugin's code is the point; the user switched it on
    unsafe { Dll::load_with_flags(path, places) }.map(Library::from).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn open_library(path: &Path) -> Result<Library, String> {
    // SAFETY: running a plugin's code is the point; the user switched it on
    unsafe { Library::new(path) }.map_err(|e| e.to_string())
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

    #[expect(
        clippy::undocumented_unsafe_blocks,
        reason = "one reason for all: the plugin is in the list, so it is initialized and not shut down, and this is \
                  the plugin thread"
    )]
    fn handle(&self, task: Task) {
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
        let library = open_library(path)?;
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
            host: Box::new(host::host(context.cast())),
            context,
            library: Some(library),
        };
        // SAFETY: the host lives in a box as long as the library does
        let given = unsafe { entry(&raw const *loaded.host) };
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
        let text = |p: *const c_char| {
            if p.is_null() {
                return String::new();
            }
            // SAFETY: the header demands terminated strings that stay valid
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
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
        loaded.info.id.clone_from(&id);
        // SAFETY: context was made above and is freed only in Loaded::drop
        lock(&unsafe { &*context }.id).clone_from(&id);
        std::fs::create_dir_all(self.shared.profile.plugin_data(&id)).map_err(|e| e.to_string())?;
        // SAFETY: called once, on the plugin thread, before any other callback
        let started = loaded.plugin.init.is_none_or(|init| unsafe { init() } != 0);
        if !started {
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
        let mut transmit = i32::from(transmit);
        self.for_audio(|p| {
            if let Some(f) = p.on_mic_audio {
                let before = transmit;
                // SAFETY: valid buffers of the stated size; the read lock keeps the plugin loaded
                unsafe { f(samples.as_mut_ptr(), FRAME, &raw mut transmit) };
                // A plugin may stop a block, but not open a microphone the user closed
                transmit = i32::from(before != 0 && transmit != 0);
            }
        });
        transmit != 0
    }

    /// One client's voice: mono in, stereo out.
    pub fn voice(&self, client: ClientId, mono: &[i16; FRAME]) -> [i16; FRAME * 2] {
        let mut stereo = widen(mono);
        self.for_audio(|p| {
            if let Some(f) = p.on_voice_audio {
                if p.voice_channels == 2 {
                    // SAFETY: as in mic()
                    unsafe { f(client.into(), stereo.as_mut_ptr(), FRAME, 2) };
                } else {
                    let mut mono: [i16; FRAME] = std::array::from_fn(|i| {
                        i32::midpoint(i32::from(stereo[2 * i]), i32::from(stereo[2 * i + 1])) as i16
                    });
                    // SAFETY: as in mic()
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
