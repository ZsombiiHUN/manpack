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
mod sframe;
mod text;
mod tls;
mod voice;
mod wire;

pub use e2e::{Listener, SEAL_OVERHEAD, SharedSecret, Talker, VoiceKey, VoiceKeyPair};
pub use identity::{Identity, PasswordKey, uid, verify_hello, verify_update};
pub use invite::{Invite, spaced};
pub use message::*;
pub use text::{nickname, same_name, tidy};
pub use tls::{
    client_config, fingerprint, generate_certificate, hex, peer_fingerprint, server_config, session_binding, unhex,
};
pub use voice::{RelayedVoice, VoicePacket};
pub use wire::{WireError, recv, send};

/// Bumped on every incompatible change.
pub const PROTOCOL_VERSION: u16 = 4;
pub const DEFAULT_PORT: u16 = 24800;

pub const SAMPLE_RATE: u32 = 48_000;
/// Samples per channel in one 10 ms voice frame.
pub const FRAME: usize = 480;

pub const MAX_NAME: usize = 64;
pub const MAX_TOPIC: usize = 200;
pub const MAX_PASSWORD: usize = 128;
pub const MAX_CHANNELS: usize = 1000;
/// Voice secrets in one message
pub const MAX_SHARED_SECRETS: usize = 64;
/// Size of one, encrypted for its receiver
pub const MAX_SHARED_SECRET: usize = 200;
pub const MAX_PLUGIN_ID: usize = 32;
/// Largest value a plugin may publish about its client.
pub const MAX_CLIENT_DATA: usize = 4 * 1024;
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
