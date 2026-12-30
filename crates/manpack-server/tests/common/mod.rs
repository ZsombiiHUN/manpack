// SPDX-License-Identifier: MPL-2.0
//! Clients made of nothing but the protocol, so that they can do what the app never would.
#![allow(dead_code, reason = "not every test uses everything")]

use manpack_proto::*;
use manpack_server::{Config, Server};
use std::net::SocketAddr;
use std::time::Duration;

pub const ATTACKER: &str = "127.0.0.1:0";
pub const HONEST: &str = "127.0.0.2:0";

pub fn start(change: impl FnOnce(&mut Config)) -> Server {
    // On a Mac, a server on all addresses answers from the one closest to the client, not from the one it was asked at.
    // Here these differ, because all of them are on one computer.
    let listen = if cfg!(target_os = "macos") { "127.0.0.1:0" } else { "0.0.0.0:0" };
    let mut config = Config { listen: listen.parse().unwrap(), ..Config::default() };
    change(&mut config);
    let (cert, key) = generate_certificate().unwrap();
    Server::start(&config, cert, key).unwrap()
}

/// The next message, which must be one that this version knows
pub async fn hear(rx: &mut quinn::RecvStream) -> Result<ServerMessage, String> {
    let message = recv(rx, MAX_SERVER_MESSAGE).await.map_err(|e| e.to_string())?;
    message.ok_or_else(|| "an unknown message".into())
}

pub struct Peer {
    pub id: ClientId,
    pub connection: quinn::Connection,
    pub binding: [u8; 32],
    pub tx: quinn::SendStream,
    pub rx: quinn::RecvStream,
    /// The server's minor version, if it said so
    pub protocol: Option<u16>,
    /// What the server said at login
    pub server: ServerInfo,
    pub channels: Vec<ChannelInfo>,
    pub clients: Vec<ClientInfo>,
}

pub async fn dial(server: &Server, from: &str) -> Result<quinn::Connection, quinn::ConnectionError> {
    let mut endpoint = quinn::Endpoint::client(from.parse().unwrap()).unwrap();
    endpoint.set_default_client_config(client_config().unwrap());
    let to: SocketAddr = ([127, 0, 0, 1], server.address().port()).into();
    endpoint.connect(to, "manpack").unwrap().await
}

/// The outer error: the server hung up without an answer.
pub async fn login(server: &Server, from: &str, name: &str, password: &str) -> Result<Result<Peer, Reject>, String> {
    login_as(&Identity::generate(), server, from, name, password).await
}

pub async fn login_as(
    identity: &Identity,
    server: &Server,
    from: &str,
    name: &str,
    password: &str,
) -> Result<Result<Peer, Reject>, String> {
    login_with(&ClientMessage::Version(PROTOCOL), identity, server, from, name, password).await
}

/// With any first message
pub async fn login_with(
    version: &impl serde::Serialize,
    identity: &Identity,
    server: &Server,
    from: &str,
    name: &str,
    password: &str,
) -> Result<Result<Peer, Reject>, String> {
    let connection = dial(server, from).await.map_err(|e| e.to_string())?;
    let binding = session_binding(&connection).unwrap();
    let (mut tx, mut rx) = connection.open_bi().await.map_err(|e| e.to_string())?;
    let voice_key = VoiceKeyPair::generate(identity).unwrap().public().clone();
    let password = PasswordKey::new(password, server.fingerprint())?;
    let hello = identity.hello(name, password.as_ref(), &binding, voice_key);
    send(&mut tx, version).await.map_err(|e| e.to_string())?;
    send(&mut tx, &ClientMessage::Hello(hello)).await.map_err(|e| e.to_string())?;
    let mut protocol = None;
    let mut answer = hear(&mut rx).await?;
    if let ServerMessage::Protocol { minor } = answer {
        protocol = Some(minor);
        answer = hear(&mut rx).await?;
    }
    match answer {
        ServerMessage::Welcome { you, server, channels, clients } => {
            Ok(Ok(Peer { id: you, connection, binding, tx, rx, protocol, server, channels, clients }))
        }
        ServerMessage::Rejected(reason) => Ok(Err(reason)),
        other => panic!("{other:?}"),
    }
}

pub async fn join(server: &Server, from: &str, name: &str) -> Peer {
    login(server, from, name, "").await.unwrap().unwrap()
}

impl Peer {
    /// Counts the messages of one kind that arrive during `time`. Only once: the end may cut a message in two.
    pub async fn count(mut self, time: Duration, wanted: impl Fn(&ServerMessage) -> bool) -> usize {
        let mut count = 0;
        let _ = tokio::time::timeout(time, async {
            loop {
                match recv::<ServerMessage>(&mut self.rx, MAX_SERVER_MESSAGE).await {
                    Ok(message) => count += usize::from(message.is_some_and(|m| wanted(&m))),
                    Err(e) => break println!("cut off: {e}, {:?}", self.connection.close_reason()),
                }
            }
        })
        .await;
        count
    }

    pub async fn send(&mut self, message: ClientMessage) {
        send(&mut self.tx, &message).await.unwrap();
    }

    /// The next message that fits. Panics if there is none for five seconds.
    pub async fn next<T>(&mut self, what: &str, wanted: impl Fn(ServerMessage) -> Option<T>) -> T {
        let found = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(found) = wanted(hear(&mut self.rx).await.unwrap()) {
                    break found;
                }
            }
        });
        found.await.unwrap_or_else(|_| panic!("no {what}"))
    }

    pub async fn notice(&mut self, start: &str) {
        let wanted = |m| matches!(m, ServerMessage::Notice(text) if text.contains(start)).then_some(());
        self.next(start, wanted).await;
    }

    /// Everything that the server has to say until it answers a message that it handles last.
    pub async fn all(&mut self) -> Vec<ServerMessage> {
        let mark = format!("{:?}", rand_mark());
        self.send(ClientMessage::SetData { plugin: "mark".into(), value: mark.clone() }).await;
        let mut messages = Vec::new();
        loop {
            match hear(&mut self.rx).await.unwrap() {
                ServerMessage::ClientData { value, client, .. } if value == mark && client == self.id => {
                    return messages;
                }
                message => messages.push(message),
            }
        }
    }

    /// Whose voice arrives within a moment, and in which stream
    pub async fn hears(&self) -> Vec<(ClientId, u8)> {
        let mut heard = Vec::new();
        while let Ok(datagram) = tokio::time::timeout(Duration::from_millis(250), self.connection.read_datagram()).await
        {
            let voice = RelayedVoice::decode(&datagram.unwrap()).unwrap();
            heard.push((voice.from, voice.packet.stream));
        }
        heard.dedup();
        heard
    }

    pub fn talk(&self, stream: u8) {
        for _ in 0..3 {
            let packet = VoicePacket { stream, last: false, frame: vec![1; 50], previous: None };
            self.connection.send_datagram(packet.encode().into()).unwrap();
        }
    }

    /// Sends the same thing again and again until the server hangs up or `time` is over.
    pub fn flood(self, time: Duration, message: impl Fn(u32) -> ClientMessage + Send + Sync + 'static) {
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

fn rand_mark() -> std::time::SystemTime {
    std::time::SystemTime::now()
}
