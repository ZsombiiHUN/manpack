// SPDX-License-Identifier: MPL-2.0
//! The Manpack server: tracks who is in which channel and relays voice and plugin messages there.
//! It never decodes voice.

#![forbid(unsafe_code)]
// Everything here may come from a stranger
#![warn(clippy::indexing_slicing, clippy::cast_possible_truncation, clippy::cast_possible_wrap, clippy::cast_sign_loss)]

mod bans;
mod config;
#[cfg(any(test, fuzzing))]
pub mod fuzz;
mod limit;
mod manage;
mod output;
pub mod port;
mod state;
mod visitors;

pub use config::{Channel, Config, Error, Person, Role};
pub use output::{log, log_to};

use limit::{Bucket, LossMeter, Rations};
use manpack_proto::*;
use state::{Passwords, Refusal, Session, State, User};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::Ordering::Acquire;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc};
use visitors::Visitors;

const LOGIN_TIME: Duration = Duration::from_secs(10);
/// Messages waiting for one client. A client this far behind is dropped.
const QUEUE: usize = 4096;
/// Connections that have not logged in yet.
const MAX_LOGINS: usize = 256;
/// Threads that turn the passwords in the settings into keys; each needs 64 MB
const PASSWORD_THREADS: usize = 4;

pub struct Server {
    endpoint: quinn::Endpoint,
    address: SocketAddr,
    fingerprint: String,
    admin_key: Option<String>,
    hub: Arc<Hub>,
}

/// Loads the server's certificate from the folder, creating it on first start.
pub fn load_certificate(folder: &Path) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let (cert_path, key_path) = (folder.join("server-cert.der"), folder.join("server-key.der"));
    match (cert_path.exists(), key_path.exists()) {
        (true, true) => Ok((std::fs::read(cert_path)?, std::fs::read(key_path)?)),
        (false, false) => {
            let (cert, key) = generate_certificate()?;
            write_secret(&key_path, &key)?;
            std::fs::write(cert_path, &cert)?;
            Ok((cert, key))
        }
        // Replacing half a pair would silently change who the server is
        _ => Err("only one of server-cert.der and server-key.der exists; restore the other or delete both".into()),
    }
}

/// Only the server's own user may read it. On Windows the folder decides that.
fn write_secret(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(path)?, bytes)
}

/// Slow on purpose, see [`PasswordKey`], so it is done once and for all when the server starts.
fn password_keys(config: &Config, fingerprint: &str) -> Result<Passwords, String> {
    fn collect<'a>(channels: &'a [Channel], found: &mut HashSet<&'a str>) {
        for channel in channels {
            found.insert(&channel.password);
            collect(&channel.channels, found);
        }
    }
    let mut passwords = HashSet::from([config.password.as_str()]);
    collect(&config.channels, &mut passwords);
    let passwords: Vec<_> = passwords.into_iter().collect();
    let make = |part: &[&str]| -> Result<Passwords, String> {
        let mut keys = Passwords::new();
        for password in part {
            if let Some(key) = PasswordKey::new(password, fingerprint)? {
                keys.insert((*password).to_owned(), key);
            }
        }
        Ok(keys)
    };
    std::thread::scope(|scope| {
        let parts = passwords.chunks(passwords.len().div_ceil(PASSWORD_THREADS));
        let threads: Vec<_> = parts.map(|part| scope.spawn(move || make(part))).collect();
        let mut keys = Passwords::new();
        for thread in threads {
            keys.extend(thread.join().expect("making a key does not panic")?);
        }
        Ok(keys)
    })
}

impl Server {
    pub fn start(config: &Config, cert: Vec<u8>, key: Vec<u8>) -> Result<Self, Error> {
        config.check()?;
        let fingerprint = fingerprint(&cert);
        let endpoint = server_endpoint(server_config(cert, key)?, config.listen)
            .map_err(|e| format!("cannot listen on UDP {}: {e}", config.listen))?;
        let address = endpoint.local_addr()?;
        let passwords = password_keys(config, &fingerprint)?;
        let state = State::new(config, &passwords)?;
        let admin_key = state.admin_key.clone();
        let hub = Arc::new(Hub { state: Mutex::new(state), visitors: Visitors::new(config.max_per_address > 0) });
        let (accepting, own) = (endpoint.clone(), hub.clone());
        tokio::spawn(async move {
            let logins = Arc::new(Semaphore::new(MAX_LOGINS));
            while let Some(incoming) = accepting.accept().await {
                // Make unknown addresses prove themselves, so the server cannot be used to flood others
                if !incoming.remote_address_validated() {
                    let _ = incoming.retry();
                    continue;
                }
                let Some(login) = hub.visitors.login(incoming.remote_address().ip()) else {
                    incoming.refuse();
                    continue;
                };
                let Ok(permit) = logins.clone().try_acquire_owned() else {
                    incoming.refuse();
                    continue;
                };
                let hub = hub.clone();
                tokio::spawn(async move {
                    let client = tokio::time::timeout(LOGIN_TIME, hub.login(incoming)).await;
                    drop((login, permit));
                    if let Ok(Some(client)) = client {
                        hub.serve(client).await;
                    }
                });
            }
        });
        Ok(Self { endpoint, address, fingerprint, admin_key, hub: own })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Whoever enters it in the app becomes an admin. None if there is one already.
    pub fn admin_key(&self) -> Option<&str> {
        self.admin_key.as_deref()
    }

    /// Tells the password as it is at that moment, empty if there is none, and whether there is one that was set in the
    /// app, which tells the server only what is derived from it.
    pub fn password(&self) -> impl Fn() -> (String, bool) + Send + 'static {
        let hub = self.hub.clone();
        move || {
            let password = hub.state().password.clone();
            let hidden = password.written.is_empty() && password.key.is_some();
            (password.written, hidden)
        }
    }

    pub async fn stop(self) {
        self.endpoint.close(CLOSE_STOPPED.into(), b"server stopped");
        let _ = tokio::time::timeout(Duration::from_secs(2), self.endpoint.wait_idle()).await;
    }
}

struct Hub {
    visitors: Visitors,
    state: Mutex<State>,
}

struct LoggedIn {
    id: ClientId,
    connection: quinn::Connection,
    binding: [u8; 32],
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    queue: mpsc::Receiver<Arc<ServerMessage>>,
}

impl Hub {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn login(&self, incoming: quinn::Incoming) -> Option<LoggedIn> {
        let connection = incoming.await.ok()?;
        let binding = session_binding(&connection)?;
        let (mut send, mut recv) = connection.accept_bi().await.ok()?;
        match self.admit(&connection, &binding, &mut recv).await? {
            Ok((id, queue)) => Some(LoggedIn { id, connection, binding, send, recv, queue }),
            Err(reason) => {
                log(format!("Refused {}: {reason}", connection.remote_address()));
                manpack_proto::send(&mut send, &ServerMessage::Rejected(reason)).await.ok()?;
                let _ = send.finish();
                let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
                connection.close(CLOSE_REJECTED.into(), b"rejected");
                None
            }
        }
    }

    async fn admit(
        &self,
        connection: &quinn::Connection,
        binding: &[u8; 32],
        recv: &mut quinn::RecvStream,
    ) -> Option<Result<(ClientId, mpsc::Receiver<Arc<ServerMessage>>), Reject>> {
        let version = recv_version(recv).await.ok()?;
        if version.major != PROTOCOL.major {
            return Some(Err(Reject::Version { server: PROTOCOL.major }));
        }
        let Some(ClientMessage::Hello(hello)) = manpack_proto::recv(recv, MAX_CLIENT_MESSAGE).await.ok()? else {
            return None;
        };
        let Some(uid) = verify_hello(&hello, binding) else {
            return Some(Err(Reject::BadIdentity));
        };
        let Some(name) = nickname(&hello.name) else {
            return Some(Err(Reject::BadName));
        };
        // Before the password, so that nobody banned can go on guessing
        let address = connection.remote_address().ip();
        let (banned, password) = {
            let state = self.state();
            (state.is_banned(&uid, address), state.password.key)
        };
        if let Some(reject) = banned {
            return Some(Err(reject));
        }
        if password.is_some() && !self.visitors.may_try_password(address) {
            return Some(Err(Reject::Wait));
        }
        if !opens(password.as_ref(), hello.password_proof, binding) {
            if hello.password_proof.is_some() {
                self.visitors.wrong_password(address);
            }
            return Some(Err(Reject::WrongPassword));
        }
        let (sender, queue) = mpsc::channel(QUEUE);
        let session = Session::new(connection.clone(), sender, version.minor);
        let user =
            User { name: name.clone(), uid: uid.clone(), public_key: hello.public_key, voice_key: hello.voice_key };
        let result = self.state().join(user, session);
        if let Ok(id) = &result {
            let address = connection.remote_address();
            log(format!("{name} joined as {id} from {address} ({}, protocol {version})", &uid[..12]));
        }
        Some(result.map(|id| (id, queue)))
    }

    async fn serve(&self, client: LoggedIn) {
        let LoggedIn { id, connection, binding, mut send, mut recv, mut queue } = client;
        let writer = async {
            while let Some(message) = queue.recv().await {
                if manpack_proto::send(&mut send, &*message).await.is_err() {
                    break;
                }
            }
        };
        let control = async {
            let mut rations = Rations::default();
            while let Ok(message) = manpack_proto::recv(&mut recv, MAX_CLIENT_MESSAGE).await {
                rations.wait_for(message.as_ref()).await;
                // From an app that can do more than this server
                let Some(message) = message else { continue };
                if !self.handle(id, &binding, &connection, message) {
                    connection.close(CLOSE_ABUSE.into(), b"invalid message");
                    break;
                }
            }
        };
        let voice = async {
            // 100 frames per second, with room for bursts after a network hiccup
            let mut bucket = Bucket::new(120.0, 200.0);
            // Twice what the highest bitrate needs, with the copy of the frame before
            let mut bytes = Bucket::new(65_536.0, 49_152.0);
            let changes = self.state().changes();
            let (mut seen, mut listeners) = (None, HashMap::new());
            while let Ok(packet) = connection.read_datagram().await {
                if bucket.take(1.0)
                    && bytes.take(packet.len() as f64)
                    && let Some(Wrapped { stream, full, slim }) = RelayedVoice::wrap(id, &packet)
                {
                    let (full, slim) = (bytes::Bytes::from(full), bytes::Bytes::from(slim));
                    // Asking who listens needs the lock everybody shares, so only when it may have changed.
                    // Read first: a change in between is then noticed at the next packet.
                    let now = changes.load(Acquire);
                    if seen != Some(now) {
                        listeners.clear();
                        seen = Some(now);
                    }
                    let listeners = listeners.entry(stream).or_insert_with(|| self.state().listeners(id, stream));
                    for (listener, lossy) in &*listeners {
                        // Fails only if the listener is going away or its path is too narrow
                        let _ = listener.send_datagram(if *lossy { full.clone() } else { slim.clone() });
                    }
                }
            }
        };
        let watch_loss = async {
            let mut meter = LossMeter::default();
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let path = connection.stats().path;
                self.state().set_lossy(id, meter.update(path.sent_packets, path.lost_packets));
            }
        };
        tokio::select! {
            () = watch_loss => {}
            () = writer => {}
            () = control => {}
            () = voice => {}
        }
        // Also ends a connection whose queue overflowed
        connection.close(CLOSE_ABUSE.into(), b"connection ended");
        if let Some(name) = self.state().leave(id) {
            log(format!("{name} left ({id})"));
        }
    }

    /// False if the client broke the protocol.
    fn handle(&self, id: ClientId, binding: &[u8; 32], connection: &quinn::Connection, message: ClientMessage) -> bool {
        let mut state = self.state();
        match message {
            ClientMessage::Version(_) | ClientMessage::Hello(_) => return false,
            ClientMessage::JoinChannel { channel, password_proof } => {
                let address = connection.remote_address().ip();
                let may_try = password_proof.is_none() || self.visitors.may_try_password(address);
                let proof = password_proof.filter(|_| may_try);
                match state.join_channel(id, channel, |password| opens(password, proof, binding)) {
                    Ok(()) => {}
                    Err(Refusal::Other(refusal)) => state.notice(id, refusal),
                    Err(Refusal::WrongPassword) if !may_try => {
                        state.notice(id, "Too many wrong passwords. Try again in a minute.");
                    }
                    Err(Refusal::WrongPassword) => {
                        if proof.is_some() {
                            self.visitors.wrong_password(address);
                        }
                        state.notice(id, "Wrong channel password.");
                    }
                }
            }
            ClientMessage::CreateChannel { parent, name, password } => {
                let result = match nickname(&name) {
                    Some(name) => state.create_channel(id, parent, &name, password),
                    None => Err("That channel name is not allowed."),
                };
                if let Err(refusal) = result {
                    state.notice(id, refusal);
                }
            }
            ClientMessage::ShareSecret { stream, secrets } => {
                // Opening one is work, so nobody gets more at once than the two that can be in use
                let mut counts = HashMap::new();
                let fine = |(id, secret): &(ClientId, Vec<u8>)| {
                    let count = counts.entry(*id).or_insert(0);
                    *count += 1;
                    *count <= 2 && secret.len() <= MAX_SHARED_SECRET
                };
                if stream > WHISPERS || secrets.len() > MAX_SHARED_SECRETS || !secrets.iter().all(fine) {
                    return false;
                }
                state.share_secrets(id, stream, secrets);
            }
            ClientMessage::SetWhisper { stream, clients } => {
                if !(1..=WHISPERS).contains(&stream) || clients.len() > MAX_WHISPER {
                    return false;
                }
                state.set_whisper(id, stream, clients);
            }
            ClientMessage::SetStatus(status) => state.set_status(id, status),
            ClientMessage::MuteClients { clients, muted } => state.mute(id, &clients, muted),
            ClientMessage::Move { clients, .. } if clients.len() > MAX_MOVED => return false,
            ClientMessage::Move { .. }
            | ClientMessage::Silence { .. }
            | ClientMessage::Kick { .. }
            | ClientMessage::Ban { .. }
            | ClientMessage::ListBans
            | ClientMessage::Unban(_)
            | ClientMessage::EditChannel { .. }
            | ClientMessage::RemoveChannel(_)
            | ClientMessage::ShiftChannel { .. }
            | ClientMessage::EditServer { .. }
            | ClientMessage::EditRoles(_)
            | ClientMessage::ListPeople
            | ClientMessage::SetRole { .. } => {
                if let Err(refusal) = manage(&mut state, id, message) {
                    state.notice(id, refusal);
                }
            }
            ClientMessage::UseAdminKey(key) => {
                let address = connection.remote_address().ip();
                if !self.visitors.may_try_password(address) {
                    state.notice(id, "Too many wrong keys. Try again in a minute.");
                } else if let Err(refusal) = state.use_admin_key(id, &key) {
                    self.visitors.wrong_password(address);
                    state.notice(id, refusal);
                }
            }
            ClientMessage::SetData { plugin, value } => {
                if !valid_plugin_id(&plugin) || value.len() > MAX_CLIENT_DATA {
                    return false;
                }
                return state.set_data(id, plugin, value);
            }
            ClientMessage::PluginMessage { plugin, target, data } => {
                if !valid_plugin_id(&plugin) || data.len() > MAX_PLUGIN_MESSAGE {
                    return false;
                }
                state.plugin_message(id, plugin, target, data);
            }
        }
        true
    }
}

fn manage(state: &mut State, id: ClientId, message: ClientMessage) -> Result<(), &'static str> {
    match message {
        ClientMessage::Move { clients, channel } => state.move_clients(id, &clients, channel),
        ClientMessage::Silence { client, silenced } => state.silence(id, client, silenced),
        ClientMessage::Kick { client, reason } => state.kick(id, client, reason),
        ClientMessage::Ban { client, reason, seconds } => state.ban(id, client, reason, seconds),
        ClientMessage::ListBans => state.list_bans(id),
        ClientMessage::Unban(uid) => state.unban(id, &uid),
        ClientMessage::EditChannel { info, password } => state.edit_channel(id, info, password),
        ClientMessage::RemoveChannel(channel) => state.remove_channel(id, channel),
        ClientMessage::ShiftChannel { channel, up } => state.shift_channel(id, channel, up),
        ClientMessage::EditServer { info, password } => state.edit_server(id, info, password),
        ClientMessage::EditRoles(roles) => state.edit_roles(id, roles),
        ClientMessage::ListPeople => state.list_people(id),
        ClientMessage::SetRole { uid, role } => state.set_role(id, &uid, role),
        _ => Ok(()),
    }
}

fn opens(password: Option<&PasswordKey>, proof: Option<[u8; 32]>, binding: &[u8; 32]) -> bool {
    password.is_none_or(|p| proof.is_some_and(|proof| p.accepts(&proof, binding)))
}

fn valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_PLUGIN_ID
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}
