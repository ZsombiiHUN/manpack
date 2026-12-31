// SPDX-License-Identifier: MPL-2.0
use crate::hotkey::Binding;
use crate::whisper::Whisper;
use manpack_proto::Identity;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MicMode {
    #[default]
    PushToTalk,
    VoiceActivation,
    AlwaysOn,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    pub address: String,
    #[serde(default, with = "crate::secret")]
    pub password: String,
}

/// Keys that work while a game has the focus
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    /// While held
    pub talk: Binding,
    pub mute: Binding,
    pub deafen: Binding,
    /// Switches between push-to-talk and voice activation
    pub mode: Binding,
    /// Whispers to whoever whispered to us last
    pub reply: Binding,
}

impl Default for Hotkeys {
    fn default() -> Self {
        let none = Binding::default;
        Self { talk: Binding::key(0x14 /* Caps Lock */), mute: none(), deafen: none(), mode: none(), reply: none() }
    }
}

/// Which sounds to play when something happens
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cues {
    pub volume_db: f32,
    /// Somebody comes or goes
    pub people: bool,
    /// Our own microphone, sound and connection
    pub own: bool,
    /// We start and stop talking
    pub talking: bool,
    /// No sounds about people while a game uses Manpack
    pub quiet_in_game: bool,
}

impl Default for Cues {
    fn default() -> Self {
        Self { volume_db: 0.0, people: true, own: true, talking: false, quiet_in_game: true }
    }
}

/// Devices and sound settings that belong together, for example those for a headset
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioProfile {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub mic_mode: MicMode,
    pub voice_threshold: f32,
    pub echo_cancellation: bool,
    pub noise_suppression: bool,
    pub auto_gain: bool,
    pub mic_gain_db: f32,
    pub output_gain_db: f32,
}

/// The longest time that a transmission goes on after the key was let go, in ms
pub const MAX_RELEASE_DELAY: u32 = 1000;

/// How many servers the join page remembers
const MAX_RECENT: usize = 8;

/// A server we have been on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecentServer {
    pub name: String,
    #[serde(flatten)]
    pub server: Bookmark,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub name: String,
    pub last_server: Bookmark,
    /// Newest first
    pub recent_servers: Vec<RecentServer>,
    /// cpal device ID; None follows the system
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub mic_mode: MicMode,
    pub hotkeys: Hotkeys,
    /// Only in files from before 0.3: a Windows virtual key code
    #[serde(skip_serializing)]
    #[doc(hidden)]
    pub push_to_talk_key: Option<u16>,
    /// How long push-to-talk goes on after the key was let go, in ms, so that no last syllable is lost
    pub release_delay: u32,
    pub cues: Cues,
    /// At most as many as there are streams for it
    pub whispers: Vec<Whisper>,
    /// Others may whisper to us
    pub accept_whispers: bool,
    /// By name
    pub profiles: BTreeMap<String, AudioProfile>,
    /// The one in use; empty if there is none
    pub profile: String,
    /// Voice activation: how sure the speech detector must be, 0 to 1
    pub voice_threshold: f32,
    /// Takes what the speakers play out of the microphone
    pub echo_cancellation: bool,
    pub noise_suppression: bool,
    pub auto_gain: bool,
    pub mic_gain_db: f32,
    pub output_gain_db: f32,
    pub enabled_plugins: BTreeSet<String>,
    /// Files the user was asked about
    pub known_plugins: BTreeSet<String>,
    pub automatic_updates: bool,
    /// Volume in dB by client UID
    pub volumes: BTreeMap<String, f32>,
    /// UIDs of people we do not want to hear
    pub muted_people: BTreeSet<String>,
    /// The welcome message last read, by server fingerprint
    pub welcomes: BTreeMap<String, String>,
    /// A small window that stays in front and shows who talks
    pub talk_window: bool,
    /// Where it stands on the screen
    pub talk_window_at: Option<(f32, f32)>,
    /// The user went through the first setup, or skipped it
    pub set_up: bool,
    /// Certificate fingerprint by server address
    pub known_servers: BTreeMap<String, String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            name: String::new(),
            last_server: Bookmark { address: String::new(), password: String::new() },
            recent_servers: Vec::new(),
            input_device: None,
            output_device: None,
            mic_mode: MicMode::PushToTalk,
            hotkeys: Hotkeys::default(),
            push_to_talk_key: None,
            release_delay: 150,
            cues: Cues::default(),
            whispers: Vec::new(),
            accept_whispers: true,
            profiles: BTreeMap::new(),
            profile: String::new(),
            voice_threshold: 0.6,
            echo_cancellation: true,
            noise_suppression: true,
            auto_gain: true,
            mic_gain_db: 0.0,
            output_gain_db: 0.0,
            enabled_plugins: BTreeSet::new(),
            known_plugins: BTreeSet::new(),
            automatic_updates: true,
            volumes: BTreeMap::new(),
            muted_people: BTreeSet::new(),
            welcomes: BTreeMap::new(),
            talk_window: false,
            talk_window_at: None,
            set_up: false,
            known_servers: BTreeMap::new(),
        }
    }
}

impl Settings {
    fn audio(&self) -> AudioProfile {
        AudioProfile {
            input_device: self.input_device.clone(),
            output_device: self.output_device.clone(),
            mic_mode: self.mic_mode,
            voice_threshold: self.voice_threshold,
            echo_cancellation: self.echo_cancellation,
            noise_suppression: self.noise_suppression,
            auto_gain: self.auto_gain,
            mic_gain_db: self.mic_gain_db,
            output_gain_db: self.output_gain_db,
        }
    }

    /// Makes a profile out of how things are now, and uses it.
    pub fn add_profile(&mut self, name: &str) {
        self.keep_profile();
        self.profiles.insert(name.to_owned(), self.audio());
        name.clone_into(&mut self.profile);
    }

    /// Changes belong to the profile in which they were made.
    fn keep_profile(&mut self) {
        let audio = self.audio();
        if let Some(old) = self.profiles.get_mut(&self.profile) {
            *old = audio;
        }
    }

    pub fn use_profile(&mut self, name: &str) {
        self.keep_profile();
        if let Some(audio) = self.profiles.get(name).cloned() {
            name.clone_into(&mut self.profile);
            self.input_device = audio.input_device;
            self.output_device = audio.output_device;
            self.mic_mode = audio.mic_mode;
            self.voice_threshold = audio.voice_threshold;
            self.echo_cancellation = audio.echo_cancellation;
            self.noise_suppression = audio.noise_suppression;
            self.auto_gain = audio.auto_gain;
            self.mic_gain_db = audio.mic_gain_db;
            self.output_gain_db = audio.output_gain_db;
        }
    }

    pub fn remove_profile(&mut self, name: &str) {
        self.profiles.remove(name);
        if self.profile == name {
            self.profile.clear();
        }
    }

    /// Puts the server we just joined at the top of the list.
    pub fn remember_server(&mut self, name: &str) {
        let server = self.last_server.clone();
        let known = crate::net::known_as(&server.address);
        self.recent_servers.retain(|r| crate::net::known_as(&r.server.address) != known);
        self.recent_servers.insert(0, RecentServer { name: name.to_owned(), server });
        self.recent_servers.truncate(MAX_RECENT);
    }
}

/// The folder with a user's settings, identity and plugins.
#[derive(Clone, Debug)]
pub struct Profile(PathBuf);

impl Profile {
    pub fn open(folder: impl Into<PathBuf>) -> io::Result<Self> {
        let profile = Self(folder.into());
        std::fs::create_dir_all(profile.plugins())?;
        Ok(profile)
    }

    pub fn default_folder() -> PathBuf {
        let path = |name| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let base = if cfg!(windows) {
            path("APPDATA")
        } else if cfg!(target_os = "macos") {
            path("HOME").map(|home| home.join("Library/Application Support"))
        } else {
            path("XDG_CONFIG_HOME").or_else(|| Some(path("HOME")?.join(".config")))
        };
        base.unwrap_or_else(|| ".".into()).join("Manpack")
    }

    pub fn folder(&self) -> &Path {
        &self.0
    }

    pub fn plugins(&self) -> PathBuf {
        self.0.join("plugins")
    }

    pub fn plugin_data(&self, id: &str) -> PathBuf {
        self.0.join("plugin-data").join(id)
    }

    /// Loads the key pair, creating it on first start. A damaged file is an error: replacing it would
    /// silently make the user somebody else.
    pub fn identity(&self) -> io::Result<Identity> {
        let path = self.0.join("identity.key");
        match std::fs::read(&path) {
            Ok(bytes) => {
                let secret = bytes.try_into().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("{} is damaged", path.display()))
                })?;
                Ok(Identity::from_secret(secret))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let identity = Identity::generate();
                write_atomically(&path, &identity.secret())?;
                Ok(identity)
            }
            Err(e) => Err(e),
        }
    }

    pub fn load_settings(&self) -> io::Result<Settings> {
        let path = self.0.join("settings.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let mut settings: Settings = toml::from_str(&text)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", path.display())))?;
                if let Some(key) = settings.push_to_talk_key.take() {
                    settings.hotkeys.talk = Binding::key(key);
                    // From before there was a first setup
                    settings.set_up = true;
                }
                Ok(settings)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save_settings(&self, settings: &Settings) -> io::Result<()> {
        let text = toml::to_string_pretty(settings).map_err(io::Error::other)?;
        write_atomically(&self.0.join("settings.toml"), text.as_bytes())
    }
}

/// A crash or full disk leaves the old file intact. Only this user may read it; on Windows the folder decides that.
fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension("tmp");
    // One left over from a crash may have other rights
    let _ = std::fs::remove_file(&temporary);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    io::Write::write_all(&mut options.open(&temporary)?, bytes)?;
    std::fs::rename(temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_keep_what_was_changed_in_them() {
        let mut s = Settings { mic_gain_db: 3.0, ..Settings::default() };
        s.add_profile("Headset");
        s.echo_cancellation = false;
        s.add_profile("Speakers");
        (s.mic_gain_db, s.echo_cancellation) = (9.0, true);
        s.use_profile("Headset");
        assert_eq!((s.mic_gain_db, s.echo_cancellation, s.profile.as_str()), (3.0, false, "Headset"));
        s.use_profile("Speakers");
        assert_eq!((s.mic_gain_db, s.echo_cancellation), (9.0, true));
        s.use_profile("No such thing");
        assert_eq!(s.profile, "Speakers");
        s.remove_profile("Speakers");
        assert_eq!((s.mic_gain_db, s.profile.as_str(), s.profiles.len()), (9.0, "", 1));
        let text = toml::to_string_pretty(&s).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
    }

    #[test]
    fn the_old_talk_key_is_kept() {
        let profile = Profile::open(std::env::temp_dir().join(format!("manpack-key-{}", std::process::id()))).unwrap();
        std::fs::write(profile.folder().join("settings.toml"), "push_to_talk_key = 86").unwrap();
        let settings = profile.load_settings().unwrap();
        assert_eq!(settings.hotkeys.talk, Binding::key(86));
        profile.save_settings(&settings).unwrap();
        assert_eq!(profile.load_settings().unwrap(), settings);
        std::fs::remove_dir_all(profile.folder()).unwrap();
    }

    #[test]
    fn recent_servers_are_newest_first_without_repeats_and_survive_saving() {
        let mut s = Settings::default();
        for n in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 5] {
            s.last_server = Bookmark { address: format!("host{n}"), password: format!("secret{n}") };
            s.remember_server(&format!("Unit {n}"));
        }
        let names: Vec<_> = s.recent_servers.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Unit 5", "Unit 9", "Unit 8", "Unit 7", "Unit 6", "Unit 4", "Unit 3", "Unit 2"]);
        let text = toml::to_string_pretty(&s).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
        assert!(text.contains("protected:") && (cfg!(not(windows)) || !text.contains("secret5")), "{text}");
        // Written before passwords were protected, and by another PC
        let password = |line: &str| toml::from_str::<Bookmark>(&format!("address = 'a'\n{line}")).unwrap().password;
        assert_eq!(password("password = 'plain'"), "plain");
        for foreign in ["protected:00ff", "protected:x", "protected:é", "protected:"] {
            assert_eq!(password(&format!("password = '{foreign}'")), "", "{foreign}");
        }
        // However somebody types it, it is one server
        s.last_server = Bookmark { address: " HOST9:24800 ".into(), password: String::new() };
        s.remember_server("Unit 9");
        assert_eq!(s.recent_servers.iter().filter(|r| r.name == "Unit 9").count(), 1);
        // Settings written before the list existed
        assert_eq!(toml::from_str::<Settings>("name = 'Old'").unwrap().recent_servers, Vec::new());
    }
}
