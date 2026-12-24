//! Manpack wire protocol.
//!
//! One QUIC connection per client. The client opens a single bidirectional stream for control
//! messages (length-prefixed postcard); voice travels as unreliable datagrams.

mod congestion;
mod identity;
mod message;
mod tls;
mod voice;
mod wire;

pub use identity::{Identity, password_proof, verify_hello};
pub use message::*;
pub use tls::{client_config, fingerprint, generate_certificate, peer_fingerprint, server_config, session_binding};
pub use voice::{RelayedVoice, VoicePacket};
pub use wire::{WireError, recv, send};

/// Bumped on every incompatible change.
pub const PROTOCOL_VERSION: u16 = 1;
pub const DEFAULT_PORT: u16 = 24800;

pub const SAMPLE_RATE: u32 = 48_000;
/// Samples per channel in one 10 ms voice frame.
pub const FRAME: usize = 480;

pub const MAX_NAME: usize = 64;
pub const MAX_PLUGIN_ID: usize = 32;
/// Largest value a plugin may publish about its client.
pub const MAX_CLIENT_DATA: usize = 4 * 1024;
pub const MAX_PLUGIN_MESSAGE: usize = 8 * 1024;
/// Largest Opus payload in a voice packet. Keeps relayed packets below QUIC's minimum datagram size.
pub const MAX_VOICE: usize = 1000;
pub const MAX_CLIENT_MESSAGE: usize = 16 * 1024;
pub const MAX_SERVER_MESSAGE: usize = 16 * 1024 * 1024;

/// QUIC close codes.
pub const CLOSE_STOPPED: u32 = 1;
/// The same identity logged in from somewhere else.
pub const CLOSE_REPLACED: u32 = 2;
pub const CLOSE_ABUSE: u32 = 3;
pub const CLOSE_REJECTED: u32 = 4;
