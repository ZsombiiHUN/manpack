//! What a hostile client may try against the server and against the people on it. Attackers come from 127.0.0.1,
//! everybody else from 127.0.0.2, as if they were two households.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_proto::*;
use manpack_server::{Channel, Config, Server};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

const ATTACKER: &str = "127.0.0.1:0";
const HONEST: &str = "127.0.0.2:0";

fn start(change: impl FnOnce(&mut Config)) -> Server {
    let mut config = Config { listen: "0.0.0.0:0".parse().unwrap(), ..Config::default() };
    change(&mut config);
    let (cert, key) = generate_certificate().unwrap();
    Server::start(&config, cert, key).unwrap()
}

struct Peer {
    id: ClientId,
    connection: quinn::Connection,
    binding: [u8; 32],
    tx: quinn::SendStream,
    rx: quinn::RecvStream,
}

async fn dial(server: &Server, from: &str) -> Result<quinn::Connection, quinn::ConnectionError> {
    let mut endpoint = quinn::Endpoint::client(from.parse().unwrap()).unwrap();
    endpoint.set_default_client_config(client_config().unwrap());
    let to: SocketAddr = ([127, 0, 0, 1], server.address().port()).into();
    endpoint.connect(to, "manpack").unwrap().await
}

/// The outer error: the server hung up without an answer.
async fn login(server: &Server, from: &str, name: &str, password: &str) -> Result<Result<Peer, Reject>, String> {
    let connection = dial(server, from).await.map_err(|e| e.to_string())?;
    let binding = session_binding(&connection).unwrap();
    let (mut tx, mut rx) = connection.open_bi().await.map_err(|e| e.to_string())?;
    let identity = Identity::generate();
    let voice_key = VoiceKeyPair::generate(&identity).unwrap().public().clone();
    let password = PasswordKey::new(password, server.fingerprint());
    let hello = identity.hello(name, password.as_ref(), &binding, voice_key);
    send(&mut tx, &ClientMessage::Version(PROTOCOL_VERSION)).await.map_err(|e| e.to_string())?;
    send(&mut tx, &ClientMessage::Hello(hello)).await.map_err(|e| e.to_string())?;
    match recv(&mut rx, MAX_SERVER_MESSAGE).await.map_err(|e| e.to_string())? {
        ServerMessage::Welcome { you, .. } => Ok(Ok(Peer { id: you, connection, binding, tx, rx })),
        ServerMessage::Rejected(reason) => Ok(Err(reason)),
        other => panic!("{other:?}"),
    }
}

async fn join(server: &Server, from: &str, name: &str) -> Peer {
    login(server, from, name, "").await.unwrap().unwrap()
}

impl Peer {
    /// Counts the messages of one kind that arrive during `time`. Only once: the end may cut a message in two.
    async fn count(mut self, time: Duration, wanted: impl Fn(&ServerMessage) -> bool) -> usize {
        let mut count = 0;
        let _ = tokio::time::timeout(time, async {
            loop {
                match recv::<ServerMessage>(&mut self.rx, MAX_SERVER_MESSAGE).await {
                    Ok(message) => count += usize::from(wanted(&message)),
                    Err(e) => break println!("cut off: {e}, {:?}", self.connection.close_reason()),
                }
            }
        })
        .await;
        count
    }

    /// Sends the same thing again and again until the server hangs up or `time` is over.
    fn flood(self, time: Duration, message: impl Fn(u32) -> ClientMessage + Send + Sync + 'static) {
        let Self { connection, mut tx, mut rx, .. } = self;
        tokio::spawn(async move { while recv::<ServerMessage>(&mut rx, MAX_SERVER_MESSAGE).await.is_ok() {} });
        tokio::spawn(async move {
            let _ = tokio::time::timeout(time, async {
                for n in 0.. {
                    if send(&mut tx, &message(n)).await.is_err() {
                        break;
                    }
                    // As fast as an attacker who knows the server's old limit could go without being thrown out
                    tokio::time::sleep(if n < 590 { Duration::ZERO } else { Duration::from_millis(6) }).await;
                }
            })
            .await;
            connection.close(0u32.into(), b"");
        });
    }
}

/// Another TLS stack than ours, or somebody in between, may not talk the server into anything weaker.
#[tokio::test(flavor = "multi_thread")]
async fn weaker_encryption_is_refused() {
    use rustls::crypto::aws_lc_rs::{default_provider, kx_group};
    let server = start(|_| {});
    // Any certificate will do here: the handshake must fail before it matters
    let connect = async |groups: Vec<&'static dyn rustls::crypto::SupportedKxGroup>, protocol: &[u8]| {
        let provider = rustls::crypto::CryptoProvider { kx_groups: groups, ..default_provider() };
        let mut tls = rustls::ClientConfig::builder_with_provider(provider.into())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        tls.alpn_protocols = vec![protocol.to_vec()];
        let tls = quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap();
        let mut endpoint = quinn::Endpoint::client(ATTACKER.parse().unwrap()).unwrap();
        endpoint.set_default_client_config(quinn::ClientConfig::new(std::sync::Arc::new(tls)));
        let to: SocketAddr = ([127, 0, 0, 1], server.address().port()).into();
        endpoint.connect(to, "manpack").unwrap().await.unwrap_err().to_string()
    };
    let classical = connect(vec![kx_group::X25519, kx_group::SECP256R1], b"manpack").await;
    assert!(classical.contains("aborted by peer"), "{classical}");
    let other_protocol = connect(vec![kx_group::X25519MLKEM768], b"h3").await;
    assert!(other_protocol.contains("aborted by peer"), "{other_protocol}");
    // Gets as far as the certificate, so the refusals above were about what they should be
    let strong = connect(vec![kx_group::X25519MLKEM768], b"manpack").await;
    assert!(!strong.contains("aborted by peer"), "{strong}");
}

#[tokio::test(flavor = "multi_thread")]
async fn silent_connections_do_not_lock_others_out() {
    let server = start(|_| {});
    let mut held = Vec::new();
    for _ in 0..80 {
        if let Ok(Ok(connection)) = tokio::time::timeout(Duration::from_secs(1), dial(&server, ATTACKER)).await {
            held.push(connection);
        }
    }
    println!("{} silent connections held", held.len());
    let honest = login(&server, HONEST, "Ann", "").await;
    assert!(matches!(honest, Ok(Ok(_))), "locked out: {:?}", honest.err());
}

#[tokio::test(flavor = "multi_thread")]
async fn one_address_does_not_fill_the_server() {
    let server = start(|c| c.max_clients = 30);
    let mut held = Vec::new();
    for n in 0..30 {
        if let Ok(Ok(peer)) = login(&server, ATTACKER, &format!("bot {n}"), "").await {
            held.push(peer);
        }
    }
    println!("{} bots in", held.len());
    assert!(matches!(login(&server, HONEST, "Ann", "").await, Ok(Ok(_))), "the bots took every place");
}

#[tokio::test(flavor = "multi_thread")]
async fn passwords_cannot_be_tried_quickly() {
    let vault = Channel { name: "Vault".into(), password: "c".into(), ..Channel::default() };
    let server = start(|c| {
        c.password = "s3".into();
        c.channels.push(vault);
    });
    let (begin, mut tried) = (Instant::now(), 0);
    while begin.elapsed() < Duration::from_secs(3) {
        let tries = (0..16).map(|n| {
            let password = format!("guess{n}");
            let server = &server;
            async move { matches!(login(server, ATTACKER, "x", &password).await, Ok(Err(Reject::WrongPassword))) }
        });
        for t in tries {
            tried += u32::from(t.await);
        }
    }
    println!("{tried} server passwords tried in 3 s, over one connection at a time");
    // Those who know it get in all the same, from elsewhere
    let guess = PasswordKey::new("guess", server.fingerprint()).unwrap();
    let mut inside = login(&server, HONEST, "Ann", "s3").await.unwrap().unwrap();
    for _ in 0..500 {
        let password_proof = Some(guess.prove(&inside.binding));
        let message = ClientMessage::JoinChannel { channel: 8, password_proof };
        if send(&mut inside.tx, &message).await.is_err() {
            break;
        }
    }
    let wrong = |m: &ServerMessage| matches!(m, ServerMessage::Notice(t) if t.starts_with("Wrong"));
    let answers = inside.count(Duration::from_secs(2), wrong).await;
    println!("{answers} channel passwords tried in 2 s");
    assert!(tried <= 20 && answers <= 20);
}

#[tokio::test(flavor = "multi_thread")]
async fn floods_do_not_throw_others_out() {
    let server = start(|_| {});
    let victim = join(&server, HONEST, "Ann").await;
    let connection = victim.connection.clone();
    for n in 0..9 {
        join(&server, ATTACKER, &format!("bot {n}")).await.flood(Duration::from_secs(3), |n| ClientMessage::SetData {
            plugin: "x".into(),
            value: format!("{n}{}", "x".repeat(4000)),
        });
    }
    // A line that stalls for a moment
    tokio::time::sleep(Duration::from_secs(2)).await;
    let data = victim.count(Duration::from_secs(2), |m| matches!(m, ServerMessage::ClientData { .. })).await;
    println!("{data} updates of 4 kB; victim: {:?}", connection.close_reason());
    assert!(connection.close_reason().is_none(), "the victim was thrown out, not the attackers");
}

#[tokio::test(flavor = "multi_thread")]
async fn expensive_messages_are_rationed() {
    let server = start(|_| {});
    let (victim, second) = (join(&server, HONEST, "Ann").await, join(&server, HONEST, "Bob").await);
    let id = victim.id;
    // Each one costs the victim two public key operations
    join(&server, ATTACKER, "keys")
        .await
        .flood(Duration::from_secs(3), move |_| ClientMessage::ShareSecret(vec![(id, vec![7; 150]); 2]));
    let keys = victim.count(Duration::from_secs(3), |m| matches!(m, ServerMessage::VoiceSecret { .. })).await;
    // Every time somebody comes or goes, everybody there makes new keys for everybody
    join(&server, ATTACKER, "hopper")
        .await
        .flood(Duration::from_secs(3), |n| ClientMessage::JoinChannel { channel: 1 + n % 2, password_proof: None });
    let moves = second.count(Duration::from_secs(3), |m| matches!(m, ServerMessage::ClientMoved { .. })).await;
    println!("{keys} keys and {moves} moves in 3 s each");
    assert!(keys <= 1000 && moves <= 40);
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_looks_like_somebody_else() {
    let server = start(|_| {});
    let mut ann = join(&server, HONEST, "Ann").await;
    let mut passed = Vec::new();
    for name in ["Ann\u{200b}", "\u{202e}nnA", "A\u{ad}nn", "ANN", "Ａｎｎ", "Ann\u{2060}", "Ann\u{a0}"] {
        if let Ok(Ok(peer)) = login(&server, ATTACKER, name, "").await {
            let ServerMessage::ClientJoined(info) = recv(&mut ann.rx, MAX_SERVER_MESSAGE).await.unwrap() else {
                panic!("somebody should have joined")
            };
            if !info.name.ends_with(')') {
                passed.push(info.name);
            }
            drop(peer);
            let _: ServerMessage = recv(&mut ann.rx, MAX_SERVER_MESSAGE).await.unwrap();
        }
    }
    assert!(passed.is_empty(), "these pass for Ann: {passed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn voice_packets_cannot_carry_much_else() {
    let server = start(|_| {});
    let victim = join(&server, HONEST, "Ann").await;
    let attacker = join(&server, ATTACKER, "bot").await;
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(8));
        loop {
            ticker.tick().await;
            let packet = VoicePacket { last: false, frame: vec![1; MAX_VOICE], previous: None };
            if attacker.connection.send_datagram(packet.encode().into()).is_err() {
                break;
            }
        }
    });
    let (end, mut bytes) = (tokio::time::Instant::now() + Duration::from_secs(4), 0);
    while let Ok(Ok(datagram)) = tokio::time::timeout_at(end, victim.connection.read_datagram()).await {
        bytes += datagram.len();
    }
    println!("{} kB/s to every listener", bytes / 4000);
    assert!(bytes / 4000 <= 80);
}
