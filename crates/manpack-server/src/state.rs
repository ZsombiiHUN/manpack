use crate::Config;
use manpack_proto::*;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Release};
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

/// Who somebody proved to be at login.
pub struct User {
    pub name: String,
    pub uid: String,
    pub public_key: [u8; 32],
    pub voice_key: VoiceKey,
}

struct Channel {
    info: ChannelInfo,
    password: String,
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
    /// Parents have lower IDs than their children
    channels: BTreeMap<ChannelId, Channel>,
    last_channel: ChannelId,
    may_create_channels: bool,
    max_clients: usize,
    members: BTreeMap<ClientId, Member>,
    last_id: ClientId,
    /// Counts up whenever `listeners` may have changed
    changes: Arc<AtomicU64>,
}

impl State {
    pub fn new(config: &Config) -> Self {
        let mut state = Self {
            name: config.name.clone(),
            channels: BTreeMap::new(),
            last_channel: 0,
            may_create_channels: config.temporary_channels,
            max_clients: config.max_clients as usize,
            members: BTreeMap::new(),
            last_id: 0,
            changes: Arc::default(),
        };
        state.add_channels(&config.channels, 0);
        state
    }

    fn add_channels(&mut self, channels: &[crate::Channel], parent: ChannelId) {
        for c in channels {
            let info = ChannelInfo {
                id: 0,
                parent,
                name: c.name.clone(),
                topic: c.topic.clone(),
                has_password: !c.password.is_empty(),
                max_clients: c.max_clients,
                temporary: false,
                bitrate: c.bitrate,
            };
            let id = self.add_channel(info, c.password.clone()).id;
            self.add_channels(&c.channels, id);
        }
    }

    fn add_channel(&mut self, mut info: ChannelInfo, password: String) -> ChannelInfo {
        self.last_channel += 1;
        info.id = self.last_channel;
        self.channels.insert(info.id, Channel { info: info.clone(), password });
        info
    }

    pub fn changes(&self) -> Arc<AtomicU64> {
        self.changes.clone()
    }

    fn changed(&self) {
        self.changes.fetch_add(1, Release);
    }

    fn population(&self, channel: ChannelId) -> usize {
        self.members.values().filter(|m| m.info.channel == channel).count()
    }

    pub fn join(&mut self, user: User, session: Session) -> Result<ClientId, Reject> {
        let User { name, uid, public_key, voice_key } = user;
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
            name: self.free_name(&name),
            uid,
            public_key,
            voice_key,
            channel: *self.channels.keys().next().expect("the settings have a channel"),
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
            may_create_channels: self.may_create_channels,
            channels: self.channels.values().map(|c| c.info.clone()).collect(),
            clients,
        }));
        self.members.insert(id, member);
        self.changed();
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
        self.changed();
        self.broadcast(ServerMessage::ClientLeft { client: id });
        self.tidy(member.info.channel);
        Some(member.info.name)
    }

    pub fn notice(&self, id: ClientId, text: &str) {
        if let Some(member) = self.members.get(&id) {
            member.post(Arc::new(ServerMessage::Notice(text.to_owned())));
        }
    }

    /// Says why not if the channel does not let the client in.
    pub fn join_channel(
        &mut self,
        id: ClientId,
        channel: ChannelId,
        opens: impl Fn(&str) -> bool,
    ) -> Result<(), &'static str> {
        let wanted = self.channels.get(&channel).ok_or("That channel does not exist.")?;
        if self.members.get(&id).is_none_or(|m| m.info.channel == channel) {
            return Ok(());
        }
        if !opens(&wanted.password) {
            return Err("Wrong channel password.");
        }
        let limit = wanted.info.max_clients as usize;
        if limit > 0 && self.population(channel) >= limit {
            return Err("That channel is full.");
        }
        self.move_to(id, channel);
        Ok(())
    }

    /// Everybody has at most one temporary channel at a time, because they must be in it.
    pub fn create_channel(
        &mut self,
        id: ClientId,
        parent: ChannelId,
        name: &str,
        password: String,
    ) -> Result<(), &'static str> {
        if !self.may_create_channels {
            return Err("This server does not allow new channels.");
        }
        let Some(own) = self.members.get(&id).map(|m| m.info.channel) else { return Ok(()) };
        let bitrate = match self.channels.get(&parent) {
            None if parent == 0 => crate::Channel::default().bitrate,
            None => return Err("That channel does not exist."),
            // Otherwise it would vanish under them
            Some(c) if c.info.temporary => return Err("A temporary channel cannot contain others."),
            Some(c) if c.info.has_password && own != parent => return Err("Join that channel first."),
            Some(c) => c.info.bitrate,
        };
        if self.channels.values().any(|c| c.info.parent == parent && c.info.name == name) {
            return Err("There is a channel with that name already.");
        }
        if self.channels.len() >= MAX_CHANNELS {
            return Err("This server has no room for more channels.");
        }
        let info = ChannelInfo {
            id: 0,
            parent,
            name: name.to_owned(),
            topic: String::new(),
            has_password: !password.is_empty(),
            max_clients: 0,
            temporary: true,
            bitrate,
        };
        let info = self.add_channel(info, password);
        let channel = info.id;
        self.broadcast(ServerMessage::ChannelAdded(info));
        self.move_to(id, channel);
        Ok(())
    }

    fn move_to(&mut self, id: ClientId, channel: ChannelId) {
        let Some(member) = self.members.get_mut(&id) else { return };
        let from = std::mem::replace(&mut member.info.channel, channel);
        self.changed();
        self.broadcast(ServerMessage::ClientMoved { client: id, channel });
        self.tidy(from);
    }

    /// Removes a temporary channel after its last user left.
    fn tidy(&mut self, channel: ChannelId) {
        if self.channels.get(&channel).is_some_and(|c| c.info.temporary) && self.population(channel) == 0 {
            self.channels.remove(&channel);
            self.broadcast(ServerMessage::ChannelRemoved { channel });
        }
    }

    /// Passes on voice secrets, which only their receivers can read.
    pub fn share_secrets(&self, from: ClientId, secrets: Vec<(ClientId, Vec<u8>)>) {
        let Some(channel) = self.members.get(&from).map(|m| m.info.channel) else { return };
        for (id, secret) in secrets {
            if let Some(member) = self.members.get(&id).filter(|m| m.info.channel == channel) {
                member.post(Arc::new(ServerMessage::VoiceSecret { from, secret }));
            }
        }
    }

    pub fn set_status(&mut self, id: ClientId, mic_muted: bool, deafened: bool) {
        if let Some(member) = self.members.get_mut(&id) {
            member.info.mic_muted = mic_muted;
            member.info.deafened = deafened;
            self.changed();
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
            self.changed();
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
            let before = std::mem::replace(&mut member.session.lossy, lossy);
            if before != lossy {
                self.changed();
            }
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
