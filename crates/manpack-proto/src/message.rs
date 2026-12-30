// SPDX-License-Identifier: MPL-2.0
use crate::text::tidy;
use crate::{
    MAX_CHANNELS, MAX_NAME, MAX_REASON, MAX_ROLES, MAX_TOPIC, MAX_WELCOME, PasswordKey, RoleId, RoleInfo, VoiceKey, uid,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

pub type ClientId = u16;
pub type ChannelId = u32;

/// What a program can say and understand
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Messages come in kinds, which are numbered in the order of their enum.
pub trait Message: serde::de::DeserializeOwned {
    /// How many there are. Higher numbers come from newer programs.
    const KINDS: u32;
}

/// Seconds since 1970
pub fn unix_time() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs())
}

/// What everybody knows about the server
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ServerInfo {
    pub name: String,
    /// Shown to everybody who joins
    pub welcome: String,
    pub has_password: bool,
    pub max_clients: u16,
    /// Whether people with the right to may make temporary channels
    pub temporary_channels: bool,
    /// Whoever does not touch their PC for so long goes to the first channel with `away`; 0 for never.
    pub away_minutes: u16,
    /// Highest first. The last one is for everybody who has no other.
    pub roles: Vec<RoleInfo>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ChannelInfo {
    pub id: ChannelId,
    /// The channel this one is in; 0 at the top.
    pub parent: ChannelId,
    /// Among the channels with the same parent, lower ones come first.
    pub position: u32,
    pub name: String,
    pub topic: String,
    pub has_password: bool,
    /// How many people fit in; 0 for no limit.
    pub max_clients: u16,
    /// Made by a user, and gone when the last one leaves.
    pub temporary: bool,
    /// Opus bitrate clients must use here, in bits per second.
    pub bitrate: u32,
    /// Only this role and those above know that it exists. 0 for everybody.
    pub visible_to: RoleId,
    /// Only this role and those above may talk here. 0 for everybody.
    pub speak_from: RoleId,
    /// Voice activation does not work here. Up to the clients: the server cannot tell.
    pub push_to_talk: bool,
    /// Nobody can talk here, and people who are away end up here.
    pub away: bool,
}

/// What people say about themselves
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Status {
    pub mic_muted: bool,
    pub deafened: bool,
    /// They have not touched their PC for as long as the server asked about.
    pub away: bool,
    /// They want to hear whispers.
    pub whispers: bool,
}

impl Default for Status {
    fn default() -> Self {
        Self { mic_muted: false, deafened: false, away: false, whispers: true }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ClientInfo {
    pub id: ClientId,
    pub name: String,
    /// Hash of the client's public key. Proven at login, so it cannot be faked.
    pub uid: String,
    pub public_key: [u8; 32],
    pub voice_key: VoiceKey,
    pub channel: ChannelId,
    pub status: Status,
    /// Somebody with the right to do so keeps the server from passing on their voice.
    pub silenced: bool,
    pub role: RoleId,
    /// What each plugin published about this client, by plugin ID.
    pub data: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BanInfo {
    pub uid: String,
    /// At the time of the ban
    pub name: String,
    /// The name of whoever did it
    pub by: String,
    pub reason: String,
    /// Seconds since 1970; None for good
    pub until: Option<u64>,
}

/// Somebody who has a role, whether they are here or not
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PersonInfo {
    pub uid: String,
    /// When last seen; may be empty
    pub name: String,
    pub role: RoleId,
}

/// Whoever changes something else does not have to know the password.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub enum NewPassword {
    #[default]
    Keep,
    Remove,
    Set(PasswordKey),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Hello {
    pub name: String,
    pub public_key: [u8; 32],
    /// Signature over the TLS session binding.
    pub signature: Vec<u8>,
    /// See [`PasswordKey::prove`]; None if no password was entered.
    pub password_proof: Option<[u8; 32]>,
    /// Where to send voice secrets for this connection.
    pub voice_key: VoiceKey,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Target {
    /// Everybody else in the sender's channel.
    Channel,
    /// These clients, as long as they are in the sender's channel.
    Clients(Vec<ClientId>),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum ClientMessage {
    /// Always first, and its layout never changes, so that a server can turn away other versions politely. Read it with
    /// [`recv_version`](crate::recv_version): apps before 5.1 leave out the minor version, and servers before that do
    /// not look at it.
    Version(Version),
    Hello(Hello),
    JoinChannel {
        channel: ChannelId,
        password_proof: Option<[u8; 32]>,
    },
    /// Makes a temporary channel and joins it.
    CreateChannel {
        parent: ChannelId,
        name: String,
        /// None for a channel that everybody may enter
        password: Option<PasswordKey>,
    },
    /// Our voice secret for people who may hear this stream, each encrypted for its receiver.
    ShareSecret {
        stream: u8,
        secrets: Vec<(ClientId, Vec<u8>)>,
    },
    /// Who hears what we send in this stream from now on. Not for stream 0.
    SetWhisper {
        stream: u8,
        clients: Vec<ClientId>,
    },
    SetStatus(Status),
    /// The server stops (or resumes) relaying these clients' voices to us.
    MuteClients {
        clients: Vec<ClientId>,
        muted: bool,
    },
    /// The rest of the requests need rights; without them, the answer is a Notice.
    Move {
        clients: Vec<ClientId>,
        channel: ChannelId,
    },
    Silence {
        client: ClientId,
        silenced: bool,
    },
    Kick {
        client: ClientId,
        reason: String,
    },
    Ban {
        client: ClientId,
        reason: String,
        /// None for good
        seconds: Option<u64>,
    },
    /// Answered with Bans
    ListBans,
    /// By UID; also answered with Bans
    Unban(String),
    /// Changes a channel, or makes one if its ID is 0. The server decides on `position`, `has_password` and `temporary`.
    EditChannel {
        info: ChannelInfo,
        password: NewPassword,
    },
    /// With all channels inside it
    RemoveChannel(ChannelId),
    /// Changes places with its neighbour.
    ShiftChannel {
        channel: ChannelId,
        up: bool,
    },
    /// Everything but `has_password` and `roles`
    EditServer {
        info: ServerInfo,
        password: NewPassword,
    },
    EditRoles(Vec<RoleInfo>),
    /// Answered with People
    ListPeople,
    /// By UID; also answered with People
    SetRole {
        uid: String,
        role: RoleId,
    },
    /// Whoever set up the server gets the highest role with the key that it shows as long as nobody has that.
    UseAdminKey(String),
    SetData {
        plugin: String,
        value: String,
    },
    PluginMessage {
        plugin: String,
        target: Target,
        data: Vec<u8>,
    },
}

impl Message for ClientMessage {
    const KINDS: u32 = 24;
}

/// "3 hours", rounded up
pub fn duration_text(seconds: u64) -> String {
    let (unit, name) = match seconds {
        0..3_600 => (60, "minute"),
        3_600..172_800 => (3_600, "hour"),
        _ => (86_400, "day"),
    };
    let count = seconds.div_ceil(unit).max(1);
    format!("{count} {name}{}", if count == 1 { "" } else { "s" })
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Reject {
    Version {
        server: u16,
    },
    BadIdentity,
    BadName,
    WrongPassword,
    Full,
    Banned {
        reason: String,
        /// Seconds that are left; None for good
        left: Option<u64>,
    },
    /// Too many wrong passwords from this address
    Wait,
    /// Too many clients from this address
    Crowded,
}

impl std::fmt::Display for Reject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Reject::Version { server } => {
                let ours = crate::PROTOCOL.major;
                if *server > ours {
                    write!(f, "the server needs a newer Manpack than this one, please update")?;
                } else {
                    write!(f, "the server is too old for this Manpack, its owner has to update it")?;
                }
                write!(f, " (protocol {server} there, {ours} here)")
            }
            Reject::BadIdentity => write!(f, "the server could not verify your identity"),
            Reject::BadName => write!(f, "that name is empty, too long or has hidden characters"),
            Reject::WrongPassword => write!(f, "wrong server password"),
            Reject::Full => write!(f, "the server is full"),
            Reject::Banned { reason, left } => {
                write!(f, "you are banned from this server")?;
                if let Some(left) = left {
                    write!(f, " for another {}", duration_text(*left))?;
                }
                if reason.is_empty() { Ok(()) } else { write!(f, ": {reason}") }
            }
            Reject::Wait => write!(f, "too many wrong passwords, try again in a minute"),
            Reject::Crowded => write!(f, "too many people from your internet connection are on this server"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum ServerMessage {
    Rejected(Reject),
    Welcome {
        you: ClientId,
        server: ServerInfo,
        channels: Vec<ChannelInfo>,
        clients: Vec<ClientInfo>,
    },
    /// The server's settings changed.
    Server(ServerInfo),
    /// Newest first
    Bans(Vec<BanInfo>),
    /// Everybody with another role than the last one
    People(Vec<PersonInfo>),
    /// Also for a channel that changed
    ChannelAdded(ChannelInfo),
    ChannelRemoved {
        channel: ChannelId,
    },
    VoiceSecret {
        from: ClientId,
        stream: u8,
        secret: Vec<u8>,
    },
    ClientJoined(ClientInfo),
    ClientLeft {
        client: ClientId,
    },
    ClientMoved {
        client: ClientId,
        channel: ChannelId,
    },
    ClientStatus {
        client: ClientId,
        status: Status,
        silenced: bool,
    },
    ClientRole {
        client: ClientId,
        role: RoleId,
    },
    ClientData {
        client: ClientId,
        plugin: String,
        value: String,
    },
    PluginMessage {
        from: ClientId,
        plugin: String,
        data: Vec<u8>,
    },
    /// A request was refused; the text is for the user.
    Notice(String),
    /// Before Welcome: the minor version of the server. Without it, that is 0.
    Protocol {
        minor: u16,
    },
}

impl Message for ServerMessage {
    const KINDS: u32 = 17;
}

impl ServerMessage {
    /// The minor version that this kind of message came with. Older apps must not get it: those before 5.1 hang up.
    pub fn since(&self) -> u16 {
        match self {
            Self::Protocol { .. } => 1,
            _ => 0,
        }
    }
}

/// A name with the number that the server adds to the second of its kind
const MAX_SHOWN_NAME: usize = MAX_NAME + 16;

impl ServerInfo {
    pub fn tidy(&mut self) {
        tidy(&mut self.name, MAX_TOPIC);
        // Its lines may stay
        self.welcome = self
            .welcome
            .lines()
            .take(20)
            .map(|line| {
                let mut line = line.to_owned();
                tidy(&mut line, MAX_WELCOME);
                line
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.welcome.truncate(self.welcome.floor_char_boundary(MAX_WELCOME));
        self.welcome.truncate(self.welcome.trim_end_matches('\n').len());
        self.roles.truncate(MAX_ROLES);
        self.roles.iter_mut().for_each(RoleInfo::tidy);
    }
}

impl ChannelInfo {
    pub fn tidy(&mut self) {
        tidy(&mut self.name, MAX_SHOWN_NAME);
        tidy(&mut self.topic, MAX_TOPIC);
    }
}

impl ClientInfo {
    pub fn tidy(&mut self) {
        tidy(&mut self.name, MAX_SHOWN_NAME);
        // Not what the server says it is
        self.uid = uid(&self.public_key);
    }
}

impl ServerMessage {
    /// For clients, before using a message: a hostile server may have put anything into it.
    pub fn tidy(&mut self) {
        match self {
            Self::Welcome { server, channels, clients, .. } => {
                server.tidy();
                channels.truncate(MAX_CHANNELS);
                channels.iter_mut().for_each(ChannelInfo::tidy);
                clients.iter_mut().for_each(ClientInfo::tidy);
            }
            Self::Bans(bans) => bans.iter_mut().for_each(|ban| {
                tidy(&mut ban.uid, 64);
                tidy(&mut ban.name, MAX_SHOWN_NAME);
                tidy(&mut ban.by, MAX_SHOWN_NAME);
                tidy(&mut ban.reason, MAX_REASON);
            }),
            Self::Server(info) => info.tidy(),
            Self::People(people) => people.iter_mut().for_each(|person| {
                tidy(&mut person.uid, 64);
                tidy(&mut person.name, MAX_SHOWN_NAME);
            }),
            Self::Rejected(Reject::Banned { reason, .. }) => tidy(reason, MAX_REASON),
            Self::ChannelAdded(info) => info.tidy(),
            Self::ClientJoined(info) => info.tidy(),
            Self::Notice(text) => tidy(text, MAX_TOPIC),
            Self::Rejected(_)
            | Self::Protocol { .. }
            | Self::ChannelRemoved { .. }
            | Self::VoiceSecret { .. }
            | Self::ClientLeft { .. }
            | Self::ClientMoved { .. }
            | Self::ClientStatus { .. }
            | Self::ClientRole { .. }
            | Self::ClientData { .. }
            | Self::PluginMessage { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Identity, PROTOCOL, Rights, VoiceKeyPair};

    #[test]
    fn a_hostile_server_cannot_disguise_people_or_flood_the_window() {
        let ann = Identity::generate();
        let mut message = ServerMessage::ClientJoined(ClientInfo {
            id: 1,
            name: format!("\u{202e}{}", "x".repeat(1 << 20)),
            uid: "somebody else".into(),
            public_key: ann.public_key(),
            voice_key: VoiceKeyPair::generate(&ann).unwrap().public().clone(),
            channel: 1,
            status: Status::default(),
            silenced: false,
            role: 1,
            data: BTreeMap::new(),
        });
        message.tidy();
        let ServerMessage::ClientJoined(info) = message else { unreachable!() };
        assert_eq!(info.uid, ann.uid());
        assert!(info.name.starts_with('x') && info.name.len() <= MAX_SHOWN_NAME);
        let mut message = ServerMessage::Server(ServerInfo {
            welcome: format!("Hello\n\u{202e}there{}", "\n".repeat(1 << 16)),
            roles: vec![RoleInfo { id: 1, name: "\u{200b}Boss".into(), icon: 0, rights: Rights::NONE }; 999],
            ..ServerInfo::default()
        });
        message.tidy();
        let ServerMessage::Server(info) = message else { unreachable!() };
        assert_eq!(info.welcome, "Hello\nthere");
        assert_eq!((info.roles.len(), info.roles[0].name.as_str()), (MAX_ROLES, "Boss"));
    }

    #[test]
    fn whoever_has_the_older_version_is_told_to_update() {
        let text = |server| Reject::Version { server }.to_string();
        assert!(text(PROTOCOL.major + 1).contains("please update"));
        assert!(text(PROTOCOL.major - 1).contains("its owner has to update"));
    }

    #[test]
    fn durations_are_short_and_never_too_short() {
        for (seconds, text) in
            [(1, "1 minute"), (61, "2 minutes"), (3_600, "1 hour"), (90_000, "25 hours"), (172_801, "3 days")]
        {
            assert_eq!(duration_text(seconds), text);
        }
        let banned = Reject::Banned { reason: "teamkilling".into(), left: Some(7000) };
        assert_eq!(banned.to_string(), "you are banned from this server for another 2 hours: teamkilling");
    }
}
