// SPDX-License-Identifier: MPL-2.0
//! Real server, real connections, real codec; only the audio devices are simulated.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_core::hotkey::Binding;
use manpack_core::proto::{ChannelInfo, ClientId, FRAME, Invite, Rights, ServerInfo, generate_certificate};
use manpack_core::settings::{Cues, MicMode, Profile, Settings};
use manpack_core::whisper::{Whisper, WhisperTarget};
use manpack_core::{Connection, Manpack, PasswordChange};
use manpack_server::{Channel, Config, Person, Server};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static NEXT: AtomicU32 = AtomicU32::new(0);

struct TempFolder(PathBuf);

impl TempFolder {
    fn new() -> Self {
        let n = NEXT.fetch_add(1, Relaxed);
        let path = std::env::temp_dir().join(format!("manpack-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct TestServer {
    runtime: tokio::runtime::Runtime,
    server: Option<Server>,
    address: SocketAddr,
}

fn config() -> Config {
    Config { listen: "127.0.0.1:0".parse().unwrap(), ..Config::default() }
}

impl TestServer {
    fn start(config: &Config, certificate: (Vec<u8>, Vec<u8>)) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let server = runtime.block_on(async { Server::start(config, certificate.0, certificate.1) }).unwrap();
        Self { address: server.address(), server: Some(server), runtime }
    }

    fn new() -> Self {
        Self::start(&config(), generate_certificate().unwrap())
    }

    fn stop(mut self) {
        self.runtime.block_on(self.server.take().unwrap().stop());
    }
}

/// A client whose microphone hears a 440 Hz tone while `tone` is set.
struct Peer {
    manpack: Manpack,
    tone: Arc<AtomicBool>,
    /// When the tone last started, and every rendered block with its time: left, right
    heard: Arc<Mutex<Vec<(Instant, f32, f32)>>>,
    stats: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    folder: TempFolder,
}

impl Peer {
    fn new(name: &str) -> Self {
        let folder = TempFolder::new();
        let profile = Profile::open(&folder.0).unwrap();
        let settings = Settings {
            name: name.into(),
            mic_mode: MicMode::AlwaysOn,
            echo_cancellation: false,
            noise_suppression: false,
            auto_gain: false,
            // They would count as something heard
            cues: Cues { own: false, people: false, ..Cues::default() },
            ..Settings::default()
        };
        profile.save_settings(&settings).unwrap();
        let (manpack, mut engine) = Manpack::without_devices(profile).unwrap();
        let (tone, stop) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let heard = Arc::new(Mutex::new(Vec::new()));
        let stats = Arc::new(Mutex::new(String::new()));
        let thread = std::thread::spawn({
            let (tone, stop, heard, stats) = (tone.clone(), stop.clone(), heard.clone(), stats.clone());
            move || {
                let start = Instant::now();
                let mut sample = 0u32;
                for tick in 0.. {
                    if stop.load(Relaxed) {
                        break;
                    }
                    let on = f32::from(u8::from(tone.load(Relaxed)));
                    let mut block: [f32; FRAME] = std::array::from_fn(|i| {
                        let t = (sample + i as u32) as f32 / 48_000.0;
                        on * 0.3 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
                    });
                    sample = (sample + FRAME as u32) % 48_000;
                    engine.capture(&mut block);
                    let now = start.elapsed().as_secs_f64() * 1000.0;
                    engine.receive(now);
                    let out = engine.render(now, 2, 3);
                    let side =
                        |s: usize| (out.iter().skip(s).step_by(2).map(|x| x * x).sum::<f32>() / FRAME as f32).sqrt();
                    heard.lock().unwrap().push((Instant::now(), side(0), side(1)));
                    *stats.lock().unwrap() = format!("{:?}", engine.stats());
                    let due = start + Duration::from_millis(10 * (tick + 1));
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                }
            }
        });
        Self { manpack, tone, heard, stats, stop, thread: Some(thread), folder }
    }

    fn connect(&self, address: SocketAddr) {
        self.manpack.connect(&address.to_string(), "");
        self.wait_online();
    }

    fn connection(&self) -> Connection {
        self.manpack.shared.with_model(|m| m.connection.clone())
    }

    fn wait_online(&self) {
        wait(&format!("being online ({:?})", self.connection()), || self.connection() == Connection::Online);
    }

    fn id(&self) -> ClientId {
        self.manpack.shared.with_model(|m| m.own_id)
    }

    fn channel(&self) -> String {
        self.manpack.shared.with_model(|m| m.own_channel().map_or_default(|c| c.name.clone()))
    }

    fn sees(&self) -> usize {
        self.manpack.shared.with_model(|m| m.clients.len())
    }

    /// Level of the left and right channel over the next `ms`
    fn listen(&self, ms: u64) -> (f32, f32) {
        self.heard.lock().unwrap().clear();
        std::thread::sleep(Duration::from_millis(ms));
        let heard = self.heard.lock().unwrap();
        let mean = |pick: fn(&(Instant, f32, f32)) -> f32| heard.iter().map(pick).sum::<f32>() / heard.len() as f32;
        (mean(|h| h.1), mean(|h| h.2))
    }

    fn log(&self) -> String {
        self.manpack.shared.log_lines().join("\n")
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.manpack.disconnect();
        self.stop.store(true, Relaxed);
        let _ = self.thread.take().unwrap().join();
        let _ = &self.folder;
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

const TONE: f32 = 0.3 * std::f32::consts::FRAC_1_SQRT_2;

fn is_tone(level: f32) -> bool {
    (TONE * 0.8..TONE * 1.2).contains(&level)
}

#[test]
fn talking_channels_volume_and_deafening() {
    let config = Config {
        channels: vec![
            Channel { name: "A".into(), ..Channel::default() },
            Channel { name: "B".into(), password: "secret".into(), bitrate: 24_000, ..Channel::default() },
        ],
        ..config()
    };
    let server = TestServer::start(&config, generate_certificate().unwrap());
    let (a, b) = (Peer::new("Ann"), Peer::new("Ann"));
    a.connect(server.address);
    b.connect(server.address);
    wait("both to see each other", || a.sees() == 2 && b.sees() == 2);
    let b_id = b.manpack.shared.with_model(|m| m.own_id);
    let (name, uid) =
        a.manpack.shared.with_model(|m| (m.clients[&b_id].info.name.clone(), m.clients[&b_id].info.uid.clone()));
    assert_eq!((name.as_str(), uid), ("Ann (2)", b.manpack.uid()));

    a.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(400));
    let (left, right) = b.listen(500);
    assert!(is_tone(left) && is_tone(right), "{left} {right}");
    assert!(a.listen(200).0 < 0.001, "one must not hear oneself");

    // Per-user volume
    b.manpack.shared.change_settings(|s| {
        s.volumes.insert(a.manpack.uid(), -20.0);
    });
    let quiet = b.listen(300).0;
    assert!((TONE * 0.07..TONE * 0.13).contains(&quiet), "{quiet}");
    b.manpack.shared.change_settings(|s| s.volumes.clear());

    // Deafened: silence, and others can see it
    b.manpack.set_deafened(true);
    wait("the deafened mark", || a.manpack.shared.with_model(|m| m.clients[&b_id].info.status.deafened));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(b.listen(200).0, 0.0);
    b.manpack.set_deafened(false);
    std::thread::sleep(Duration::from_millis(300));
    assert!(is_tone(b.listen(200).0));

    // Another channel, behind a password
    b.manpack.join_channel(2, "wrong");
    wait("the refusal", || b.log().contains("Wrong channel password"));
    b.manpack.join_channel(2, "secret");
    wait("the move", || a.manpack.shared.with_model(|m| m.clients[&b_id].info.channel == 2));
    std::thread::sleep(Duration::from_millis(200));
    assert!(b.listen(200).0 < 0.001);
    a.manpack.join_channel(2, "secret");
    std::thread::sleep(Duration::from_millis(400));
    assert!(is_tone(b.listen(300).0));

    // Microphone mute, and the talking mark
    let a_id = a.manpack.shared.with_model(|m| m.own_id);
    let talking = |p: &Peer| p.manpack.shared.with_model(|m| m.clients[&a_id].talking);
    assert!(talking(&a) && talking(&b));
    a.manpack.set_mic_muted(true);
    wait("silence", || !talking(&a) && !talking(&b));
}

#[test]
fn delay_through_the_whole_chain_is_small() {
    let server = TestServer::new();
    let (a, b) = (Peer::new("a"), Peer::new("b"));
    a.connect(server.address);
    b.connect(server.address);
    wait("both to see each other", || a.sees() == 2 && b.sees() == 2);
    std::thread::sleep(Duration::from_millis(500));
    let (mut delays, mut gaps) = (Vec::new(), Vec::new());
    for _ in 0..8 {
        b.heard.lock().unwrap().clear();
        let start = Instant::now();
        a.tone.store(true, Relaxed);
        std::thread::sleep(Duration::from_millis(250));
        a.tone.store(false, Relaxed);
        let heard = b.heard.lock().unwrap().clone();
        let first = heard.iter().find(|h| h.1 > TONE / 2.0).expect("a tone").0;
        gaps.extend(heard.windows(2).map(|w| (w[1].0 - w[0].0).as_secs_f64() * 1000.0));
        delays.push((first - start).as_secs_f64() * 1000.0);
        std::thread::sleep(Duration::from_millis(250));
    }
    delays.sort_by(f64::total_cmp);
    println!("microphone block to speaker block, without devices: {delays:.0?} ms");
    // How well this computer keeps time: the delay grows with it, on purpose
    gaps.sort_by(f64::total_cmp);
    let at = |share: usize| gaps[(gaps.len() - 1) * share / 100];
    println!("between two blocks, 10 ms if in time: half {:.1}, 95 % {:.1}, longest {:.1} ms", at(50), at(95), at(100));
    println!("client, delay in ms, counts: {}", b.stats.lock().unwrap());
    // GitHub's Macs wake a thread up to 80 ms late. Then this would test them and not Manpack.
    if cfg!(target_os = "macos") && at(95) > 15.0 {
        println!("this Mac keeps time too badly to judge the delay");
        return;
    }
    assert!(delays[4] < 60.0, "{delays:?}");
}

#[test]
fn passwords_identity_and_certificates() {
    let certificate = generate_certificate().unwrap();
    let server = TestServer::start(&Config { password: "pw".into(), max_clients: 2, ..config() }, certificate.clone());
    let a = Peer::new("a");
    let address = server.address.to_string();
    let failed = |p: &Peer| matches!(p.connection(), Connection::Failed(_));
    for wrong in ["", "PW"] {
        a.manpack.connect(&address, wrong);
        wait("the refusal", || failed(&a));
        assert_eq!(a.connection(), Connection::Failed("wrong server password".into()));
    }
    a.manpack.connect(&address, "pw");
    a.wait_online();

    // The same key from elsewhere takes over, and the first one must not fight back
    let twin = Peer::new("twin");
    twin.manpack.disconnect();
    std::fs::copy(a.folder.0.join("identity.key"), twin.folder.0.join("identity.key")).unwrap();
    let twin_profile = Profile::open(&twin.folder.0).unwrap();
    let (second, _engine) = Manpack::without_devices(twin_profile).unwrap();
    assert_eq!(second.uid(), a.manpack.uid());
    second.connect(&address, "pw");
    wait("being replaced", || failed(&a));
    assert!(format!("{:?}", a.connection()).contains("connected from elsewhere"));
    wait("the second login", || second.shared.with_model(|m| m.clients.len()) == 1);

    // Full
    let (b, c) = (Peer::new("b"), Peer::new("c"));
    b.manpack.connect(&address, "pw");
    b.wait_online();
    c.manpack.connect(&address, "pw");
    wait("the refusal", || failed(&c));
    assert_eq!(c.connection(), Connection::Failed("the server is full".into()));

    // The same address with another certificate
    second.disconnect();
    b.manpack.disconnect();
    let port = server.address;
    server.stop();
    let server = TestServer::start(&Config { listen: port, ..config() }, generate_certificate().unwrap());
    b.manpack.connect(&address, "");
    wait("the warning", || matches!(b.connection(), Connection::Untrusted { .. }));
    let Connection::Untrusted { address: known, remembered, fingerprint } = b.connection() else { unreachable!() };
    assert_ne!(remembered, fingerprint);
    assert_eq!(fingerprint, server.server.as_ref().unwrap().fingerprint());
    b.manpack.trust(&known, &fingerprint);
    b.manpack.connect(&address, "");
    b.wait_online();
}

#[test]
fn an_invite_makes_the_first_visit_safe() {
    let server = TestServer::start(&config(), generate_certificate().unwrap());
    let address = server.address.to_string();
    let real = server.server.as_ref().unwrap().fingerprint().to_owned();
    let invite = |fingerprint: &str| Invite {
        address: address.clone(),
        password: String::new(),
        fingerprint: fingerprint.to_owned(),
    };
    let (a, b) = (Peer::new("a"), Peer::new("b"));
    a.manpack.expect(&invite(&real));
    a.manpack.connect(&address, "");
    a.wait_online();
    // Somebody else answers than the one who sent the invite
    let other = "0".repeat(64);
    b.manpack.expect(&invite(&other));
    b.manpack.connect(&address, "");
    wait("the warning", || matches!(b.connection(), Connection::Untrusted { .. }));
    let expected = Connection::Untrusted { address: address.clone(), remembered: other, fingerprint: real.clone() };
    assert_eq!(b.connection(), expected);
    // Here the server's address is 127.0.0.1, which would lead others to their own PC
    assert_eq!(a.manpack.invite(), None);
    for (address, own) in [("LOCALHOST", true), ("[::1]:5", true), ("127.0.0.1", true), ("192.168.1.2", false)] {
        assert_eq!(manpack_core::is_this_pc(address), own, "{address}");
    }
    // An invite does not replace what we know
    a.manpack.expect(&invite(&"1".repeat(64)));
    a.manpack.disconnect();
    a.manpack.connect(&address, "");
    a.wait_online();
}

#[test]
fn reconnects_after_a_server_restart() {
    let certificate = generate_certificate().unwrap();
    let server = TestServer::start(&config(), certificate.clone());
    let (a, b) = (Peer::new("a"), Peer::new("b"));
    a.connect(server.address);
    b.connect(server.address);
    let address = server.address;
    server.stop();
    wait("noticing it", || matches!(a.connection(), Connection::Connecting { lost: Some(_), .. }));
    assert_eq!(a.sees(), 0);
    std::thread::sleep(Duration::from_millis(500));
    let _server = TestServer::start(&Config { listen: address, ..config() }, certificate);
    a.wait_online();
    b.wait_online();
    wait("both to be back", || a.sees() == 2 && b.sees() == 2);
    a.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(500));
    assert!(is_tone(b.listen(300).0));
}

#[test]
fn switching_servers_cancels_pending_reconnects() {
    let first = TestServer::new();
    let second = TestServer::start(&Config { name: "Second".into(), ..config() }, generate_certificate().unwrap());
    let peer = Peer::new("Switcher");
    peer.connect(first.address);
    first.stop();
    wait("a pending reconnect", || matches!(peer.connection(), Connection::Connecting { lost: Some(_), .. }));
    peer.connect(second.address);
    // Allow time for the previous session's one-second retry to fire.
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(peer.connection(), Connection::Online);
    assert!(peer.manpack.shared.with_model(|m| m.server.name == "Second"));
    for _ in 0..2 {
        peer.manpack.disconnect();
        assert_eq!(peer.connection(), Connection::Offline);
        assert_eq!((peer.id(), peer.sees()), (0, 0));
        assert!(peer.manpack.shared.with_model(|m| m.channels.is_empty()));
    }
}

#[test]
fn cancelling_a_dial_repeatedly_leaves_the_client_offline() {
    let peer = Peer::new("Switcher");
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap().to_string();
    for _ in 0..32 {
        peer.manpack.connect(&address, "");
        std::thread::yield_now();
        peer.manpack.disconnect();
        assert_eq!(peer.connection(), Connection::Offline);
        assert_eq!(peer.sees(), 0);
    }
}

/// Not in the first channel, where the server puts everybody who arrives.
#[test]
fn a_lost_connection_leads_back_to_the_same_channel() {
    let certificate = generate_certificate().unwrap();
    let channels = vec![
        Channel { name: "Lobby".into(), ..Channel::default() },
        Channel { name: "Arma".into(), ..Channel::default() },
        Channel { name: "Command".into(), password: "secret".into(), ..Channel::default() },
    ];
    let server = TestServer::start(&Config { channels: channels.clone(), ..config() }, certificate.clone());
    let (a, b, c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    for p in [&a, &b, &c] {
        p.connect(server.address);
    }
    a.manpack.join_channel(2, "");
    b.manpack.join_channel(2, "");
    c.manpack.join_channel(3, "secret");
    wait("the moves", || a.channel() == "Arma" && b.channel() == "Arma" && c.channel() == "Command");
    let address = server.address;
    server.stop();
    wait("noticing it", || [&a, &b, &c].iter().all(|p| p.connection() != Connection::Online));
    std::thread::sleep(Duration::from_millis(500));
    let _server = TestServer::start(&Config { listen: address, channels, ..config() }, certificate);
    for p in [&a, &b, &c] {
        p.wait_online();
    }
    wait("the old channels", || a.channel() == "Arma" && b.channel() == "Arma" && c.channel() == "Command");
    a.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(500));
    assert!(is_tone(b.listen(300).0));
    // Whoever connects by hand starts where the server puts them
    a.connect(address);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(a.channel(), "Lobby");
}

/// The server gives its channels new numbers when it starts, and one name may be there twice in different places.
#[test]
fn the_way_back_is_found_when_the_channels_got_other_numbers() {
    let certificate = generate_certificate().unwrap();
    let channel = |name: &str, channels| Channel { name: name.into(), channels, ..Channel::default() };
    let room = |password: &str| Channel { password: password.into(), ..channel("Room", vec![]) };
    let (alpha, bravo) = (channel("Alpha", vec![room("")]), channel("Bravo", vec![room("secret")]));
    let new = channel("New", vec![]);
    let before = vec![channel("Lobby", vec![]), alpha.clone(), bravo.clone()];
    // Lobby 1, Alpha 2 with 3, Bravo 4 with 5
    let mut server = TestServer::start(&Config { channels: before, ..config() }, certificate.clone());
    let address = server.address;
    let a = Peer::new("a");
    a.connect(address);
    a.manpack.join_channel(5, "secret");
    let place = || {
        a.manpack.shared.with_model(|m| {
            let own = m.own_channel()?;
            let parent = m.channels.iter().find(|c| c.id == own.parent).map(|c| c.name.clone());
            Some((parent.unwrap_or_default(), own.name.clone()))
        })
    };
    let bravos = Some(("Bravo".to_owned(), "Room".to_owned()));
    wait("the move", || place() == bravos);
    let lobby = channel("Lobby", vec![]);
    for after in [
        vec![lobby.clone(), new.clone(), alpha.clone(), bravo.clone()],
        // The password must be known once more
        vec![lobby.clone(), bravo.clone(), new.clone(), alpha.clone()],
    ] {
        server.stop();
        wait("noticing it", || a.connection() != Connection::Online);
        std::thread::sleep(Duration::from_millis(500));
        server = TestServer::start(&Config { listen: address, channels: after, ..config() }, certificate.clone());
        a.wait_online();
        wait(&format!("the old channel, not {:?}", place()), || place() == bravos);
    }
}

/// An admin gives the channel another name before the connection is lost.
#[test]
fn the_way_back_is_found_under_a_new_name() {
    let certificate = generate_certificate().unwrap();
    let server = TestServer::start(&config(), certificate.clone());
    let key = server.server.as_ref().unwrap().admin_key().unwrap().to_owned();
    let (address, a) = (server.address, Peer::new("a"));
    a.connect(address);
    a.manpack.use_admin_key(&key);
    wait("the role", || a.manpack.shared.with_model(|m| m.may(Rights::SERVER)));
    a.manpack.join_channel(2, "");
    wait("the move", || a.channel() == "Arma");
    let info = a.manpack.shared.with_model(|m| m.own_channel().unwrap().clone());
    a.manpack.edit_channel(ChannelInfo { name: "Operation".into(), ..info }, PasswordChange::Keep);
    wait("the name", || a.channel() == "Operation");
    server.stop();
    wait("noticing it", || a.connection() != Connection::Online);
    std::thread::sleep(Duration::from_millis(500));
    let mut channels = config().channels;
    channels[1].name = "Operation".into();
    let _server = TestServer::start(&Config { listen: address, channels, ..config() }, certificate);
    a.wait_online();
    wait("the old channel", || a.channel() == "Operation");
}

/// A plugin may name people who do not exist, and any number of them.
#[test]
fn long_lists_from_plugins_do_not_end_the_connection() {
    let server = TestServer::new();
    let (a, b) = (Peer::new("a"), Peer::new("b"));
    a.connect(server.address);
    b.connect(server.address);
    let (id, everybody) = (a.id(), (1..=ClientId::MAX).collect::<Vec<_>>());
    wait("each other", || a.manpack.shared.with_model(|m| m.clients.len() == 2));
    a.manpack.shared.set_muted("one", &everybody, true);
    a.manpack.shared.set_muted("one", &everybody, false);
    assert!(a.manpack.shared.send_plugin_message("one".into(), Some(everybody), vec![1; 8 * 1024]));
    assert!(a.manpack.shared.publish("one", "still here".into()));
    wait("the data", || b.manpack.shared.with_model(|m| m.clients.get(&id).is_some_and(|c| !c.info.data.is_empty())));
    assert_eq!((a.connection(), a.id()), (Connection::Online, id), "{}", a.log());
}

/// The server allows eight. One more must not cost the connection.
#[test]
fn many_plugins_with_data_do_not_end_the_connection() {
    let server = TestServer::new();
    let (a, b) = (Peer::new("a"), Peer::new("b"));
    let publish = |n: usize| a.manpack.shared.publish(&format!("plugin{n}"), "x".into());
    let accepted = (0..9).filter(|n| publish(*n)).count();
    a.connect(server.address);
    b.connect(server.address);
    let id = a.id();
    wait("the data", || b.manpack.shared.with_model(|m| m.clients.get(&id).is_some_and(|c| c.info.data.len() == 8)));
    assert_eq!((accepted, publish(9), publish(0)), (8, false, true));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!((a.connection(), a.id()), (Connection::Online, id), "{}", a.log());
}

/// The client forgets a mute when somebody goes out of sight, so the server has to as well.
#[test]
fn a_mute_does_not_outlast_a_visit_to_a_hidden_channel() {
    let (officer, b) = (Peer::new("officer"), Peer::new("b"));
    let hidden = Channel { name: "Hidden".into(), visible_to: "Officer".into(), ..Channel::default() };
    let config = Config {
        people: vec![Person { uid: officer.manpack.uid(), name: String::new(), role: "Officer".into() }],
        channels: vec![Channel { name: "Lobby".into(), ..Channel::default() }, hidden],
        ..config()
    };
    let server = TestServer::start(&config, generate_certificate().unwrap());
    officer.connect(server.address);
    b.connect(server.address);
    wait("both to see each other", || officer.sees() == 2 && b.sees() == 2);
    b.manpack.shared.set_muted("mod", &[officer.id()], true);
    officer.manpack.join_channel(2, "");
    wait("the officer to be out of sight", || b.sees() == 1);
    officer.manpack.join_channel(1, "");
    wait("the officer to be back", || b.sees() == 2);
    officer.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(500));
    assert!(is_tone(b.listen(300).0));
}

/// Forwards UDP between one client and the server, losing and delaying packets.
fn bad_network(server: SocketAddr, loss: f64, jitter_ms: f64, stop: Arc<AtomicBool>) -> SocketAddr {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let front = runtime.block_on(tokio::net::UdpSocket::bind("127.0.0.1:0")).unwrap();
    let address = front.local_addr().unwrap();
    std::thread::spawn(move || {
        runtime.block_on(async move {
            let (front, back) = (Arc::new(front), Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap()));
            back.connect(server).await.unwrap();
            let client: Arc<Mutex<Option<SocketAddr>>> = Arc::default();
            let seed = Arc::new(Mutex::new(0x1234_5678_9ABC_DEFFu64));
            let random = move || {
                let mut s = seed.lock().unwrap();
                *s ^= *s << 13;
                *s ^= *s >> 7;
                *s ^= *s << 17;
                (*s >> 11) as f64 / (1u64 << 53) as f64
            };
            let up = {
                let (front, back, client, random) = (front.clone(), back.clone(), client.clone(), random.clone());
                async move {
                    let mut buffer = [0; 2048];
                    loop {
                        let Ok((n, from)) = front.recv_from(&mut buffer).await else { continue };
                        *client.lock().unwrap() = Some(from);
                        if random() >= loss {
                            let (data, back, wait) = (buffer[..n].to_vec(), back.clone(), random() * jitter_ms);
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_secs_f64(wait / 1000.0)).await;
                                let _ = back.send(&data).await;
                            });
                        }
                    }
                }
            };
            let down = async move {
                let mut buffer = [0; 2048];
                loop {
                    let Ok(n) = back.recv(&mut buffer).await else { continue };
                    let to = *client.lock().unwrap();
                    if let Some(to) = to
                        && random() >= loss
                    {
                        let (data, front, wait) = (buffer[..n].to_vec(), front.clone(), random() * jitter_ms);
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs_f64(wait / 1000.0)).await;
                            let _ = front.send_to(&data, to).await;
                        });
                    }
                }
            };
            let stopped = async {
                while !stop.load(Relaxed) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };
            tokio::select! { () = up => {}, () = down => {}, () = stopped => {} }
        });
    });
    address
}

/// `to_listener`: on the way from the server instead of the way to it.
fn loss_and_jitter(to_listener: bool) {
    let server = TestServer::new();
    let (a, b) = (Peer::new("a"), Peer::new("b"));
    let stop = Arc::new(AtomicBool::new(false));
    // Loses 5 % and delays by up to 30 ms
    let bad = bad_network(server.address, 0.05, 30.0, stop.clone());
    a.connect(if to_listener { server.address } else { bad });
    b.connect(if to_listener { bad } else { server.address });
    wait("both to see each other", || a.sees() == 2 && b.sees() == 2);
    a.tone.store(true, Relaxed);
    // Time for the server to notice the loss
    std::thread::sleep(Duration::from_secs(2));
    b.heard.lock().unwrap().clear();
    std::thread::sleep(Duration::from_secs(8));
    let heard = b.heard.lock().unwrap();
    let good = heard.iter().filter(|h| (TONE * 0.7..TONE * 1.4).contains(&h.1)).count();
    let share = good as f64 / heard.len() as f64;
    println!("{:.1} % of {} blocks at the right level", share * 100.0, heard.len());
    println!("client, delay in ms, counts: {}", b.stats.lock().unwrap());

    assert!(share > 0.95, "{share}");
    stop.store(true, Relaxed);
}

#[test]
fn loss_and_jitter_at_the_talker() {
    loss_and_jitter(false);
}

#[test]
fn loss_and_jitter_at_the_listener() {
    loss_and_jitter(true);
}

#[test]
fn plugin_written_in_c() {
    let build = TempFolder::new();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let target = env!("MANPACK_TARGET");
    let library = |name: &str| format!("{name}.{}", std::env::consts::DLL_EXTENSION);
    let compile = |source: PathBuf, name: &str| {
        let mut command =
            cc::Build::new().target(target).host(target).opt_level(1).cargo_metadata(false).get_compiler().to_command();
        command.current_dir(&build.0).arg(source).arg("-I").arg(root.join("../manpack-plugin-api/include"));
        if cfg!(windows) {
            command.args(["/LD", "/W4", "/WX"]).arg(format!("/Fe:{}", library(name)));
        } else {
            command.args(["-shared", "-fPIC", "-Wall", "-Wextra", "-Werror", "-o", &library(name), "-lm"]);
        }
        let output = command.output().unwrap();
        let said = [output.stdout, output.stderr].concat();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&said));
        build.0.join(library(name))
    };
    let probe = compile(root.join("tests/plugin/probe.c"), "probe");
    let tone = compile(root.join("../../examples/tone-plugin/tone_plugin.c"), "tone");

    let server = TestServer::new();
    let (a, b) = (Peer::new("Ann"), Peer::new("Bob"));
    // Different files, so that the system keeps two separate copies in this process
    for (peer, name) in [(&a, library("probe-a")), (&b, library("probe-b"))] {
        let path = peer.manpack.shared.profile.plugins().join(name);
        std::fs::copy(&probe, &path).unwrap();
        assert_eq!(peer.manpack.plugin_files(), std::slice::from_ref(&path));
        peer.manpack.load_plugin(&path);
        wait("the plugin", || peer.manpack.loaded_plugins().len() == 1);
    }
    let sizes = format!(
        "[probe] sizes {} {}\n",
        size_of::<manpack_plugin_api::ManpackHost>(),
        size_of::<manpack_plugin_api::ManpackPlugin>()
    );
    assert!(a.log().contains(&sizes), "{}", a.log());
    assert!(a.log().contains("[probe] folder 1 "));
    a.connect(server.address);
    b.connect(server.address);
    a.tone.store(true, Relaxed);
    let saw = |p: &Peer, text: &str| {
        let what = format!("{text:?} in:\n{}", p.log());
        wait(&what, || p.log().contains(text));
    };
    saw(
        &a,
        "connected own=1 name=Ann tiny=Ann uid=64 server=Manpack server clients=1 channels=7 first=Lobby bitrate=48000 in=1 missing=-1",
    );
    saw(&a, "[probe] joined");
    for p in [&a, &b] {
        saw(p, "[probe] mic 480 1");
        saw(p, "[probe] voice 480 2");
        saw(p, "[probe] mix 480 2 3");
        saw(p, "[probe] talking own=1 1");
        saw(p, "[probe] talking own=0 1");
    }
    saw(&a, "data hello from probe");
    saw(&b, "message ping own=0");
    saw(&a, "message pong! own=0");
    saw(&a, "sound 1");
    // The probe silences the right channel
    let (left, right) = b.listen(400);
    assert!(is_tone(left) && right < 0.001, "{left} {right}");

    b.manpack.join_channel(2, "");
    saw(&a, "[probe] moved own=0 1>2");
    saw(&b, "[probe] moved own=1 1>2");
    b.manpack.disconnect();
    saw(&a, "[probe] left");
    saw(&b, "[probe] disconnected");
    let path = a.manpack.loaded_plugins()[0].path.clone();
    a.manpack.unload_plugin(&path);
    saw(&a, "[probe] shutdown");
    wait("the plugin to go", || a.manpack.loaded_plugins().is_empty());
    std::fs::remove_file(&path).expect("the file is free again");

    // A mod replaces its running plugin: renames it, which Windows allows, and puts the new one there
    let path = b.manpack.loaded_plugins()[0].path.clone();
    std::fs::rename(&path, path.with_extension("old")).unwrap();
    std::fs::copy(&tone, &path).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(5))
        .unwrap();
    b.manpack.check_plugin_files();
    saw(&b, "tone plugin ready");
    std::fs::remove_file(path.with_extension("old")).expect("the old file is free again");

    // The example compiles and loads, and nonsense is refused
    a.manpack.load_plugin(&tone);
    saw(&a, "tone plugin ready");
    let broken = build.0.join(library("broken"));
    std::fs::write(&broken, "not a DLL").unwrap();
    a.manpack.load_plugin(&broken);
    saw(&a, "Could not load");
    a.manpack.unload_plugin(&tone);
    wait("the example to go", || a.manpack.loaded_plugins().is_empty());
}

/// What radio mods lean on most: muting voices, and working the microphone.
#[test]
fn muting_and_microphone_control() {
    let server = TestServer::new();
    let (a, b) = (Peer::new("a"), Peer::new("b"));
    a.connect(server.address);
    b.connect(server.address);
    wait("both to see each other", || a.sees() == 2 && b.sees() == 2);
    a.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(400));
    assert!(is_tone(b.listen(200).0));
    let a_id = a.manpack.shared.with_model(|m| m.own_id);
    b.manpack.shared.set_muted("one", &[a_id], true);
    b.manpack.shared.set_muted("two", &[a_id], true);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(b.listen(200).0, 0.0);
    // Both plugins must agree to hear a voice
    b.manpack.shared.set_muted("one", &[a_id], false);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(b.listen(200).0, 0.0);
    b.manpack.shared.drop_wishes("two");
    std::thread::sleep(Duration::from_millis(300));
    assert!(is_tone(b.listen(200).0));

    let sending = || a.manpack.shared.controls.transmitting.load(Relaxed);
    a.manpack.shared.with_wishes("one", |w| w.mic_blocked = true);
    wait("the block", || !sending());
    a.manpack.shared.with_wishes("one", |w| w.mic_blocked = false);
    a.manpack.shared.change_settings(|s| s.mic_mode = MicMode::PushToTalk);
    std::thread::sleep(Duration::from_millis(50));
    assert!(!sending());
    a.manpack.shared.with_wishes("one", |w| w.mic_open = true);
    wait("the open microphone", sending);
    // Plugins can tell their own transmission from the user's
    let user_talking = || a.manpack.shared.controls.user_talking.load(Relaxed);
    assert!(!user_talking());
    a.manpack.shared.controls.push_to_talk.store(true, Relaxed);
    wait("the key", user_talking);
    a.manpack.shared.with_wishes("one", |w| w.mic_open = false);
    std::thread::sleep(Duration::from_millis(50));
    assert!(sending() && user_talking());
    a.manpack.shared.controls.push_to_talk.store(false, Relaxed);
    wait("the release", || !sending() && !user_talking());
    a.manpack.shared.with_wishes("one", |w| w.mic_open = true);
    wait("the open microphone", sending);
    // The user's own mute wins over a plugin
    a.manpack.set_mic_muted(true);
    wait("the mute", || !sending());
}

/// Whoever comes late hears at once, and nobody notices the change of keys after somebody left.
#[test]
fn voice_goes_on_while_people_come_and_go() {
    let server = TestServer::new();
    let (a, b, c) = (Peer::new("a"), Peer::new("b"), Peer::new("c"));
    for p in [&a, &b, &c] {
        p.connect(server.address);
    }
    wait("all to see each other", || [&a, &b, &c].iter().all(|p| p.sees() == 3));
    a.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(500));
    assert!(is_tone(c.listen(200).0));
    b.heard.lock().unwrap().clear();
    c.manpack.disconnect();
    let late = Peer::new("late");
    late.connect(server.address);
    std::thread::sleep(Duration::from_millis(500));
    assert!(is_tone(late.listen(200).0));
    // Longer than the pause before the keys change
    std::thread::sleep(Duration::from_millis(4500));
    let blocks: Vec<_> = b.heard.lock().unwrap().iter().map(|h| h.1).collect();
    let good = blocks.iter().filter(|level| (TONE * 0.7..TONE * 1.4).contains(*level)).count();
    assert!(good * 100 >= blocks.len() * 98, "{good} of {}", blocks.len());
    assert!(is_tone(late.listen(200).0));
    for p in [&a, &b, &late] {
        assert!(!p.log().contains("decrypt") && !p.log().contains("Warning"), "{}", p.log());
    }
}

#[test]
fn channels_inside_channels_and_temporary_ones() {
    let inner = Channel { name: "Small".into(), max_clients: 1, ..Channel::default() };
    let config = Config {
        channels: vec![
            Channel { name: "Lobby".into(), topic: "Welcome".into(), ..Channel::default() },
            Channel { name: "Ops".into(), bitrate: 32_000, channels: vec![inner], ..Channel::default() },
        ],
        ..config()
    };
    let server = TestServer::start(&config, generate_certificate().unwrap());
    let (a, b) = (Peer::new("a"), Peer::new("b"));
    a.connect(server.address);
    b.connect(server.address);
    wait("both to see each other", || a.sees() == 2 && b.sees() == 2);
    let tree = |p: &Peer| {
        p.manpack.shared.with_model(|m| {
            m.channel_tree().iter().map(|(depth, c)| format!("{depth}{}", c.name)).collect::<Vec<_>>().join(" ")
        })
    };
    let channel = |p: &Peer| p.manpack.shared.with_model(|m| m.own_channel().map_or_default(|c| c.name.clone()));
    assert_eq!(tree(&a), "0Lobby 0Ops 1Small");
    a.manpack.join_channel(3, "");
    wait("the move", || channel(&a) == "Small");
    b.manpack.join_channel(3, "");
    wait("the refusal", || b.log().contains("That channel is full."));

    a.manpack.create_channel(2, " Raid ", "pw");
    wait("the new channel", || channel(&a) == "Raid" && tree(&b) == "0Lobby 0Ops 1Small 1Raid");
    let raid = b.manpack.shared.with_model(|m| m.channels.last().cloned().unwrap());
    assert!(raid.temporary && raid.has_password && raid.bitrate == 32_000);
    b.manpack.create_channel(2, "Raid", "");
    wait("the refusal", || b.log().contains("with that name already"));
    b.manpack.create_channel(raid.id, "Deeper", "");
    wait("the refusal", || b.log().contains("cannot contain others"));
    b.manpack.create_channel(0, "\n", "");
    wait("the refusal", || b.log().contains("not allowed"));
    b.manpack.join_channel(raid.id, "");
    wait("the refusal", || b.log().contains("Wrong channel password"));
    b.manpack.join_channel(raid.id, "pw");
    wait("the move", || channel(&b) == "Raid");
    a.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(500));
    assert!(is_tone(b.listen(200).0));

    a.manpack.join_channel(1, "");
    b.manpack.disconnect();
    wait("the channel to vanish", || tree(&a) == "0Lobby 0Ops 1Small");
}

#[test]
fn admins_kick_ban_and_unban() {
    let folder = TempFolder::new();
    let (admin, b, c) = (Peer::new("admin"), Peer::new("b"), Peer::new("c"));
    let start = |listen: SocketAddr, certificate: &(Vec<u8>, Vec<u8>)| {
        let admins = vec![admin.manpack.uid()];
        let ban_file = Some(folder.0.join("bans.toml"));
        TestServer::start(&Config { listen, admins, ban_file, ..config() }, certificate.clone())
    };
    let certificate = generate_certificate().unwrap();
    let server = start("127.0.0.1:0".parse().unwrap(), &certificate);
    let address = server.address;
    for p in [&admin, &b, &c] {
        p.connect(address);
    }
    wait("all to see each other", || [&admin, &b, &c].iter().all(|p| p.sees() == 3));
    let id = |p: &Peer| p.manpack.shared.with_model(|m| m.own_id);
    let is_admin = |p: &Peer| p.manpack.shared.with_model(|m| m.may(Rights::BAN));
    let bans = || admin.manpack.shared.with_model(|m| m.bans.iter().map(|b| b.name.clone()).collect::<Vec<_>>());
    let failed = |p: &Peer, text: &str| {
        wait(text, || matches!(p.connection(), Connection::Failed(reason) if reason.contains(text)));
    };
    assert!(is_admin(&admin) && !is_admin(&b));

    b.manpack.ban(id(&c), "", None);
    wait("the refusal", || b.log().contains("Your role does not allow that."));
    assert_eq!(c.connection(), Connection::Online);
    admin.manpack.ban(id(&admin), "", None);
    wait("the refusal", || admin.log().contains("only to people with a lower role"));

    admin.manpack.kick(id(&b), "");
    failed(&b, "kicked by admin");
    b.connect(address);
    wait("b to be back", || admin.sees() == 3);

    // The others share its address, so only the identity is banned
    admin.manpack.ban(id(&b), "", None);
    failed(&b, "banned by admin");
    wait("the list", || bans() == ["b"]);
    b.manpack.connect(&address.to_string(), "");
    failed(&b, "you are banned");
    assert_eq!((c.connection(), c.sees()), (Connection::Online, 2));

    // Bans outlive the server
    server.stop();
    std::thread::sleep(Duration::from_millis(300));
    let _server = start(address, &certificate);
    admin.wait_online();
    b.manpack.connect(&address.to_string(), "");
    failed(&b, "you are banned");
    admin.manpack.list_bans();
    wait("the list", || bans() == ["b"]);
    admin.manpack.unban(&b.manpack.uid());
    wait("the empty list", || bans().is_empty());
    b.connect(address);
}

/// Whispers cross channels, reach nobody else, need no plugin's consent, and are not mixed up with what is said in the
/// channel.
#[test]
fn whispering() {
    let folder = TempFolder::new();
    let config = Config { ban_file: Some(folder.0.join("bans.toml")), ..config() };
    let server = TestServer::start(&config, generate_certificate().unwrap());
    let [a, b, c] = ["a", "b", "c"].map(Peer::new);
    for p in [&a, &b, &c] {
        p.connect(server.address);
    }
    wait("all to see each other", || [&a, &b, &c].iter().all(|p| p.sees() == 3));
    b.manpack.join_channel(2, "");
    wait("the move", || b.channel() == "Arma" && a.manpack.shared.with_model(|m| m.clients[&b.id()].info.channel == 2));
    for p in [&a, &b] {
        p.manpack.shared.change_settings(|s| s.mic_mode = MicMode::PushToTalk);
    }
    a.manpack.shared.change_settings(|s| {
        s.release_delay = 0;
        s.whispers = vec![Whisper { key: Binding::default(), targets: vec![WhisperTarget::Channel("arma".into())] }];
    });
    wait("somebody to whisper to", || a.manpack.shared.whisper_reach(1) == 1);
    // Mods mute everybody who is out of earshot, but a whisper is not theirs
    b.manpack.shared.set_muted("mod", &[a.id()], true);
    a.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(100));
    let whisper = |p: &Peer, stream| p.manpack.shared.controls.whisper.store(stream, Relaxed);
    whisper(&a, 1);
    std::thread::sleep(Duration::from_millis(400));
    assert!(is_tone(b.listen(200).0));
    assert_eq!(c.listen(200).0, 0.0);
    assert!(b.manpack.shared.with_model(|m| m.clients[&a.id()].whispering));
    // Plugins do not take it for somebody talking in the channel
    assert!(!a.manpack.shared.controls.user_talking.load(Relaxed));
    // Straight on to the channel with the other key
    a.manpack.shared.controls.push_to_talk.store(true, Relaxed);
    whisper(&a, 0);
    std::thread::sleep(Duration::from_millis(400));
    assert!(is_tone(c.listen(200).0));
    assert_eq!(b.listen(200).0, 0.0);
    assert!(!c.manpack.shared.with_model(|m| m.clients[&a.id()].whispering));
    a.manpack.shared.controls.push_to_talk.store(false, Relaxed);
    a.tone.store(false, Relaxed);

    // The answer finds its way back without any settings
    wait("somebody to answer", || b.manpack.shared.whisper_reach(4) == 1);
    b.tone.store(true, Relaxed);
    whisper(&b, 4);
    std::thread::sleep(Duration::from_millis(400));
    assert!(is_tone(a.listen(200).0));
    assert_eq!(c.listen(200).0, 0.0);
    whisper(&b, 0);

    // Whoever is muted by hand does not get through with a whisper either
    b.manpack.shared.change_settings(|s| {
        s.muted_people.insert(a.manpack.uid());
    });
    a.tone.store(true, Relaxed);
    whisper(&a, 1);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(b.listen(200).0, 0.0);
    b.manpack.shared.change_settings(|s| s.muted_people.clear());
    std::thread::sleep(Duration::from_millis(200));
    assert!(is_tone(b.listen(200).0));
    b.manpack.shared.change_settings(|s| s.accept_whispers = false);
    wait("the whisper to end", || a.manpack.shared.whisper_reach(1) == 0);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(b.listen(200).0, 0.0);
    for p in [&a, &b, &c] {
        assert!(!p.log().contains("decrypt") && !p.log().contains("Warning"), "{}", p.log());
    }
}

/// What an officer and the settings of a channel do to people's voices.
#[test]
fn channel_rules_and_priority() {
    let (officer, a, b) = (Peer::new("officer"), Peer::new("a"), Peer::new("b"));
    let stage = Channel { name: "Stage".into(), speak_from: "Officer".into(), ..Channel::default() };
    let drill = Channel { name: "Drill".into(), push_to_talk: true, ..Channel::default() };
    let config = Config {
        people: vec![Person { uid: officer.manpack.uid(), name: String::new(), role: "Officer".into() }],
        channels: vec![Channel { name: "Lobby".into(), ..Channel::default() }, stage, drill],
        ..config()
    };
    let server = TestServer::start(&config, generate_certificate().unwrap());
    for p in [&officer, &a, &b] {
        p.connect(server.address);
    }
    let all = [&officer, &a, &b];
    wait("all to see each other", || all.iter().all(|p| p.sees() == 3));
    a.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(400));
    assert!(is_tone(b.listen(200).0));
    let to = |channel| officer.manpack.move_clients(all.iter().map(|p| p.id()).collect(), channel);
    to(2);
    wait("the move", || all.iter().all(|p| p.channel() == "Stage"));
    assert_eq!(a.manpack.shared.with_model(manpack_core::Model::speechless), Some("You can only listen here"));
    wait("silence", || !a.manpack.shared.controls.transmitting.load(Relaxed));
    a.manpack.shared.with_wishes("mod", |w| w.mic_open = true);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!a.manpack.shared.controls.transmitting.load(Relaxed), "a mod cannot open it either");
    a.manpack.shared.with_wishes("mod", |w| w.mic_open = false);
    officer.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(400));
    assert!(is_tone(b.listen(200).0));

    // Only with a key, whatever people have set
    to(3);
    wait("the move", || all.iter().all(|p| p.channel() == "Drill"));
    let sending = |p: &Peer| p.manpack.shared.controls.transmitting.load(Relaxed);
    wait("silence", || all.iter().all(|p| !sending(p)));
    a.manpack.shared.controls.push_to_talk.store(true, Relaxed);
    wait("the key", || sending(&a));
    // The key's end does not cut off the end of the word
    let released = Instant::now();
    a.manpack.shared.controls.push_to_talk.store(false, Relaxed);
    wait("the end", || !sending(&a));
    assert!((120..400).contains(&released.elapsed().as_millis()), "{:?}", released.elapsed());

    // Muted for everyone
    a.manpack.shared.controls.push_to_talk.store(true, Relaxed);
    wait("the key", || sending(&a));
    officer.manpack.silence(a.id(), true);
    wait("silence", || !sending(&a));
    assert_eq!(a.manpack.shared.with_model(manpack_core::Model::speechless), Some("Muted for everyone"));
}

/// While somebody with priority talks, the others are quieter, except in a game, where a mod decides.
#[test]
fn a_priority_speaker_is_heard_above_the_others() {
    let (officer, a, b) = (Peer::new("officer"), Peer::new("a"), Peer::new("b"));
    let config = Config {
        people: vec![Person { uid: officer.manpack.uid(), name: String::new(), role: "Officer".into() }],
        ..config()
    };
    let server = TestServer::start(&config, generate_certificate().unwrap());
    officer.manpack.shared.change_settings(|s| s.mic_mode = MicMode::PushToTalk);
    for p in [&officer, &a, &b] {
        p.connect(server.address);
    }
    wait("all to see each other", || [&officer, &a, &b].iter().all(|p| p.sees() == 3));
    a.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(400));
    assert!(is_tone(b.listen(200).0));
    // An open microphone alone holds nobody down
    officer.manpack.shared.controls.push_to_talk.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(400));
    assert!(is_tone(b.listen(200).0));
    // Turned down for b, so that only the other one is measured
    b.manpack.shared.change_settings(|s| {
        s.volumes.insert(officer.manpack.uid(), -40.0);
    });
    officer.tone.store(true, Relaxed);
    std::thread::sleep(Duration::from_millis(400));
    let quiet = b.listen(200).0;
    assert!((TONE * 0.18..TONE * 0.33).contains(&quiet), "{quiet}");
    b.manpack.shared.with_wishes("mod", |w| w.in_game = true);
    std::thread::sleep(Duration::from_millis(200));
    assert!(is_tone(b.listen(200).0));
}

/// An admin changes the server from the app, and everybody sees it.
#[test]
fn managing_a_server_from_the_app() {
    let server = TestServer::new();
    let key = server.server.as_ref().unwrap().admin_key().unwrap().to_owned();
    let (admin, b) = (Peer::new("admin"), Peer::new("b"));
    admin.connect(server.address);
    b.connect(server.address);
    wait("both to see each other", || admin.sees() == 2 && b.sees() == 2);
    admin.manpack.use_admin_key(&key);
    wait("the role", || admin.manpack.shared.with_model(|m| m.may(Rights::SERVER)));
    let info = ChannelInfo { name: "Vault".into(), bitrate: 96_000, ..ChannelInfo::default() };
    admin.manpack.edit_channel(info, PasswordChange::Set("pw".into()));
    let vault = |p: &Peer| p.manpack.shared.with_model(|m| m.channels.iter().find(|c| c.name == "Vault").cloned());
    wait("the channel", || vault(&b).is_some_and(|c| c.has_password));
    let id = vault(&b).unwrap().id;
    b.manpack.join_channel(id, "");
    wait("the refusal", || b.log().contains("Wrong channel password"));
    b.manpack.join_channel(id, "pw");
    wait("the move", || b.channel() == "Vault");
    admin.manpack.edit_channel(vault(&admin).unwrap(), PasswordChange::Set(String::new()));
    wait("no password", || vault(&b).is_some_and(|c| !c.has_password));
    let server_info = admin.manpack.shared.with_model(|m| m.server.clone());
    admin.manpack.edit_server(
        ServerInfo { name: "Our unit".into(), welcome: "Hi".into(), ..server_info },
        PasswordChange::Set("door".into()),
    );
    wait("the name", || b.manpack.shared.with_model(|m| m.server.name == "Our unit" && m.server.has_password));
    admin.manpack.remove_channel(id);
    wait("the way back", || b.channel() == "Lobby" && vault(&b).is_none());
    // The new password counts from the next login on
    let c = Peer::new("c");
    c.manpack.connect(&server.address.to_string(), "");
    wait("the refusal", || matches!(c.connection(), Connection::Failed(r) if r.contains("wrong server password")));
    c.manpack.connect(&server.address.to_string(), "door");
    c.wait_online();
}
