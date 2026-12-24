//! End-to-end encryption of voice: the server relays it, but only the people in the talker's channel can hear it.
//!
//! - Every connection has a fresh X25519 key pair, signed with the user's identity ([`VoiceKey`]). A server
//!   cannot pass off its own key as somebody else's.
//! - Every talker encrypts with their own secret, and hands it to each person in the channel with HPKE (RFC 9180),
//!   signed for that person and that connection.
//! - Frames are sealed with AES-256-GCM. The nonce comes from the frame's sequence number.
//! - When somebody joins, talkers step their secret forward through HKDF, so that the newcomer cannot open what was
//!   said before; the others take the same step on their own. When somebody leaves, talkers start over with a new
//!   secret, a few seconds later.
//!
//! What the server still sees: who is in which channel, who talks when, and plugin messages.
//!
//! Frames are not signed one by one. Everybody who may hear a talker holds that talker's secret, so a listener who
//! works together with a dishonest server could imitate them.

use crate::identity::{Identity, verify};
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::hkdf::{HKDF_SHA256, KeyType, Prk};
use rustls::crypto::aws_lc_rs::hpke::DH_KEM_X25519_HKDF_SHA256_AES_256 as HPKE;
use rustls::crypto::hpke::{EncapsulatedSecret, Hpke, HpkePrivateKey, HpkePublicKey};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const KEY_CONTEXT: &[u8] = b"manpack voice key v1";
const SECRET_CONTEXT: &[u8] = b"manpack voice secret v1";
/// What sealing adds to a frame: the secret's number and the authentication tag.
pub const SEAL_OVERHEAD: usize = 2 + 16;
/// How many steps a listener follows at most. A talker only steps after having talked, so a listener falls
/// behind only while they do not receive that talker.
const MAX_STEPS: u16 = 512;
/// Secrets a listener keeps per talker, for frames that arrive late
const KEPT: usize = 4;
/// Frames older than this, compared to the newest, are a recording that somebody plays again. The jitter buffer
/// drops what is more recent.
const MAX_AGE: i32 = 500;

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

struct Length(usize);

impl KeyType for Length {
    fn len(&self) -> usize {
        self.0
    }
}

fn derive<const N: usize>(secret: &[u8; 32], label: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    Prk::new_less_safe(HKDF_SHA256, secret)
        .expand(&[label], Length(N))
        .and_then(|okm| okm.fill(&mut out))
        .expect("HKDF can make this many bytes");
    out
}

/// One of a talker's secrets, and what follows from it.
struct Secret {
    number: u16,
    chain: [u8; 32],
    key: LessSafeKey,
    salt: [u8; 12],
}

impl Secret {
    fn new(number: u16, chain: [u8; 32]) -> Self {
        let key = UnboundKey::new(&AES_256_GCM, &derive::<32>(&chain, b"manpack frame key")).expect("the key's length");
        Self { number, chain, key: LessSafeKey::new(key), salt: derive(&chain, b"manpack frame salt") }
    }

    fn next_chain(chain: &[u8; 32]) -> [u8; 32] {
        derive(chain, b"manpack next secret")
    }

    fn nonce(&self, sequence: u32) -> Nonce {
        let mut nonce = self.salt;
        nonce.iter_mut().zip(sequence.to_le_bytes()).for_each(|(n, s)| *n ^= s);
        Nonce::assume_unique_for_key(nonce)
    }

    fn open(&self, sequence: u32, last: bool, sealed: &[u8]) -> Option<Vec<u8>> {
        let mut frame = sealed.to_vec();
        let length = self.key.open_in_place(self.nonce(sequence), Aad::from([last as u8]), &mut frame).ok()?.len();
        frame.truncate(length);
        Some(frame)
    }
}

/// A talker's secret, to be sealed for each listener.
pub struct SharedSecret {
    number: u16,
    chain: [u8; 32],
}

impl SharedSecret {
    fn of(secret: &Secret) -> Self {
        Self { number: secret.number, chain: secret.chain }
    }

    /// None if the listener's key is unusable.
    pub fn seal_for(&self, identity: &Identity, listener: &VoiceKey) -> Option<Vec<u8>> {
        let body = [&self.number.to_le_bytes()[..], &self.chain].concat();
        let signature = identity.sign(&[SECRET_CONTEXT, &listener.key, &body]);
        let plain = [body, signature].concat();
        let (encapsulated, sealed) =
            HPKE.seal(SECRET_CONTEXT, &[], &plain, &HpkePublicKey(listener.key.to_vec())).ok()?;
        Some([encapsulated.0, sealed].concat())
    }
}

/// Seals our own voice.
pub struct Talker {
    secret: Secret,
    used: bool,
    /// Handed out already, and in use from then on
    next: Option<(Instant, Secret)>,
}

impl Default for Talker {
    fn default() -> Self {
        Self { secret: Secret::new(rand::random(), rand::random()), used: false, next: None }
    }
}

impl Talker {
    fn switch(&mut self, now: Instant) {
        if let Some((_, secret)) = self.next.take_if(|(from, _)| *from <= now) {
            self.secret = secret;
            self.used = false;
        }
    }

    /// No sequence number may come twice in a talker's life.
    pub fn seal(&mut self, sequence: u32, last: bool, frame: &[u8], now: Instant) -> Vec<u8> {
        self.switch(now);
        self.used = true;
        let mut sealed = Vec::with_capacity(frame.len() + SEAL_OVERHEAD);
        sealed.extend_from_slice(&self.secret.number.to_le_bytes());
        sealed.extend_from_slice(frame);
        let tag = self
            .secret
            .key
            .seal_in_place_separate_tag(self.secret.nonce(sequence), Aad::from([last as u8]), &mut sealed[2..])
            .expect("a frame is never too long for AES-GCM");
        sealed.extend_from_slice(tag.as_ref());
        sealed
    }

    /// Somebody joined: they must not be able to open what was said before.
    pub fn step(&mut self, now: Instant) {
        self.switch(now);
        if self.used {
            let chain = Secret::next_chain(&self.secret.chain);
            self.secret = Secret::new(self.secret.number.wrapping_add(1), chain);
            self.used = false;
        }
    }

    /// Somebody left: they must not be able to open what comes next. Share the result with everybody else; it is
    /// used after `pause`.
    pub fn renew(&mut self, now: Instant, pause: Duration) -> SharedSecret {
        self.switch(now);
        // Far enough that nobody takes it for steps from an earlier one
        let newest = self.next.as_ref().map_or(self.secret.number, |(_, next)| next.number);
        let secret = Secret::new(newest.wrapping_add(MAX_STEPS * 2), rand::random());
        let shared = SharedSecret::of(&secret);
        self.next = Some((now + pause, secret));
        self.switch(now);
        shared
    }

    /// What somebody new needs in order to hear us.
    pub fn live(&self) -> Vec<SharedSecret> {
        let next = self.next.as_ref().map(|(_, next)| next);
        [&self.secret].into_iter().chain(next).map(SharedSecret::of).collect()
    }
}

/// Opens one other person's voice.
#[derive(Default)]
pub struct Listener {
    /// Newest first
    secrets: VecDeque<Secret>,
    /// The newest frame opened so far
    newest: Option<u32>,
}

impl Listener {
    /// Takes in what [`SharedSecret::seal_for`] made. False if it is not from this identity, or not for us.
    pub fn accept(&mut self, own: &VoiceKeyPair, talker: &[u8; 32], shared: &[u8]) -> bool {
        let Some((encapsulated, sealed)) = shared.split_at_checked(32) else { return false };
        let encapsulated = EncapsulatedSecret(encapsulated.to_vec());
        let Ok(plain) = HPKE.open(&encapsulated, SECRET_CONTEXT, &[], sealed, &own.private) else {
            return false;
        };
        let Some((body, signature)) = plain.split_at_checked(34) else { return false };
        if !verify(talker, &[SECRET_CONTEXT, &own.public.key, body], signature) {
            return false;
        }
        let number = u16::from_le_bytes([body[0], body[1]]);
        self.keep(Secret::new(number, body[2..].try_into().expect("32 bytes")));
        true
    }

    fn keep(&mut self, secret: Secret) {
        self.secrets.retain(|s| s.number != secret.number);
        self.secrets.push_front(secret);
        self.secrets.truncate(KEPT);
    }

    /// None if it was damaged, forged or recorded earlier, or if the secret has not arrived yet.
    pub fn open(&mut self, sequence: u32, last: bool, sealed: &[u8]) -> Option<Vec<u8>> {
        let ahead = self.newest.map_or(1, |newest| sequence.wrapping_sub(newest) as i32);
        if ahead < -MAX_AGE {
            return None;
        }
        let frame = self.unseal(sequence, last, sealed)?;
        if ahead > 0 {
            self.newest = Some(sequence);
        }
        Some(frame)
    }

    fn unseal(&mut self, sequence: u32, last: bool, sealed: &[u8]) -> Option<Vec<u8>> {
        let (number, frame) = sealed.split_at_checked(2)?;
        let number = u16::from_le_bytes([number[0], number[1]]);
        if let Some(secret) = self.secrets.iter().find(|s| s.number == number) {
            return secret.open(sequence, last, frame);
        }
        // The talker stepped forward since
        let steps = |s: &Secret| number.wrapping_sub(s.number);
        let nearest = self.secrets.iter().min_by_key(|s| steps(s)).filter(|s| steps(s) <= MAX_STEPS)?;
        let chain = (0..steps(nearest)).fold(nearest.chain, |chain, _| Secret::next_chain(&chain));
        let secret = Secret::new(number, chain);
        // Anybody can write a number; only the right secret opens the frame
        let frame = secret.open(sequence, last, frame)?;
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
            let sealed = secret.seal_for(&from.identity, self.keys.public()).unwrap();
            listener.accept(&self.keys, &from.identity.public_key(), &sealed)
        }
    }

    #[test]
    fn a_listener_hears_and_a_changed_frame_is_refused() {
        let now = Instant::now();
        let (a, b) = (Person::new(), Person::new());
        let mut talker = Talker::default();
        let mut listener = b.hears(&talker, &a);
        let sealed = talker.seal(7, false, b"voice", now);
        assert_eq!(sealed.len(), 5 + SEAL_OVERHEAD);
        assert_eq!(listener.open(7, false, &sealed).as_deref(), Some(&b"voice"[..]));
        assert_eq!(listener.open(8, false, &sealed), None);
        assert_eq!(listener.open(7, true, &sealed), None);
        for i in 0..sealed.len() {
            let mut changed = sealed.clone();
            changed[i] ^= 1;
            assert_eq!(listener.open(7, false, &changed), None);
        }
        assert_eq!(listener.open(7, false, &[]), None);
        // Failed attempts leave the listener as it was
        assert_eq!(listener.open(7, false, &sealed).as_deref(), Some(&b"voice"[..]));
    }

    #[test]
    fn newcomers_do_not_hear_the_past_and_leavers_not_the_future() {
        let now = Instant::now();
        let (a, b, c) = (Person::new(), Person::new(), Person::new());
        let mut talker = Talker::default();
        let mut early = b.hears(&talker, &a);
        let past = talker.seal(1, false, b"past", now);
        talker.step(now);
        let mut late = c.hears(&talker, &a);
        let present = talker.seal(2, false, b"present", now);
        assert_eq!(late.open(1, false, &past), None);
        assert!(late.open(2, false, &present).is_some());
        // Without another message, and also when the packets arrive in the wrong order
        assert!(early.open(2, false, &present).is_some());
        assert!(early.open(1, false, &past).is_some());

        let pause = Duration::from_secs(1);
        let secret = talker.renew(now, pause);
        assert!(c.accepts(&mut late, &secret, &a));
        // Until everybody has the new secret, the old one stays in use, and somebody may even join
        talker.step(now);
        let meanwhile = talker.seal(3, false, b"meanwhile", now);
        assert!(early.open(3, false, &meanwhile).is_some());
        assert!(late.open(3, false, &meanwhile).is_some());
        let mut newest = b.hears(&talker, &a);
        let future = talker.seal(4, false, b"future", now + pause);
        assert_eq!(early.open(4, false, &future), None);
        assert!(late.open(4, false, &future).is_some());
        assert!(newest.open(4, false, &future).is_some());
        assert!(late.open(2, false, &present).is_some());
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
        assert!(listener.open(1, false, &talker.seal(1, false, b"x", now)).is_some());
        for n in 0..MAX_STEPS as u32 - 1 {
            talker.step(now);
            talker.seal(n + 2, false, b"unheard", now);
        }
        talker.step(now);
        assert!(listener.open(9999, false, &talker.seal(9999, false, b"x", now)).is_some());
    }

    #[test]
    fn a_server_in_the_middle_gets_nowhere() {
        let (a, b, server) = (Person::new(), Person::new(), Person::new());
        assert!(b.keys.public().is_from(&b.identity.public_key()));
        assert!(!server.keys.public().is_from(&b.identity.public_key()));
        let secret = |talker: Talker| talker.live().remove(0);
        let for_b = secret(Talker::default()).seal_for(&a.identity, b.keys.public()).unwrap();
        // It cannot read it, and cannot give B a secret in A's name
        assert!(!Listener::default().accept(&server.keys, &a.identity.public_key(), &for_b));
        let forged = secret(Talker::default()).seal_for(&server.identity, b.keys.public()).unwrap();
        assert!(!Listener::default().accept(&b.keys, &a.identity.public_key(), &forged));
        for damaged in [&for_b[..31], &for_b[..60], &[]] {
            assert!(!Listener::default().accept(&b.keys, &a.identity.public_key(), damaged));
        }
    }

    #[test]
    fn a_recording_played_again_is_refused() {
        let now = Instant::now();
        let (a, b) = (Person::new(), Person::new());
        let mut talker = Talker::default();
        let mut listener = b.hears(&talker, &a);
        let old = talker.seal(u32::MAX - 100, false, b"attack at dawn", now);
        assert!(listener.open(u32::MAX - 100, false, &old).is_some());
        // The numbers may wrap around in between
        assert!(listener.open(600, false, &talker.seal(600, false, b"x", now)).is_some());
        assert_eq!(listener.open(u32::MAX - 100, false, &old), None);
    }
}
