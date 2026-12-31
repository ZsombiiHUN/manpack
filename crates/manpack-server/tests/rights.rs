// SPDX-License-Identifier: MPL-2.0
//! Roles, whispers and hidden channels: what works, and what people may try to get around them.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

mod common;

use common::*;
use manpack_proto::*;
use manpack_server::{Channel, Config, Person, Server};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const ADMIN: RoleId = 1;
const OFFICER: RoleId = 2;
const MEMBER: RoleId = 3;

const LOBBY: ChannelId = 1;
const OPS: ChannelId = 2;
/// Hidden from members
const STAFF: ChannelId = 3;
const VAULT: ChannelId = 4;
/// Members can only listen
const STAGE: ChannelId = 5;
const AWAY: ChannelId = 6;

struct Unit {
    server: Server,
    admin: Identity,
    officer: Identity,
}

fn unit(change: impl FnOnce(&mut Config)) -> Unit {
    let (admin, officer) = (Identity::generate(), Identity::generate());
    let channel = |name: &str| Channel { name: name.into(), ..Channel::default() };
    let server = start(|c| {
        c.admins = vec![admin.uid()];
        c.people = vec![Person { uid: officer.uid(), name: String::new(), role: "Officer".into() }];
        c.away_minutes = 10;
        c.channels = vec![
            channel("Lobby"),
            channel("Ops"),
            Channel {
                visible_to: "Officer".into(),
                channels: vec![Channel { password: "pw".into(), ..channel("Vault") }],
                ..channel("Staff")
            },
            Channel { speak_from: "Officer".into(), ..channel("Stage") },
            Channel { away: true, ..channel("Away") },
        ];
        change(c);
    });
    Unit { server, admin, officer }
}

impl Unit {
    async fn admin(&self) -> Peer {
        login_as(&self.admin, &self.server, HONEST, "Admin", "").await.unwrap().unwrap()
    }

    async fn officer(&self) -> Peer {
        login_as(&self.officer, &self.server, HONEST, "Officer", "").await.unwrap().unwrap()
    }

    async fn member(&self, name: &str) -> Peer {
        join(&self.server, ATTACKER, name).await
    }
}

fn go(channel: ChannelId) -> ClientMessage {
    ClientMessage::JoinChannel { channel, password_proof: None }
}

#[expect(clippy::needless_pass_by_value, reason = "what next() wants")]
fn moved(m: ServerMessage) -> Option<(ClientId, ChannelId)> {
    if let ServerMessage::ClientMoved { client, channel } = m { Some((client, channel)) } else { None }
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_does_more_than_their_role_allows() {
    let unit = unit(|_| {});
    let (mut admin, mut officer) = (unit.admin().await, unit.officer().await);
    let (mut ann, bob) = (unit.member("Ann").await, unit.member("Bob").await);
    let info = ann.channels[0].clone();
    let everything = [
        ClientMessage::Move { clients: vec![bob.id], channel: OPS },
        ClientMessage::Silence { client: bob.id, silenced: true },
        ClientMessage::Kick { client: bob.id, reason: String::new() },
        ClientMessage::Ban { client: bob.id, reason: String::new(), seconds: None },
        ClientMessage::ListBans,
        ClientMessage::Unban("x".into()),
        ClientMessage::EditChannel { info: ChannelInfo { name: "Mine".into(), ..info }, password: NewPassword::Keep },
        ClientMessage::RemoveChannel(OPS),
        ClientMessage::ShiftChannel { channel: OPS, up: true },
        ClientMessage::EditServer { info: ann.server.clone(), password: NewPassword::Remove },
        ClientMessage::EditRoles(ann.server.roles.clone()),
        ClientMessage::ListPeople,
        ClientMessage::SetRole { uid: bob.clients[0].uid.clone(), role: ADMIN },
    ];
    admin.all().await;
    for message in everything {
        ann.send(message).await;
        ann.notice("Your role does not allow that.").await;
    }
    let seen = admin.all().await;
    let harmless = |m: &ServerMessage| matches!(m, ServerMessage::ClientData { .. });
    assert!(seen.iter().all(harmless), "{seen:?}");

    // An officer may kick, but not upwards or sideways, and may not ban at all
    officer.send(ClientMessage::Kick { client: admin.id, reason: String::new() }).await;
    officer.notice("lower role").await;
    officer.send(ClientMessage::Silence { client: officer.id, silenced: true }).await;
    officer.notice("lower role").await;
    officer.send(ClientMessage::Move { clients: vec![admin.id], channel: OPS }).await;
    officer.notice("higher role").await;
    officer.send(ClientMessage::Ban { client: bob.id, reason: String::new(), seconds: None }).await;
    officer.notice("does not allow").await;
    officer.send(ClientMessage::Kick { client: bob.id, reason: " team\nkilling ".into() }).await;
    let reason = bob.connection.closed().await;
    assert!(reason.to_string().contains("kicked by Officer: teamkilling"), "{reason}");
    // Nobody changes their own role, so there is always an admin
    admin.send(ClientMessage::SetRole { uid: unit.admin.uid(), role: MEMBER }).await;
    admin.notice("your own role").await;
}

/// Moving others into a locked channel is what the right is for, but one cannot let oneself in with it.
#[tokio::test(flavor = "multi_thread")]
async fn the_right_to_move_is_no_key_for_oneself() {
    for may_enter in [false, true] {
        let unit = unit(|c| {
            c.roles[1].rights = vec!["move".into()];
            if may_enter {
                c.roles[1].rights.push("enter".into());
            }
        });
        let (mut officer, ann) = (unit.officer().await, unit.member("Ann").await);
        officer.send(ClientMessage::Move { clients: vec![officer.id, ann.id], channel: VAULT }).await;
        let messages = officer.all().await;
        let went: Vec<_> = messages.iter().cloned().filter_map(moved).collect();
        let refused = messages.iter().any(|m| matches!(m, ServerMessage::Notice(t) if t.contains("need the password")));
        assert!(went.contains(&(ann.id, VAULT)), "{messages:?}");
        assert_eq!((went.contains(&(officer.id, VAULT)), refused), (may_enter, !may_enter), "{messages:?}");
        // Without a password, everybody may go there anyway
        officer.send(ClientMessage::Move { clients: vec![officer.id], channel: OPS }).await;
        let own = officer.id;
        officer.next("the move", |m| moved(m).filter(|m| *m == (own, OPS))).await;
    }
}

/// Somebody who may change roles must not be able to climb with that.
#[tokio::test(flavor = "multi_thread")]
async fn roles_cannot_be_used_to_climb() {
    let unit = unit(|c| {
        c.roles[1].rights = ["server", "roles", "kick"].map(String::from).to_vec();
        let recruit = manpack_server::Role { name: "Recruit".into(), ..Default::default() };
        c.roles.push(recruit);
    });
    let (mut officer, ann) = (unit.officer().await, unit.member("Ann").await);
    let ann_uid = ann.clients.iter().find(|c| c.id == ann.id).unwrap().uid.clone();
    let roles = officer.server.roles.clone();
    let edited = |edit: &dyn Fn(&mut Vec<RoleInfo>)| {
        let mut roles = roles.clone();
        edit(&mut roles);
        ClientMessage::EditRoles(roles)
    };
    for (attempt, refusal) in [
        (edited(&|r| r[1].rights = Rights::ALL), "below your own"),
        (edited(&|r| r[0].name = "Puppet".into()), "below your own"),
        (edited(&|r| r.swap(1, 2)), "below your own"),
        (edited(&|r| r[2].rights = Rights::BAN), "rights that you do not have"),
        (edited(&|r| r.insert(2, RoleInfo { id: 0, rights: Rights::ALL, ..r[2].clone() })), "two roles"),
        (
            edited(&|r| r.insert(2, RoleInfo { id: 0, name: "Spy".into(), icon: 0, rights: Rights::ALL })),
            "rights that you do not have",
        ),
        (edited(&|r| r.swap(2, 3)), "first and the last"),
        (edited(&|r| drop(r.remove(0))), "first and the last"),
        (edited(&|r| r[2].id = 77), "Somebody else"),
        (edited(&|r| r[2].id = r[3].id), "there twice"),
        (edited(&|r| r.truncate(1)), "2 to 32"),
        (edited(&|r| r[2].name = "\u{202e}x".into()), "not allowed"),
        (ClientMessage::SetRole { uid: ann_uid.clone(), role: ADMIN }, "below your own"),
        (ClientMessage::SetRole { uid: ann_uid.clone(), role: OFFICER }, "below your own"),
        (ClientMessage::SetRole { uid: unit.admin.uid(), role: 4 }, "below your own"),
        (ClientMessage::SetRole { uid: unit.officer.uid(), role: ADMIN }, "your own role"),
        (ClientMessage::SetRole { uid: "f".repeat(64), role: MEMBER }, "Nobody"),
        (ClientMessage::SetRole { uid: ann_uid.clone(), role: 99 }, "does not exist"),
    ] {
        officer.send(attempt).await;
        officer.notice(refusal).await;
    }
    // What they do have, they may pass on
    officer.send(edited(&|r| r[2].rights = Rights::KICK)).await;
    officer.send(ClientMessage::SetRole { uid: ann_uid, role: MEMBER }).await;
    let people = officer.next("the list", |m| if let ServerMessage::People(p) = m { Some(p) } else { None }).await;
    assert!(people.iter().any(|p| p.name == "Ann" && p.role == MEMBER));
}

#[tokio::test(flavor = "multi_thread")]
async fn hidden_channels_leave_no_trace() {
    let unit = unit(|_| {});
    let mut officer = unit.officer().await;
    let mut ann = unit.member("Ann").await;
    assert!(officer.channels.iter().any(|c| c.name == "Vault"));
    assert_eq!(ann.channels.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Lobby", "Ops", "Stage", "Away"]);

    officer.send(go(STAFF)).await;
    officer.next("the move", moved).await;
    let left = |m: &ServerMessage| matches!(m, ServerMessage::ClientLeft { .. });
    assert!(ann.all().await.iter().any(left));
    // Everything the officer does in there
    officer.send(ClientMessage::SetStatus(Status { mic_muted: true, ..Status::default() })).await;
    officer.send(ClientMessage::SetData { plugin: "x".into(), value: "secret".into() }).await;
    officer.send(ClientMessage::CreateChannel { parent: STAFF, name: "Plan".into(), password: None }).await;
    officer.send(go(VAULT)).await;
    officer.all().await;
    let messages = ann.all().await;
    assert!(messages.is_empty(), "{messages:?}");
    let late = unit.member("Late").await;
    assert!(late.clients.iter().all(|c| c.name != "Officer") && late.channels.len() == 4);
    // Guessing does not help either
    for channel in [STAFF, VAULT, 99] {
        ann.send(go(channel)).await;
        ann.notice("That channel does not exist.").await;
    }
    ann.send(ClientMessage::CreateChannel { parent: STAFF, name: "Hole".into(), password: None }).await;
    ann.notice("That channel does not exist.").await;
    ann.send(ClientMessage::SetWhisper { stream: 1, clients: vec![officer.id] }).await;
    ann.send(ClientMessage::ShareSecret { stream: 1, secrets: vec![(officer.id, vec![1; 50])] }).await;
    ann.all().await;
    ann.talk(1);
    assert_eq!(officer.hears().await.len(), 0);
    let secret = |m: &ServerMessage| matches!(m, ServerMessage::VoiceSecret { .. });
    assert!(!officer.all().await.iter().any(secret));

    // Somebody who is taken in sees where they are, and forgets it when they leave
    officer.send(ClientMessage::Move { clients: vec![ann.id], channel: VAULT }).await;
    officer.all().await;
    let messages = ann.all().await;
    let names = |messages: &[ServerMessage]| -> Vec<String> {
        let name = |m: &ServerMessage| match m {
            ServerMessage::ChannelAdded(c) => Some(format!("+{}", c.name)),
            ServerMessage::ClientJoined(c) => Some(format!("+{}", c.name)),
            ServerMessage::ClientMoved { .. } => Some("moved".into()),
            ServerMessage::ClientLeft { .. } => Some("-somebody".into()),
            ServerMessage::ChannelRemoved { channel } => Some(format!("-{channel}")),
            _ => None,
        };
        messages.iter().filter_map(name).collect()
    };
    assert_eq!(names(&messages), ["+Staff", "+Vault", "+Officer", "moved"]);
    ann.send(go(LOBBY)).await;
    ann.next("the move", moved).await;
    assert_eq!(names(&ann.all().await), ["-somebody", "-4", "-3"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn whispers_reach_only_those_who_are_meant() {
    let unit = unit(|c| {
        // Nobody with the last role may whisper here
        c.roles.push(manpack_server::Role { name: "Mute".into(), ..Default::default() });
    });
    let (mut admin, mut officer) = (unit.admin().await, unit.officer().await);
    let ann = unit.member("Ann").await;
    let mut bob = unit.member("Bob").await;
    admin.send(go(OPS)).await;
    admin.next("the move", moved).await;

    officer.send(ClientMessage::SetWhisper { stream: 2, clients: vec![admin.id, officer.id, admin.id, 999] }).await;
    let secrets = vec![(admin.id, vec![1; 50]), (ann.id, vec![2; 50])];
    officer.send(ClientMessage::ShareSecret { stream: 2, secrets }).await;
    officer.all().await;
    officer.talk(2);
    let id = officer.id;
    let (a, b, c) = tokio::join!(admin.hears(), ann.hears(), officer.hears());
    assert_eq!((a, b.len(), c.len()), (vec![(id, 2)], 0, 0));
    let secret = |m| if let ServerMessage::VoiceSecret { from, stream, .. } = m { Some((from, stream)) } else { None };
    assert_eq!(admin.next("the secret", secret).await, (id, 2));
    // Another stream has other listeners
    officer.talk(3);
    assert_eq!(admin.hears().await.len(), 0);

    // Whoever does not want to hear whispers does not
    admin.send(ClientMessage::SetStatus(Status { whispers: false, ..Status::default() })).await;
    admin.all().await;
    officer.talk(2);
    assert_eq!(admin.hears().await.len(), 0);
    admin.send(ClientMessage::SetStatus(Status::default())).await;

    // Without the right
    bob.send(ClientMessage::SetWhisper { stream: 1, clients: vec![admin.id] }).await;
    bob.all().await;
    bob.talk(1);
    // Silenced for everyone, whispering or not, and coming back does not help
    admin.send(ClientMessage::Silence { client: officer.id, silenced: true }).await;
    admin.all().await;
    officer.talk(2);
    officer.talk(0);
    let (a, b) = tokio::join!(admin.hears(), ann.hears());
    assert!(a.is_empty() && b.is_empty(), "{a:?} {b:?}");
    let mut officer = unit.officer().await;
    assert!(officer.clients.iter().any(|c| c.id == officer.id && c.silenced));
    officer.talk(0);
    assert_eq!(ann.hears().await.len(), 0);
    admin.send(ClientMessage::Silence { client: officer.id, silenced: false }).await;
    officer.notice("hear you again").await;
    officer.talk(0);
    assert_eq!(ann.hears().await, [(officer.id, 0)]);

    // Not even the stream of the channel, or one that does not exist, can be aimed
    bob.send(ClientMessage::SetWhisper { stream: 0, clients: vec![admin.id] }).await;
    assert!(bob.connection.closed().await.to_string().contains("invalid message"));
}

#[tokio::test(flavor = "multi_thread")]
async fn some_channels_are_for_listening_and_some_for_being_away() {
    let unit = unit(|_| {});
    let (mut officer, mut ann, mut bob) = (unit.officer().await, unit.member("Ann").await, unit.member("Bob").await);
    for peer in [&mut officer, &mut ann, &mut bob] {
        peer.send(go(STAGE)).await;
        peer.all().await;
    }
    ann.talk(0);
    assert_eq!(bob.hears().await.len(), 0);
    officer.talk(0);
    assert_eq!(bob.hears().await, [(officer.id, 0)]);

    // Away and back again
    let away = |away| ClientMessage::SetStatus(Status { away, ..Status::default() });
    let own = ann.id;
    let moved_self = move |m| moved(m).filter(|(client, _)| *client == own);
    ann.send(away(true)).await;
    assert_eq!(ann.next("the move", moved_self).await, (ann.id, AWAY));
    bob.send(go(AWAY)).await;
    bob.all().await;
    ann.talk(0);
    assert_eq!(bob.hears().await.len(), 0);
    ann.send(away(false)).await;
    assert_eq!(ann.next("the move", moved_self).await, (ann.id, STAGE));
    // Whoever was put somewhere else meanwhile stays there
    ann.send(away(true)).await;
    ann.next("the move", moved_self).await;
    officer.send(ClientMessage::Move { clients: vec![ann.id], channel: OPS }).await;
    ann.notice("Officer moved you to Ops.").await;
    ann.send(away(false)).await;
    let messages = ann.all().await;
    assert!(!messages.iter().any(|m| moved_self(m.clone()).is_some()), "{messages:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn bans_have_an_end_and_a_reason() {
    let unit = unit(|_| {});
    let (mut admin, ann) = (unit.admin().await, Identity::generate());
    let enter = async || login_as(&ann, &unit.server, ATTACKER, "Ann", "").await.unwrap();
    let first = enter().await.unwrap();
    let id = first.id;
    let ban = |id, seconds| ClientMessage::Ban { client: id, reason: "teamkilling".into(), seconds };
    admin.send(ban(id, Some(1))).await;
    let bans = |m| if let ServerMessage::Bans(bans) = m { Some(bans) } else { None };
    let list = admin.next("the list", bans).await;
    assert_eq!((list[0].by.as_str(), list[0].reason.as_str()), ("Admin", "teamkilling"));
    assert!(matches!(enter().await, Err(Reject::Banned { reason, left: Some(0..=1) }) if reason == "teamkilling"));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let second = enter().await.unwrap();
    let id = second.id;
    // Numbers that would overflow are for good
    admin.send(ban(id, Some(u64::MAX))).await;
    admin.next("the list", bans).await;
    assert!(matches!(enter().await, Err(Reject::Banned { left: None, .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_key_works_once_and_cannot_be_guessed() {
    let server = start(|_| {});
    let key = server.admin_key().unwrap().to_owned();
    let mut bot = join(&server, ATTACKER, "bot").await;
    for n in 0..40 {
        bot.send(ClientMessage::UseAdminKey(format!("{n:032x}"))).await;
    }
    let messages = bot.all().await;
    let tried = messages.iter().filter(|m| matches!(m, ServerMessage::Notice(t) if t.starts_with("That is not")));
    assert!(tried.count() <= 11);
    let mut ann = join(&server, HONEST, "Ann").await;
    ann.send(ClientMessage::UseAdminKey(format!(" {key}\n"))).await;
    ann.notice("Your role is Admin now.").await;
    let mut eve = join(&server, HONEST, "Eve").await;
    eve.send(ClientMessage::UseAdminKey(key)).await;
    eve.notice("That is not this server's admin key.").await;
    assert_eq!(unit(|_| {}).server.admin_key(), None);
}

/// The only channel that everybody sees cannot be hidden, and then its new password must not stay either.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_change_to_a_channel_changes_nothing() {
    let unit = unit(|c| c.channels.retain(|c| ["Lobby", "Staff"].contains(&c.name.as_str())));
    let (mut admin, mut ann) = (unit.admin().await, unit.member("Ann").await);
    let lobby = admin.channels.iter().find(|c| c.name == "Lobby").unwrap().clone();
    let key = PasswordKey::new("new", unit.server.fingerprint()).unwrap().unwrap();
    let info = ChannelInfo { visible_to: OFFICER, ..lobby.clone() };
    admin.send(ClientMessage::EditChannel { info, password: NewPassword::Set(key) }).await;
    admin.notice("Newcomers need a channel").await;
    ann.all().await;
    let late = unit.member("Late").await;
    assert_eq!(late.channels, [lobby]);
}

/// The server shows an invite link again when its internet address changes.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_password_goes_into_new_invites() {
    let unit = unit(|c| c.password = "old".into());
    let password = unit.server.password();
    assert_eq!(password(), ("old".to_owned(), false));
    let mut admin = login_as(&unit.admin, &unit.server, HONEST, "Admin", "old").await.unwrap().unwrap();
    let key = PasswordKey::new("new", unit.server.fingerprint()).unwrap().unwrap();
    for (change, hidden) in [(NewPassword::Set(key), true), (NewPassword::Remove, false)] {
        admin.send(ClientMessage::EditServer { info: admin.server.clone(), password: change }).await;
        admin.all().await;
        assert_eq!(password(), (String::new(), hidden));
    }
}

/// Somebody who has a role already does not need another place in the list.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_list_of_people_still_lets_roles_change() {
    let person = |n: u32| Person { uid: format!("{n:064x}"), name: String::new(), role: "Officer".into() };
    let mut unit = unit(|c| c.people.extend((0..4998).map(person)));
    let ann = unit.member("Ann").await;
    let ann_uid = ann.clients.iter().find(|c| c.id == ann.id).unwrap().uid.clone();
    let mut admin = unit.admin().await;
    admin.send(ClientMessage::SetRole { uid: ann_uid, role: OFFICER }).await;
    admin.notice("Too many people").await;
    admin.send(ClientMessage::SetRole { uid: unit.officer.uid(), role: ADMIN }).await;
    let people = admin.next("the list", |m| if let ServerMessage::People(p) = m { Some(p) } else { None }).await;
    assert!(people.iter().any(|p| p.uid == unit.officer.uid() && p.role == ADMIN));
    drop(admin);

    // Whoever uses the admin key in vain can still use it later
    unit = self::unit(|c| {
        c.admins.clear();
        c.people.extend((0..4999).map(person));
    });
    let key = unit.server.admin_key().unwrap().to_owned();
    let mut ann = unit.member("Ann").await;
    for _ in 0..2 {
        ann.send(ClientMessage::UseAdminKey(key.clone())).await;
        ann.notice("Too many people").await;
    }
}

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        for end in ["toml", "tmp"] {
            let _ = std::fs::remove_file(self.0.with_extension(end));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_deepest_allowed_channel_survives_a_restart() {
    let file = TempFile(std::env::temp_dir().join(format!("manpack-depth-{}.toml", std::process::id())));
    let admin = Identity::generate();
    let mut channels = Vec::new();
    for level in (1..MAX_DEPTH).rev() {
        channels = vec![Channel { name: level.to_string(), channels, ..Channel::default() }];
    }
    let config =
        Config { listen: "127.0.0.1:0".parse().unwrap(), admins: vec![admin.uid()], channels, ..Config::default() };
    std::fs::write(&file.0, config.to_text()).unwrap();
    let (cert, key) = generate_certificate().unwrap();
    let server = Server::start(&Config::load(&file.0).unwrap(), cert, key).unwrap();
    let mut peer = login_as(&admin, &server, "127.0.0.1:0", "Admin", "").await.unwrap().unwrap();
    let parent = peer.channels.iter().find(|c| c.name == (MAX_DEPTH - 1).to_string()).unwrap().id;
    let edit = |parent, name: &str| ClientMessage::EditChannel {
        info: ChannelInfo { parent, name: name.into(), ..ChannelInfo::default() },
        password: NewPassword::Keep,
    };
    peer.send(edit(parent, "Last level")).await;
    let replies = peer.all().await;
    assert!(!replies.iter().any(|m| matches!(m, ServerMessage::Notice(_))), "{replies:?}");
    let last = replies
        .iter()
        .find_map(|m| match m {
            ServerMessage::ChannelAdded(c) if c.name == "Last level" => Some(c.id),
            _ => None,
        })
        .unwrap();
    peer.send(edit(last, "One too many")).await;
    peer.notice("Channels cannot be nested any deeper").await;
    server.stop().await;
    let saved = Config::load(&file.0).expect("an accepted channel edit must leave a loadable server file");
    let mut level = &saved.channels;
    for _ in 1..MAX_DEPTH {
        level = &level[0].channels;
    }
    assert_eq!(level[0].name, "Last level");
    assert_eq!(level[0].channels.len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_survive_a_restart_and_never_overwrite_somebodys_work() {
    let file = TempFile(std::env::temp_dir().join(format!("manpack-config-{}.toml", std::process::id())));
    let admin = Identity::generate();
    let config = Config { listen: "127.0.0.1:0".parse().unwrap(), admins: vec![admin.uid()], ..Config::default() };
    std::fs::write(&file.0, config.to_text()).unwrap();
    let certificate = generate_certificate().unwrap();
    let start =
        || Server::start(&Config::load(&file.0).unwrap(), certificate.0.clone(), certificate.1.clone()).unwrap();
    let server = start();
    let enter =
        async |server: &Server, password: &str| login_as(&admin, server, HONEST, "Admin", password).await.unwrap();
    let mut peer = enter(&server, "").await.unwrap();
    let key = PasswordKey::new("new", server.fingerprint()).unwrap().unwrap();
    let info = ServerInfo { name: "Our unit".into(), welcome: "Hi\nthere".into(), ..peer.server.clone() };
    peer.send(ClientMessage::EditServer { info, password: NewPassword::Set(key) }).await;
    let mut roles = peer.server.roles.clone();
    roles.insert(2, RoleInfo { id: 0, name: "Medic".into(), icon: 9, rights: Rights::PRIORITY });
    peer.send(ClientMessage::EditRoles(roles)).await;
    let channel = |name: &str, parent| ChannelInfo { name: name.into(), parent, ..ChannelInfo::default() };
    let edit = |info, password| ClientMessage::EditChannel { info, password };
    peer.send(edit(ChannelInfo { visible_to: 4, ..channel("Medics", 2) }, NewPassword::Set(key))).await;
    peer.send(edit(ChannelInfo { id: 1, topic: "Start here".into(), ..channel("Hall", 0) }, NewPassword::Keep)).await;
    for _ in 0..2 {
        peer.send(ClientMessage::ShiftChannel { channel: 7, up: true }).await;
    }
    peer.send(ClientMessage::RemoveChannel(3)).await;
    let messages = peer.all().await;
    assert!(!messages.iter().any(|m| matches!(m, ServerMessage::Notice(_))), "{messages:?}");
    server.stop().await;

    let server = start();
    assert!(matches!(enter(&server, "").await, Err(Reject::WrongPassword)));
    let mut peer = enter(&server, "new").await.unwrap();
    assert_eq!((peer.server.name.as_str(), peer.server.welcome.as_str()), ("Our unit", "Hi\nthere"));
    assert_eq!(peer.server.roles[2].name, "Medic");
    let names: Vec<_> = peer.channels.iter().map(|c| (c.name.as_str(), c.parent, c.has_password)).collect();
    assert_eq!(names, [("Hall", 0, false), ("Away", 0, false), ("Arma", 0, false), ("Medics", 3, true)]);
    assert_eq!(peer.channels[3].visible_to, peer.server.roles[2].id);
    assert_eq!(peer.server.rank(peer.clients[0].role), 0);

    // Somebody edits the file while the server runs
    let by_hand = std::fs::read_to_string(&file.0).unwrap() + "\n# my notes\n";
    std::fs::write(&file.0, &by_hand).unwrap();
    peer.send(ClientMessage::ShiftChannel { channel: 1, up: false }).await;
    peer.notice("it is not saved").await;
    assert_eq!(std::fs::read_to_string(&file.0).unwrap(), by_hand);
    // The place where everybody starts cannot go
    for n in 1..=3 {
        peer.send(ClientMessage::RemoveChannel(n)).await;
    }
    peer.notice("Newcomers need a channel").await;
    server.stop().await;
}

/// Every channel, and who is where with which role
type Picture = (BTreeMap<ChannelId, ChannelInfo>, BTreeSet<(String, ChannelId, RoleId)>);

/// What somebody knows, put together from the messages alone
#[derive(Default)]
struct Mirror {
    channels: BTreeMap<ChannelId, ChannelInfo>,
    clients: BTreeMap<ClientId, ClientInfo>,
}

impl Mirror {
    fn new(peer: &Peer) -> Self {
        Self {
            channels: peer.channels.iter().map(|c| (c.id, c.clone())).collect(),
            clients: peer.clients.iter().map(|c| (c.id, c.clone())).collect(),
        }
    }

    fn apply(&mut self, message: ServerMessage) {
        match message {
            ServerMessage::ChannelAdded(info) => drop(self.channels.insert(info.id, info)),
            ServerMessage::ChannelRemoved { channel } => {
                assert!(self.channels.remove(&channel).is_some(), "a channel that nobody knew went away");
                assert!(self.clients.values().all(|c| c.channel != channel), "with people in it");
            }
            ServerMessage::ClientJoined(info) => {
                assert!(self.channels.contains_key(&info.channel), "somebody came into a channel that nobody knows");
                assert!(self.clients.insert(info.id, info).is_none(), "somebody came twice");
            }
            ServerMessage::ClientLeft { client } => {
                assert!(self.clients.remove(&client).is_some(), "somebody left who was not there");
            }
            ServerMessage::ClientMoved { client, channel } => {
                assert!(self.channels.contains_key(&channel), "a move to nowhere");
                self.clients.get_mut(&client).expect("a move of nobody").channel = channel;
            }
            ServerMessage::ClientRole { client, role } => {
                if let Some(c) = self.clients.get_mut(&client) {
                    c.role = role;
                }
            }
            _ => {}
        }
    }

    /// Without what is not about places and roles
    fn picture(&self) -> Picture {
        (self.channels.clone(), self.clients.values().map(|c| (c.name.clone(), c.channel, c.role)).collect())
    }
}

/// Many random changes to channels, roles and places. Whoever followed the messages must then know exactly what they
/// would be told if they came in anew.
#[tokio::test(flavor = "multi_thread")]
async fn what_people_see_stays_true_whatever_happens() {
    let start = Instant::now();
    let mut dice = 0x5EEDu64;
    let mut roll = move |below: usize| {
        dice ^= dice << 13;
        dice ^= dice >> 7;
        dice ^= dice << 17;
        usize::try_from(dice >> 16).unwrap() % below
    };
    let mut rounds = 0;
    while start.elapsed() < Duration::from_secs(8) {
        rounds += 1;
        let unit = unit(|c| {
            c.max_per_address = 0;
            // Nobody here knows the password, so a ready key does. Making one takes 64 MB, in every round.
            let vault = &mut c.channels[2].channels[0];
            (vault.password, vault.password_key) = (String::new(), "ab".repeat(32));
        });
        let identities: Vec<_> = (0..4).map(|_| Identity::generate()).collect();
        let mut admin = unit.admin().await;
        let mut peers = Vec::new();
        for (n, identity) in identities.iter().enumerate() {
            let peer = login_as(identity, &unit.server, HONEST, &format!("p{n}"), "").await.unwrap().unwrap();
            peers.push((Mirror::new(&peer), peer));
        }
        let mut view = Mirror::new(&admin);
        for _ in 0..25 {
            admin.all().await.into_iter().for_each(|m| view.apply(m));
            let channels: Vec<_> = view.channels.keys().copied().collect();
            let channel = channels[roll(channels.len())];
            let who = roll(peers.len());
            let role = [0, ADMIN, OFFICER, MEMBER][roll(4)];
            let message = match roll(10) {
                0..=3 => ClientMessage::Move { clients: vec![peers[who].1.id, admin.id], channel },
                4 => ClientMessage::SetRole { uid: identities[who].uid(), role: role.max(ADMIN) },
                5 | 6 => {
                    let info = ChannelInfo { visible_to: role, ..view.channels[&channel].clone() };
                    ClientMessage::EditChannel { info, password: NewPassword::Keep }
                }
                7 => {
                    let info =
                        ChannelInfo { parent: channels[roll(channels.len())], ..view.channels[&channel].clone() };
                    ClientMessage::EditChannel { info, password: NewPassword::Keep }
                }
                8 => ClientMessage::RemoveChannel(channel),
                _ => {
                    let name = format!("new {}", roll(1000));
                    let info = ChannelInfo { parent: channel, visible_to: role, name, ..ChannelInfo::default() };
                    ClientMessage::EditChannel { info, password: NewPassword::Keep }
                }
            };
            admin.send(message).await;
            // The others go where they like as well
            let peer = &mut peers[who].1;
            match roll(9) {
                0..3 => peer.send(go(channel)).await,
                3..5 => {
                    let den = ClientMessage::CreateChannel { parent: channel, name: "Den".into(), password: None };
                    peer.send(den).await;
                }
                _ => {}
            }
        }
        admin.all().await;
        // What somebody still has under way would otherwise happen between two looks at the server
        for (mirror, peer) in &mut peers {
            peer.all().await.into_iter().for_each(|m| mirror.apply(m));
        }
        // Nobody may leave while the others are compared
        let mut here = Vec::new();
        for (n, (mut mirror, mut peer)) in peers.into_iter().enumerate() {
            peer.all().await.into_iter().for_each(|m| mirror.apply(m));
            // To the start, where one ends up when coming in anew
            let first = mirror.channels.values().filter(|c| c.parent == 0 && c.visible_to == 0 && !c.temporary);
            let first = first.min_by_key(|c| c.position).unwrap().id;
            peer.send(go(first)).await;
            peer.all().await.into_iter().for_each(|m| mirror.apply(m));
            let anew = login_as(&identities[n], &unit.server, HONEST, &format!("p{n}"), "").await.unwrap().unwrap();
            assert_eq!(mirror.picture(), Mirror::new(&anew).picture());
            here.push(anew);
        }
    }
    println!("{rounds} rounds");
}
