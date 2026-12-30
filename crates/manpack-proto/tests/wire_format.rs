// SPDX-License-Identifier: MPL-2.0
//! The bytes that apps and servers of other versions send and expect. They must never change within one major version
//! of the protocol: `wire_format.txt` may only get new lines. See "The protocol" in CONTRIBUTING.md.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_proto::*;
use std::collections::BTreeSet;
use std::fmt::{Debug, Write};

/// Every field has a value of its own, so that none can change places with another unnoticed.
fn samples() -> String {
    let ann = Identity::from_secret([7; 32]);
    let voice_key = VoiceKey { key: [8; 32], signature: vec![9; 64] };
    let password = PasswordKey::new("secret", "a server").unwrap().unwrap();
    let info = ClientInfo {
        id: 300,
        name: "Ann".into(),
        uid: "u1".into(),
        public_key: [6; 32],
        voice_key: voice_key.clone(),
        channel: 70_000,
        status: Status { mic_muted: true, deafened: false, away: true, whispers: false },
        silenced: true,
        role: 4,
        data: [("tre".to_owned(), "data".to_owned())].into(),
    };
    let channel = ChannelInfo {
        id: 1,
        parent: 2,
        position: 3,
        name: "Lobby".into(),
        topic: "Topic".into(),
        has_password: true,
        max_clients: 5,
        temporary: false,
        bitrate: 48_000,
        visible_to: 6,
        speak_from: 7,
        push_to_talk: true,
        away: false,
    };
    let role = RoleInfo { id: 1, name: "Admin".into(), icon: 2, rights: Rights::BAN.with(Rights::SERVER) };
    let about = ServerInfo {
        name: "Server".into(),
        welcome: "Hello".into(),
        has_password: true,
        max_clients: 100,
        temporary_channels: false,
        away_minutes: 9,
        roles: vec![role.clone()],
    };
    let ban = BanInfo {
        uid: "u2".into(),
        name: "Bob".into(),
        by: "Cid".into(),
        reason: "Why".into(),
        until: Some(1_800_000_000),
    };

    let mut text = String::new();
    let mut client = |message| line(&mut text, "app", &message);
    client(ClientMessage::Version(Version { major: 5, minor: 1 }));
    client(ClientMessage::Hello(ann.hello("Ann", Some(&password), &[1; 32], voice_key)));
    client(ClientMessage::JoinChannel { channel: 1, password_proof: Some([2; 32]) });
    client(ClientMessage::JoinChannel { channel: 1, password_proof: None });
    client(ClientMessage::CreateChannel { parent: 1, name: "Mine".into(), password: Some(password) });
    client(ClientMessage::ShareSecret { stream: 1, secrets: vec![(2, vec![3, 4]), (5, vec![6])] });
    client(ClientMessage::SetWhisper { stream: 1, clients: vec![2, 300] });
    client(ClientMessage::SetStatus(info.status));
    client(ClientMessage::MuteClients { clients: vec![1, 2], muted: true });
    client(ClientMessage::Move { clients: vec![1, 2], channel: 3 });
    client(ClientMessage::Silence { client: 1, silenced: true });
    client(ClientMessage::Kick { client: 1, reason: "Why".into() });
    client(ClientMessage::Ban { client: 1, reason: "Why".into(), seconds: Some(3600) });
    client(ClientMessage::ListBans);
    client(ClientMessage::Unban("u1".into()));
    client(ClientMessage::EditChannel { info: channel.clone(), password: NewPassword::Keep });
    client(ClientMessage::EditChannel { info: channel.clone(), password: NewPassword::Remove });
    client(ClientMessage::EditChannel { info: channel.clone(), password: NewPassword::Set(password) });
    client(ClientMessage::RemoveChannel(1));
    client(ClientMessage::ShiftChannel { channel: 1, up: true });
    client(ClientMessage::EditServer { info: about.clone(), password: NewPassword::Keep });
    client(ClientMessage::EditRoles(vec![role]));
    client(ClientMessage::ListPeople);
    client(ClientMessage::SetRole { uid: "u1".into(), role: 2 });
    client(ClientMessage::UseAdminKey("key".into()));
    client(ClientMessage::SetData { plugin: "tre".into(), value: "x".into() });
    client(ClientMessage::PluginMessage { plugin: "tre".into(), target: Target::Channel, data: vec![1, 2] });
    client(ClientMessage::PluginMessage {
        plugin: "tre".into(),
        target: Target::Clients(vec![3, 4]),
        data: vec![1, 2],
    });

    let mut server = |message| line(&mut text, "server", &message);
    for reject in [
        Reject::Version { server: 6 },
        Reject::BadIdentity,
        Reject::BadName,
        Reject::WrongPassword,
        Reject::Full,
        Reject::Banned { reason: "Why".into(), left: Some(60) },
        Reject::Wait,
        Reject::Crowded,
    ] {
        server(ServerMessage::Rejected(reject));
    }
    server(ServerMessage::Welcome {
        you: 1,
        server: about.clone(),
        channels: vec![channel.clone()],
        clients: vec![info.clone()],
    });
    server(ServerMessage::Server(about));
    server(ServerMessage::Bans(vec![ban]));
    server(ServerMessage::People(vec![PersonInfo { uid: "u1".into(), name: "Ann".into(), role: 2 }]));
    server(ServerMessage::ChannelAdded(channel));
    server(ServerMessage::ChannelRemoved { channel: 1 });
    server(ServerMessage::VoiceSecret { from: 1, stream: 2, secret: vec![3, 4] });
    server(ServerMessage::ClientJoined(info.clone()));
    server(ServerMessage::ClientLeft { client: 1 });
    server(ServerMessage::ClientMoved { client: 1, channel: 2 });
    server(ServerMessage::ClientStatus { client: 1, status: info.status, silenced: true });
    server(ServerMessage::ClientRole { client: 1, role: 2 });
    server(ServerMessage::ClientData { client: 1, plugin: "tre".into(), value: "x".into() });
    server(ServerMessage::PluginMessage { from: 1, plugin: "tre".into(), data: vec![2, 3] });
    server(ServerMessage::Notice("Hello".into()));
    server(ServerMessage::Protocol { minor: 1 });

    let voice = VoicePacket { stream: 3, last: true, frame: vec![1, 2, 3], previous: Some(vec![4, 5]) }.encode();
    let relayed = RelayedVoice::wrap(513, &voice).unwrap();
    for (name, bytes) in [("sent", &voice), ("relayed", &relayed.full), ("relayed-slim", &relayed.slim)] {
        writeln!(text, "voice {name} {}", hex(bytes)).unwrap();
    }
    text
}

fn line(text: &mut String, from: &str, message: &(impl serde::Serialize + Debug)) {
    let name = format!("{message:?}");
    let name = name.split(|c: char| !c.is_alphanumeric()).next().unwrap();
    writeln!(text, "{from} {name} {}", hex(&postcard::to_stdvec(message).unwrap())).unwrap();
}

#[test]
fn what_is_sent_never_changes() {
    let now = samples();
    let (now, frozen): (Vec<_>, Vec<_>) = (now.lines().collect(), include_str!("wire_format.txt").lines().collect());
    let changed: Vec<_> = frozen.iter().filter(|line| !now.contains(line)).collect();
    assert!(changed.is_empty(), "other versions no longer understand these: {changed:#?}");
    let new: Vec<_> = now.iter().filter(|line| !frozen.contains(line)).collect();
    assert!(new.is_empty(), "add these lines to wire_format.txt: {new:#?}");
}

/// Otherwise the newest kind would be skipped, or one be missing above.
#[test]
fn there_is_a_sample_of_every_kind() {
    let samples = samples();
    let kinds = |from: &str| -> BTreeSet<u32> {
        let bytes = samples.lines().filter_map(|l| l.strip_prefix(from)?.split(' ').nth(1)).map(|l| unhex(l).unwrap());
        bytes.map(|b| postcard::take_from_bytes(&b).unwrap().0).collect()
    };
    assert_eq!(kinds("app "), (0..ClientMessage::KINDS).collect());
    assert_eq!(kinds("server "), (0..ServerMessage::KINDS).collect());
}
