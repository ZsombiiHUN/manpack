// SPDX-License-Identifier: MPL-2.0
//! The program itself, as somebody starts it
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

mod common;

use common::hear;
use manpack_proto::*;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::process::{Command, Stdio};

/// Such as `manpack-server | head`, or when whatever collects the output has crashed.
#[tokio::test(flavor = "multi_thread")]
async fn it_goes_on_when_nobody_reads_its_output() {
    let folder = std::env::temp_dir().join(format!("manpack-output-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let settings = "listen = '127.0.0.1:0'\nopen_port = false\n[[channel]]\nname = 'Lobby'\n";
    std::fs::write(folder.join("manpack-server.toml"), settings).unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_manpack-server"))
        .arg(&folder)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(server.stdout.take().unwrap()).lines().map(Result::unwrap);
    let address = lines.find_map(|l| l.split_once("listening on UDP ").map(|(_, a)| a.to_owned())).unwrap();
    let address: SocketAddr = address.parse().unwrap();
    lines.find(|l| l.contains("Press Ctrl+C") || l.contains("Nobody is an admin")).unwrap();
    drop(lines);

    // The server logs why it refuses somebody before it tells them
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    endpoint.set_default_client_config(client_config().unwrap());
    let connection = endpoint.connect(address, "manpack").unwrap().await.unwrap();
    let (mut tx, mut rx) = connection.open_bi().await.unwrap();
    send(&mut tx, &ClientMessage::Version(Version { major: PROTOCOL.major + 1, ..PROTOCOL })).await.unwrap();
    let answer = hear(&mut rx).await;
    server.kill().unwrap();
    server.wait().unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(matches!(answer, Ok(ServerMessage::Rejected(Reject::Version { .. }))), "{answer:?}");
}
