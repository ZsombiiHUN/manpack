// SPDX-License-Identifier: MPL-2.0
//! The app at a server that can do more than it knows.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_core::proto::*;
use manpack_core::settings::Profile;
use manpack_core::{Connection, Manpack};
use std::time::{Duration, Instant};

/// Lets one app in, and sends it messages from the future all the time.
async fn serve(endpoint: quinn::Endpoint) {
    let connection = endpoint.accept().await.unwrap().await.unwrap();
    let (mut tx, mut rx) = connection.accept_bi().await.unwrap();
    assert_eq!(recv_version(&mut rx).await.unwrap(), PROTOCOL);
    let Some(ClientMessage::Hello(hello)) = recv(&mut rx, MAX_CLIENT_MESSAGE).await.unwrap() else {
        panic!("no hello")
    };
    let unknown = (ServerMessage::KINDS + 3, "something new", [0xffu8; 32]);
    send(&mut tx, &unknown).await.unwrap();
    send(&mut tx, &ServerMessage::Protocol { minor: 99 }).await.unwrap();
    send(&mut tx, &unknown).await.unwrap();
    let own = ClientInfo {
        id: 1,
        name: hello.name,
        uid: uid(&hello.public_key),
        public_key: hello.public_key,
        voice_key: hello.voice_key,
        channel: 1,
        status: Status::default(),
        silenced: false,
        role: 1,
        data: [].into(),
    };
    let lobby = ChannelInfo { id: 1, name: "Lobby".into(), bitrate: 48_000, ..ChannelInfo::default() };
    let server = ServerInfo { name: "Future".into(), ..ServerInfo::default() };
    let welcome = ServerMessage::Welcome { you: 1, server, channels: vec![lobby], clients: vec![own] };
    send(&mut tx, &welcome).await.unwrap();
    send(&mut tx, &unknown).await.unwrap();
    send(&mut tx, &ServerMessage::Notice("Still here".into())).await.unwrap();
    connection.closed().await;
}

#[test]
fn messages_from_the_future_are_skipped() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let address = runtime.block_on(async {
        let (certificate, key) = generate_certificate().unwrap();
        let listen = "127.0.0.1:0".parse().unwrap();
        let endpoint = server_endpoint(server_config(certificate, key).unwrap(), listen).unwrap();
        let address = endpoint.local_addr().unwrap();
        tokio::spawn(serve(endpoint));
        address
    });
    let folder = std::env::temp_dir().join(format!("manpack-newer-server-{}", std::process::id()));
    let (manpack, _engine) = Manpack::without_devices(Profile::open(folder.clone()).unwrap()).unwrap();
    manpack.connect(&address.to_string(), "");
    let start = Instant::now();
    while manpack.shared.notice().as_deref() != Some("Still here") {
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", manpack.shared.log_lines());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(manpack.shared.with_model(|m| m.connection == Connection::Online));
    let log = manpack.shared.log_lines().join("\n");
    assert!(log.contains("Connected to Future (protocol 5.99)"), "{log}");
    manpack.disconnect();
    drop(manpack);
    let _ = std::fs::remove_dir_all(folder);
}
