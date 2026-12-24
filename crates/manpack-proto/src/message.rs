use crate::text::tidy;
use crate::{MAX_CHANNELS, MAX_NAME, MAX_TOPIC, PasswordKey, VoiceKey, uid};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub type ClientId = u16;
pub type ChannelId = u32;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ChannelInfo {
    pub id: ChannelId,
    /// The channel this one is in; 0 at the top. Parents come before their children.
    pub parent: ChannelId,
    pub name: String,
    pub topic: String,
    pub has_password: bool,
    /// How many people fit in; 0 for no limit.
    pub max_clients: u16,
    /// Made by a user, and gone when the last one leaves.
    pub temporary: bool,
    /// Opus bitrate clients must use here, in bits per second.
    pub bitrate: u32,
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
    pub mic_muted: bool,
    pub deafened: bool,
    /// May remove others from the server.
    pub admin: bool,
    /// What each plugin published about this client, by plugin ID.
    pub data: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BanInfo {
    pub uid: String,
    /// At the time of the ban
    pub name: String,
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
    /// Always first, and its layout never changes, so that a server can turn away other versions politely.
    Version(u16),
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
    /// Our voice secret for people in our channel, each encrypted for its receiver.
    ShareSecret(Vec<(ClientId, Vec<u8>)>),
    SetStatus {
        mic_muted: bool,
        deafened: bool,
    },
    /// The server stops (or resumes) relaying these clients' voices to us.
    MuteClients {
        clients: Vec<ClientId>,
        muted: bool,
    },
    /// For admins: disconnects somebody, and with `ban` for good.
    Remove {
        client: ClientId,
        ban: bool,
    },
    /// For admins: the server answers with Bans.
    ListBans,
    /// For admins, by UID; also answered with Bans.
    Unban(String),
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Reject {
    Version {
        server: u16,
    },
    BadIdentity,
    BadName,
    WrongPassword,
    Full,
    Banned,
    /// Too many wrong passwords from this address
    Wait,
    /// Too many clients from this address
    Crowded,
}

impl std::fmt::Display for Reject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Reject::Version { server } => {
                write!(f, "the server uses protocol {server}, this app uses {}", crate::PROTOCOL_VERSION)
            }
            Reject::BadIdentity => write!(f, "the server could not verify your identity"),
            Reject::BadName => write!(f, "that name is empty, too long or has hidden characters"),
            Reject::WrongPassword => write!(f, "wrong server password"),
            Reject::Full => write!(f, "the server is full"),
            Reject::Banned => write!(f, "you are banned from this server"),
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
        server_name: String,
        /// Whether `CreateChannel` is allowed.
        may_create_channels: bool,
        channels: Vec<ChannelInfo>,
        clients: Vec<ClientInfo>,
    },
    /// Newest first
    Bans(Vec<BanInfo>),
    ChannelAdded(ChannelInfo),
    ChannelRemoved {
        channel: ChannelId,
    },
    VoiceSecret {
        from: ClientId,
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
        mic_muted: bool,
        deafened: bool,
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
}

/// A name with the number that the server adds to the second of its kind
const MAX_SHOWN_NAME: usize = MAX_NAME + 16;

impl ChannelInfo {
    fn tidy(&mut self) {
        tidy(&mut self.name, MAX_SHOWN_NAME);
        tidy(&mut self.topic, MAX_TOPIC);
    }
}

impl ClientInfo {
    fn tidy(&mut self) {
        tidy(&mut self.name, MAX_SHOWN_NAME);
        // Not what the server says it is
        self.uid = uid(&self.public_key);
    }
}

impl ServerMessage {
    /// For clients, before using a message: a hostile server may have put anything into it.
    pub fn tidy(&mut self) {
        match self {
            Self::Welcome { server_name, channels, clients, .. } => {
                tidy(server_name, MAX_TOPIC);
                channels.truncate(MAX_CHANNELS);
                channels.iter_mut().for_each(ChannelInfo::tidy);
                clients.iter_mut().for_each(ClientInfo::tidy);
            }
            Self::Bans(bans) => bans.iter_mut().for_each(|ban| {
                tidy(&mut ban.uid, 64);
                tidy(&mut ban.name, MAX_SHOWN_NAME);
            }),
            Self::ChannelAdded(info) => info.tidy(),
            Self::ClientJoined(info) => info.tidy(),
            Self::Notice(text) => tidy(text, MAX_TOPIC),
            Self::Rejected(_)
            | Self::ChannelRemoved { .. }
            | Self::VoiceSecret { .. }
            | Self::ClientLeft { .. }
            | Self::ClientMoved { .. }
            | Self::ClientStatus { .. }
            | Self::ClientData { .. }
            | Self::PluginMessage { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Identity, VoiceKeyPair};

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
            mic_muted: false,
            deafened: false,
            admin: false,
            data: BTreeMap::new(),
        });
        message.tidy();
        let ServerMessage::ClientJoined(info) = message else { unreachable!() };
        assert_eq!(info.uid, ann.uid());
        assert!(info.name.starts_with('x') && info.name.len() <= MAX_SHOWN_NAME);
    }
}
