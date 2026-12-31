// SPDX-License-Identifier: MPL-2.0
//! Who is where on the server, who hears whom, and who knows what. What people with rights may change is in
//! [`mod@crate::manage`].

use crate::bans::{Bans, household};
use crate::config::{icon, rights};
use crate::{Config, Error};
use manpack_proto::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Release};
use tokio::sync::mpsc;

pub struct Session {
    pub connection: quinn::Connection,
    pub queue: mpsc::Sender<Arc<ServerMessage>>,
    /// Clients this one does not want to hear in the channel.
    pub muted: HashSet<ClientId>,
    /// Who hears each whisper, by stream
    pub whispers: BTreeMap<u8, Vec<ClientId>>,
    /// Where they were before they went away
    pub came_from: Option<ChannelId>,
    /// The way to this client loses packets.
    pub lossy: bool,
    /// Their app knows the messages up to this minor version of the protocol.
    minor: u16,
}

impl Session {
    pub fn new(connection: quinn::Connection, queue: mpsc::Sender<Arc<ServerMessage>>, minor: u16) -> Self {
        let (muted, whispers) = (HashSet::new(), BTreeMap::new());
        Self { connection, queue, muted, whispers, came_from: None, lossy: false, minor }
    }

    pub fn address(&self) -> IpAddr {
        self.connection.remote_address().ip()
    }
}

/// Every password in the settings, and what it becomes on this server
pub type Passwords = HashMap<String, PasswordKey>;

/// Why somebody may not enter a channel
pub enum Refusal {
    WrongPassword,
    Other(&'static str),
}

/// Who somebody proved to be at login.
pub struct User {
    pub name: String,
    pub uid: String,
    pub public_key: [u8; 32],
    pub voice_key: VoiceKey,
}

#[derive(Clone, Default)]
pub struct Password {
    /// As in the settings file; empty if it was set in the app, which does not tell
    pub written: String,
    pub key: Option<PasswordKey>,
}

impl Password {
    pub fn new(written: &str, key: &str, passwords: &Passwords) -> Self {
        match PasswordKey::from_hex(key) {
            Some(key) => Self { written: String::new(), key: Some(key) },
            None => Self { written: written.to_owned(), key: passwords.get(written).copied() },
        }
    }

    pub fn change(&mut self, new: NewPassword) {
        match new {
            NewPassword::Keep => {}
            NewPassword::Remove => *self = Self::default(),
            NewPassword::Set(key) => *self = Self { written: String::new(), key: Some(key) },
        }
    }
}

pub struct Channel {
    pub info: ChannelInfo,
    pub password: Password,
}

pub struct Member {
    pub info: ClientInfo,
    pub session: Session,
}

impl Member {
    pub fn post(&self, message: Arc<ServerMessage>) {
        if message.since() > self.session.minor {
            return;
        }
        if let Err(mpsc::error::TrySendError::Full(_)) = self.session.queue.try_send(message) {
            self.session.connection.close(CLOSE_ABUSE.into(), b"client too slow");
        }
    }
}

pub struct Person {
    pub name: String,
    pub role: RoleId,
}

pub struct State {
    /// The settings that can only be changed in the file
    pub base: Config,
    /// The settings file as we know it
    pub file_text: String,
    pub info: ServerInfo,
    pub password: Password,
    pub channels: BTreeMap<ChannelId, Channel>,
    last_channel: ChannelId,
    /// Some channel is hidden from somebody
    secret: bool,
    /// By UID, everybody with another role than the last one
    pub people: BTreeMap<String, Person>,
    /// Makes its user an admin, while there is none
    pub admin_key: Option<String>,
    /// By UID, so that coming back does not help
    pub silenced: HashSet<String>,
    pub bans: Bans,
    pub members: BTreeMap<ClientId, Member>,
    last_id: ClientId,
    /// Counts up whenever `listeners` may have changed
    changes: Arc<AtomicU64>,
}

impl State {
    pub fn new(config: &Config, passwords: &Passwords) -> Result<Self, Error> {
        let mut roles = Vec::new();
        for (role, id) in config.roles.iter().zip(1..) {
            let (name, icon) = (role.name.clone(), icon(&role.icon).unwrap_or(0));
            roles.push(RoleInfo { id, name, icon, rights: rights(&role.rights)? });
        }
        if let Some(first) = roles.first_mut() {
            first.rights = Rights::ALL;
        }
        let info = ServerInfo {
            name: config.name.clone(),
            welcome: config.welcome.clone(),
            has_password: !config.password.is_empty() || !config.password_key.is_empty(),
            max_clients: config.max_clients,
            temporary_channels: config.temporary_channels,
            away_minutes: config.away_minutes,
            roles,
        };
        let file_text = config.file.as_ref().map(std::fs::read_to_string).transpose()?.unwrap_or_default();
        let mut state = Self {
            password: Password::new(&config.password, &config.password_key, passwords),
            bans: Bans::load(config.ban_file.clone())?,
            base: config.clone(),
            file_text,
            info,
            channels: BTreeMap::new(),
            last_channel: 0,
            secret: false,
            people: BTreeMap::new(),
            admin_key: None,
            silenced: HashSet::new(),
            members: BTreeMap::new(),
            last_id: 0,
            changes: Arc::default(),
        };
        let lowest = state.lowest_role();
        for person in &config.people {
            let role = state.role_called(&person.role);
            if role != lowest {
                state.people.insert(person.uid.clone(), Person { name: person.name.clone(), role });
            }
        }
        let highest = state.highest_role();
        for uid in &config.admins {
            let name = state.people.remove(uid).map_or_default(|p| p.name);
            state.people.insert(uid.clone(), Person { name, role: highest });
        }
        if !state.people.values().any(|p| p.role == highest) {
            state.admin_key = Some(random_key());
        }
        state.add_channels(&config.channels, 0, passwords);
        state.look_for_secrets();
        Ok(state)
    }

    pub fn highest_role(&self) -> RoleId {
        self.info.roles.first().map_or(0, |r| r.id)
    }

    pub fn lowest_role(&self) -> RoleId {
        self.info.roles.last().map_or(0, |r| r.id)
    }

    /// 0 for an empty name
    fn role_called(&self, name: &str) -> RoleId {
        self.info.roles.iter().find(|r| r.name == name).map_or(0, |r| r.id)
    }

    pub fn role_of(&self, uid: &str) -> RoleId {
        self.people.get(uid).map_or(self.lowest_role(), |p| p.role)
    }

    fn add_channels(&mut self, channels: &[crate::Channel], parent: ChannelId, passwords: &Passwords) {
        for c in channels {
            let info = ChannelInfo {
                parent,
                name: c.name.clone(),
                topic: c.topic.clone(),
                max_clients: c.max_clients,
                bitrate: c.bitrate,
                visible_to: self.role_called(&c.visible_to),
                speak_from: self.role_called(&c.speak_from),
                push_to_talk: c.push_to_talk,
                away: c.away,
                ..ChannelInfo::default()
            };
            let id = self.add_channel(info, Password::new(&c.password, &c.password_key, passwords)).id;
            self.add_channels(&c.channels, id, passwords);
        }
    }

    /// Gives it a number, and the last place.
    pub fn add_channel(&mut self, mut info: ChannelInfo, password: Password) -> ChannelInfo {
        self.last_channel += 1;
        info.id = self.last_channel;
        info.position = self.channels.values().map(|c| c.info.position).max().unwrap_or(0) + 1;
        info.has_password = password.key.is_some();
        self.channels.insert(info.id, Channel { info: info.clone(), password });
        info
    }

    pub fn changes(&self) -> Arc<AtomicU64> {
        self.changes.clone()
    }

    pub fn changed(&self) {
        self.changes.fetch_add(1, Release);
    }

    pub fn population(&self, channel: ChannelId) -> usize {
        self.members.values().filter(|m| m.info.channel == channel).count()
    }

    pub fn is_full(&self, channel: ChannelId) -> bool {
        let limit = self.channels.get(&channel).map_or(0, |c| usize::from(c.info.max_clients));
        limit > 0 && self.population(channel) >= limit
    }

    /// The channels inside one, in order
    pub fn inside(&self, parent: ChannelId) -> Vec<ChannelId> {
        let mut found: Vec<_> = self.channels.values().filter(|c| c.info.parent == parent).map(|c| &c.info).collect();
        found.sort_by_key(|c| c.position);
        found.into_iter().map(|c| c.id).collect()
    }

    /// Those below `parent` as people see them, each before the ones inside it
    pub fn tree(&self, parent: ChannelId) -> Vec<ChannelId> {
        let mut children: HashMap<ChannelId, Vec<&ChannelInfo>> = HashMap::new();
        for channel in self.channels.values() {
            children.entry(channel.info.parent).or_default().push(&channel.info);
        }
        children.values_mut().for_each(|c| c.sort_by_key(|c| std::cmp::Reverse(c.position)));
        let mut waiting = children.remove(&parent).unwrap_or_default();
        let mut tree = Vec::new();
        while let Some(channel) = waiting.pop() {
            tree.push(channel.id);
            waiting.extend(children.remove(&channel.id).unwrap_or_default());
        }
        tree
    }

    /// This channel, the one it is in, and so on
    pub fn upwards(&self, channel: ChannelId) -> impl Iterator<Item = &ChannelInfo> {
        std::iter::successors(self.channels.get(&channel), |c| self.channels.get(&c.info.parent)).map(|c| &c.info)
    }

    /// Where everybody starts
    pub fn first_channel(&self) -> Option<ChannelId> {
        let open = |id: &ChannelId| self.channels.get(id).is_some_and(|c| c.info.visible_to == 0 && !c.info.temporary);
        self.inside(0).into_iter().find(open)
    }

    fn away_channel(&self) -> Option<ChannelId> {
        self.tree(0).into_iter().find(|id| self.channels.get(id).is_some_and(|c| c.info.away))
    }

    // ------------------------------------------------------------ who knows what

    fn look_for_secrets(&mut self) {
        self.secret = self.channels.values().any(|c| c.info.visible_to != 0);
    }

    /// Whether somebody may know of a channel and the people in it. Everybody knows where they are themselves.
    pub fn sees(&self, viewer: &ClientInfo, channel: ChannelId) -> bool {
        !self.secret
            || self.upwards(channel).all(|c| {
                self.info.reaches(viewer.role, c.visible_to) || self.upwards(viewer.channel).any(|own| own.id == c.id)
            })
    }

    /// Everything that somebody sees
    fn view(&self, viewer: &ClientInfo) -> HashSet<ChannelId> {
        self.channels.keys().copied().filter(|id| self.sees(viewer, *id)).collect()
    }

    /// Tells somebody about what appeared for them and what vanished, with something else in between.
    fn show_changes(&self, id: ClientId, before: &HashSet<ChannelId>, between: Option<Arc<ServerMessage>>) {
        let Some(member) = self.members.get(&id) else { return };
        let after = self.view(&member.info);
        let tree = self.tree(0);
        let people = |channel: ChannelId| {
            self.members.values().map(|m| &m.info).filter(move |c| c.channel == channel && c.id != id)
        };
        for channel in tree.iter().filter(|c| after.contains(c) && !before.contains(c)) {
            if let Some(channel) = self.channels.get(channel) {
                member.post(Arc::new(ServerMessage::ChannelAdded(channel.info.clone())));
            }
            people(*channel).for_each(|c| member.post(Arc::new(ServerMessage::ClientJoined(c.clone()))));
        }
        if let Some(message) = between {
            member.post(message);
        }
        for channel in tree.iter().rev().filter(|c| before.contains(c) && !after.contains(c)) {
            people(*channel).for_each(|c| member.post(Arc::new(ServerMessage::ClientLeft { client: c.id })));
            member.post(Arc::new(ServerMessage::ChannelRemoved { channel: *channel }));
        }
    }

    /// For changes after which people may see other channels than before.
    pub fn reshape(&mut self, change: impl FnOnce(&mut Self)) {
        self.reshape_with(None, change);
    }

    /// The same, when it is this channel that changes.
    pub fn reshape_channel(&mut self, channel: ChannelId, change: impl FnOnce(&mut Self)) {
        self.reshape_with(Some(channel), change);
    }

    fn reshape_with(&mut self, channel: Option<ChannelId>, change: impl FnOnce(&mut Self)) {
        let was_secret = self.secret;
        let views: Vec<_> = self.members.values().map(|m| (m.info.id, self.view(&m.info))).collect();
        change(self);
        self.look_for_secrets();
        if was_secret || self.secret {
            for (id, before) in &views {
                let Some(member) = self.members.get(id) else { continue };
                // After the channel it is in now has appeared, and before the one it was in vanishes
                let known = channel.filter(|c| before.contains(c) && self.sees(&member.info, *c));
                let changed = known.and_then(|c| self.channels.get(&c));
                let changed = changed.map(|c| Arc::new(ServerMessage::ChannelAdded(c.info.clone())));
                self.show_changes(*id, before, changed);
            }
        } else if let Some(channel) = channel {
            self.announce(channel);
        }
        self.changed();
    }

    pub fn broadcast(&self, message: ServerMessage) {
        let message = Arc::new(message);
        self.members.values().for_each(|member| member.post(message.clone()));
    }

    /// To everybody who may know what goes on in that channel
    pub fn tell_about(&self, channel: ChannelId, message: ServerMessage) {
        let message = Arc::new(message);
        for member in self.members.values().filter(|m| self.sees(&m.info, channel)) {
            member.post(message.clone());
        }
    }

    pub fn notice(&self, id: ClientId, text: &str) {
        if let Some(member) = self.members.get(&id) {
            member.post(Arc::new(ServerMessage::Notice(text.to_owned())));
        }
    }

    // ------------------------------------------------------------ coming and going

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
        let channel = self.first_channel().ok_or(Reject::Full)?;
        if self.members.len() >= self.info.max_clients.into() {
            return Err(Reject::Full);
        }
        let limit = usize::from(self.base.max_per_address);
        if limit > 0 && self.neighbours(household(session.address())).count() >= limit {
            return Err(Reject::Crowded);
        }
        let id = self.free_id();
        let info = ClientInfo {
            id,
            name: self.free_name(&name),
            role: self.role_of(&uid),
            silenced: self.silenced.contains(&uid),
            uid,
            public_key,
            voice_key,
            channel,
            status: Status::default(),
            data: BTreeMap::new(),
        };
        if let Some(person) = self.people.get_mut(&info.uid) {
            person.name.clone_from(&name);
        }
        self.tell_about(channel, ServerMessage::ClientJoined(info.clone()));
        let visible = self.view(&info);
        let others = self.members.values().map(|m| &m.info).filter(|c| visible.contains(&c.channel)).cloned();
        let clients = others.chain([info.clone()]).collect();
        let channels = self.tree(0).into_iter().filter(|id| visible.contains(id));
        let channels = channels.filter_map(|id| Some(self.channels.get(&id)?.info.clone())).collect();
        let member = Member { info, session };
        member.post(Arc::new(ServerMessage::Protocol { minor: PROTOCOL.minor }));
        member.post(Arc::new(ServerMessage::Welcome { you: id, server: self.info.clone(), channels, clients }));
        self.members.insert(id, member);
        self.changed();
        Ok(id)
    }

    /// Everybody from one address
    pub fn neighbours(&self, address: IpAddr) -> impl Iterator<Item = &Member> {
        self.members.values().filter(move |m| household(m.session.address()) == address)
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
        let taken = |name: &str| self.members.values().any(|m| same_name(&m.info.name, name));
        if !taken(wanted) {
            return wanted.to_owned();
        }
        (2..=self.members.len() + 2)
            .map(|n| format!("{wanted} ({n})"))
            .find(|name| !taken(name))
            .expect("one more name than there are people")
    }

    /// Returns the name of the client, or None if it had left already.
    pub fn leave(&mut self, id: ClientId) -> Option<String> {
        let member = self.members.remove(&id)?;
        for other in self.members.values_mut() {
            other.session.muted.remove(&id);
            // Somebody else may get this number
            other.session.whispers.values_mut().for_each(|clients| clients.retain(|c| *c != id));
        }
        self.changed();
        self.tell_about(member.info.channel, ServerMessage::ClientLeft { client: id });
        self.tidy(member.info.channel);
        Some(member.info.name)
    }

    /// Admins always get in: a ban may cover the address they share with somebody.
    pub fn is_banned(&self, uid: &str, address: IpAddr) -> Option<Reject> {
        if self.role_of(uid) == self.highest_role() {
            return None;
        }
        let ban = self.bans.find(uid, address)?;
        let left = ban.until.map(|until| until.saturating_sub(unix_time()));
        Some(Reject::Banned { reason: ban.reason.clone(), left })
    }

    /// Says why not if the channel does not let the client in.
    pub fn join_channel(
        &mut self,
        id: ClientId,
        channel: ChannelId,
        opens: impl Fn(Option<&PasswordKey>) -> bool,
    ) -> Result<(), Refusal> {
        let Some(member) = self.members.get(&id).map(|m| &m.info) else { return Ok(()) };
        let wanted = self.channels.get(&channel).filter(|_| self.sees(member, channel));
        let wanted = wanted.ok_or(Refusal::Other("That channel does not exist."))?;
        if member.channel == channel || self.may(id, Rights::ENTER) {
            self.move_to(id, channel);
            return Ok(());
        }
        if !opens(wanted.password.key.as_ref()) {
            return Err(Refusal::WrongPassword);
        }
        if self.is_full(channel) {
            return Err(Refusal::Other("That channel is full."));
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
        password: Option<PasswordKey>,
    ) -> Result<(), &'static str> {
        if !self.info.temporary_channels {
            return Err("This server does not allow new channels.");
        }
        if !self.may(id, Rights::CREATE) {
            return Err("Your role does not allow you to make channels.");
        }
        let Some(member) = self.members.get(&id).map(|m| &m.info) else { return Ok(()) };
        let bitrate = match self.channels.get(&parent).filter(|_| self.sees(member, parent)) {
            None if parent == 0 => crate::Channel::default().bitrate,
            None => return Err("That channel does not exist."),
            // Otherwise it would vanish under them
            Some(c) if c.info.temporary => return Err("A temporary channel cannot contain others."),
            Some(c) if c.info.has_password && member.channel != parent => return Err("Join that channel first."),
            Some(c) => c.info.bitrate,
        };
        if self.upwards(parent).count() >= MAX_DEPTH {
            return Err("Channels cannot be nested any deeper.");
        }
        self.check_name(0, parent, name)?;
        let info = ChannelInfo { parent, name: name.to_owned(), temporary: true, bitrate, ..ChannelInfo::default() };
        let info = self.add_channel(info, Password { written: String::new(), key: password });
        let channel = info.id;
        self.tell_about(channel, ServerMessage::ChannelAdded(info));
        self.move_to(id, channel);
        Ok(())
    }

    /// For a channel that is new (0) or gets another name or place.
    pub fn check_name(&self, channel: ChannelId, parent: ChannelId, name: &str) -> Result<(), &'static str> {
        let mut others = self.channels.values().map(|c| &c.info).filter(|c| c.id != channel && c.parent == parent);
        if others.any(|c| same_name(&c.name, name)) {
            return Err("There is a channel with that name already.");
        }
        if channel == 0 && self.channels.len() >= MAX_CHANNELS {
            return Err("This server has no room for more channels.");
        }
        Ok(())
    }

    pub fn move_to(&mut self, id: ClientId, channel: ChannelId) {
        let Some(from) = self.members.get(&id).map(|m| m.info.channel).filter(|from| *from != channel) else { return };
        let (mut saw, mut before) = (HashSet::new(), HashSet::new());
        if self.secret {
            saw.extend(self.members.values().filter(|m| self.sees(&m.info, from)).map(|m| m.info.id));
            before = self.members.get(&id).map_or_default(|m| self.view(&m.info));
        }
        let Some(member) = self.members.get_mut(&id) else { return };
        member.info.channel = channel;
        member.session.came_from = None;
        let joined = Arc::new(ServerMessage::ClientJoined(member.info.clone()));
        let left = Arc::new(ServerMessage::ClientLeft { client: id });
        let moved = Arc::new(ServerMessage::ClientMoved { client: id, channel });
        for other in self.members.values().filter(|m| m.info.id != id) {
            match (!self.secret || saw.contains(&other.info.id), self.sees(&other.info, channel)) {
                (true, true) => other.post(moved.clone()),
                (true, false) => other.post(left.clone()),
                (false, true) => other.post(joined.clone()),
                (false, false) => {}
            }
        }
        if self.secret {
            self.show_changes(id, &before, Some(moved));
        } else if let Some(member) = self.members.get(&id) {
            member.post(moved);
        }
        self.changed();
        self.tidy(from);
    }

    /// Removes a temporary channel after its last user left.
    fn tidy(&mut self, channel: ChannelId) {
        if self.channels.get(&channel).is_some_and(|c| c.info.temporary) && self.population(channel) == 0 {
            self.drop_channel(channel);
        }
    }

    /// Of an empty channel
    pub fn drop_channel(&mut self, channel: ChannelId) {
        self.tell_about(channel, ServerMessage::ChannelRemoved { channel });
        self.channels.remove(&channel);
    }

    // ------------------------------------------------------------ what everybody may do

    /// Whether they may whisper to somebody, or could if that person wanted.
    fn reaches(&self, from: &Member, to: &Member) -> bool {
        from.info.id != to.info.id
            && self.info.rights(from.info.role).has(Rights::WHISPER)
            // Whoever is not to know that somebody is here could not tell who whispers
            && self.sees(&from.info, to.info.channel)
            && self.sees(&to.info, from.info.channel)
    }

    /// Passes on voice secrets, which only their receivers can read.
    pub fn share_secrets(&self, from: ClientId, stream: u8, secrets: Vec<(ClientId, Vec<u8>)>) {
        let Some(talker) = self.members.get(&from) else { return };
        for (id, secret) in secrets.into_iter().filter(|(id, _)| *id != from) {
            let Some(member) = self.members.get(&id) else { continue };
            let meant = match stream {
                0 => member.info.channel == talker.info.channel,
                _ => {
                    talker.session.whispers.get(&stream).is_some_and(|w| w.contains(&id))
                        && self.reaches(talker, member)
                }
            };
            if meant {
                member.post(Arc::new(ServerMessage::VoiceSecret { from, stream, secret }));
            }
        }
    }

    pub fn set_whisper(&mut self, id: ClientId, stream: u8, mut clients: Vec<ClientId>) {
        if !self.may(id, Rights::WHISPER) {
            clients.clear();
        }
        clients.sort_unstable();
        clients.dedup();
        clients.retain(|c| self.members.contains_key(c));
        if let Some(member) = self.members.get_mut(&id) {
            member.session.whispers.insert(stream, clients);
            self.changed();
        }
    }

    pub fn set_status(&mut self, id: ClientId, status: Status) {
        let Some(member) = self.members.get_mut(&id) else { return };
        let before = std::mem::replace(&mut member.info.status, status);
        let (channel, silenced) = (member.info.channel, member.info.silenced);
        self.changed();
        self.tell_about(channel, ServerMessage::ClientStatus { client: id, status, silenced });
        match (before.away, status.away) {
            (false, true) => self.send_away(id),
            (true, false) => self.bring_back(id),
            _ => {}
        }
    }

    fn send_away(&mut self, id: ClientId) {
        let Some(from) = self.members.get(&id).map(|m| m.info.channel) else { return };
        if self.info.away_minutes == 0 {
            return;
        }
        let Some(to) = self.away_channel().filter(|to| *to != from) else { return };
        self.move_to(id, to);
        if let Some(member) = self.members.get_mut(&id) {
            member.session.came_from = Some(from);
        }
    }

    fn bring_back(&mut self, id: ClientId) {
        let Some(member) = self.members.get_mut(&id) else { return };
        if let Some(back) = member.session.came_from.take()
            && self.members.get(&id).is_some_and(|m| self.sees(&m.info, back))
            && self.channels.contains_key(&back)
            && !self.is_full(back)
        {
            self.move_to(id, back);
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
            if !data.contains_key(&plugin) && data.len() >= MAX_CLIENT_DATA_ENTRIES {
                return false;
            }
            data.insert(plugin.clone(), value.clone());
        }
        let channel = member.info.channel;
        self.tell_about(channel, ServerMessage::ClientData { client: id, plugin, value });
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
    pub fn listeners(&self, from: ClientId, stream: u8) -> Vec<(quinn::Connection, bool)> {
        let Some(talker) = self.members.get(&from).filter(|m| !m.info.silenced) else { return Vec::new() };
        let way = |m: &Member| (m.session.connection.clone(), m.session.lossy);
        if stream > 0 {
            let targets = talker.session.whispers.get(&stream).into_iter().flatten();
            let wants = |m: &&Member| m.info.status.whispers && !m.info.status.deafened && self.reaches(talker, m);
            return targets.filter_map(|id| self.members.get(id)).filter(wants).map(way).collect();
        }
        let channel = talker.info.channel;
        let may_speak = |c: &Channel| !c.info.away && self.info.reaches(talker.info.role, c.info.speak_from);
        if !self.channels.get(&channel).is_some_and(may_speak) {
            return Vec::new();
        }
        let hears = |m: &&Member| {
            m.info.id != from
                && m.info.channel == channel
                && !m.info.status.deafened
                && !m.session.muted.contains(&from)
        };
        self.members.values().filter(hears).map(way).collect()
    }
}
