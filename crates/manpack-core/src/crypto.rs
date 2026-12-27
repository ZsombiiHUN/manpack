// SPDX-License-Identifier: MPL-2.0
//! Keys for end-to-end encrypted voice on one connection. See `manpack_proto::e2e` for the method.

use crate::jitter::Frame;
use crate::shared::{Shared, lock};
use manpack_proto::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// After somebody left, new secrets wait this long, so that a whole group leaving costs one change and not many.
const LEAVE_PAUSE: Duration = Duration::from_secs(3);
/// From handing out a new secret to using it: time for it to arrive everywhere.
const SWITCH_PAUSE: Duration = Duration::from_millis(500);
/// Frames in a row that could not be opened before the log says so
const REPORT_AFTER: u32 = 200;

/// One stream of our own voice
struct Own {
    talker: Talker,
    /// The last frame of this transmission, sealed
    previous: Option<Vec<u8>>,
}

struct Peer {
    public_key: [u8; 32],
    voice_key: VoiceKey,
    /// By stream
    listeners: BTreeMap<u8, Listener>,
    unopened: u32,
}

#[derive(Default)]
struct Peers {
    /// Only people who proved that their keys are theirs
    here: BTreeMap<ClientId, Peer>,
    /// Those who left, by voice key. Usually everybody makes a new one each time they connect, but people also vanish when
    /// they go into a channel that is hidden from us. If the server only says that somebody is back, it can not play old
    /// recordings of them: what they said before they left does not count any more.
    gone: HashMap<[u8; 32], Peer>,
}

impl Peers {
    /// Remembers what somebody said so far, for when they come back.
    fn retire(&mut self, client: ClientId) {
        if let Some(mut peer) = self.here.remove(&client) {
            peer.listeners.values_mut().for_each(Listener::pause);
            self.gone.insert(peer.voice_key.key, peer);
        }
    }
}

pub struct VoiceCrypto {
    identity: Arc<Identity>,
    keys: VoiceKeyPair,
    /// The audio thread takes this lock, so nothing slow may happen under it
    own: Mutex<Vec<Own>>,
    /// Who can hear each whisper, by stream
    whispers: Mutex<BTreeMap<u8, BTreeSet<ClientId>>>,
    peers: Mutex<Peers>,
    somebody_left: Notify,
}

impl VoiceCrypto {
    pub fn new(identity: Arc<Identity>) -> Option<Self> {
        Some(Self {
            keys: VoiceKeyPair::generate(&identity)?,
            identity,
            own: Mutex::new((0..=WHISPERS).map(|n| Own { talker: Talker::new(n), previous: None }).collect()),
            whispers: Mutex::default(),
            peers: Mutex::default(),
            somebody_left: Notify::new(),
        })
    }

    pub fn public(&self) -> &VoiceKey {
        self.keys.public()
    }

    /// Seals a frame of our own voice. `first` starts a transmission. None if its number was used before.
    pub fn seal(&self, stream: u8, sequence: u32, first: bool, last: bool, frame: &[u8]) -> Option<VoicePacket> {
        let mut own = lock(&self.own);
        let own = own.get_mut(usize::from(stream))?;
        let sealed = own.talker.seal(sequence, last, frame, Instant::now())?;
        let previous = own.previous.replace(sealed.clone()).filter(|_| !first);
        Some(VoicePacket { stream, last, frame: sealed, previous })
    }

    /// Opens a packet from somebody else. None if it is not genuine, or if we have no secret for it yet.
    pub fn open(&self, shared: &Shared, from: ClientId, packet: &VoicePacket) -> Option<Frame> {
        let mut peers = lock(&self.peers);
        let peer = peers.here.get_mut(&from)?;
        let listener = peer.listeners.entry(packet.stream).or_insert_with(|| Listener::new(packet.stream));
        let Some((sequence, opus)) = listener.open(packet.last, &packet.frame) else {
            peer.unopened = peer.unopened.saturating_add(1);
            if peer.unopened == REPORT_AFTER {
                drop(peers);
                let name = shared.with_model(|m| m.clients.get(&from).map(|c| c.info.name.clone()));
                shared.notify(format!("Cannot decrypt the voice of {}", name.unwrap_or_default()));
            }
            return None;
        };
        peer.unopened = 0;
        let previous = packet.previous.as_ref().and_then(|p| listener.open(false, p));
        let previous = previous.filter(|(number, _)| *number == sequence.wrapping_sub(1)).map(|(_, opus)| opus);
        Some(Frame { sequence, last: packet.last, whisper: packet.stream > 0, opus, previous })
    }

    /// Remembers somebody's keys, unless the server made them up.
    pub fn add(&self, shared: &Shared, info: &ClientInfo) {
        if info.uid != uid(&info.public_key) || !info.voice_key.is_from(&info.public_key) {
            shared.notify(format!("Warning: the server sent false keys for {}. No voice goes to them.", info.name));
            return;
        }
        let key = info.voice_key.key;
        let mut peers = lock(&self.peers);
        if peers.here.iter().any(|(id, peer)| *id != info.id && peer.voice_key.key == key) {
            drop(peers);
            shared.notify(format!("Warning: the server repeats the keys of {}. You will not hear them.", info.name));
            return;
        }
        // Whoever had this number until now counts as gone, even if it is the same person once more
        peers.retire(info.id);
        let before = peers.gone.remove(&key).map_or_default(|p| p.listeners);
        let peer =
            Peer { public_key: info.public_key, voice_key: info.voice_key.clone(), listeners: before, unopened: 0 };
        peers.here.insert(info.id, peer);
    }

    /// Takes in a secret that somebody shared with us.
    pub fn accept(&self, shared: &Shared, from: ClientId, stream: u8, secret: &[u8]) {
        let accepted = lock(&self.peers).here.get_mut(&from).is_some_and(|peer| {
            stream <= WHISPERS && {
                let listener = peer.listeners.entry(stream).or_insert_with(|| Listener::new(stream));
                listener.accept(&self.keys, &peer.public_key, &peer.voice_key, secret)
            }
        });
        if !accepted {
            shared.log(format!("Warning: refused a false voice key in the name of client {from}"));
        }
    }

    /// Somebody disconnected, or went out of sight.
    pub fn remove(&self, client: ClientId, from_our_channel: bool) {
        let mut peers = lock(&self.peers);
        peers.retire(client);
        drop(peers);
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
            own[0].talker.step(Instant::now());
            own[0].talker.live()
        };
        self.share(shared, 0, &[client], &secrets).await;
    }

    /// We came into a channel with these people.
    pub async fn enter(&self, shared: &Shared, clients: &[ClientId]) {
        let secret = lock(&self.own)[0].talker.renew(Instant::now(), Duration::ZERO);
        self.share(shared, 0, clients, &[secret]).await;
    }

    /// Changes our secret whenever somebody has left our channel. Never ends.
    pub async fn renew_after_leaving(&self, shared: &Shared) {
        loop {
            self.somebody_left.notified().await;
            tokio::time::sleep(LEAVE_PAUSE).await;
            let others = shared.with_model(super::shared::Model::others_in_own_channel);
            let secret = lock(&self.own)[0].talker.renew(Instant::now(), SWITCH_PAUSE);
            self.share(shared, 0, &others, &[secret]).await;
        }
    }

    /// Says who is to hear a whisper from now on, and gives them the secret for it. Done before anybody whispers, so that
    /// not a syllable is lost.
    pub async fn whisper_to(&self, shared: &Shared, stream: u8, listeners: BTreeSet<ClientId>) {
        let before = lock(&self.whispers).insert(stream, listeners.clone()).unwrap_or_default();
        if before == listeners {
            return;
        }
        shared.send(ClientMessage::SetWhisper { stream, clients: listeners.iter().copied().collect() });
        let now = Instant::now();
        let (secrets, to) = {
            let mut own = lock(&self.own);
            let Some(own) = own.get_mut(usize::from(stream)) else { return };
            if before.is_subset(&listeners) {
                own.talker.step(now);
                (own.talker.live(), &listeners - &before)
            } else {
                own.talker.renew(now, SWITCH_PAUSE);
                (own.talker.live(), listeners)
            }
        };
        self.share(shared, stream, &to.into_iter().collect::<Vec<_>>(), &secrets).await;
    }

    async fn share(&self, shared: &Shared, stream: u8, clients: &[ClientId], secrets: &[SharedSecret]) {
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
                shared.send(ClientMessage::ShareSecret { stream, secrets: sealed });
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
            status: Status::default(),
            silenced: false,
            role: 1,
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
        let secret = lock(&ann.own)[0].talker.live()[0].seal_for(&ann.identity, &ann.keys, us.public()).unwrap();
        let recording = ann.seal(0, 1, true, false, b"attack at dawn").unwrap();
        us.add(&shared, &info(5, &ann));
        us.accept(&shared, 5, 0, &secret);
        assert_eq!(us.open(&shared, 5, &recording).unwrap().opus, b"attack at dawn");
        // She leaves. The server lets her come back, with all she once sent
        us.remove(5, true);
        us.add(&shared, &info(6, &ann));
        us.accept(&shared, 6, 0, &secret);
        assert_eq!(us.open(&shared, 6, &recording), None);
        // Or with the keys of another connection of hers
        let later = VoiceCrypto::new(ann.identity.clone()).unwrap();
        us.add(&shared, &info(7, &later));
        us.accept(&shared, 7, 0, &secret);
        assert_eq!(us.open(&shared, 7, &recording), None);
        // If she really is back, one hears her again
        let live = ann.seal(0, 2, true, false, b"hello").unwrap();
        assert_eq!(us.open(&shared, 6, &live).unwrap().opus, b"hello");
        // Nobody can be there twice
        us.add(&shared, &info(8, &ann));
        assert_eq!(us.open(&shared, 8, &ann.seal(0, 3, true, false, b"x").unwrap()), None);
        assert!(shared.log_lines().iter().any(|l| l.contains("repeats the keys of Ann")));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn joining_again_without_leaving_changes_nothing() {
        let folder = std::env::temp_dir().join(format!("manpack-joined-twice-{}", std::process::id()));
        let (audio, _events) = std::sync::mpsc::channel();
        let (tasks, _tasks) = std::sync::mpsc::channel();
        let shared = Shared::new(Profile::open(&folder).unwrap(), Settings::default(), audio, tasks);
        let (ann, bob, us) = (person(), person(), person());
        for stream in [0, 1] {
            let own = usize::from(stream);
            let secret = lock(&ann.own)[own].talker.live()[0].seal_for(&ann.identity, &ann.keys, us.public()).unwrap();
            let first = ann.seal(stream, 1, true, false, b"first").unwrap();
            us.add(&shared, &info(5, &ann));
            us.accept(&shared, 5, stream, &secret);
            assert_eq!(us.open(&shared, 5, &first).unwrap().opus, b"first");
            // The same person once more, then with somebody else under the number in between
            for others in [&[][..], &[&bob]] {
                others.iter().for_each(|other| us.add(&shared, &info(5, other)));
                us.add(&shared, &info(5, &ann));
                us.accept(&shared, 5, stream, &secret);
                assert_eq!(us.open(&shared, 5, &first), None);
            }
            let next = ann.seal(stream, 2, false, false, b"next").unwrap();
            assert_eq!(us.open(&shared, 5, &next).unwrap().opus, b"next");
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
