//! 40 clients in one channel, 5 of them talking at once.

use manpack_proto::*;
use manpack_server::{Config, Server};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

const CLIENTS: u64 = 40;
const TALKERS: u64 = 5;
const PACKETS: u64 = 1000;

#[tokio::test(flavor = "multi_thread")]
async fn forty_clients() {
    let (cert, key) = generate_certificate().unwrap();
    let config = Config { listen: "127.0.0.1:0".parse().unwrap(), ..Config::default() };
    let server = Server::start(config, cert, key).unwrap();
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    endpoint.set_default_client_config(client_config().unwrap());

    let started = Instant::now();
    let [received, worst, total] = std::array::from_fn(|_| Arc::new(AtomicU64::new(0)));
    let mut clients = Vec::new();
    for n in 0..CLIENTS {
        let connection = endpoint.connect(server.address(), "manpack").unwrap().await.unwrap();
        let binding = session_binding(&connection).unwrap();
        let (mut tx, mut rx) = connection.open_bi().await.unwrap();
        send(&mut tx, &ClientMessage::Version(PROTOCOL_VERSION)).await.unwrap();
        let hello = Identity::generate().hello(&format!("client {n}"), "", &binding);
        send(&mut tx, &ClientMessage::Hello(hello)).await.unwrap();
        let welcome: ServerMessage = recv(&mut rx, MAX_SERVER_MESSAGE).await.unwrap();
        let ServerMessage::Welcome { clients: seen, .. } = welcome else { panic!("{welcome:?}") };
        assert_eq!(seen.len() as u64, n + 1);
        tokio::spawn(async move { while recv::<ServerMessage>(&mut rx, MAX_SERVER_MESSAGE).await.is_ok() {} });
        let (hearing, received, worst, total) = (connection.clone(), received.clone(), worst.clone(), total.clone());
        tokio::spawn(async move {
            while let Ok(datagram) = hearing.read_datagram().await {
                let voice = RelayedVoice::decode(&datagram).unwrap();
                let sent = u64::from_le_bytes(voice.packet.opus[..8].try_into().unwrap());
                let delay = started.elapsed().as_micros() as u64 - sent;
                received.fetch_add(1, Relaxed);
                total.fetch_add(delay, Relaxed);
                worst.fetch_max(delay, Relaxed);
            }
        });
        clients.push((connection, tx));
    }
    let mut ticker = tokio::time::interval(Duration::from_millis(10));
    for sequence in 0..PACKETS as u32 {
        ticker.tick().await;
        for (connection, _) in &clients[..TALKERS as usize] {
            let mut opus = vec![0; 80]; // 64 kbit/s
            opus[..8].copy_from_slice(&(started.elapsed().as_micros() as u64).to_le_bytes());
            connection
                .send_datagram(VoicePacket { sequence, last: false, opus, previous: None }.encode().into())
                .unwrap();
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (expected, got) = (TALKERS * PACKETS * (CLIENTS - 1), received.load(Relaxed));
    println!(
        "{got} of {expected} packets, {:.2} ms on average, {:.1} ms at worst",
        total.load(Relaxed) as f64 / got.max(1) as f64 / 1000.0,
        worst.load(Relaxed) as f64 / 1000.0
    );
    assert!(got as f64 > expected as f64 * 0.995);
    assert!(clients.iter().all(|(c, _)| c.close_reason().is_none()));
    server.stop().await;
}
