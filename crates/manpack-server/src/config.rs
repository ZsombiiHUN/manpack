use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::Path;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub name: String,
    pub listen: SocketAddr,
    pub password: String,
    pub max_clients: u16,
    #[serde(rename = "channel")]
    pub channels: Vec<Channel>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub name: String,
    #[serde(default)]
    pub password: String,
    #[serde(default = "default_bitrate")]
    pub bitrate: u32,
}

fn default_bitrate() -> u32 {
    48_000
}

impl Default for Config {
    fn default() -> Self {
        let channel = |name: &str| Channel { name: name.into(), password: String::new(), bitrate: default_bitrate() };
        Self {
            name: "Manpack server".into(),
            listen: ([0, 0, 0, 0], manpack_proto::DEFAULT_PORT).into(),
            password: String::new(),
            max_clients: 100,
            channels: vec![channel("Lobby"), channel("Arma")],
        }
    }
}

const TEMPLATE: &str = r#"# Manpack server settings. Restart the server after changing them.

name = "Manpack server"

# Players need this UDP port open. Use "[::]:24800" for IPv6.
listen = "0.0.0.0:24800"

# Leave empty for a server anyone can join.
password = ""

max_clients = 100

# Players start in the first channel. Optional per channel: password = "...", bitrate = 16000 to 128000.
[[channel]]
name = "Lobby"

[[channel]]
name = "Arma"
"#;

impl Config {
    /// Reads the settings, writing a commented default file on first start.
    pub fn load(path: &Path) -> Result<Self, Error> {
        if !path.exists() {
            std::fs::write(path, TEMPLATE)?;
        }
        let config: Self =
            toml::from_str(&std::fs::read_to_string(path)?).map_err(|e| format!("{}: {e}", path.display()))?;
        config.check()?;
        Ok(config)
    }

    pub fn check(&self) -> Result<(), Error> {
        if self.channels.is_empty() {
            return Err("the server needs at least one [[channel]]".into());
        }
        for channel in &self.channels {
            if channel.name.trim().is_empty() || channel.name.len() > manpack_proto::MAX_NAME {
                return Err(format!("channel name {:?} is empty or too long", channel.name).into());
            }
            if !(16_000..=128_000).contains(&channel.bitrate) {
                return Err(format!("channel {:?}: bitrate must be 16000 to 128000", channel.name).into());
            }
        }
        Ok(())
    }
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
}
