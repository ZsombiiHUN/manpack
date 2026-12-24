//! The Manpack server: tracks who is in which channel and relays voice and plugin messages there.
//! It never decodes voice.

mod bans;
mod config;
mod limit;
mod state;

pub use config::{Channel, Config, Error};

use limit::{Bucket, LossMeter};
use manpack_proto::*;
use state::{Session, State, User};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::Ordering::Acquire;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc};

const LOGIN_TIME: Duration = Duration::from_secs(10);
/// Messages waiting for one client. A client this far behind is dropped.
const QUEUE: usize = 4096;
/// Connections that have not logged in yet.
const MAX_LOGINS: usize = 64;

pub struct Server {
    endpoint: quinn::Endpoint,
    address: SocketAddr,
    fingerprint: String,
}

/// Loads the server's certificate from the folder, creating it on first start.
pub fn load_certificate(folder: &Path) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let (cert_path, key_path) = (folder.join("server-cert.der"), folder.join("server-key.der"));
    match (cert_path.exists(), key_path.exists()) {
        (true, true) => Ok((std::fs::read(cert_path)?, std::fs::read(key_path)?)),
        (false, false) => {
            let (cert, key) = generate_certificate()?;
            std::fs::write(key_path, &key)?;
            std::fs::write(cert_path, &cert)?;
            Ok((cert, key))
        }
        // Replacing half a pair would silently change who the server is
        _ => Err("only one of server-cert.der and server-key.der exists; restore the other or delete both".into()),
    }
}

impl Server {
    pub fn start(config: Config, cert: Vec<u8>, key: Vec<u8>) -> Result<Self, Error> {
        config.check()?;
        let fingerprint = fingerprint(&cert);
        let endpoint = quinn::Endpoint::server(server_config(cert, key)?, config.listen)
            .map_err(|e| format!("cannot listen on UDP {}: {e}", config.listen))?;
        let address = endpoint.local_addr()?;
        let hub = Arc::new(Hub { state: Mutex::new(State::new(&config)?), password: config.password });
        let accepting = endpoint.clone();
        tokio::spawn(async move {
            let logins = Arc::new(Semaphore::new(MAX_LOGINS));
            while let Some(incoming) = accepting.accept().await {
                let Ok(permit) = logins.clone().try_acquire_owned() else {
                    incoming.refuse();
                    continue;
                };
                // Make unknown addresses prove themselves, so the server cannot be used to flood others
                if !incoming.remote_address_validated() {
                    let _ = incoming.retry();
                    continue;
                }
                let hub = hub.clone();
                tokio::spawn(async move {
                    let login = tokio::time::timeout(LOGIN_TIME, hub.login(incoming)).await;
                    drop(permit);
                    if let Ok(Some(client)) = login {
                        hub.serve(client).await;
                    }
                });
            }
        });
        Ok(Self { endpoint, address, fingerprint })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub async fn stop(self) {
        self.endpoint.close(CLOSE_STOPPED.into(), b"server stopped");
        let _ = tokio::time::timeout(Duration::from_secs(2), self.endpoint.wait_idle()).await;
    }
}

struct Hub {
    password: String,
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
                println!("Refused {}: {reason}", connection.remote_address());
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
        let ClientMessage::Version(version) = manpack_proto::recv(recv, MAX_CLIENT_MESSAGE).await.ok()? else {
            return None;
        };
        if version != PROTOCOL_VERSION {
            return Some(Err(Reject::Version { server: PROTOCOL_VERSION }));
        }
        let ClientMessage::Hello(hello) = manpack_proto::recv(recv, MAX_CLIENT_MESSAGE).await.ok()? else {
            return None;
        };
        let Some(uid) = verify_hello(&hello, binding) else {
            return Some(Err(Reject::BadIdentity));
        };
        let name = hello.name.trim();
        if !valid_name(name) {
            return Some(Err(Reject::BadName));
        }
        // Before the password, so that nobody banned can go on guessing
        if self.state().is_banned(&uid, connection.remote_address().ip()) {
            return Some(Err(Reject::Banned));
        }
        if !password_ok(&self.password, hello.password_proof, binding) {
            return Some(Err(Reject::WrongPassword));
        }
        let (sender, queue) = mpsc::channel(QUEUE);
        let session =
            Session { connection: connection.clone(), queue: sender, muted: Default::default(), lossy: false };
        let user =
            User { name: name.to_owned(), uid: uid.clone(), public_key: hello.public_key, voice_key: hello.voice_key };
        let result = self.state().join(user, session);
        if let Ok(id) = &result {
            println!("{name} joined as {id} from {} ({})", connection.remote_address(), &uid[..12]);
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
            let mut bucket = Bucket::new(200.0, 600.0);
            while let Ok(message) = manpack_proto::recv(&mut recv, MAX_CLIENT_MESSAGE).await {
                if !bucket.take() || !self.handle(id, &binding, message) {
                    connection.close(CLOSE_ABUSE.into(), b"too many or invalid messages");
                    break;
                }
            }
        };
        let voice = async {
            // 100 frames per second, with room for bursts after a network hiccup
            let mut bucket = Bucket::new(120.0, 200.0);
            let changes = self.state().changes();
            let (mut seen, mut listeners) = (None, Vec::new());
            while let Ok(packet) = connection.read_datagram().await {
                if bucket.take()
                    && let Some((full, slim)) = RelayedVoice::wrap(id, &packet)
                {
                    let (full, slim) = (bytes::Bytes::from(full), bytes::Bytes::from(slim));
                    // Asking who listens needs the lock everybody shares, so only when it may have changed.
                    // Read first: a change in between is then noticed at the next packet.
                    let now = changes.load(Acquire);
                    if seen != Some(now) {
                        listeners = self.state().listeners(id);
                        seen = Some(now);
                    }
                    for (listener, lossy) in &listeners {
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
            println!("{name} left ({id})");
        }
    }

    /// False if the client broke the protocol.
    fn handle(&self, id: ClientId, binding: &[u8; 32], message: ClientMessage) -> bool {
        let mut state = self.state();
        match message {
            ClientMessage::Version(_) | ClientMessage::Hello(_) => return false,
            ClientMessage::JoinChannel { channel, password_proof } => {
                let opens = |password: &str| password_ok(password, password_proof, binding);
                if let Err(refusal) = state.join_channel(id, channel, opens) {
                    state.notice(id, refusal);
                }
            }
            ClientMessage::CreateChannel { parent, name, password } => {
                if !valid_name(name.trim()) || password.len() > MAX_PASSWORD {
                    state.notice(id, "That channel name or password is not allowed.");
                } else if let Err(refusal) = state.create_channel(id, parent, name.trim(), password) {
                    state.notice(id, refusal);
                }
            }
            ClientMessage::ShareSecret(secrets) => {
                if secrets.len() > MAX_SHARED_SECRETS || secrets.iter().any(|(_, s)| s.len() > MAX_SHARED_SECRET) {
                    return false;
                }
                state.share_secrets(id, secrets);
            }
            ClientMessage::SetStatus { mic_muted, deafened } => state.set_status(id, mic_muted, deafened),
            ClientMessage::MuteClients { clients, muted } => state.mute(id, &clients, muted),
            ClientMessage::Remove { client, ban } => state.remove(id, client, ban),
            ClientMessage::ListBans => state.send_bans(id),
            ClientMessage::Unban(uid) => state.unban(id, &uid),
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

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && !name.chars().any(char::is_control)
}

fn password_ok(password: &str, proof: Option<[u8; 32]>, binding: &[u8; 32]) -> bool {
    password.is_empty() || (proof.is_some() && proof == password_proof(password, binding))
}

fn valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_PLUGIN_ID
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}
