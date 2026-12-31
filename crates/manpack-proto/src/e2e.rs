// SPDX-License-Identifier: MPL-2.0
//! End-to-end encryption of voice: the server relays it, but only the people in the talker's channel can hear it.
//!
//! - Every connection has a fresh X25519 key pair, signed with the user's identity ([`VoiceKey`]). A server
//!   cannot pass off its own key as somebody else's.
//! - Every talker encrypts with their own secret, and hands it to each person in the channel with HPKE (RFC 9180),
//!   signed (Ed25519, RFC 8032) for that person and for both connections.
//! - Frames are sealed with `SFrame` (RFC 9605), as its section 5.1 describes for such "sender keys".
//! - When somebody joins, talkers step their secret forward, so that the newcomer cannot open what was said before;
//!   the others take the same step on their own. When somebody leaves, talkers start over with a new secret, a few
//!   seconds later.
//!
//! Whispers work the same way, each with a secret of its own that only those who are meant to hear it get. Secrets and
//! frames say which stream they belong to, so the server cannot pass a whisper off as said to the channel.
//!
//! What the server still sees: who is in which channel, who talks when, and plugin messages.
//!
//! Frames are not signed one by one. Everybody who may hear a talker holds that talker's secret, so a listener who
//! works together with a dishonest server could imitate them.

use crate::identity::{Identity, verify};
use crate::sframe::{HASH, Header, Key, OVERHEAD, ratchet};
use rustls::crypto::aws_lc_rs::hpke::DH_KEM_X25519_HKDF_SHA256_AES_256 as HPKE;
use rustls::crypto::hpke::{EncapsulatedSecret, Hpke, HpkePrivateKey, HpkePublicKey};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const KEY_CONTEXT: &[u8] = b"manpack voice key v1";
const SECRET_CONTEXT: &[u8] = b"manpack voice secret v3";
/// The most that sealing adds to a frame
pub const SEAL_OVERHEAD: usize = OVERHEAD;
/// How many bits of a key ID count the steps; the others count the secrets that were handed out
const STEP_BITS: u32 = 8;
const STEPS: u64 = 1 << STEP_BITS;
/// What is further ahead lies behind, since the count goes round
const MAX_STEPS: u64 = STEPS / 2 - 1;
/// Secrets a listener keeps per talker, for frames that arrive late
const KEPT: usize = 4;
/// Frames older than this, compared to the newest, are a recording that somebody plays again. The jitter buffer
/// drops what is more recent.
const MAX_AGE: i32 = 500;
/// Following a talker's steps is costly. After doing so in vain, a listener does not try again for this many frames,
/// or forged ones could keep a PC busy.
const REST: u32 = 100;

/// A connection's public key for receiving voice secrets, and its owner's signature.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct VoiceKey {
    pub key: [u8; 32],
    pub signature: Vec<u8>,
}

impl VoiceKey {
    /// Whether the owner of this identity made it.
    pub fn is_from(&self, public_key: &[u8; 32]) -> bool {
        verify(public_key, &[KEY_CONTEXT, &self.key], &self.signature)
    }
}

/// A connection's own key pair.
pub struct VoiceKeyPair {
    private: HpkePrivateKey,
    public: VoiceKey,
}

impl VoiceKeyPair {
    pub fn generate(identity: &Identity) -> Option<Self> {
        let (public, private) = HPKE.generate_key_pair().ok()?;
        let key: [u8; 32] = public.0.as_slice().try_into().ok()?;
        let signature = identity.sign(&[KEY_CONTEXT, &key]);
        Some(Self { private, public: VoiceKey { key, signature } })
    }

    pub fn public(&self) -> &VoiceKey {
        &self.public
    }
}

/// One of a talker's secrets, and what follows from it.
struct Secret {
    base: [u8; HASH],
    key: Key,
}

impl Secret {
    fn new(id: u64, base: [u8; HASH]) -> Self {
        Self { key: Key::new(id, &base), base }
    }

    fn fresh(generation: u64) -> Self {
        Self::new(generation << STEP_BITS, std::array::from_fn(|_| rand::random()))
    }

    fn generation(&self) -> u64 {
        self.key.id() >> STEP_BITS
    }

    /// How many steps lead from here to that key ID. None if it is not of this generation, or an earlier one.
    fn steps_to(&self, id: u64) -> Option<u64> {
        let steps = id.wrapping_sub(self.key.id()) % STEPS;
        (id >> STEP_BITS == self.generation() && steps <= MAX_STEPS).then_some(steps)
    }

    fn after(&self, steps: u64) -> Self {
        let step = (self.key.id() + steps) % STEPS;
        let base = (0..steps).fold(self.base, |base, _| ratchet(&base));
        Self::new(self.generation() << STEP_BITS | step, base)
    }
}

/// A talker's secret, to be sealed for each listener.
pub struct SharedSecret {
    stream: u8,
    id: u64,
    base: [u8; HASH],
}

impl SharedSecret {
    const SIZE: usize = 9 + HASH;

    fn of(stream: u8, secret: &Secret) -> Self {
        Self { stream, id: secret.key.id(), base: secret.base }
    }

    /// `own` is the talker's connection. None if the listener's key is unusable.
    pub fn seal_for(&self, identity: &Identity, own: &VoiceKeyPair, listener: &VoiceKey) -> Option<Vec<u8>> {
        let body = [&[self.stream][..], &self.id.to_be_bytes(), &self.base].concat();
        let signature = identity.sign(&[SECRET_CONTEXT, &own.public.key, &listener.key, &body]);
        let plain = [body, signature].concat();
        let (encapsulated, sealed) =
            HPKE.seal(SECRET_CONTEXT, &[], &plain, &HpkePublicKey(listener.key.to_vec())).ok()?;
        Some([encapsulated.0, sealed].concat())
    }
}

/// Seals our own voice.
pub struct Talker {
    stream: u8,
    secret: Secret,
    /// The last frame number sealed with it
    used: Option<u32>,
    /// Handed out already, and in use from then on
    next: Option<(Instant, Secret)>,
}

impl Default for Talker {
    fn default() -> Self {
        Self::new(0)
    }
}

/// What a frame's seal covers besides the sound
fn metadata(stream: u8, last: bool) -> [u8; 1] {
    [stream << 1 | u8::from(last)]
}

impl Talker {
    pub fn new(stream: u8) -> Self {
        Self { stream, secret: Secret::fresh(0), used: None, next: None }
    }

    fn switch(&mut self, now: Instant) {
        if let Some((_, secret)) = self.next.take_if(|(from, _)| *from <= now) {
            self.secret = secret;
            self.used = None;
        }
    }

    /// Sequence numbers must go up. None if this one does not: sealing two frames with one number would give both away.
    pub fn seal(&mut self, sequence: u32, last: bool, frame: &[u8], now: Instant) -> Option<Vec<u8>> {
        self.switch(now);
        if self.used.is_some_and(|used| used >= sequence) {
            return None;
        }
        self.used = Some(sequence);
        Some(self.secret.key.seal(sequence.into(), &metadata(self.stream, last), frame))
    }

    /// Somebody joined: they must not be able to open what was said before.
    pub fn step(&mut self, now: Instant) {
        self.switch(now);
        if self.used.is_some() {
            self.secret = self.secret.after(1);
            self.used = None;
        }
    }

    /// Somebody left: they must not be able to open what comes next. Share the result with everybody else; it is
    /// used after `pause`.
    pub fn renew(&mut self, now: Instant, pause: Duration) -> SharedSecret {
        self.switch(now);
        let newest = self.next.as_ref().map_or(&self.secret, |(_, next)| next).generation();
        let secret = Secret::fresh(newest + 1);
        let shared = SharedSecret::of(self.stream, &secret);
        self.next = Some((now + pause, secret));
        self.switch(now);
        shared
    }

    /// What somebody new needs in order to hear us.
    pub fn live(&self) -> Vec<SharedSecret> {
        let next = self.next.as_ref().map(|(_, next)| next);
        [&self.secret].into_iter().chain(next).map(|s| SharedSecret::of(self.stream, s)).collect()
    }
}

/// Opens one other person's voice.
#[derive(Default)]
pub struct Listener {
    stream: u8,
    /// Newest first
    secrets: VecDeque<Secret>,
    /// The newest frame opened so far
    newest: Option<u32>,
    /// Frames to go before following steps again
    rest: u32,
    /// Only what is newer counts: the talker was gone, and somebody could play what they said before.
    floor: Option<u32>,
}

impl Listener {
    pub fn new(stream: u8) -> Self {
        Self { stream, ..Self::default() }
    }

    /// The talker went out of sight. Should they come back on the same connection, nothing they said until now is accepted
    /// any more.
    pub fn pause(&mut self) {
        self.floor = self.newest;
    }

    /// Takes in what [`SharedSecret::seal_for`] made. False if it is not from this identity and connection, or not
    /// for us.
    pub fn accept(&mut self, own: &VoiceKeyPair, talker: &[u8; 32], talker_key: &VoiceKey, shared: &[u8]) -> bool {
        let Some((encapsulated, sealed)) = shared.split_at_checked(32) else { return false };
        let encapsulated = EncapsulatedSecret(encapsulated.to_vec());
        let Ok(plain) = HPKE.open(&encapsulated, SECRET_CONTEXT, &[], sealed, &own.private) else {
            return false;
        };
        let Some((body, signature)) = plain.split_at_checked(SharedSecret::SIZE) else { return false };
        if !verify(talker, &[SECRET_CONTEXT, &talker_key.key, &own.public.key, body], signature) {
            return false;
        }
        let Some((&stream, body)) = body.split_first() else { return false };
        let Some((id, base)) = body.split_first_chunk() else { return false };
        let Ok(base) = base.try_into() else { return false };
        if stream != self.stream {
            return false;
        }
        self.keep(Secret::new(u64::from_be_bytes(*id), base));
        true
    }

    fn keep(&mut self, secret: Secret) {
        self.secrets.retain(|s| s.key.id() != secret.key.id());
        self.secrets.push_front(secret);
        // The talker's next secret arrives before its time, and many steps may come until then
        let from_oldest = self.secrets.iter().enumerate().rev();
        if self.secrets.len() > KEPT
            && let Some((n, _)) = from_oldest.min_by_key(|(_, s)| s.generation())
        {
            self.secrets.remove(n);
        }
    }

    /// The frame and its number. None if it was damaged, forged or recorded earlier, or if the secret has not arrived
    /// yet.
    pub fn open(&mut self, last: bool, sealed: &[u8]) -> Option<(u32, Vec<u8>)> {
        let header = Header::decode(sealed)?;
        let sequence = u32::try_from(header.counter).ok()?;
        let ahead = self.newest.map_or(1, |newest| sequence.wrapping_sub(newest).cast_signed());
        let gone = self.floor.is_some_and(|floor| sequence.wrapping_sub(floor).cast_signed() <= 0);
        if gone || ahead < -MAX_AGE {
            return None;
        }
        self.rest = self.rest.saturating_sub(1);
        let frame = self.unseal(header, last, sealed)?;
        if ahead > 0 {
            self.newest = Some(sequence);
        }
        Some((sequence, frame))
    }

    fn unseal(&mut self, header: Header, last: bool, sealed: &[u8]) -> Option<Vec<u8>> {
        let metadata = metadata(self.stream, last);
        if let Some(secret) = self.secrets.iter().find(|s| s.key.id() == header.key_id) {
            return secret.key.open(header, &metadata, sealed);
        }
        if self.rest > 0 {
            return None;
        }
        // The talker stepped forward since
        let from = |s| Some((Secret::steps_to(s, header.key_id)?, s));
        let (steps, nearest) = self.secrets.iter().filter_map(from).min_by_key(|(steps, _)| *steps)?;
        let secret = nearest.after(steps);
        // Anybody can write a number; only the right secret opens the frame
        let Some(frame) = secret.key.open(header, &metadata, sealed) else {
            self.rest = REST;
            return None;
        };
        self.keep(secret);
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Person {
        identity: Identity,
        keys: VoiceKeyPair,
    }

    impl Person {
        fn new() -> Self {
            let identity = Identity::generate();
            Self { keys: VoiceKeyPair::generate(&identity).unwrap(), identity }
        }

        fn hears(&self, talker: &Talker, from: &Person) -> Listener {
            let mut listener = Listener::default();
            for secret in talker.live() {
                assert!(self.accepts(&mut listener, &secret, from));
            }
            listener
        }

        fn accepts(&self, listener: &mut Listener, secret: &SharedSecret, from: &Person) -> bool {
            let sealed = secret.seal_for(&from.identity, &from.keys, self.keys.public()).unwrap();
            listener.accept(&self.keys, &from.identity.public_key(), from.keys.public(), &sealed)
        }
    }

    #[test]
    fn a_whisper_cannot_pass_for_something_else() {
        let now = Instant::now();
        let (a, b) = (Person::new(), Person::new());
        let mut whisper = Talker::new(2);
        let secret = &whisper.live()[0];
        let mut channel = Listener::default();
        assert!(!b.accepts(&mut channel, secret, &a) && !b.accepts(&mut Listener::new(1), secret, &a));
        let mut listener = Listener::new(2);
        assert!(b.accepts(&mut listener, secret, &a));
        let sealed = whisper.seal(1, false, b"psst", now).unwrap();
        // Even somebody who uses the right secret for the wrong stream does not get through
        listener.stream = 1;
        assert_eq!(listener.open(false, &sealed), None);
        listener.stream = 2;
        assert_eq!(listener.open(false, &sealed), Some((1, b"psst".to_vec())));
    }

    #[test]
    fn nothing_from_before_a_pause_is_heard_after_it() {
        let now = Instant::now();
        let (a, b) = (Person::new(), Person::new());
        let mut talker = Talker::default();
        let mut listener = b.hears(&talker, &a);
        let old = [1, 2].map(|n| talker.seal(n, false, b"old", now).unwrap());
        assert!(listener.open(false, &old[0]).is_some() && listener.open(false, &old[1]).is_some());
        listener.pause();
        assert!(old.iter().all(|frame| listener.open(false, frame).is_none()));
        assert!(listener.open(false, &talker.seal(3, false, b"new", now).unwrap()).is_some());
    }

    #[test]
    fn a_listener_hears_and_a_changed_frame_is_refused() {
        let now = Instant::now();
        let (a, b) = (Person::new(), Person::new());
        let mut talker = Talker::default();
        let mut listener = b.hears(&talker, &a);
        let sealed = talker.seal(7, false, b"voice", now).unwrap();
        assert!(sealed.len() <= 5 + SEAL_OVERHEAD);
        assert_eq!(listener.open(false, &sealed), Some((7, b"voice".to_vec())));
        assert_eq!(listener.open(true, &sealed), None);
        for i in 0..sealed.len() {
            let mut changed = sealed.clone();
            changed[i] ^= 1;
            assert_eq!(listener.open(false, &changed), None);
        }
        assert_eq!(listener.open(false, &[]), None);
        // Failed attempts leave the listener as it was
        assert_eq!(listener.open(false, &sealed), Some((7, b"voice".to_vec())));
    }

    #[test]
    fn newcomers_do_not_hear_the_past_and_leavers_not_the_future() {
        let now = Instant::now();
        let (a, b, c) = (Person::new(), Person::new(), Person::new());
        let mut talker = Talker::default();
        let mut early = b.hears(&talker, &a);
        let past = talker.seal(1, false, b"past", now).unwrap();
        talker.step(now);
        let mut late = c.hears(&talker, &a);
        let present = talker.seal(2, false, b"present", now).unwrap();
        assert_eq!(late.open(false, &past), None);
        assert!(late.open(false, &present).is_some());
        // Without another message, and also when the packets arrive in the wrong order
        assert!(early.open(false, &present).is_some());
        assert!(early.open(false, &past).is_some());

        let pause = Duration::from_secs(1);
        let secret = talker.renew(now, pause);
        assert!(c.accepts(&mut late, &secret, &a));
        // Until everybody has the new secret, the old one stays in use, and somebody may even join
        talker.step(now);
        let meanwhile = talker.seal(3, false, b"meanwhile", now).unwrap();
        assert!(early.open(false, &meanwhile).is_some());
        assert!(late.open(false, &meanwhile).is_some());
        let mut newest = b.hears(&talker, &a);
        let future = talker.seal(4, false, b"future", now + pause).unwrap();
        assert_eq!(early.open(false, &future), None);
        assert!(late.open(false, &future).is_some());
        assert!(newest.open(false, &future).is_some());
        assert!(late.open(false, &present).is_some());
    }

    /// Each newcomer makes the talker take a step while the secret that shuts out the one who left is on its way.
    #[test]
    fn many_newcomers_do_not_push_out_the_next_secret() {
        let (now, pause) = (Instant::now(), Duration::from_secs(1));
        let (a, b) = (Person::new(), Person::new());
        let mut talker = Talker::default();
        let mut listener = b.hears(&talker, &a);
        assert!(listener.open(false, &talker.seal(0, false, b"x", now).unwrap()).is_some());
        assert!(b.accepts(&mut listener, &talker.renew(now, pause), &a));
        for n in 1..10 {
            talker.step(now);
            assert!(listener.open(false, &talker.seal(n, false, b"x", now).unwrap()).is_some());
        }
        assert!(listener.open(false, &talker.seal(10, false, b"x", now + pause).unwrap()).is_some());
        assert!(listener.secrets.len() <= KEPT);
    }

    #[test]
    fn a_silent_talker_does_not_step_and_long_gaps_are_followed() {
        let now = Instant::now();
        let (a, b) = (Person::new(), Person::new());
        let mut talker = Talker::default();
        let mut listener = b.hears(&talker, &a);
        for _ in 0..100_000 {
            talker.step(now);
        }
        assert!(listener.open(false, &talker.seal(1, false, b"x", now).unwrap()).is_some());
        for n in 0..u32::try_from(MAX_STEPS).unwrap() - 1 {
            talker.step(now);
            talker.seal(n + 2, false, b"unheard", now).unwrap();
        }
        talker.step(now);
        assert!(listener.open(false, &talker.seal(9999, false, b"x", now).unwrap()).is_some());
    }

    #[test]
    fn a_server_in_the_middle_gets_nowhere() {
        let (a, b, server) = (Person::new(), Person::new(), Person::new());
        assert!(b.keys.public().is_from(&b.identity.public_key()));
        assert!(!server.keys.public().is_from(&b.identity.public_key()));
        let secret = |talker: Talker| talker.live().remove(0);
        let for_b = secret(Talker::default()).seal_for(&a.identity, &a.keys, b.keys.public()).unwrap();
        // It cannot read it, and cannot give B a secret in A's name
        assert!(!Listener::default().accept(&server.keys, &a.identity.public_key(), a.keys.public(), &for_b));
        let forged = secret(Talker::default()).seal_for(&server.identity, &server.keys, b.keys.public()).unwrap();
        assert!(!Listener::default().accept(&b.keys, &a.identity.public_key(), a.keys.public(), &forged));
        // Nor pass off one from A's earlier connection
        let later = VoiceKeyPair::generate(&a.identity).unwrap();
        assert!(!Listener::default().accept(&b.keys, &a.identity.public_key(), later.public(), &for_b));
        assert!(Listener::default().accept(&b.keys, &a.identity.public_key(), a.keys.public(), &for_b));
        for damaged in [&for_b[..31], &for_b[..60], &[]] {
            assert!(!Listener::default().accept(&b.keys, &a.identity.public_key(), a.keys.public(), damaged));
        }
    }

    #[test]
    fn a_recording_played_again_is_refused() {
        let now = Instant::now();
        let (a, b) = (Person::new(), Person::new());
        let mut talker = Talker::default();
        let mut listener = b.hears(&talker, &a);
        let old = talker.seal(u32::MAX - 100, false, b"attack at dawn", now).unwrap();
        assert!(listener.open(false, &old).is_some());
        // The numbers may wrap around in between, though not under one key
        assert_eq!(talker.seal(600, false, b"x", now), None);
        talker.step(now);
        assert!(listener.open(false, &talker.seal(600, false, b"x", now).unwrap()).is_some());
        assert_eq!(listener.open(false, &old), None);
    }

    #[test]
    fn a_number_is_never_used_twice() {
        let now = Instant::now();
        let mut talker = Talker::default();
        assert!(talker.seal(5, false, b"a", now).is_some());
        assert_eq!(talker.seal(5, false, b"b", now), None);
        assert_eq!(talker.seal(4, false, b"b", now), None);
        assert!(talker.seal(6, false, b"b", now).is_some());
    }

    #[test]
    fn forged_steps_are_followed_only_now_and_then() {
        let now = Instant::now();
        let (a, b) = (Person::new(), Person::new());
        let mut talker = Talker::default();
        let mut listener = b.hears(&talker, &a);
        let forged = Key::new(MAX_STEPS, b"a guess").seal(1, &[0], b"x");
        assert_eq!((listener.open(false, &forged), listener.rest), (None, REST));
        talker.seal(1, false, b"x", now).unwrap();
        talker.step(now);
        let opened =
            (0..REST).filter(|n| listener.open(false, &talker.seal(n + 2, false, b"x", now).unwrap()).is_some());
        assert_eq!(opened.count(), 1);
        assert_eq!(listener.secrets.len(), 2);
    }
}
