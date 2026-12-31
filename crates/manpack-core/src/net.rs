// SPDX-License-Identifier: MPL-2.0
//! The connection to a server: login, reconnecting, and applying what the server says to the model.

use crate::crypto::VoiceCrypto;
use crate::cue::Cue;
use crate::dns;
use crate::plugin::Task;
use crate::shared::{AudioEvent, Client, Connection, Link, Shared};
use manpack_proto::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

const CONNECT_TIME: Duration = Duration::from_secs(8);
/// Before finding out anew who hears our whispers
const WHISPER_PAUSE: Duration = Duration::from_millis(50);

enum Failure {
    /// Trying again later may help
    Temporary(String),
    Final(Connection),
}

fn temporary(e: impl std::fmt::Display) -> Failure {
    Failure::Temporary(e.to_string())
}

/// Splits `host`, `host:port`, `[v6]` or `[v6]:port`.
pub fn parse_address(text: &str) -> Option<(String, u16)> {
    split_address(text).map(|(host, port)| (host, port.unwrap_or(DEFAULT_PORT)))
}

/// The same, without a port if there is none
fn split_address(text: &str) -> Option<(String, Option<u16>)> {
    let text = text.trim();
    if let Ok(address) = text.parse::<Ipv6Addr>() {
        return Some((address.to_string(), None));
    }
    let (host, port) = if let Some(rest) = text.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        // Whatever else follows is a mistake, and must not lead to the usual port instead
        (host, if after.is_empty() { None } else { Some(after.strip_prefix(':')?) })
    } else {
        match text.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (text, None),
        }
    };
    let port = port.map(|p| p.parse().ok()).map_or(Some(None), |p| p.map(Some))?;
    (!host.is_empty() && !host.contains(char::is_whitespace)).then(|| (host.to_lowercase(), port))
}

/// The name under which a server's fingerprint is remembered
pub fn known_as(address: &str) -> Option<String> {
    parse_address(address).map(|(host, port)| format!("{host}:{port}"))
}

/// Stays connected to a server until it refuses us or the task is cancelled.
pub async fn run(shared: Arc<Shared>, identity: Arc<Identity>, address: String, password: String) {
    let mut was_online = false;
    let mut wait = 1;
    let mut lost = None;
    shared.forget_home();
    loop {
        shared.change_model(|m| {
            m.connection = Connection::Connecting { address: address.clone(), lost: lost.clone() };
        });
        let (result, went_online) = session(&shared, &identity, &address, &password).await;
        if went_online {
            was_online = true;
            wait = 1;
            shared.cue(Cue::Lost);
            clear(&shared);
        }
        let reason = match result {
            Failure::Final(connection) => {
                shared.change_model(|m| m.connection = connection);
                return;
            }
            Failure::Temporary(reason) => reason,
        };
        if !was_online {
            shared.change_model(|m| m.connection = Connection::Failed(reason));
            return;
        }
        shared.log(format!("{reason}. Reconnecting in {wait} s"));
        shared.change_model(|m| {
            m.connection = Connection::Connecting { address: address.clone(), lost: Some(reason.clone()) };
        });
        lost = Some(reason);
        tokio::time::sleep(Duration::from_secs(wait)).await;
        wait = (wait * 2).min(15);
    }
}

/// Removes everything that belonged to a connection.
pub fn clear(shared: &Shared) {
    shared.set_link(None);
    let was_online = shared.change_model(|m| {
        let was_online = m.own_id != 0;
        let connection = std::mem::take(&mut m.connection);
        *m = Default::default();
        if connection != Connection::Online {
            m.connection = connection;
        }
        was_online
    });
    shared.forget_mutes();
    let _ = shared.audio.send(AudioEvent::Reset);
    if was_online {
        let _ = shared.plugin_tasks.send(Task::Disconnected);
    }
}

async fn dial(address: &str) -> Result<quinn::Connection, Failure> {
    let (host, port) = split_address(address)
        .ok_or_else(|| Failure::Final(Connection::Failed(format!("{address:?} is not a valid address"))))?;
    // A domain can say where its server is, unless the user already did
    let mut places = match port {
        None if host.contains('.') && host.parse::<IpAddr>().is_err() => dns::servers(&host).await,
        _ => Vec::new(),
    };
    if places.is_empty() {
        places.push((host.clone(), port.unwrap_or(DEFAULT_PORT)));
    }
    let mut targets: Vec<SocketAddr> = Vec::new();
    for (host, port) in &places {
        targets.extend(tokio::net::lookup_host((host.as_str(), *port)).await.into_iter().flatten());
    }
    // One socket for both IP versions, unless this PC has no IPv6
    let mut endpoint = client_endpoint((Ipv6Addr::UNSPECIFIED, 0).into())
        .or_else(|_| client_endpoint((Ipv4Addr::UNSPECIFIED, 0).into()))
        .map_err(temporary)?;
    endpoint.set_default_client_config(client_config().map_err(temporary)?);
    let mut error = format!("cannot find a server called {host}");
    for target in targets {
        let attempt = match endpoint.connect(target, "manpack") {
            Ok(connecting) => tokio::time::timeout(CONNECT_TIME, connecting).await,
            Err(e) => {
                error = e.to_string();
                continue;
            }
        };
        match attempt {
            Ok(Ok(connection)) => return Ok(connection),
            Ok(Err(e)) => error = describe(&e),
            Err(_) => error = format!("no answer from {target}"),
        }
    }
    Err(Failure::Temporary(error))
}

fn describe(e: &quinn::ConnectionError) -> String {
    match e {
        quinn::ConnectionError::TimedOut => "The server stopped answering".into(),
        quinn::ConnectionError::ApplicationClosed(close) => {
            let mut reason = String::from_utf8_lossy(&close.reason).into_owned();
            tidy(&mut reason, MAX_TOPIC);
            format!("Disconnected: {reason}")
        }
        e => e.to_string(),
    }
}

/// One connection from start to end. Also tells whether login worked.
async fn session(shared: &Arc<Shared>, identity: &Arc<Identity>, address: &str, password: &str) -> (Failure, bool) {
    match login(shared, identity, address, password).await {
        Err(failure) => (failure, false),
        Ok((connection, recv, crypto)) => (online(shared, connection, recv, &crypto).await, true),
    }
}

async fn login(
    shared: &Shared,
    identity: &Arc<Identity>,
    address: &str,
    password: &str,
) -> Result<(quinn::Connection, quinn::RecvStream, Arc<VoiceCrypto>), Failure> {
    let connection = dial(address).await?;
    let fingerprint = peer_fingerprint(&connection).ok_or_else(|| temporary("the server has no certificate"))?;
    let known = known_as(address).unwrap_or_default();
    match shared.settings().known_servers.get(&known) {
        Some(expected) if *expected != fingerprint => {
            connection.close(0u32.into(), b"");
            let remembered = expected.clone();
            return Err(Failure::Final(Connection::Untrusted { address: known, remembered, fingerprint }));
        }
        Some(_) => {}
        None => {
            shared.log(format!("First visit to {known}, fingerprint {fingerprint}"));
            shared.change_settings(|s| {
                s.known_servers.insert(known, fingerprint.clone());
            });
        }
    }
    let binding = session_binding(&connection).ok_or_else(|| temporary("secure login failed"))?;
    let (mut send, mut recv) = connection.open_bi().await.map_err(|e| temporary(describe(&e)))?;
    let crypto = Arc::new(VoiceCrypto::new(identity.clone()).ok_or_else(|| temporary("could not make voice keys"))?);
    let key = {
        let (password, server) = (password.to_owned(), fingerprint.clone());
        tokio::task::spawn_blocking(move || PasswordKey::new(&password, &server))
            .await
            .map_err(temporary)?
            .map_err(temporary)?
    };
    let hello = identity.hello(&shared.settings().name, key.as_ref(), &binding, crypto.public().clone());
    manpack_proto::send(&mut send, &ClientMessage::Version(PROTOCOL)).await.map_err(temporary)?;
    manpack_proto::send(&mut send, &ClientMessage::Hello(hello)).await.map_err(temporary)?;
    let mut protocol = Version { minor: 0, ..PROTOCOL };
    let answer = async {
        loop {
            match manpack_proto::recv(&mut recv, MAX_SERVER_MESSAGE).await {
                Ok(Some(ServerMessage::Protocol { minor })) => protocol.minor = minor,
                // From a server that can do more than this app
                Ok(None) => {}
                Ok(Some(answer)) => break Ok(answer),
                Err(e) => break Err(e),
            }
        }
    };
    let mut answer = tokio::time::timeout(CONNECT_TIME, answer)
        .await
        .map_err(|_| temporary("the server did not answer the login"))?
        .map_err(temporary)?;
    answer.tidy();
    match answer {
        ServerMessage::Welcome { you, server, channels, clients } => {
            let (sender, mut queue) = mpsc::unbounded_channel();
            // Queue our state before anyone else can send, so that it comes first
            let link = Link {
                sender,
                connection: connection.clone(),
                binding,
                fingerprint: fingerprint.clone(),
                crypto: crypto.clone(),
            };
            shared.set_link(Some(link));
            // Before our status: when we are away, the server then knows where to bring us back to
            if let Some(info) = clients.iter().find(|info| info.id == you) {
                shared.go_home(&channels, info.channel);
            }
            shared.send_status();
            for (plugin, value) in shared.published_data() {
                shared.send(ClientMessage::SetData { plugin, value });
            }
            shared.log(format!("Connected to {} (protocol {protocol})", server.name));
            clients.iter().filter(|info| info.id != you).for_each(|info| crypto.add(shared, info));
            shared.change_model(|m| {
                m.connection = Connection::Online;
                m.own_id = you;
                m.server = server;
                m.server_uid = fingerprint;
                m.channels = channels;
                m.clients = clients.into_iter().map(|info| (info.id, Client::from(info))).collect();
            });
            shared.tell_mutes();
            let _ = shared.audio.send(AudioEvent::Reset);
            shared.cue(Cue::Connected);
            let _ = shared.plugin_tasks.send(Task::Connected(you));
            tokio::spawn(async move {
                while let Some(message) = queue.recv().await {
                    if manpack_proto::send(&mut send, &message).await.is_err() {
                        break;
                    }
                }
            });
            Ok((connection, recv, crypto))
        }
        ServerMessage::Rejected(reason) => Err(Failure::Final(Connection::Failed(reason.to_string()))),
        _ => Err(temporary("the server sent an unexpected answer")),
    }
}

async fn online(
    shared: &Arc<Shared>,
    connection: quinn::Connection,
    mut recv: quinn::RecvStream,
    crypto: &VoiceCrypto,
) -> Failure {
    let control = async {
        crypto.enter(shared, &shared.with_model(super::shared::Model::others_in_own_channel)).await;
        loop {
            match manpack_proto::recv::<ServerMessage>(&mut recv, MAX_SERVER_MESSAGE).await {
                Ok(Some(mut message)) => {
                    message.tidy();
                    apply(shared, crypto, message).await;
                }
                // From a server that can do more than this app
                Ok(None) => {}
                Err(e) => break e.to_string(),
            }
        }
    };
    let voice = async {
        loop {
            match connection.read_datagram().await {
                Ok(datagram) => {
                    if let Some(voice) = RelayedVoice::decode(&datagram)
                        && let Some(frame) = crypto.open(shared, voice.from, &voice.packet)
                    {
                        let _ = shared.audio.send(AudioEvent::Voice(voice.from, frame));
                    }
                }
                Err(e) => break describe(&e),
            }
        }
    };
    let whispers = async {
        loop {
            for (stream, listeners) in shared.whisper_listeners() {
                crypto.whisper_to(shared, stream, listeners).await;
            }
            shared.whispers_changed.notified().await;
            // Changes often come in groups
            tokio::time::sleep(WHISPER_PAUSE).await;
        }
    };
    let reason = tokio::select! {
        reason = control => reason,
        reason = voice => reason,
        () = crypto.renew_after_leaving(shared) => String::new(),
        () = whispers => String::new(),
    };
    match connection.close_reason() {
        Some(quinn::ConnectionError::ApplicationClosed(close)) => {
            let text = describe(&quinn::ConnectionError::ApplicationClosed(close.clone()));
            // Coming back would throw out the other session in turn, for ever, or defy an admin
            if close.error_code == CLOSE_REPLACED.into() || close.error_code == CLOSE_REMOVED.into() {
                Failure::Final(Connection::Failed(text))
            } else {
                Failure::Temporary(text)
            }
        }
        Some(e) => Failure::Temporary(describe(&e)),
        None => {
            connection.close(0u32.into(), b"");
            Failure::Temporary(reason)
        }
    }
}

pub async fn apply(shared: &Shared, crypto: &VoiceCrypto, message: ServerMessage) {
    let own_channel = || shared.with_model(|m| m.own_channel().map(|c| c.id));
    let task = match message {
        ServerMessage::Rejected(_) | ServerMessage::Welcome { .. } | ServerMessage::Protocol { .. } => None,
        ServerMessage::Server(info) => {
            shared.change_model(|m| m.server = info);
            None
        }
        ServerMessage::People(people) => {
            shared.change_model(|m| m.people = people);
            None
        }
        ServerMessage::Bans(bans) => {
            shared.change_model(|m| m.bans = bans);
            None
        }
        ServerMessage::ChannelAdded(info) => {
            shared.change_model(|m| {
                if let Some(known) = m.channels.iter_mut().find(|c| c.id == info.id) {
                    *known = info;
                } else if m.channels.len() < MAX_CHANNELS {
                    m.channels.push(info);
                }
            });
            shared.refresh_home();
            None
        }
        ServerMessage::ChannelRemoved { channel } => {
            shared.change_model(|m| m.channels.retain(|c| c.id != channel));
            None
        }
        ServerMessage::VoiceSecret { from, stream, secret } => {
            crypto.accept(shared, from, stream, &secret);
            None
        }
        ServerMessage::ClientJoined(info) => {
            let (id, channel) = (info.id, info.channel);
            crypto.add(shared, &info);
            shared.change_model(|m| m.clients.insert(id, Client::from(info)));
            shared.tell_mutes();
            if own_channel() == Some(channel) {
                shared.cue(Cue::Joined);
                crypto.welcome(shared, id).await;
            }
            Some(Task::Joined(id))
        }
        ServerMessage::ClientLeft { client } => {
            let left = shared.change_model(|m| m.clients.remove(&client));
            shared.forget_client(client);
            let _ = shared.audio.send(AudioEvent::Left(client));
            let was_here = left.as_ref().is_some_and(|c| own_channel() == Some(c.info.channel));
            crypto.remove(client, was_here);
            if was_here {
                shared.cue(Cue::Left);
            }
            left.map(|_| Task::Left(client))
        }
        ServerMessage::ClientMoved { client, channel } => {
            let from = shared
                .change_model(|m| m.clients.get_mut(&client).map(|c| std::mem::replace(&mut c.info.channel, channel)));
            let here = own_channel();
            if client == shared.with_model(|m| m.own_id) {
                shared.remember_home();
                crypto.enter(shared, &shared.with_model(super::shared::Model::others_in_own_channel)).await;
            } else if here == Some(channel) {
                shared.cue(Cue::Joined);
                crypto.welcome(shared, client).await;
            } else if here == from {
                shared.cue(Cue::Left);
                crypto.left_channel();
            }
            from.map(|from| Task::Moved(client, from, channel))
        }
        ServerMessage::ClientStatus { client, status, silenced } => {
            shared.change_model(|m| {
                if let Some(c) = m.clients.get_mut(&client) {
                    c.info.status = status;
                    c.info.silenced = silenced;
                }
            });
            None
        }
        ServerMessage::ClientRole { client, role } => {
            shared.change_model(|m| {
                if let Some(c) = m.clients.get_mut(&client) {
                    c.info.role = role;
                }
            });
            None
        }
        ServerMessage::ClientData { client, plugin, value } => {
            shared.change_model(|m| {
                if let Some(c) = m.clients.get_mut(&client) {
                    if value.is_empty() {
                        c.info.data.remove(&plugin);
                    } else {
                        c.info.data.insert(plugin.clone(), value);
                    }
                }
            });
            Some(Task::Data(client, plugin))
        }
        ServerMessage::PluginMessage { from, plugin, data } => Some(Task::Message(from, plugin, data)),
        ServerMessage::Notice(text) => {
            shared.notify(text);
            None
        }
    };
    if let Some(task) = task {
        let _ = shared.plugin_tasks.send(task);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let ok = |t: &str, h: &str, p| assert_eq!(parse_address(t), Some((h.to_owned(), p)), "{t}");
        ok("Example.com", "example.com", DEFAULT_PORT);
        ok(" 10.0.0.1:99 ", "10.0.0.1", 99);
        ok("::1", "::1", DEFAULT_PORT);
        ok("[::1]:5", "::1", 5);
        ok("[::1]", "::1", DEFAULT_PORT);
        for bad in ["", ":5", "a:b", "a:70000", "a b", "[::1", "[::1]5"] {
            assert_eq!(parse_address(bad), None, "{bad}");
        }
    }
}
