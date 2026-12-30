// SPDX-License-Identifier: MPL-2.0
//! Apps that are older or newer than the server. `packaging/compatibility.py` does the same with real releases.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

mod common;

use common::*;
use manpack_proto::*;
use manpack_server::Server;

async fn come(server: &Server, version: &impl serde::Serialize) -> Result<Peer, Reject> {
    login_with(version, &Identity::generate(), server, HONEST, "Ann", "").await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn older_and_newer_apps_may_come_in() {
    let server = start(|_| {});
    // Manpack 0.3 says only the major version, and hangs up on messages that it does not know
    let mut old = come(&server, &(0u8, PROTOCOL.major)).await.unwrap();
    assert_eq!(old.protocol, None);
    let newer = Version { minor: PROTOCOL.minor + 1, ..PROTOCOL };
    let mut new = come(&server, &(0u8, newer, "and more")).await.unwrap();
    assert_eq!(new.protocol, Some(PROTOCOL.minor));
    let id = new.id;
    old.next("the other", |m| matches!(m, ServerMessage::ClientJoined(c) if c.id == id).then_some(())).await;

    // A message from the future does no harm, and what comes after it is still understood
    send(&mut new.tx, &(ClientMessage::KINDS, [0xffu8; 32])).await.unwrap();
    new.all().await;
    assert!(new.connection.close_reason().is_none());
    // But one that makes no sense does
    send(&mut new.tx, &(ClientMessage::KINDS - 1, [0xffu8; 32])).await.unwrap();
    new.connection.closed().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn other_major_versions_are_turned_away_politely() {
    let server = start(|_| {});
    for major in [PROTOCOL.major - 1, PROTOCOL.major + 1] {
        let refused = come(&server, &(0u8, major, [0xffu8; 9])).await.err();
        assert_eq!(refused, Some(Reject::Version { server: PROTOCOL.major }));
    }
}

/// Skipped messages cost a little, too.
#[tokio::test(flavor = "multi_thread")]
async fn unknown_messages_are_rationed() {
    let server = start(|_| {});
    let mut peer = join(&server, ATTACKER, "Ann").await;
    let started = std::time::Instant::now();
    // 600 at once, then 200 per second
    for _ in 0..1000 {
        send(&mut peer.tx, &ClientMessage::KINDS).await.unwrap();
    }
    peer.all().await;
    assert!(started.elapsed().as_secs_f64() > 1.5, "{:?}", started.elapsed());
}
