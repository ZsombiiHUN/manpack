// SPDX-License-Identifier: MPL-2.0
use manpack_proto::{
    MAX_CHANNELS, MAX_DEPTH, MAX_NAME, MAX_PASSWORD, MAX_ROLES, MAX_TOPIC, MAX_WELCOME, PasswordKey, ROLE_ICONS, Rights,
};
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

pub type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub name: String,
    /// Shown to everybody who joins
    pub welcome: String,
    pub listen: SocketAddr,
    /// Ask the router to let players on the internet in
    pub open_port: bool,
    pub password: String,
    /// What the app sends instead of a password when somebody sets one there
    pub password_key: String,
    pub max_clients: u16,
    /// From one internet connection; 0 for no limit
    pub max_per_address: u16,
    /// Users may make channels of their own, which vanish when empty.
    pub temporary_channels: bool,
    /// 0 for never
    pub away_minutes: u16,
    /// UIDs of people with the highest role
    pub admins: Vec<String>,
    /// Where bans are kept; None keeps them only while the server runs
    #[serde(skip)]
    pub ban_file: Option<PathBuf>,
    /// Where changes made in the app are kept; None keeps them only while the server runs
    #[serde(skip)]
    pub file: Option<PathBuf>,
    #[serde(rename = "role")]
    pub roles: Vec<Role>,
    #[serde(rename = "person")]
    pub people: Vec<Person>,
    #[serde(rename = "channel")]
    pub channels: Vec<Channel>,
}

/// Highest first
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Role {
    pub name: String,
    pub icon: String,
    pub rights: Vec<String>,
}

/// Somebody with another role than the last one
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Person {
    pub uid: String,
    pub name: String,
    pub role: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Channel {
    pub name: String,
    pub topic: String,
    pub password: String,
    pub password_key: String,
    pub bitrate: u32,
    /// 0 for no limit
    pub max_clients: u16,
    /// The lowest role that sees it; empty for everybody
    pub visible_to: String,
    /// The lowest role that may talk in it; empty for everybody
    pub speak_from: String,
    pub push_to_talk: bool,
    /// Nobody can talk here, and people who are away end up here.
    pub away: bool,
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
            password_key: String::new(),
            bitrate: 48_000,
            max_clients: 0,
            visible_to: String::new(),
            speak_from: String::new(),
            push_to_talk: false,
            away: false,
            channels: Vec::new(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        let channel = |name: &str| Channel { name: name.into(), ..Channel::default() };
        let role = |name: &str, icon: &str, rights: &[&str]| Role {
            name: name.into(),
            icon: icon.into(),
            rights: rights.iter().map(|r| (*r).to_owned()).collect(),
        };
        Self {
            name: "Manpack server".into(),
            welcome: String::new(),
            listen: ([0, 0, 0, 0], manpack_proto::DEFAULT_PORT).into(),
            open_port: true,
            password: String::new(),
            password_key: String::new(),
            max_clients: 100,
            max_per_address: 16,
            temporary_channels: true,
            away_minutes: 0,
            admins: Vec::new(),
            ban_file: None,
            file: None,
            roles: vec![
                role("Admin", "star", &[]),
                role("Officer", "shield", &["kick", "move", "mute", "enter", "create", "whisper", "priority"]),
                role("Member", "none", &["create", "whisper"]),
            ],
            people: Vec::new(),
            channels: vec![
                channel("Lobby"),
                channel("Arma"),
                Channel {
                    channels: vec![channel("Room 1"), channel("Room 2"), channel("Room 3")],
                    ..channel("Lounge")
                },
                Channel { away: true, ..channel("Away") },
            ],
        }
    }
}

/// Reads the names of rights.
pub fn rights(names: &[String]) -> Result<Rights, Error> {
    names.iter().try_fold(Rights::NONE, |all, name| {
        let (_, right) = Rights::NAMED
            .iter()
            .find(|(n, _)| n == name)
            .ok_or_else(|| format!("there is no right called {name:?}"))?;
        Ok(all.with(*right))
    })
}

pub fn icon(name: &str) -> Option<u8> {
    let name = if name.is_empty() { "none" } else { name };
    ROLE_ICONS.iter().position(|i| *i == name).and_then(|i| u8::try_from(i).ok())
}

fn is_uid(uid: &str) -> bool {
    uid.len() == 64 && uid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// As TOML
fn quoted(text: &str) -> String {
    toml::Value::from(text).to_string()
}

fn list(texts: &[String]) -> String {
    texts.iter().map(|t| quoted(t)).collect::<Vec<_>>().join(", ")
}

impl Config {
    /// Reads the settings, writing a commented default file on first start.
    pub fn load(path: &Path) -> Result<Self, Error> {
        if !path.exists() {
            std::fs::write(path, Self::default().to_text())?;
        }
        let mut config: Self =
            toml::from_str(&std::fs::read_to_string(path)?).map_err(|e| format!("{}: {e}", path.display()))?;
        config.check()?;
        config.ban_file = Some(path.with_file_name("manpack-bans.toml"));
        config.file = Some(path.to_owned());
        Ok(config)
    }

    pub fn check(&self) -> Result<(), Error> {
        if !self.channels.iter().any(|c| c.visible_to.is_empty()) {
            return Err("the server needs at least one [[channel]] that everybody can see".into());
        }
        if let Some(uid) = self.admins.iter().chain(self.people.iter().map(|p| &p.uid)).find(|uid| !is_uid(uid)) {
            return Err(format!("{uid:?} is not a user ID: 64 digits and letters from a to f").into());
        }
        if self.welcome.len() > MAX_WELCOME {
            return Err("the welcome message is too long".into());
        }
        if !(2..=MAX_ROLES).contains(&self.roles.len()) {
            return Err(format!("the server needs 2 to {MAX_ROLES} roles").into());
        }
        for (n, role) in self.roles.iter().enumerate() {
            if manpack_proto::nickname(&role.name).as_deref() != Some(role.name.as_str()) {
                return Err(format!("role name {:?} is empty, too long or has hidden characters", role.name).into());
            }
            if self.roles.iter().take(n).any(|other| other.name == role.name) {
                return Err(format!("there are two roles called {:?}", role.name).into());
            }
            if icon(&role.icon).is_none() {
                return Err(format!("role {:?}: there is no icon called {:?}", role.name, role.icon).into());
            }
            rights(&role.rights).map_err(|e| format!("role {:?}: {e}", role.name))?;
        }
        for person in &self.people {
            self.check_role(&person.role)?;
        }
        if self.max_clients == 0 {
            return Err("max_clients must be at least 1, or nobody can join".into());
        }
        check_password(&self.password)?;
        check_key(&self.password_key)?;
        self.check_channels(&self.channels, 1)?;
        let count = count_channels(&self.channels);
        if count > MAX_CHANNELS {
            return Err(format!("{count} channels are too many, at most {MAX_CHANNELS}").into());
        }
        Ok(())
    }

    fn check_role(&self, name: &str) -> Result<(), Error> {
        let known = self.roles.iter().any(|r| r.name == name);
        if known { Ok(()) } else { Err(format!("there is no role called {name:?}").into()) }
    }

    fn check_channels(&self, channels: &[Channel], depth: usize) -> Result<(), Error> {
        // The deepest channels have an empty list below them, too
        if depth > MAX_DEPTH && !channels.is_empty() {
            return Err(format!("channels can be at most {MAX_DEPTH} levels deep").into());
        }
        for channel in channels {
            let wrong = |what: String| -> Error { format!("channel {:?}: {what}", channel.name).into() };
            if channel.name.trim().is_empty() || channel.name.len() > MAX_NAME {
                return Err(format!("channel name {:?} is empty or too long", channel.name).into());
            }
            if !(16_000..=128_000).contains(&channel.bitrate) {
                return Err(wrong("bitrate must be 16000 to 128000".into()));
            }
            if channel.topic.len() > MAX_TOPIC {
                return Err(wrong("the topic is too long".into()));
            }
            for role in [&channel.visible_to, &channel.speak_from].into_iter().filter(|r| !r.is_empty()) {
                self.check_role(role).map_err(|e| wrong(e.to_string()))?;
            }
            check_password(&channel.password).map_err(|e| wrong(e.to_string()))?;
            check_key(&channel.password_key).map_err(|e| wrong(e.to_string()))?;
            self.check_channels(&channel.channels, depth + 1)?;
        }
        Ok(())
    }

    /// The settings file, with explanations. The app changes settings by writing it anew.
    pub fn to_text(&self) -> String {
        let mut text = String::from(
            "# Manpack server settings. Restart the server after changing them here. Admins can change most of them in the \
             app,\n# which writes this file anew.\n\n",
        );
        let mut add = |comment: &str, line: String| {
            for part in comment.lines() {
                let _ = writeln!(text, "# {part}");
            }
            let _ = writeln!(text, "{line}\n");
        };
        add("", format!("name = {}", quoted(&self.name)));
        add("Shown to everybody who joins", format!("welcome = {}", quoted(&self.welcome)));
        add("Players need this UDP port open. Use \"[::]:24800\" for IPv6.", format!("listen = \"{}\"", self.listen));
        add(
            "Ask the router (UPnP) to open that port for players on the internet while the server runs, and show an invite\n\
             link. Set this to false if only people in your own network or VPN should be able to join.",
            format!("open_port = {}", self.open_port),
        );
        let mut password = format!("password = {}", quoted(&self.password));
        if !self.password_key.is_empty() {
            let _ =
                write!(password, "\n# Set in the app, and used instead\npassword_key = {}", quoted(&self.password_key));
        }
        add("Leave empty for a server anyone can join.", password);
        add("", format!("max_clients = {}", self.max_clients));
        add(
            "Players from one internet connection, so that nobody fills the server alone. The server also slows down\n\
             whoever logs in or tries passwords again and again from one address. Set this to 0, which switches all of\n\
             that off, if a proxy or tunnel in front of the server gives all players the same address.",
            format!("max_per_address = {}", self.max_per_address),
        );
        add(
            "Players may make channels of their own. They vanish when the last person leaves.",
            format!("temporary_channels = {}", self.temporary_channels),
        );
        add(
            "Whoever does not touch their PC for so many minutes goes to the first channel with away = true, and back when\n\
             they return. 0 switches that off.",
            format!("away_minutes = {}", self.away_minutes),
        );
        add(
            "User IDs of people with the first role, for example [\"3e350f03...\", \"8542a1ab...\"]. Everybody finds their\n\
             own under Settings, Identity. As long as there is nobody, the server shows a key when it starts, with which\n\
             you make yourself an admin in the app.",
            format!("admins = [{}]", list(&self.admins)),
        );
        let icons = ROLE_ICONS.join(", ");
        let rights: Vec<_> = Rights::NAMED.iter().map(|(name, _)| *name).collect();
        let _ = writeln!(
            text,
            "# Roles, highest first. The first one may do everything; the last one is for everybody without another.\n\
             # Nobody can kick, ban, mute or give roles to somebody of their own role or a higher one.\n\
             # Icons: {icons}\n# Rights: {}\n#   enter: join channels that are full or have a password. create: temporary \
             channels.\n#   priority: the others get quieter while they talk. roles: give people roles below their own.\n\
             #   server: change settings and lower roles.",
            rights.join(", ")
        );
        for (n, role) in self.roles.iter().enumerate() {
            let _ = writeln!(text, "[[role]]\nname = {}\nicon = {}", quoted(&role.name), quoted(&role.icon));
            if n > 0 {
                let _ = writeln!(text, "rights = [{}]", list(&role.rights));
            }
            text.push('\n');
        }
        for person in &self.people {
            let Person { uid, name, role } = person;
            let _ = writeln!(text, "[[person]]\nuid = {}", quoted(uid));
            let _ = writeln!(text, "name = {}\nrole = {}\n", quoted(name), quoted(role));
        }
        text += "# Players start in the first channel. Optional per channel:\n\
                 #   topic = \"...\", password = \"...\", bitrate = 16000 to 128000 (normally 48000), max_clients = 10\n\
                 #   visible_to = \"Officer\" hides it from everybody below that role. speak_from = \"Officer\" lets the others \
                 only listen.\n\
                 #   push_to_talk = true switches voice activation off there. away = true: nobody can talk there.\n\
                 # For channels inside a channel, write [[channel.channel]] below it, and [[channel.channel.channel]] one level\n\
                 # deeper.\n";
        write_channels(&mut text, &self.channels, "channel");
        text.truncate(text.trim_end().len());
        text.push('\n');
        text
    }
}

fn write_channels(text: &mut String, channels: &[Channel], path: &str) {
    let usual = Channel::default();
    for c in channels {
        let _ = writeln!(text, "[[{path}]]\nname = {}", quoted(&c.name));
        for (key, value) in [
            ("topic", &c.topic),
            ("password", &c.password),
            ("password_key", &c.password_key),
            ("visible_to", &c.visible_to),
            ("speak_from", &c.speak_from),
        ] {
            if !value.is_empty() {
                let _ = writeln!(text, "{key} = {}", quoted(value));
            }
        }
        if c.bitrate != usual.bitrate {
            let _ = writeln!(text, "bitrate = {}", c.bitrate);
        }
        if c.max_clients != 0 {
            let _ = writeln!(text, "max_clients = {}", c.max_clients);
        }
        for (key, on) in [("push_to_talk", c.push_to_talk), ("away", c.away)] {
            if on {
                let _ = writeln!(text, "{key} = true");
            }
        }
        text.push('\n');
        write_channels(text, &c.channels, &format!("{path}.channel"));
    }
}

/// The app would refuse it, and an invite with it.
fn check_password(password: &str) -> Result<(), Error> {
    if password.len() <= MAX_PASSWORD {
        Ok(())
    } else {
        Err(format!("the password is too long, at most {MAX_PASSWORD} bytes").into())
    }
}

fn check_key(key: &str) -> Result<(), Error> {
    if key.is_empty() || PasswordKey::from_hex(key).is_some() {
        Ok(())
    } else {
        Err("password_key is damaged; use password instead".into())
    }
}

fn count_channels(channels: &[Channel]) -> usize {
    channels.iter().map(|c| 1 + count_channels(&c.channels)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Config {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn what_is_written_is_what_is_read() {
        let mut config = Config::default();
        config.check().unwrap();
        assert_eq!(read(&config.to_text()), config);
        config.name = "\"Quotes\" \\ and\n[[role]]\nname = 'x'".into();
        config.welcome = "One\nTwo # three".into();
        config.password_key = "ab".repeat(32);
        config.admins = vec!["0a".repeat(32)];
        config.people = vec![Person { uid: "1b".repeat(32), name: "Ann's \"\"\"".into(), role: "Officer".into() }];
        config.channels[2].channels[1] = Channel {
            name: "Staff".into(),
            topic: "a \u{1F600}".into(),
            password: "p".into(),
            bitrate: 64_000,
            max_clients: 5,
            visible_to: "Officer".into(),
            speak_from: "Admin".into(),
            push_to_talk: true,
            channels: vec![Channel { name: "Deeper".into(), ..Channel::default() }],
            ..Channel::default()
        };
        config.check().unwrap();
        assert_eq!(read(&config.to_text()), config);
        // What people wrote before there were roles still works
        let old = read("admins = []\n[[channel]]\nname = 'A'");
        old.check().unwrap();
        assert_eq!(old.roles, Config::default().roles);
    }

    #[test]
    fn channels_nest_and_have_limits() {
        let nested =
            "[[channel]]\nname = 'A'\n[[channel.channel]]\nname = 'A1'\nmax_clients = 3\n[[channel]]\nname = 'B'";
        let parsed = read(nested);
        parsed.check().unwrap();
        assert_eq!((parsed.channels.len(), parsed.channels[0].channels[0].max_clients), (2, 3));
        let deep = (1..=MAX_DEPTH + 1).map(|n| format!("[[channel{}]]\nname = 'x'\n", ".channel".repeat(n - 1)));
        let deep = read(&deep.collect::<String>());
        assert!(deep.check().unwrap_err().to_string().contains("levels deep"));
        let many = Config { channels: vec![parsed.channels[1].clone(); 1001], ..Config::default() };
        assert!(many.check().unwrap_err().to_string().contains("too many"));
    }

    #[test]
    fn mistakes_are_explained() {
        let channel = "[[channel]]\nname = 'A'\n";
        for (text, complaint) in [
            ("[[channel]]\n", "empty"),
            ("[[channel]]\nname = 'A'\nvisible_to = 'Member'", "everybody can see"),
            (&format!("admins = ['Ann']\n{channel}"), "not a user ID"),
            (&format!("{channel}speak_from = 'Boss'"), "no role called \"Boss\""),
            (&format!("{channel}password_key = 'x'"), "damaged"),
            (&format!("password_key = '{}'\n{channel}", "a".repeat(63)), "damaged"),
            (&format!("max_clients = 0\n{channel}"), "max_clients"),
            (&format!("password = '{}'\n{channel}", "x".repeat(129)), "too long"),
            (&format!("{channel}password = '{}'", "x".repeat(129)), "too long"),
            (&format!("[[role]]\nname = 'A'\n{channel}"), "2 to 32 roles"),
            (&format!("[[role]]\nname = 'A'\n[[role]]\nname = 'A'\n{channel}"), "two roles"),
            (&format!("[[role]]\nname = 'A'\n[[role]]\nname = 'B'\nrights = ['fly']\n{channel}"), "\"fly\""),
            (&format!("[[role]]\nname = 'A'\n[[role]]\nname = 'B'\nicon = 'cat'\n{channel}"), "\"cat\""),
        ] {
            let error = read(text).check().unwrap_err().to_string();
            assert!(error.contains(complaint), "{error}");
        }
    }
}
