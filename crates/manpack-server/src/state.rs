use crate::Config;
use manpack_proto::*;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use tokio::sync::mpsc;

/// Different plugins one client may publish data for.
const MAX_DATA_ENTRIES: usize = 8;

pub struct Session {
    pub connection: quinn::Connection,
    pub queue: mpsc::Sender<Arc<ServerMessage>>,
    /// Clients this one does not want to hear.
    pub muted: HashSet<ClientId>,
    /// The way to this client loses packets.
    pub lossy: bool,
}

struct Member {
    info: ClientInfo,
    session: Session,
}

impl Member {
    fn post(&self, message: Arc<ServerMessage>) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.session.queue.try_send(message) {
            self.session.connection.close(CLOSE_ABUSE.into(), b"client too slow");
        }
    }
}

pub struct State {
    name: String,
    channels: Vec<ChannelInfo>,
    max_clients: usize,
    members: BTreeMap<ClientId, Member>,
    last_id: ClientId,
}

impl State {
    pub fn new(config: &Config) -> Self {
        let channels = config
            .channels
            .iter()
            .zip(1..)
            .map(|(c, id)| ChannelInfo {
                id,
                name: c.name.clone(),
                has_password: !c.password.is_empty(),
                bitrate: c.bitrate,
            })
            .collect();
        Self {
            name: config.name.clone(),
            channels,
            max_clients: config.max_clients as usize,
            members: BTreeMap::new(),
            last_id: 0,
        }
    }

    pub fn join(&mut self, name: &str, uid: &str, session: Session) -> Result<ClientId, Reject> {
        // The same user again: usually a reconnect before the old connection timed out
        let old: Vec<_> = self.members.values().filter(|m| m.info.uid == uid).map(|m| m.info.id).collect();
        for id in old {
            if let Some(member) = self.members.get(&id) {
                member.session.connection.close(CLOSE_REPLACED.into(), b"connected from elsewhere");
            }
            self.leave(id);
        }
        if self.members.len() >= self.max_clients {
            return Err(Reject::Full);
        }
        let id = self.free_id();
        let info = ClientInfo {
            id,
            name: self.free_name(name),
            uid: uid.to_owned(),
            channel: self.channels[0].id,
            mic_muted: false,
            deafened: false,
            data: BTreeMap::new(),
        };
        self.broadcast(ServerMessage::ClientJoined(info.clone()));
        let member = Member { info: info.clone(), session };
        let clients = self.members.values().map(|m| m.info.clone()).chain([info]).collect();
        member.post(Arc::new(ServerMessage::Welcome {
            you: id,
            server_name: self.name.clone(),
            channels: self.channels.clone(),
            clients,
        }));
        self.members.insert(id, member);
        Ok(id)
    }

    /// Goes round instead of reusing the lowest ID: a plugin may still hold a leaver's ID.
    fn free_id(&mut self) -> ClientId {
        loop {
            self.last_id = self.last_id.checked_add(1).unwrap_or(1);
            if !self.members.contains_key(&self.last_id) {
                return self.last_id;
            }
        }
    }

    fn free_name(&self, wanted: &str) -> String {
        let taken = |name: &str| self.members.values().any(|m| m.info.name == name);
        if !taken(wanted) {
            return wanted.to_owned();
        }
        (2..).map(|n| format!("{wanted} ({n})")).find(|name| !taken(name)).expect("endless names")
    }

    /// Returns the name of the client, or None if it had left already.
    pub fn leave(&mut self, id: ClientId) -> Option<String> {
        let member = self.members.remove(&id)?;
        for other in self.members.values_mut() {
            other.session.muted.remove(&id);
        }
        self.broadcast(ServerMessage::ClientLeft { client: id });
        Some(member.info.name)
    }

    pub fn notice(&self, id: ClientId, text: &str) {
        if let Some(member) = self.members.get(&id) {
            member.post(Arc::new(ServerMessage::Notice(text.to_owned())));
        }
    }

    pub fn move_to(&mut self, id: ClientId, channel: ChannelId) {
        if let Some(member) = self.members.get_mut(&id)
            && member.info.channel != channel
        {
            member.info.channel = channel;
            self.broadcast(ServerMessage::ClientMoved { client: id, channel });
        }
    }

    pub fn set_status(&mut self, id: ClientId, mic_muted: bool, deafened: bool) {
        if let Some(member) = self.members.get_mut(&id) {
            member.info.mic_muted = mic_muted;
            member.info.deafened = deafened;
            self.broadcast(ServerMessage::ClientStatus { client: id, mic_muted, deafened });
        }
    }

    pub fn mute(&mut self, id: ClientId, clients: &[ClientId], muted: bool) {
        // Only known clients, so the set cannot grow without limit
        let known: Vec<_> = clients.iter().copied().filter(|c| self.members.contains_key(c)).collect();
        if let Some(member) = self.members.get_mut(&id) {
            for client in known {
                if muted {
                    member.session.muted.insert(client);
                } else {
                    member.session.muted.remove(&client);
                }
            }
        }
    }

    /// False if the client publishes for too many plugins.
    pub fn set_data(&mut self, id: ClientId, plugin: String, value: String) -> bool {
        let Some(member) = self.members.get_mut(&id) else { return true };
        let data = &mut member.info.data;
        if value.is_empty() {
            data.remove(&plugin);
        } else {
            if !data.contains_key(&plugin) && data.len() >= MAX_DATA_ENTRIES {
                return false;
            }
            data.insert(plugin.clone(), value.clone());
        }
        self.broadcast(ServerMessage::ClientData { client: id, plugin, value });
        true
    }

    pub fn plugin_message(&self, from: ClientId, plugin: String, target: Target, data: Vec<u8>) {
        let Some(channel) = self.members.get(&from).map(|m| m.info.channel) else { return };
        let message = Arc::new(ServerMessage::PluginMessage { from, plugin, data });
        let wanted: Option<HashSet<ClientId>> = match target {
            Target::Channel => None,
            Target::Clients(ids) => Some(ids.into_iter().collect()),
        };
        for (id, member) in &self.members {
            if *id != from && member.info.channel == channel && wanted.as_ref().is_none_or(|w| w.contains(id)) {
                member.post(message.clone());
            }
        }
    }

    pub fn set_lossy(&mut self, id: ClientId, lossy: bool) {
        if let Some(member) = self.members.get_mut(&id) {
            member.session.lossy = lossy;
        }
    }

    /// Who should receive a voice packet of this client, and whether the way there loses packets.
    pub fn listeners(&self, from: ClientId) -> Vec<(quinn::Connection, bool)> {
        let Some(channel) = self.members.get(&from).map(|m| m.info.channel) else { return Vec::new() };
        self.members
            .values()
            .filter(|m| {
                m.info.id != from && m.info.channel == channel && !m.info.deafened && !m.session.muted.contains(&from)
            })
            .map(|m| (m.session.connection.clone(), m.session.lossy))
            .collect()
    }

    fn broadcast(&self, message: ServerMessage) {
        let message = Arc::new(message);
        for member in self.members.values() {
            member.post(message.clone());
        }
    }
}
