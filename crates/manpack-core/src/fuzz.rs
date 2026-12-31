// SPDX-License-Identifier: MPL-2.0
//! A server, and a person on it, that send the app anything at all. Used by `fuzz/` and, for a moment, by the normal tests.
//!
//! Nothing may panic or go on for ever, what is shown stays within its limits, and what is played stays in range.

#![allow(clippy::unwrap_used, clippy::panic, clippy::missing_panics_doc, reason = "failing loudly is what this is for")]

use crate::crypto::VoiceCrypto;
use crate::engine::Engine;
use crate::net::apply;
use crate::plugin::{Plugins, Task};
use crate::settings::{Profile, Settings};
use crate::shared::{AudioEvent, Client, Connection, Shared};
use manpack_proto::*;
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Instant;

const OWN: ClientId = 1;
/// Whose voice we can hear
const ANN: ClientId = 2;

/// Slow to make, and always the same
struct People {
    own: Arc<Identity>,
    ann: Identity,
    ann_keys: VoiceKeyPair,
    runtime: tokio::runtime::Runtime,
    profile: Profile,
}

fn people() -> &'static People {
    static PEOPLE: OnceLock<People> = OnceLock::new();
    PEOPLE.get_or_init(|| {
        let ann = Identity::from_secret([2; 32]);
        let folder = std::env::temp_dir().join(format!("manpack-fuzz-{}", std::process::id()));
        People {
            own: Arc::new(Identity::from_secret([1; 32])),
            ann_keys: VoiceKeyPair::generate(&ann).unwrap(),
            ann,
            runtime: tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap(),
            profile: Profile::open(folder).unwrap(),
        }
    })
}

fn info(id: ClientId, identity: &Identity, voice_key: &VoiceKey) -> ClientInfo {
    ClientInfo {
        id,
        name: format!("Person {id}"),
        uid: identity.uid(),
        public_key: identity.public_key(),
        voice_key: voice_key.clone(),
        channel: 1,
        status: Status::default(),
        silenced: false,
        role: 1,
        data: std::collections::BTreeMap::new(),
    }
}

/// As many bytes as the first one says
fn part<'a>(script: &mut &'a [u8]) -> &'a [u8] {
    let Some((&length, rest)) = script.split_first() else { return &[] };
    let (part, rest) = rest.split_at(usize::from(length).min(rest.len()));
    *script = rest;
    part
}

/// Each step is a byte that says what happens, and what belongs to it.
pub fn run(mut script: &[u8]) {
    let people = people();
    let (audio, events) = mpsc::channel();
    let (tasks, waiting) = mpsc::channel();
    let shared = Shared::new(people.profile.clone(), Settings::default(), audio, tasks);
    let (plugins, plugin_thread) = Plugins::start(shared.clone(), waiting);
    let mut engine = Engine::new(shared.clone(), plugins, events).unwrap();
    let crypto = VoiceCrypto::new(people.own.clone()).unwrap();
    let mut ann = Talker::default();
    let friend = info(ANN, &people.ann, people.ann_keys.public());
    crypto.add(&shared, &friend);
    shared.change_model(|m| {
        (m.connection, m.own_id) = (Connection::Online, OWN);
        m.channels = vec![ChannelInfo { id: 1, name: "Lobby".into(), ..ChannelInfo::default() }];
        for client in [info(OWN, &people.own, crypto.public()), friend] {
            m.clients.insert(client.id, Client::from(client));
        }
    });
    let secret = ann.live()[0].seal_for(&people.ann, &people.ann_keys, crypto.public()).unwrap();
    crypto.accept(&shared, ANN, 0, &secret);
    let (mut sequence, mut time) = (0u32, 0f64);
    while let Some((&step, rest)) = script.split_first() {
        script = rest;
        match step {
            // A packet that the server made up
            0 => {
                if let Some(voice) = RelayedVoice::decode(part(&mut script)) {
                    assert!(crypto.open(&shared, voice.from, &voice.packet).is_none(), "a forged frame was accepted");
                }
            }
            // Ann says something, but what is in it may not be sound
            1..=9 => {
                sequence = sequence.saturating_add(if step == 9 { 1 << 24 } else { step.into() });
                let sound = part(&mut script);
                if let Some(frame) = ann.seal(sequence, step == 8, sound, Instant::now()) {
                    let packet = VoicePacket { stream: 0, last: step == 8, frame, previous: None };
                    if let Some(packet) = VoicePacket::decode(&packet.encode())
                        && let Some(frame) = crypto.open(&shared, ANN, &packet)
                    {
                        let _ = shared.audio.send(AudioEvent::Voice(ANN, frame));
                    }
                }
            }
            // Time goes by
            10..=29 => {
                engine.receive(time);
                for _ in 10..=step {
                    time += 10.0;
                    let channels = if step % 2 == 0 { 2 } else { 6 };
                    let mix = engine.render(time, channels, 0);
                    assert!(mix.iter().all(|s| (-1.0..=1.0).contains(s)), "sound out of range");
                }
            }
            _ => match postcard::take_from_bytes::<ServerMessage>(script) {
                Ok((mut message, rest)) => {
                    script = rest;
                    message.tidy();
                    people.runtime.block_on(apply(&shared, &crypto, message));
                    check(&shared);
                }
                Err(_) => break,
            },
        }
    }
    shared.plugin_tasks.send(Task::Quit).unwrap();
    plugin_thread.join().unwrap();
}

fn check(shared: &Shared) {
    let model = shared.model();
    assert!(model.channels.len() <= MAX_CHANNELS && model.server.roles.len() <= MAX_ROLES);
    // A channel inside itself must not keep the window busy for ever
    assert!(model.channel_tree().len() <= model.channels.len());
    assert!(model.clients.iter().all(|(id, c)| *id == c.info.id && c.info.uid == uid(&c.info.public_key)));
    let _ = (model.speechless(), model.others_in_own_channel(), model.may(Rights::KICK), shared.whisper_listeners());
}

/// Scripts to start from
pub fn samples() -> Vec<Vec<u8>> {
    let people = people();
    let channel = |id, parent| ChannelInfo { id, parent, name: "Channel".into(), ..ChannelInfo::default() };
    let new = Identity::from_secret([3; 32]);
    let new_keys = VoiceKeyPair::generate(&new).unwrap();
    let role = RoleInfo { id: 1, name: "Admin".into(), icon: 1, rights: Rights::ALL };
    let ban = BanInfo { uid: "a".into(), name: "b".into(), by: "c".into(), reason: "d".into(), until: Some(9) };
    let messages = [
        ServerMessage::Server(ServerInfo { name: "Server".into(), roles: vec![role], ..ServerInfo::default() }),
        ServerMessage::Bans(vec![ban]),
        ServerMessage::People(vec![PersonInfo { uid: "a".into(), name: "b".into(), role: 1 }]),
        ServerMessage::ChannelAdded(channel(2, 1)),
        ServerMessage::ChannelAdded(channel(1, 2)),
        ServerMessage::ChannelRemoved { channel: 1 },
        ServerMessage::VoiceSecret { from: ANN, stream: 1, secret: vec![1; 180] },
        ServerMessage::ClientJoined(info(3, &new, new_keys.public())),
        ServerMessage::ClientJoined(info(OWN, &people.ann, people.ann_keys.public())),
        ServerMessage::ClientLeft { client: ANN },
        ServerMessage::ClientMoved { client: ANN, channel: 2 },
        ServerMessage::ClientMoved { client: OWN, channel: 1 },
        ServerMessage::ClientStatus { client: ANN, status: Status::default(), silenced: true },
        ServerMessage::ClientRole { client: OWN, role: 9 },
        ServerMessage::ClientData { client: ANN, plugin: "tre".into(), value: "on".into() },
        ServerMessage::PluginMessage { from: ANN, plugin: "tre".into(), data: vec![1; 9] },
        ServerMessage::Notice("Hello".into()),
    ];
    let mut encoder = opus::Encoder::new(SAMPLE_RATE, opus::Channels::Mono, opus::Application::Voip).unwrap();
    let mut talk = Vec::new();
    for n in 0..8 {
        let tone: Vec<f32> = (0..FRAME).map(|i| ((n * FRAME + i) as f32 * 0.05).sin() * 0.5).collect();
        let sound = encoder.encode_vec_float(&tone, 200).unwrap();
        talk.extend([if n == 7 { 8 } else { 1 }, u8::try_from(sound.len()).unwrap()]);
        talk.extend(sound);
        talk.push(10);
    }
    talk.push(29);
    let mut samples: Vec<_> = messages.iter().map(|m| [vec![30], postcard::to_stdvec(m).unwrap()].concat()).collect();
    samples.push(talk);
    samples.push([&[0, 23, 0, 2, 0][..], &[5; 20]].concat());
    samples
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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

    /// A short version of what `fuzz/` does for hours
    #[test]
    fn no_server_can_confuse_the_app() {
        let samples = samples();
        samples.iter().for_each(|script| run(script));
        let mut seed = seed();
        let mut roll = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 33) as usize % below
        };
        let (start, mut count) = (Instant::now(), 0);
        while start.elapsed() < Duration::from_secs(4) {
            let mut script = Vec::new();
            for _ in 0..=roll(16) {
                let mut step = samples[roll(samples.len())].clone();
                if roll(3) == 0 {
                    let at = roll(step.len());
                    step[at] = roll(256) as u8;
                }
                script.extend(step);
            }
            run(&script);
            count += 1;
        }
        println!("{count} scripts");
    }
}
