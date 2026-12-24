//! Keys for end-to-end encrypted voice on one connection. See `manpack_proto::e2e` for the method.

use crate::shared::{Shared, lock};
use manpack_proto::*;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// After somebody left, new secrets wait this long, so that a whole group leaving costs one change and not many.
const LEAVE_PAUSE: Duration = Duration::from_secs(3);
/// From handing out a new secret to using it: time for it to arrive everywhere.
const SWITCH_PAUSE: Duration = Duration::from_millis(500);
/// Frames in a row that could not be opened before the log says so
const REPORT_AFTER: u32 = 200;

struct Own {
    talker: Talker,
    /// The last frame of this transmission, sealed
    previous: Option<Vec<u8>>,
}

struct Peer {
    public_key: [u8; 32],
    voice_key: VoiceKey,
    listener: Listener,
    unopened: u32,
}

pub struct VoiceCrypto {
    identity: Arc<Identity>,
    keys: VoiceKeyPair,
    /// The audio thread takes this lock, so nothing slow may happen under it
    own: Mutex<Own>,
    /// Only people who proved that their keys are theirs
    peers: Mutex<BTreeMap<ClientId, Peer>>,
    somebody_left: Notify,
}

impl VoiceCrypto {
    pub fn new(identity: Arc<Identity>) -> Option<Self> {
        Some(Self {
            keys: VoiceKeyPair::generate(&identity)?,
            identity,
            own: Mutex::new(Own { talker: Talker::default(), previous: None }),
            peers: Mutex::default(),
            somebody_left: Notify::new(),
        })
    }

    pub fn public(&self) -> &VoiceKey {
        self.keys.public()
    }

    /// Seals a frame of our own voice. `first` starts a transmission.
    pub fn seal(&self, sequence: u32, first: bool, last: bool, frame: &[u8]) -> VoicePacket {
        let mut own = lock(&self.own);
        let opus = own.talker.seal(sequence, last, frame, Instant::now());
        let previous = own.previous.replace(opus.clone()).filter(|_| !first);
        VoicePacket { sequence, last, opus, previous }
    }

    /// Opens a packet from somebody else. None if it is not genuine, or if we have no secret for it yet.
    pub fn open(&self, shared: &Shared, voice: RelayedVoice) -> Option<RelayedVoice> {
        let RelayedVoice { from, mut packet } = voice;
        let mut peers = lock(&self.peers);
        let peer = peers.get_mut(&from)?;
        let Some(opus) = peer.listener.open(packet.sequence, packet.last, &packet.opus) else {
            peer.unopened += 1;
            if peer.unopened == REPORT_AFTER {
                drop(peers);
                let name = shared.with_model(|m| m.clients.get(&from).map(|c| c.info.name.clone()));
                shared.notify(format!("Cannot decrypt the voice of {}", name.unwrap_or_default()));
            }
            return None;
        };
        peer.unopened = 0;
        packet.opus = opus;
        packet.previous = packet.previous.and_then(|p| peer.listener.open(packet.sequence.wrapping_sub(1), false, &p));
        Some(RelayedVoice { from, packet })
    }

    /// Remembers somebody's keys, unless the server made them up.
    pub fn add(&self, shared: &Shared, info: &ClientInfo) {
        if info.uid != uid(&info.public_key) || !info.voice_key.is_from(&info.public_key) {
            shared.notify(format!("Warning: the server sent false keys for {}. No voice goes to them.", info.name));
            return;
        }
        let peer = Peer {
            public_key: info.public_key,
            voice_key: info.voice_key.clone(),
            listener: Listener::default(),
            unopened: 0,
        };
        lock(&self.peers).insert(info.id, peer);
    }

    /// Takes in a secret that somebody shared with us.
    pub fn accept(&self, shared: &Shared, from: ClientId, secret: &[u8]) {
        let accepted = lock(&self.peers)
            .get_mut(&from)
            .is_some_and(|peer| peer.listener.accept(&self.keys, &peer.public_key, secret));
        if !accepted {
            shared.log(format!("Warning: refused a false voice key in the name of client {from}"));
        }
    }

    /// Somebody disconnected.
    pub fn remove(&self, client: ClientId, from_our_channel: bool) {
        lock(&self.peers).remove(&client);
        if from_our_channel {
            self.left_channel();
        }
    }

    /// Somebody went from our channel to another one.
    pub fn left_channel(&self) {
        self.somebody_left.notify_one();
    }

    /// Somebody came into our channel.
    pub async fn welcome(&self, shared: &Shared, client: ClientId) {
        let secrets = {
            let mut own = lock(&self.own);
            own.talker.step(Instant::now());
            own.talker.live()
        };
        self.share(shared, &[client], &secrets).await;
    }

    /// We came into a channel with these people.
    pub async fn enter(&self, shared: &Shared, clients: &[ClientId]) {
        let secret = lock(&self.own).talker.renew(Instant::now(), Duration::ZERO);
        self.share(shared, clients, &[secret]).await;
    }

    /// Changes our secret whenever somebody has left our channel. Never ends.
    pub async fn renew_after_leaving(&self, shared: &Shared) {
        loop {
            self.somebody_left.notified().await;
            tokio::time::sleep(LEAVE_PAUSE).await;
            let others = shared.with_model(|m| m.others_in_own_channel());
            let secret = lock(&self.own).talker.renew(Instant::now(), SWITCH_PAUSE);
            self.share(shared, &others, &[secret]).await;
        }
    }

    async fn share(&self, shared: &Shared, clients: &[ClientId], secrets: &[SharedSecret]) {
        for clients in clients.chunks(MAX_SHARED_SECRETS / 2) {
            let keys: Vec<_> = {
                let peers = lock(&self.peers);
                clients.iter().filter_map(|id| Some((*id, peers.get(id)?.voice_key.clone()))).collect()
            };
            let sealed: Vec<_> = keys
                .iter()
                .flat_map(|(id, key)| secrets.iter().map(move |s| (*id, s.seal_for(&self.identity, key))))
                .filter_map(|(id, sealed)| Some((id, sealed?)))
                .collect();
            if !sealed.is_empty() {
                shared.send(ClientMessage::ShareSecret(sealed));
            }
            // Sealing takes a moment; let voice through in between
            tokio::task::yield_now().await;
        }
    }
}
