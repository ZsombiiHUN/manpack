//! Keys for end-to-end encrypted voice on one connection. See `manpack_proto::e2e` for the method.

use crate::jitter::Frame;
use crate::shared::{Shared, lock};
use manpack_proto::*;
use std::collections::{BTreeMap, HashSet};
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

#[derive(Default)]
struct Peers {
    /// Only people who proved that their keys are theirs
    here: BTreeMap<ClientId, Peer>,
    /// Voice keys that have been in use on this connection. Everybody makes a new one each time they connect, so one that
    /// comes back means that the server lets somebody return who did not, in order to play old recordings of them.
    used: HashSet<[u8; 32]>,
}

pub struct VoiceCrypto {
    identity: Arc<Identity>,
    keys: VoiceKeyPair,
    /// The audio thread takes this lock, so nothing slow may happen under it
    own: Mutex<Own>,
    peers: Mutex<Peers>,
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

    /// Seals a frame of our own voice. `first` starts a transmission. None if its number was used before.
    pub fn seal(&self, sequence: u32, first: bool, last: bool, frame: &[u8]) -> Option<VoicePacket> {
        let mut own = lock(&self.own);
        let sealed = own.talker.seal(sequence, last, frame, Instant::now())?;
        let previous = own.previous.replace(sealed.clone()).filter(|_| !first);
        Some(VoicePacket { last, frame: sealed, previous })
    }

    /// Opens a packet from somebody else. None if it is not genuine, or if we have no secret for it yet.
    pub fn open(&self, shared: &Shared, from: ClientId, packet: &VoicePacket) -> Option<Frame> {
        let mut peers = lock(&self.peers);
        let peer = peers.here.get_mut(&from)?;
        let Some((sequence, opus)) = peer.listener.open(packet.last, &packet.frame) else {
            peer.unopened = peer.unopened.saturating_add(1);
            if peer.unopened == REPORT_AFTER {
                drop(peers);
                let name = shared.with_model(|m| m.clients.get(&from).map(|c| c.info.name.clone()));
                shared.notify(format!("Cannot decrypt the voice of {}", name.unwrap_or_default()));
            }
            return None;
        };
        peer.unopened = 0;
        let previous = packet.previous.as_ref().and_then(|p| peer.listener.open(false, p));
        let previous = previous.filter(|(number, _)| *number == sequence.wrapping_sub(1)).map(|(_, opus)| opus);
        Some(Frame { sequence, last: packet.last, opus, previous })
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
        let mut peers = lock(&self.peers);
        if peers.used.insert(info.voice_key.key) {
            peers.here.insert(info.id, peer);
        } else {
            peers.here.remove(&info.id);
            drop(peers);
            shared.notify(format!("Warning: the server repeats old keys of {}. You will not hear them.", info.name));
        }
    }

    /// Takes in a secret that somebody shared with us.
    pub fn accept(&self, shared: &Shared, from: ClientId, secret: &[u8]) {
        let accepted = lock(&self.peers)
            .here
            .get_mut(&from)
            .is_some_and(|peer| peer.listener.accept(&self.keys, &peer.public_key, &peer.voice_key, secret));
        if !accepted {
            shared.log(format!("Warning: refused a false voice key in the name of client {from}"));
        }
    }

    /// Somebody disconnected.
    pub fn remove(&self, client: ClientId, from_our_channel: bool) {
        lock(&self.peers).here.remove(&client);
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
            let others = shared.with_model(super::shared::Model::others_in_own_channel);
            let secret = lock(&self.own).talker.renew(Instant::now(), SWITCH_PAUSE);
            self.share(shared, &others, &[secret]).await;
        }
    }

    async fn share(&self, shared: &Shared, clients: &[ClientId], secrets: &[SharedSecret]) {
        for clients in clients.chunks(MAX_SHARED_SECRETS / 2) {
            let keys: Vec<_> = {
                let peers = lock(&self.peers);
                clients.iter().filter_map(|id| Some((*id, peers.here.get(id)?.voice_key.clone()))).collect()
            };
            let sealed: Vec<_> = keys
                .iter()
                .flat_map(|(id, key)| secrets.iter().map(move |s| (*id, s.seal_for(&self.identity, &self.keys, key))))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Profile, Settings};

    fn person() -> VoiceCrypto {
        VoiceCrypto::new(Arc::new(Identity::generate())).unwrap()
    }

    fn info(id: ClientId, crypto: &VoiceCrypto) -> ClientInfo {
        ClientInfo {
            id,
            name: "Ann".into(),
            uid: crypto.identity.uid(),
            public_key: crypto.identity.public_key(),
            voice_key: crypto.public().clone(),
            channel: 1,
            mic_muted: false,
            deafened: false,
            admin: false,
            data: BTreeMap::new(),
        }
    }

    #[test]
    fn a_server_cannot_replay_somebody_who_left() {
        let folder = std::env::temp_dir().join(format!("manpack-replay-{}", std::process::id()));
        let (audio, _events) = std::sync::mpsc::channel();
        let (tasks, _tasks) = std::sync::mpsc::channel();
        let shared = Shared::new(Profile::open(&folder).unwrap(), Settings::default(), audio, tasks);
        let (ann, us) = (person(), person());
        let secret = lock(&ann.own).talker.live()[0].seal_for(&ann.identity, &ann.keys, us.public()).unwrap();
        let recording = ann.seal(1, true, false, b"attack at dawn").unwrap();
        us.add(&shared, &info(5, &ann));
        us.accept(&shared, 5, &secret);
        assert_eq!(us.open(&shared, 5, &recording).unwrap().opus, b"attack at dawn");
        // She leaves. The server lets her come back, with all she once sent
        us.remove(5, true);
        us.add(&shared, &info(6, &ann));
        us.accept(&shared, 6, &secret);
        assert_eq!(us.open(&shared, 6, &recording), None);
        // Or with the keys of another connection of hers
        let later = VoiceCrypto::new(ann.identity.clone()).unwrap();
        us.add(&shared, &info(7, &later));
        us.accept(&shared, 7, &secret);
        assert_eq!(us.open(&shared, 7, &recording), None);
        assert!(shared.log_lines().iter().any(|l| l.contains("repeats old keys of Ann")));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
