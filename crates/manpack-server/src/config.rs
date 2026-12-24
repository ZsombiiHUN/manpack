use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

/// Channels inside channels
const MAX_DEPTH: usize = 8;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub name: String,
    pub listen: SocketAddr,
    /// Ask the router to let players on the internet in
    pub open_port: bool,
    pub password: String,
    pub max_clients: u16,
    /// From one internet connection; 0 for no limit
    pub max_per_address: u16,
    /// Users may make channels of their own, which vanish when empty.
    pub temporary_channels: bool,
    /// UIDs of the people who may kick and ban
    pub admins: Vec<String>,
    /// Where bans are kept; None keeps them only while the server runs
    #[serde(skip)]
    pub ban_file: Option<PathBuf>,
    #[serde(rename = "channel")]
    pub channels: Vec<Channel>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Channel {
    pub name: String,
    pub topic: String,
    pub password: String,
    pub bitrate: u32,
    /// 0 for no limit
    pub max_clients: u16,
    /// Channels inside this one
    #[serde(rename = "channel")]
    pub channels: Vec<Channel>,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            name: String::new(),
            topic: String::new(),
            password: String::new(),
            bitrate: 48_000,
            max_clients: 0,
            channels: Vec::new(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        let channel = |name: &str| Channel { name: name.into(), ..Channel::default() };
        Self {
            name: "Manpack server".into(),
            listen: ([0, 0, 0, 0], manpack_proto::DEFAULT_PORT).into(),
            open_port: true,
            password: String::new(),
            max_clients: 100,
            max_per_address: 16,
            temporary_channels: true,
            admins: Vec::new(),
            ban_file: None,
            channels: vec![
                channel("Lobby"),
                channel("Arma"),
                Channel {
                    channels: vec![channel("Room 1"), channel("Room 2"), channel("Room 3")],
                    ..channel("Lounge")
                },
                channel("Away"),
            ],
        }
    }
}

const TEMPLATE: &str = r#"# Manpack server settings. Restart the server after changing them.

name = "Manpack server"

# Players need this UDP port open. Use "[::]:24800" for IPv6.
listen = "0.0.0.0:24800"

# Ask the router (UPnP) to open that port for players on the internet while the server runs, and show an invite link.
# Set this to false if only people in your own network or VPN should be able to join.
open_port = true

# Leave empty for a server anyone can join.
password = ""

max_clients = 100

# Players from one internet connection, so that nobody fills the server alone. The server also slows down whoever logs
# in or tries passwords again and again from one address. Set this to 0, which switches all of that off, if a proxy or
# tunnel in front of the server gives all players the same address.
max_per_address = 16

# Players may make channels of their own. They vanish when the last person leaves.
temporary_channels = true

# User IDs of the people who may kick and ban, for example ["3e350f03...", "8542a1ab..."]. Everybody finds their own
# under Settings, Identity.
admins = []

# Players start in the first channel. Optional per channel:
#   topic = "...", password = "...", bitrate = 16000 to 128000 (normally 48000), max_clients = 10
# For channels inside a channel, write [[channel.channel]] below it, and [[channel.channel.channel]] one level deeper.
[[channel]]
name = "Lobby"

[[channel]]
name = "Arma"

[[channel]]
name = "Lounge"

[[channel.channel]]
name = "Room 1"

[[channel.channel]]
name = "Room 2"

[[channel.channel]]
name = "Room 3"

[[channel]]
name = "Away"
"#;

impl Config {
    /// Reads the settings, writing a commented default file on first start.
    pub fn load(path: &Path) -> Result<Self, Error> {
        if !path.exists() {
            std::fs::write(path, TEMPLATE)?;
        }
        let mut config: Self =
            toml::from_str(&std::fs::read_to_string(path)?).map_err(|e| format!("{}: {e}", path.display()))?;
        config.check()?;
        config.ban_file = Some(path.with_file_name("manpack-bans.toml"));
        Ok(config)
    }

    pub fn check(&self) -> Result<(), Error> {
        if self.channels.is_empty() {
            return Err("the server needs at least one [[channel]]".into());
        }
        for uid in &self.admins {
            if uid.len() != 64 || !uid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err(format!("admin {uid:?} is not a user ID: 64 digits and letters from a to f").into());
            }
        }
        check_channels(&self.channels, 1)?;
        let count = count_channels(&self.channels);
        if count > manpack_proto::MAX_CHANNELS {
            return Err(format!("{count} channels are too many, at most {}", manpack_proto::MAX_CHANNELS).into());
        }
        Ok(())
    }
}

fn count_channels(channels: &[Channel]) -> usize {
    channels.iter().map(|c| 1 + count_channels(&c.channels)).sum()
}

fn check_channels(channels: &[Channel], depth: usize) -> Result<(), Error> {
    if depth > MAX_DEPTH {
        return Err(format!("channels can be at most {MAX_DEPTH} levels deep").into());
    }
    for channel in channels {
        if channel.name.trim().is_empty() || channel.name.len() > manpack_proto::MAX_NAME {
            return Err(format!("channel name {:?} is empty or too long", channel.name).into());
        }
        if !(16_000..=128_000).contains(&channel.bitrate) {
            return Err(format!("channel {:?}: bitrate must be 16000 to 128000", channel.name).into());
        }
        if channel.topic.len() > manpack_proto::MAX_TOPIC {
            return Err(format!("channel {:?}: the topic is too long", channel.name).into());
        }
        check_channels(&channel.channels, depth + 1)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_is_the_default() {
        let parsed: Config = toml::from_str(TEMPLATE).unwrap();
        parsed.check().unwrap();
        assert_eq!(format!("{parsed:?}"), format!("{:?}", Config::default()));
    }

    #[test]
    fn channels_nest_and_have_limits() {
        let nested =
            "[[channel]]\nname = 'A'\n[[channel.channel]]\nname = 'A1'\nmax_clients = 3\n[[channel]]\nname = 'B'";
        let parsed: Config = toml::from_str(nested).unwrap();
        parsed.check().unwrap();
        assert_eq!((parsed.channels.len(), parsed.channels[0].channels[0].max_clients), (2, 3));
        let deep = (1..=MAX_DEPTH + 1).map(|n| format!("[[channel{}]]\nname = 'x'\n", ".channel".repeat(n - 1)));
        let deep: Config = toml::from_str(&deep.collect::<String>()).unwrap();
        assert!(deep.check().unwrap_err().to_string().contains("levels deep"));
        let many = Config { channels: vec![parsed.channels[1].clone(); 1001], ..Config::default() };
        assert!(many.check().unwrap_err().to_string().contains("too many"));
        assert!(Config { admins: vec!["Ann".into()], ..Config::default() }.check().is_err());
        assert!(toml::from_str::<Config>("[[channel]]\n").unwrap().check().is_err());
    }
}
