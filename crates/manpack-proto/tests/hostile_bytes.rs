// SPDX-License-Identifier: MPL-2.0
//! Everything that reads bytes from strangers, fed with millions of damaged and made-up ones. Nothing may panic, and
//! nothing that was changed may pass for genuine.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_proto::*;
use std::time::{Duration, Instant};

const TIME: Duration = Duration::from_secs(4);

/// Different each time, so that every run tries something new. A failed test shows it; to repeat that one, set
/// `MANPACK_SEED` to it.
fn seed() -> u64 {
    let given = std::env::var("MANPACK_SEED").ok().map(|s| s.parse().unwrap());
    let now = std::time::UNIX_EPOCH.elapsed().unwrap();
    // Zero would stay zero
    let seed = given.unwrap_or(now.as_secs() << 30 | u64::from(now.subsec_nanos())) | 1;
    println!("MANPACK_SEED={seed}");
    seed
}

/// Small deterministic generator
struct Dice(u64);

impl Dice {
    fn roll(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 16).unwrap() % below.max(1)
    }

    fn byte(&mut self) -> u8 {
        u8::try_from(self.roll(256)).unwrap()
    }

    /// Damages a sample here and there, or makes something up.
    fn damage(&mut self, sample: &[u8]) -> Vec<u8> {
        let mut bytes = sample.to_vec();
        if self.roll(8) == 0 {
            return (0..self.roll(200)).map(|_| self.byte()).collect();
        }
        for _ in 0..=self.roll(4) {
            let at = self.roll(bytes.len());
            match self.roll(5) {
                0 => bytes.truncate(at),
                1 => bytes.insert(at, self.byte()),
                2 => bytes.extend_from_within(at..),
                // Lengths are the interesting part
                3 if at < bytes.len() => bytes[at] = [0, 1, 0x7f, 0x80, 0xff][self.roll(5)],
                _ if at < bytes.len() => bytes[at] ^= 1 << self.roll(8),
                _ => {}
            }
        }
        bytes
    }
}

/// Calls `attack` with damaged samples until the time is over.
fn storm(samples: &[Vec<u8>], mut attack: impl FnMut(&[u8], bool)) {
    let (mut dice, start, mut count) = (Dice(seed()), Instant::now(), 0u64);
    while start.elapsed() < TIME {
        for _ in 0..500 {
            let sample = &samples[dice.roll(samples.len())];
            let bytes = dice.damage(sample);
            attack(&bytes, samples.contains(&bytes));
            count += 1;
        }
    }
    println!("{count} attempts");
}

#[test]
fn messages() {
    let ann = Identity::generate();
    let key = VoiceKeyPair::generate(&ann).unwrap().public().clone();
    let hello = ann.hello("Ann", PasswordKey::new("x", "y").unwrap().as_ref(), &[1; 32], key.clone());
    let info = ClientInfo {
        id: 1,
        name: "Ann".into(),
        uid: ann.uid(),
        public_key: ann.public_key(),
        voice_key: key,
        channel: 1,
        status: Status::default(),
        silenced: false,
        role: 1,
        data: [("tre".to_owned(), "data".to_owned())].into(),
    };
    let channel =
        ChannelInfo { id: 1, name: "Lobby".into(), topic: "x".into(), bitrate: 48_000, ..ChannelInfo::default() };
    let role = RoleInfo { id: 1, name: "Admin".into(), icon: 1, rights: Rights::ALL };
    let about = ServerInfo {
        name: "Server".into(),
        welcome: "Hello\nthere".into(),
        roles: vec![role.clone(), role.clone()],
        ..ServerInfo::default()
    };
    let client = [
        ClientMessage::Hello(hello),
        ClientMessage::ShareSecret { stream: 1, secrets: vec![(1, vec![1; 20]), (2, vec![2; 20])] },
        ClientMessage::SetWhisper { stream: 2, clients: vec![1, 2, 3] },
        ClientMessage::EditRoles(vec![role.clone(), role]),
        ClientMessage::EditServer { info: about.clone(), password: NewPassword::Remove },
        ClientMessage::EditChannel { info: channel.clone(), password: NewPassword::Keep },
        ClientMessage::PluginMessage { plugin: "tre".into(), target: Target::Clients(vec![1, 2]), data: vec![1; 9] },
    ];
    let server = [
        ServerMessage::Welcome {
            you: 1,
            server: about,
            channels: vec![channel.clone(), channel],
            clients: vec![info.clone(), info],
        },
        ServerMessage::Bans(vec![BanInfo {
            uid: "a".into(),
            name: "b".into(),
            by: "c".into(),
            reason: "d".into(),
            until: Some(5),
        }]),
    ];
    let samples: Vec<_> = client.iter().map(encoded).chain(server.iter().map(encoded)).collect();
    storm(&samples, |bytes, _| {
        if let Ok(ClientMessage::Hello(hello)) = postcard::from_bytes(bytes) {
            let _ = (nickname(&hello.name), verify_hello(&hello, &[1; 32]));
        }
        if let Ok(mut message) = postcard::from_bytes::<ServerMessage>(bytes) {
            message.tidy();
        }
    });
}

fn encoded(message: &impl serde::Serialize) -> Vec<u8> {
    postcard::to_stdvec(message).unwrap()
}

#[test]
fn voice() {
    let now = Instant::now();
    let (ann, bob) = (Identity::generate(), Identity::generate());
    let (from, to) = (VoiceKeyPair::generate(&ann).unwrap(), VoiceKeyPair::generate(&bob).unwrap());
    let mut talker = Talker::default();
    let secret = talker.live()[0].seal_for(&ann, &from, to.public()).unwrap();
    let mut listener = Listener::default();
    assert!(listener.accept(&to, &ann.public_key(), from.public(), &secret));
    let samples: Vec<_> = (1..=50u32)
        .map(|n| {
            let mut seal = |n| talker.seal(n, false, b"a frame of voice", now).unwrap();
            let previous = Some(seal(2 * n));
            VoicePacket { stream: 0, last: false, frame: seal(2 * n + 1), previous }.encode()
        })
        .collect();
    let genuine: Vec<_> = samples.iter().map(|s| VoicePacket::decode(s).unwrap()).collect();
    let genuine: Vec<_> = genuine.into_iter().flat_map(|p| [Some(p.frame), p.previous]).flatten().collect();
    storm(&samples, |bytes, _| {
        if let Some(Wrapped { full, slim, .. }) = RelayedVoice::wrap(7, bytes) {
            assert!(RelayedVoice::decode(&slim).is_some());
            let packet = RelayedVoice::decode(&full).unwrap().packet;
            if listener.open(packet.last, &packet.frame).is_some() {
                assert!(genuine.contains(&packet.frame) && !packet.last, "a forged frame was accepted");
            }
        }
    });
}

#[test]
fn voice_secrets() {
    let (ann, bob) = (Identity::generate(), Identity::generate());
    let (from, to) = (VoiceKeyPair::generate(&ann).unwrap(), VoiceKeyPair::generate(&bob).unwrap());
    let secret = Talker::default().live()[0].seal_for(&ann, &from, to.public()).unwrap();
    storm(&[secret], |bytes, untouched| {
        assert_eq!(Listener::default().accept(&to, &ann.public_key(), from.public(), bytes), untouched);
    });
}
