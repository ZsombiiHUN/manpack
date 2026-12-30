// SPDX-License-Identifier: MPL-2.0
//! 40 clients in one channel, 5 of them talking at once. For larger measurements, with `--release`:
//! `MANPACK_LOAD="200` 10" (clients, talkers). To see what the server alone costs, start `manpack-server` separately and
//! give its address in `MANPACK_SERVER`.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_proto::*;
use manpack_server::{Config, Server};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

const PACKETS: u64 = 1000;

#[tokio::test(flavor = "multi_thread")]
async fn many_clients() {
    let load = std::env::var("MANPACK_LOAD").unwrap_or("40 5".into());
    let (clients, talkers) = load.split_once(' ').expect("clients and talkers");
    let (client_count, talkers): (u64, u64) = (clients.parse().unwrap(), talkers.parse().unwrap());
    let (cert, key) = generate_certificate().unwrap();
    let config =
        Config { listen: "127.0.0.1:0".parse().unwrap(), max_clients: 1000, max_per_address: 0, ..Config::default() };
    let other = std::env::var("MANPACK_SERVER").ok().map(|a| a.parse().unwrap());
    let server = other.is_none().then(|| Server::start(&config, cert, key).unwrap());
    let address = other.or(server.as_ref().map(Server::address)).unwrap();

    let started = Instant::now();
    let [received, worst, total] = std::array::from_fn(|_| Arc::new(AtomicU64::new(0)));
    let mut clients = Vec::new();
    for n in 0..client_count {
        // Each client has its own socket, like real ones
        let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        endpoint.set_default_client_config(client_config().unwrap());
        let connection = endpoint.connect(address, "manpack").unwrap().await.unwrap();
        let binding = session_binding(&connection).unwrap();
        let (mut tx, mut rx) = connection.open_bi().await.unwrap();
        send(&mut tx, &ClientMessage::Version(PROTOCOL)).await.unwrap();
        let identity = Identity::generate();
        let voice_key = VoiceKeyPair::generate(&identity).unwrap().public().clone();
        let hello = identity.hello(&format!("client {n}"), None, &binding, voice_key);
        send(&mut tx, &ClientMessage::Hello(hello)).await.unwrap();
        let seen = loop {
            match recv(&mut rx, MAX_SERVER_MESSAGE).await.unwrap() {
                Some(ServerMessage::Welcome { clients, .. }) => break clients,
                Some(ServerMessage::Protocol { .. }) => {}
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(seen.len() as u64, n + 1);
        tokio::spawn(async move { while recv::<ServerMessage>(&mut rx, MAX_SERVER_MESSAGE).await.is_ok() {} });
        let (hearing, received, worst, total) = (connection.clone(), received.clone(), worst.clone(), total.clone());
        tokio::spawn(async move {
            while let Ok(datagram) = hearing.read_datagram().await {
                let voice = RelayedVoice::decode(&datagram).unwrap();
                let sent = u64::from_le_bytes(voice.packet.frame[..8].try_into().unwrap());
                let delay = started.elapsed().as_micros() as u64 - sent;
                received.fetch_add(1, Relaxed);
                total.fetch_add(delay, Relaxed);
                worst.fetch_max(delay, Relaxed);
            }
        });
        clients.push((connection, tx));
    }
    let mut ticker = tokio::time::interval(Duration::from_millis(10));
    for _ in 0..PACKETS {
        ticker.tick().await;
        for (connection, _) in &clients[..talkers as usize] {
            let mut frame = vec![0; 80]; // 64 kbit/s
            frame[..8].copy_from_slice(&(started.elapsed().as_micros() as u64).to_le_bytes());
            connection
                .send_datagram(VoicePacket { stream: 0, last: false, frame, previous: None }.encode().into())
                .unwrap();
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (expected, got) = (talkers * PACKETS * (client_count - 1), received.load(Relaxed));
    println!(
        "{got} of {expected} packets, {:.2} ms on average, {:.1} ms at worst",
        total.load(Relaxed) as f64 / got.max(1) as f64 / 1000.0,
        worst.load(Relaxed) as f64 / 1000.0
    );
    assert!(got as f64 > expected as f64 * 0.995);
    assert!(clients.iter().all(|(c, _)| c.close_reason().is_none()));
    if let Some(server) = server {
        server.stop().await;
    }
}
