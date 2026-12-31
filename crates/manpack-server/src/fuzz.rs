// SPDX-License-Identifier: MPL-2.0
//! People who send the server anything at all, in any order. Used by `fuzz/` and, for a moment, by the normal tests.
//!
//! Nothing may panic, and after every message
//! - what each person was told adds up to exactly what they may know, so nobody learns of a hidden channel, and nobody's
//!   window shows something that is not so;
//! - the channels form a tree, and names, limits and roles hold;
//! - the settings that the server would save can be read again and mean the same.

#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing, reason = "failing loudly is what this is for")]

use crate::state::{Passwords, Session, State, User};
use crate::visitors::Visitors;
use crate::{Channel, Config, Hub, Person, Role};
use manpack_proto::*;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::mpsc;

const SEATS: u8 = 6;
const BINDING: [u8; 32] = [7; 32];

/// Real connections, because the server's logic holds on to them. They are only asked for their address, so that they
/// can be used again after the server has closed them.
fn connections() -> &'static [quinn::Connection] {
    static MADE: OnceLock<(tokio::runtime::Runtime, Vec<quinn::Connection>)> = OnceLock::new();
    let (_, connections) = MADE.get_or_init(|| {
        crate::log_to(|_| {});
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let connections = runtime.block_on(async {
            let (cert, key) = generate_certificate().unwrap();
            let server = server_endpoint(server_config(cert, key).unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap();
            let mut made = Vec::new();
            for _ in 0..SEATS {
                let mut client = client_endpoint("127.0.0.1:0".parse().unwrap()).unwrap();
                client.set_default_client_config(client_config().unwrap());
                let dial = client.connect(server.local_addr().unwrap(), "manpack").unwrap();
                let (theirs, ours) = tokio::join!(dial, async { server.accept().await.unwrap().await });
                theirs.unwrap().close(0u32.into(), b"");
                made.push(ours.unwrap());
            }
            made
        });
        (runtime, connections)
    });
    connections
}

fn uid_of(seat: u8) -> String {
    uid(&[seat; 32])
}

fn config() -> Config {
    let channel = |name: &str| Channel { name: name.into(), ..Channel::default() };
    let role = |name: &str, rights: &[&str]| Role {
        name: name.into(),
        icon: "none".into(),
        rights: rights.iter().map(|r| (*r).to_owned()).collect(),
    };
    let person = |seat, role: &str| Person { uid: uid_of(seat), name: String::new(), role: role.into() };
    let hidden = Channel { visible_to: "Officer".into(), channels: vec![channel("Inner")], ..channel("Hidden") };
    let small = Channel { max_clients: 1, speak_from: "Officer".into(), ..channel("Small") };
    let locked = Channel { password_key: "ab".repeat(32), channels: vec![channel("Vault")], ..channel("Locked") };
    Config {
        max_clients: 5,
        max_per_address: 0,
        away_minutes: 5,
        admins: vec![uid_of(0)],
        people: vec![person(1, "Officer"), person(2, "Builder")],
        roles: vec![
            role("Admin", &[]),
            role(
                "Officer",
                &["kick", "ban", "move", "mute", "channels", "enter", "create", "whisper", "roles", "server"],
            ),
            role("Builder", &["channels", "create", "whisper"]),
            role("Member", &["create", "whisper"]),
        ],
        channels: vec![channel("Lobby"), hidden, small, locked, Channel { away: true, ..channel("Away") }],
        ..Config::default()
    }
}

/// Somebody's app, reduced to what it knows
#[derive(Default)]
struct Window {
    own: ClientId,
    server: ServerInfo,
    channels: BTreeMap<ChannelId, ChannelInfo>,
    clients: BTreeMap<ClientId, ClientInfo>,
}

impl Window {
    /// Panics if the message is about something that this person has not heard of.
    fn show(&mut self, message: &ServerMessage) {
        let known = "somebody this person knows";
        match message.clone() {
            ServerMessage::Welcome { you, server, channels, clients } => {
                *self = Self { own: you, server, ..Self::default() };
                for channel in channels {
                    self.show(&ServerMessage::ChannelAdded(channel));
                }
                for client in clients {
                    self.show(&ServerMessage::ClientJoined(client));
                }
            }
            ServerMessage::Server(server) => self.server = server,
            ServerMessage::ChannelAdded(info) => {
                assert!(info.parent == 0 || self.channels.contains_key(&info.parent), "before the one it is in");
                self.channels.insert(info.id, info);
            }
            ServerMessage::ChannelRemoved { channel } => {
                assert!(self.channels.remove(&channel).is_some(), "an unknown channel vanished");
                assert!(self.clients.values().all(|c| c.channel != channel), "somebody was in it");
                assert!(self.channels.values().all(|c| c.parent != channel), "a channel was in it");
            }
            ServerMessage::ClientJoined(info) => {
                assert!(self.channels.contains_key(&info.channel), "into an unknown channel");
                assert!(self.clients.insert(info.id, info).is_none(), "joined twice");
            }
            ServerMessage::ClientLeft { client } => {
                assert!(self.clients.remove(&client).is_some(), "an unknown person left");
            }
            ServerMessage::ClientMoved { client, channel } => {
                assert!(self.channels.contains_key(&channel), "into an unknown channel");
                self.clients.get_mut(&client).expect(known).channel = channel;
            }
            ServerMessage::ClientStatus { client, status, silenced } => {
                let info = self.clients.get_mut(&client).expect(known);
                (info.status, info.silenced) = (status, silenced);
            }
            ServerMessage::ClientRole { client, role } => self.clients.get_mut(&client).expect(known).role = role,
            ServerMessage::ClientData { client, plugin, value } => {
                let data = &mut self.clients.get_mut(&client).expect(known).data;
                if value.is_empty() {
                    data.remove(&plugin);
                } else {
                    data.insert(plugin, value);
                }
            }
            ServerMessage::VoiceSecret { from, .. } | ServerMessage::PluginMessage { from, .. } => {
                assert!(self.clients.contains_key(&from), "from somebody unknown");
                assert_ne!(from, self.own, "from oneself");
            }
            ServerMessage::Rejected(_)
            | ServerMessage::Protocol { .. }
            | ServerMessage::Bans(_)
            | ServerMessage::People(_)
            | ServerMessage::Notice(_) => {}
        }
    }
}

#[derive(Default)]
struct Seat {
    here: Option<(ClientId, mpsc::Receiver<Arc<ServerMessage>>)>,
    window: Window,
}

struct Table {
    hub: Hub,
    seats: Vec<Seat>,
}

/// Each step is a byte that says who does what, and for most of them a [`ClientMessage`] as on the wire.
pub fn run(mut script: &[u8]) {
    let state = State::new(&config(), &Passwords::new()).unwrap();
    let hub = Hub { state: Mutex::new(state), visitors: Visitors::new(false) };
    let mut table = Table { hub, seats: (0..SEATS).map(|_| Seat::default()).collect() };
    for seat in 0..4 {
        table.join(seat);
    }
    table.check();
    while let Some((&step, rest)) = script.split_first() {
        script = rest;
        let seat = step % SEATS;
        match step / SEATS {
            0 => table.join(seat),
            1 => table.leave(seat),
            2 => table.with_password(seat, &mut script),
            _ => match postcard::take_from_bytes(script) {
                Ok((message, rest)) => {
                    script = rest;
                    table.say(seat, message);
                }
                Err(_) => break,
            },
        }
        table.check();
    }
    table.check_settings();
}

impl Table {
    fn id(&self, seat: u8) -> Option<ClientId> {
        self.seats[usize::from(seat)].here.as_ref().map(|(id, _)| *id)
    }

    fn join(&mut self, seat: u8) {
        let connection = connections()[usize::from(seat)].clone();
        let mut state = self.hub.state();
        if state.is_banned(&uid_of(seat), connection.remote_address().ip()).is_some() {
            return;
        }
        let user = User {
            // Two of each name
            name: format!("Person {}", seat / 2),
            uid: uid_of(seat),
            public_key: [seat; 32],
            voice_key: VoiceKey { key: [seat; 32], signature: Vec::new() },
        };
        let (sender, queue) = mpsc::channel(crate::QUEUE);
        let joined = state.join(user, Session::new(connection, sender, u16::from(seat % 2) * PROTOCOL.minor));
        // Whoever comes back has lost the old connection in any case
        self.seats[usize::from(seat)] = Seat { here: joined.ok().map(|id| (id, queue)), window: Window::default() };
    }

    fn leave(&mut self, seat: u8) {
        if let Some((id, _)) = self.seats[usize::from(seat)].here.take() {
            self.hub.state().leave(id);
        }
    }

    /// Joins a channel as if with the right password, which no fuzzer can guess.
    fn with_password(&mut self, seat: u8, script: &mut &[u8]) {
        if let (Some(id), Some((&channel, rest))) = (self.id(seat), script.split_first()) {
            *script = rest;
            let _ = self.hub.state().join_channel(id, channel.into(), |_| true);
        }
    }

    fn say(&mut self, seat: u8, message: ClientMessage) {
        let Some(id) = self.id(seat) else { return };
        if !self.hub.handle(id, &BINDING, &connections()[usize::from(seat)], message) {
            self.leave(seat);
        }
    }

    fn check(&mut self) {
        let state = self.hub.state();
        for seat in &mut self.seats {
            let Some((id, queue)) = &mut seat.here else { continue };
            while let Ok(message) = queue.try_recv() {
                seat.window.show(&message);
            }
            let Some(member) = state.members.get(id) else {
                // Thrown out
                seat.here = None;
                continue;
            };
            let sees = |channel: &ChannelId| state.sees(&member.info, *channel);
            let channels: BTreeMap<_, _> =
                state.channels.iter().filter(|(id, _)| sees(id)).map(|(id, c)| (id, &c.info)).collect();
            let clients: BTreeMap<_, _> =
                state.members.iter().filter(|(_, m)| sees(&m.info.channel)).map(|(id, m)| (id, &m.info)).collect();
            assert_eq!(seat.window.server, state.info, "the server as {} knows it", member.info.name);
            assert_eq!(seat.window.channels.iter().collect::<BTreeMap<_, _>>(), channels, "{}", member.info.name);
            assert_eq!(seat.window.clients.iter().collect::<BTreeMap<_, _>>(), clients, "{}", member.info.name);
            for stream in 0..=WHISPERS {
                state.listeners(*id, stream);
            }
        }
        check_state(&state);
    }

    fn check_settings(&self) {
        let state = self.hub.state();
        let saved = state.config();
        let read: Config = toml::from_str(&saved.to_text()).expect("settings that can be read");
        read.check().expect("settings that are allowed");
        assert_eq!(read, saved);
        let again = State::new(&read, &Passwords::new()).unwrap();
        // Numbers are given anew, so compare what would be saved
        assert_eq!(again.config(), saved);
    }
}

fn check_state(state: &State) {
    assert!(state.first_channel().is_some(), "newcomers have nowhere to go");
    assert_eq!(state.tree(0).len(), state.channels.len(), "channels that nobody can find");
    assert!((2..=MAX_ROLES).contains(&state.info.roles.len()));
    let role_exists = |role: RoleId| role == 0 || state.info.roles.iter().any(|r| r.id == role);
    for (id, channel) in &state.channels {
        let info = &channel.info;
        assert_eq!((*id, info.has_password), (info.id, channel.password.key.is_some()));
        assert!(state.upwards(*id).count() <= MAX_DEPTH, "too deep");
        assert!(!info.temporary || state.population(*id) > 0, "an empty temporary channel stayed");
        assert!(role_exists(info.visible_to) && role_exists(info.speak_from), "reserved for a role that is gone");
        assert_eq!(nickname(&info.name).as_ref(), Some(&info.name));
        let mut others = state.channels.values().map(|c| &c.info).filter(|c| c.id != info.id);
        assert!(!others.any(|c| c.parent == info.parent && same_name(&c.name, &info.name)), "two of one name");
    }
    for member in state.members.values() {
        assert!(state.channels.contains_key(&member.info.channel), "in a channel that is gone");
        assert!(member.info.role != 0 && role_exists(member.info.role), "with a role that is gone");
        assert_eq!(member.info.role, state.role_of(&member.info.uid));
        let mut others = state.members.values().filter(|m| m.info.id != member.info.id);
        assert!(!others.any(|m| same_name(&m.info.name, &member.info.name)), "two people of one name");
    }
}

/// Scripts to start from: every message once, by somebody who may send it, with values that mean something.
pub fn samples() -> Vec<Vec<u8>> {
    let channel = |id, parent, name: &str| ChannelInfo {
        id,
        parent,
        name: name.into(),
        bitrate: 48_000,
        ..ChannelInfo::default()
    };
    let roles: Vec<_> = (1..).zip(["Admin", "Officer", "Builder", "Member"]).collect();
    let role = |(id, name): (RoleId, &str)| RoleInfo { id, name: name.into(), icon: 1, rights: Rights(0x3ff) };
    let server = ServerInfo {
        name: "Server".into(),
        welcome: "Hello\nthere".into(),
        max_clients: 6,
        temporary_channels: true,
        away_minutes: 1,
        ..ServerInfo::default()
    };
    let key = PasswordKey::from_hex(&"cd".repeat(32));
    let away = Status { away: true, ..Status::default() };
    let mut fewer: Vec<_> = roles.iter().copied().map(role).collect();
    fewer.remove(1);
    let more = roles.iter().copied().map(role).collect::<Vec<_>>();
    let more = [&more[..1], &[role((0, "New"))], &more[1..]].concat();
    let messages = [
        ClientMessage::JoinChannel { channel: 2, password_proof: None },
        ClientMessage::JoinChannel { channel: 5, password_proof: Some([1; 32]) },
        ClientMessage::CreateChannel { parent: 2, name: "Mine".into(), password: key },
        ClientMessage::CreateChannel { parent: 0, name: "Mine".into(), password: None },
        ClientMessage::ShareSecret { stream: 1, secrets: vec![(1, vec![1; 9]), (2, vec![2; 9])] },
        ClientMessage::SetWhisper { stream: 1, clients: vec![1, 2, 3, 4] },
        ClientMessage::SetStatus(away),
        ClientMessage::SetStatus(Status::default()),
        ClientMessage::MuteClients { clients: vec![1, 2, 3], muted: true },
        ClientMessage::Move { clients: vec![1, 2, 3, 4], channel: 3 },
        ClientMessage::Silence { client: 3, silenced: true },
        ClientMessage::Kick { client: 3, reason: "x".into() },
        ClientMessage::Ban { client: 4, reason: "x".into(), seconds: Some(60) },
        ClientMessage::ListBans,
        ClientMessage::Unban(uid_of(3)),
        ClientMessage::EditChannel { info: channel(0, 1, "New"), password: NewPassword::Remove },
        ClientMessage::EditChannel {
            info: ChannelInfo { visible_to: 2, speak_from: 3, ..channel(4, 0, "Moved") },
            password: key.map_or(NewPassword::Keep, NewPassword::Set),
        },
        ClientMessage::RemoveChannel(2),
        ClientMessage::ShiftChannel { channel: 4, up: true },
        ClientMessage::EditServer { info: server, password: NewPassword::Keep },
        ClientMessage::EditRoles(fewer),
        ClientMessage::EditRoles(more),
        ClientMessage::ListPeople,
        ClientMessage::SetRole { uid: uid_of(3), role: 2 },
        ClientMessage::UseAdminKey("key".into()),
        ClientMessage::SetData { plugin: "tre".into(), value: "on".into() },
        ClientMessage::PluginMessage { plugin: "tre".into(), target: Target::Clients(vec![1, 2]), data: vec![1; 4] },
    ];
    let step =
        |seat: u8, message: &ClientMessage| [vec![3 * SEATS + seat], postcard::to_stdvec(message).unwrap()].concat();
    let mut samples: Vec<_> = messages.iter().flat_map(|m| [step(0, m), step(3, m)]).collect();
    // Coming, going, and into a channel with the right password
    samples.extend([vec![4], vec![SEATS + 1], vec![2 * SEATS + 3, 5], vec![2 * SEATS, 2]]);
    samples
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Each new role gets a higher number, and they end somewhere.
    #[test]
    fn the_last_number_for_a_role_does_no_harm() {
        let mut state = State::new(&config(), &Passwords::new()).unwrap();
        state.info.roles[2].id = RoleId::MAX;
        let hub = Hub { state: Mutex::new(state), visitors: Visitors::new(false) };
        let mut table = Table { hub, seats: (0..SEATS).map(|_| Seat::default()).collect() };
        table.join(0);
        let id = table.id(0).unwrap();
        let mut state = table.hub.state();
        let mut roles = state.info.roles.clone();
        roles[1].name = "Renamed".into();
        assert_eq!(state.edit_roles(id, roles.clone()), Ok(()));
        roles.insert(1, RoleInfo { id: 0, name: "New".into(), icon: 0, rights: Rights::NONE });
        assert_eq!(state.edit_roles(id, roles), Err("There were too many roles."));
    }

    /// Whoever is in it sees the hidden channel around it only for as long as it is there.
    #[test]
    fn a_channel_leaves_a_hidden_one_before_that_vanishes() {
        const HIDDEN: ChannelId = 2;
        const INNER: ChannelId = 3;
        let state = State::new(&config(), &Passwords::new()).unwrap();
        let hub = Hub { state: Mutex::new(state), visitors: Visitors::new(false) };
        let mut table = Table { hub, seats: (0..SEATS).map(|_| Seat::default()).collect() };
        table.join(0);
        table.join(3);
        let member = table.id(3).unwrap();
        table.say(0, ClientMessage::Move { clients: vec![member], channel: INNER });
        for parent in [0, HIDDEN, 0] {
            table.check();
            let info = ChannelInfo { parent, ..table.hub.state().channels[&INNER].info.clone() };
            table.say(0, ClientMessage::EditChannel { info, password: NewPassword::Keep });
            table.check();
            let knows = table.seats[3].window.channels.contains_key(&HIDDEN);
            assert_eq!((knows, table.seats[3].window.channels[&INNER].parent), (parent == HIDDEN, parent));
        }
    }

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
    fn nobody_can_confuse_the_server() {
        let samples = samples();
        samples.iter().for_each(|script| run(script));
        let mut seed = seed();
        let mut roll = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed >> 33).unwrap() % below
        };
        let (start, mut count) = (Instant::now(), 0);
        while start.elapsed() < Duration::from_secs(4) {
            let mut script = Vec::new();
            for _ in 0..=roll(24) {
                let mut step = samples[roll(samples.len())].clone();
                // Somebody else, and now and then something else
                if step[0] >= SEATS {
                    step[0] = step[0] / SEATS * SEATS + u8::try_from(roll(SEATS.into())).unwrap();
                }
                if roll(3) == 0 {
                    let at = roll(step.len());
                    step[at] = u8::try_from(roll(8)).unwrap();
                }
                script.extend(step);
            }
            run(&script);
            count += 1;
        }
        println!("{count} scripts");
    }
}
