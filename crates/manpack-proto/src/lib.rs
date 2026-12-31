// SPDX-License-Identifier: MPL-2.0
//! Manpack wire protocol.
//!
//! One QUIC connection per client. The client opens a single bidirectional stream for control
//! messages (length-prefixed postcard); voice travels as unreliable datagrams.

#![forbid(unsafe_code)]
// Everything here may come from a stranger
#![warn(clippy::indexing_slicing, clippy::cast_possible_truncation, clippy::cast_possible_wrap, clippy::cast_sign_loss)]

mod congestion;
mod e2e;
mod identity;
mod invite;
mod message;
mod roles;
mod sframe;
mod socket;
mod text;
mod tls;
mod voice;
mod wire;

pub use e2e::{Listener, SEAL_OVERHEAD, SharedSecret, Talker, VoiceKey, VoiceKeyPair};
pub use identity::{Identity, PasswordKey, random_key, uid, verify_hello, verify_update};
pub use invite::{Invite, spaced};
pub use message::*;
pub use roles::{ROLE_ICONS, Rights, RoleId, RoleInfo};
pub use socket::{client_endpoint, server_endpoint};
pub use text::{nickname, same_name, tidy};
pub use tls::{
    client_config, fingerprint, generate_certificate, hex, peer_fingerprint, server_config, session_binding, unhex,
};
pub use voice::{RelayedVoice, VoicePacket, Wrapped};
pub use wire::{WireError, recv, recv_version, send};

/// Every app with the same major version works with every server that has it. CONTRIBUTING.md says what may change when.
///
/// | Minor | New |
/// |---|---|
/// | 0 | Manpack 0.3. Hangs up on messages that it does not know |
/// | 1 | `ServerMessage::Protocol`. From here on, unknown messages are skipped |
pub const PROTOCOL: Version = Version { major: 5, minor: 1 };
pub const DEFAULT_PORT: u16 = 24800;

pub const SAMPLE_RATE: u32 = 48_000;
/// Samples per channel in one 10 ms voice frame.
pub const FRAME: usize = 480;

pub const MAX_NAME: usize = 64;
pub const MAX_TOPIC: usize = 200;
/// What a server says to everybody who joins
pub const MAX_WELCOME: usize = 1000;
pub const MAX_REASON: usize = 200;
pub const MAX_ROLES: usize = 32;
/// Channels inside channels
pub const MAX_DEPTH: usize = 8;
/// People one can move at once
pub const MAX_MOVED: usize = 500;
/// Voice goes to the channel in stream 0, and to people one whispers to in the others.
pub const WHISPERS: u8 = 4;
/// People who hear one whisper
pub const MAX_WHISPER: usize = 200;
pub const MAX_PASSWORD: usize = 128;
pub const MAX_CHANNELS: usize = 1000;
/// Voice secrets in one message
pub const MAX_SHARED_SECRETS: usize = 64;
/// Size of one, encrypted for its receiver
pub const MAX_SHARED_SECRET: usize = 200;
pub const MAX_PLUGIN_ID: usize = 32;
/// Largest value a plugin may publish about its client.
pub const MAX_CLIENT_DATA: usize = 4 * 1024;
/// Plugins that may publish something about one client
pub const MAX_CLIENT_DATA_ENTRIES: usize = 8;
pub const MAX_PLUGIN_MESSAGE: usize = 8 * 1024;
/// Largest sealed Opus payload in a voice packet. Keeps relayed packets below QUIC's minimum datagram size.
pub const MAX_VOICE: usize = 1000;
pub const MAX_CLIENT_MESSAGE: usize = 16 * 1024;
pub const MAX_SERVER_MESSAGE: usize = 16 * 1024 * 1024;

/// QUIC close codes.
pub const CLOSE_STOPPED: u32 = 1;
/// The same identity logged in from somewhere else.
pub const CLOSE_REPLACED: u32 = 2;
pub const CLOSE_ABUSE: u32 = 3;
pub const CLOSE_REJECTED: u32 = 4;
/// An admin removed the client.
pub const CLOSE_REMOVED: u32 = 5;
