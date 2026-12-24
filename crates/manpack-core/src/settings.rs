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
    /// cpal device ID; None follows the Windows default
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub mic_mode: MicMode,
    /// Windows virtual key code
    pub push_to_talk_key: u16,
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
            push_to_talk_key: 0x14, // Caps Lock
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
            known_servers: BTreeMap::new(),
        }
    }
}

impl Settings {
    /// Puts the server we just joined at the top of the list.
    pub fn remember_server(&mut self, name: &str) {
        let server = self.last_server.clone();
        self.recent_servers.retain(|r| r.server.address != server.address);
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
        let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME")).unwrap_or_else(|| ".".into());
        Path::new(&base).join("Manpack")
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
            Ok(text) => toml::from_str(&text)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save_settings(&self, settings: &Settings) -> io::Result<()> {
        let text = toml::to_string_pretty(settings).map_err(io::Error::other)?;
        write_atomically(&self.0.join("settings.toml"), text.as_bytes())
    }
}

/// A crash or full disk leaves the old file intact.
fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // Settings written before the list existed
        assert_eq!(toml::from_str::<Settings>("name = 'Old'").unwrap().recent_servers, Vec::new());
    }
}
