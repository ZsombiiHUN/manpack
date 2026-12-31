// SPDX-License-Identifier: MPL-2.0
//! What only people with rights may do. Everything here first asks whether they may.

use crate::bans::{Ban, household};
use crate::config::{Channel as ChannelConfig, Config, Person as PersonConfig, Role};
use crate::output::log;
use crate::state::{Password, Person, State};
use manpack_proto::*;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

/// People with roles
const MAX_PEOPLE: usize = 5000;
/// A ban for longer than ten years is one for good.
const LONGEST_BAN: u64 = 10 * 365 * 86_400;

type Answer = Result<(), &'static str>;

const NOT_ALLOWED: &str = "Your role does not allow that.";
const NO_CHANNEL: &str = "That channel does not exist.";

impl State {
    pub fn may(&self, id: ClientId, right: Rights) -> bool {
        self.members.get(&id).is_some_and(|m| self.info.rights(m.info.role).has(right))
    }

    /// Whoever wants something, if they may do it
    fn allowed(&self, id: ClientId, right: Rights) -> Result<ClientInfo, &'static str> {
        let member = self.members.get(&id).ok_or("")?;
        if self.info.rights(member.info.role).has(right) { Ok(member.info.clone()) } else { Err(NOT_ALLOWED) }
    }

    /// The same, and whoever it is about, who must have a lower role
    fn allowed_to(
        &self,
        id: ClientId,
        right: Rights,
        client: ClientId,
    ) -> Result<(ClientInfo, ClientInfo), &'static str> {
        let by = self.allowed(id, right)?;
        let target = self.members.get(&client).filter(|m| self.sees(&by, m.info.channel)).ok_or("They have left.")?;
        if !self.info.outranks(by.role, target.info.role) {
            return Err("You can do that only to people with a lower role.");
        }
        Ok((by, target.info.clone()))
    }

    pub fn move_clients(&mut self, id: ClientId, clients: &[ClientId], channel: ChannelId) -> Answer {
        let by = self.allowed(id, Rights::MOVE)?;
        let (name, locked) = match self.channels.get(&channel) {
            Some(c) if self.sees(&by, channel) => (c.info.name.clone(), c.info.has_password),
            _ => return Err(NO_CHANNEL),
        };
        let mut answer = Ok(());
        let mut done = HashSet::new();
        for client in clients.iter().filter(|c| done.insert(**c)) {
            let Some(info) = self.members.get(client).map(|m| &m.info).filter(|c| self.sees(&by, c.channel)) else {
                continue;
            };
            if info.channel == channel {
                continue;
            }
            if self.info.outranks(info.role, by.role) {
                answer = Err("You cannot move people with a higher role.");
                continue;
            }
            // The right to move others does not open doors for oneself
            if *client == id && locked && !self.may(id, Rights::ENTER) {
                answer = Err("You need the password of that channel. Click it to join.");
                continue;
            }
            if self.is_full(channel) && !self.may(id, Rights::ENTER) {
                answer = Err("That channel is full.");
                break;
            }
            self.move_to(*client, channel);
            if *client != id {
                self.notice(*client, &format!("{} moved you to {name}.", by.name));
            }
        }
        answer
    }

    pub fn silence(&mut self, id: ClientId, client: ClientId, silenced: bool) -> Answer {
        let (by, target) = self.allowed_to(id, Rights::MUTE, client)?;
        if silenced {
            self.silenced.insert(target.uid.clone());
        } else {
            self.silenced.remove(&target.uid);
        }
        let Some(member) = self.members.get_mut(&client) else { return Ok(()) };
        member.info.silenced = silenced;
        let status = member.info.status;
        self.changed();
        self.tell_about(target.channel, ServerMessage::ClientStatus { client, status, silenced });
        let what = if silenced { "muted you for everyone" } else { "lets everyone hear you again" };
        self.notice(client, &format!("{} {what}.", by.name));
        log(format!("{} {} {}", by.name, if silenced { "muted" } else { "unmuted" }, target.name));
        Ok(())
    }

    fn throw_out(&mut self, target: &ClientInfo, what: &str, by: &str, reason: &str) {
        let mut text = format!("{what} by {by}");
        if !reason.is_empty() {
            text = format!("{text}: {reason}");
        }
        log(format!("{} ({}) was {text}", target.name, target.uid));
        if let Some(member) = self.members.get(&target.id) {
            member.session.connection.close(CLOSE_REMOVED.into(), text.as_bytes());
        }
        self.leave(target.id);
    }

    pub fn kick(&mut self, id: ClientId, client: ClientId, mut reason: String) -> Answer {
        let (by, target) = self.allowed_to(id, Rights::KICK, client)?;
        tidy(&mut reason, MAX_REASON);
        self.throw_out(&target, "kicked", &by.name, reason.trim());
        Ok(())
    }

    pub fn ban(&mut self, id: ClientId, client: ClientId, mut reason: String, seconds: Option<u64>) -> Answer {
        let (by, target) = self.allowed_to(id, Rights::BAN, client)?;
        tidy(&mut reason, MAX_REASON);
        let seconds = seconds.filter(|s| *s < LONGEST_BAN);
        let address = self.members.get(&client).map(|m| household(m.session.address()));
        // Banning the address would hit them too, or everybody where a proxy hides the real addresses
        let address = address.filter(|a| self.neighbours(*a).all(|m| m.info.id == client));
        self.bans.add(Ban {
            uid: target.uid.clone(),
            name: target.name.clone(),
            by: by.name.clone(),
            reason: reason.trim().to_owned(),
            until: seconds.map(|s| unix_time() + s),
            address,
        });
        let what = seconds.map_or("banned".to_owned(), |s| format!("banned for {}", duration_text(s)));
        self.throw_out(&target, &what, &by.name, reason.trim());
        self.list_bans(id)
    }

    pub fn unban(&mut self, id: ClientId, uid: &str) -> Answer {
        let by = self.allowed(id, Rights::BAN)?;
        log(format!("{} lifted the ban of {uid:?}", by.name));
        self.bans.remove(uid);
        self.list_bans(id)
    }

    pub fn list_bans(&self, id: ClientId) -> Answer {
        self.allowed(id, Rights::BAN)?;
        if let Some(member) = self.members.get(&id) {
            member.post(Arc::new(ServerMessage::Bans(self.bans.list())));
        }
        Ok(())
    }

    // ------------------------------------------------------------ channels

    pub fn edit_channel(&mut self, id: ClientId, mut info: ChannelInfo, password: NewPassword) -> Answer {
        let by = self.allowed(id, Rights::CHANNELS)?;
        let old = self.channels.get(&info.id).filter(|_| self.sees(&by, info.id)).map(|c| c.info.clone());
        if old.is_none() && info.id != 0 {
            return Err(NO_CHANNEL);
        }
        info.name = nickname(&info.name).ok_or("That channel name is not allowed.")?;
        tidy(&mut info.topic, MAX_TOPIC);
        info.bitrate = info.bitrate.clamp(16_000, 128_000);
        let known = |role: RoleId| role == 0 || self.info.roles.iter().any(|r| r.id == role);
        if !known(info.visible_to) || !known(info.speak_from) {
            return Err("That role does not exist any more.");
        }
        if !self.info.reaches(by.role, info.visible_to) {
            return Err("You cannot hide a channel from yourself.");
        }
        self.check_name(info.id, info.parent, &info.name)?;
        self.check_place(&by, &info)?;
        let Some(old) = old else {
            info.temporary = false;
            let mut secret = Password::default();
            secret.change(password);
            let name = info.name.clone();
            let mut new = 0;
            self.reshape(|state| new = state.add_channel(info, secret).id);
            // Where nothing is hidden, nobody has heard of it yet
            self.announce(new);
            log(format!("{} made the channel {name}", by.name));
            return self.save();
        };
        (info.temporary, info.position) = (old.temporary, old.position);
        if info.parent != old.parent {
            info.position = self.channels.values().map(|c| c.info.position).max().unwrap_or(0) + 1;
        }
        let channel = info.id;
        let first = self.first_channel() == Some(channel) && self.inside(0).len() == 1;
        if first && (info.visible_to != 0 || info.parent != 0) {
            return Err("Newcomers need a channel that everybody can see.");
        }
        let mut old_password = Password::default();
        self.reshape(|state| {
            if let Some(c) = state.channels.get_mut(&channel) {
                old_password = c.password.clone();
                c.password.change(password);
                info.has_password = c.password.key.is_some();
                c.info = info;
            }
        });
        if self.first_channel().is_none() {
            self.reshape(|state| {
                if let Some(c) = state.channels.get_mut(&channel) {
                    (c.info, c.password) = (old, old_password);
                }
            });
            self.announce(channel);
            return Err("Newcomers need a channel that everybody can see.");
        }
        self.announce(channel);
        log(format!("{} changed the channel {channel}", by.name));
        self.save()
    }

    fn announce(&self, channel: ChannelId) {
        if let Some(c) = self.channels.get(&channel) {
            self.tell_about(channel, ServerMessage::ChannelAdded(c.info.clone()));
        }
    }

    /// Whether a channel can be inside the one it asks for.
    fn check_place(&self, by: &ClientInfo, info: &ChannelInfo) -> Answer {
        let Some(parent) = self.channels.get(&info.parent) else {
            return if info.parent == 0 { Ok(()) } else { Err(NO_CHANNEL) };
        };
        if !self.sees(by, info.parent) {
            return Err(NO_CHANNEL);
        }
        if parent.info.temporary {
            return Err("A temporary channel cannot contain others.");
        }
        if info.id != 0 && self.upwards(info.parent).any(|c| c.id == info.id) {
            return Err("A channel cannot be inside itself.");
        }
        let levels = |id: ChannelId| self.upwards(id).count();
        let below = match info.id {
            0 => 1,
            id => self.tree(id).into_iter().map(levels).max().unwrap_or(levels(id)) + 1 - levels(id),
        };
        if levels(info.parent) + below > MAX_DEPTH {
            return Err("Channels cannot be nested any deeper.");
        }
        Ok(())
    }

    pub fn remove_channel(&mut self, id: ClientId, channel: ChannelId) -> Answer {
        let by = self.allowed(id, Rights::CHANNELS)?;
        let name = match self.channels.get(&channel) {
            Some(c) if self.sees(&by, channel) => c.info.name.clone(),
            _ => return Err(NO_CHANNEL),
        };
        let mut doomed = self.tree(channel);
        doomed.insert(0, channel);
        let open = |c: &ChannelInfo| c.id != channel && c.parent == 0 && c.visible_to == 0 && !c.temporary;
        let mut shelters: Vec<_> = self.channels.values().map(|c| &c.info).filter(|c| open(c)).collect();
        shelters.sort_by_key(|c| c.position);
        let shelter = shelters.first().ok_or("Newcomers need a channel that everybody can see.")?.id;
        let people: Vec<_> =
            self.members.values().filter(|m| doomed.contains(&m.info.channel)).map(|m| m.info.id).collect();
        for client in people {
            self.move_to(client, shelter);
            self.notice(client, &format!("{} removed the channel {name}.", by.name));
        }
        // Inner ones first. Temporary ones are gone already.
        for channel in doomed.into_iter().rev() {
            if self.channels.contains_key(&channel) {
                self.drop_channel(channel);
            }
        }
        self.reshape(|_| {});
        log(format!("{} removed the channel {name}", by.name));
        self.save()
    }

    pub fn shift_channel(&mut self, id: ClientId, channel: ChannelId, up: bool) -> Answer {
        let by = self.allowed(id, Rights::CHANNELS)?;
        if !self.sees(&by, channel) {
            return Err(NO_CHANNEL);
        }
        let parent = self.channels.get(&channel).ok_or(NO_CHANNEL)?.info.parent;
        let mut row = self.inside(parent);
        // Jumping over one that they cannot see would look as if nothing had happened
        row.retain(|c| self.sees(&by, *c));
        if up {
            row.reverse();
        }
        let Some(neighbour) = row.iter().skip_while(|c| **c != channel).nth(1).copied() else { return Ok(()) };
        let position = |state: &Self, id| state.channels.get(&id).map_or(0, |c| c.info.position);
        let places = [(channel, position(self, neighbour)), (neighbour, position(self, channel))];
        for (channel, position) in places {
            if let Some(c) = self.channels.get_mut(&channel) {
                c.info.position = position;
            }
            self.announce(channel);
        }
        self.save()
    }

    // ------------------------------------------------------------ the server and its roles

    pub fn edit_server(&mut self, id: ClientId, mut info: ServerInfo, password: NewPassword) -> Answer {
        let by = self.allowed(id, Rights::SERVER)?;
        info.tidy();
        if info.name.trim().is_empty() || info.max_clients == 0 {
            return Err("The server needs a name and room for somebody.");
        }
        self.password.change(password);
        self.info = ServerInfo {
            has_password: self.password.key.is_some(),
            roles: std::mem::take(&mut self.info.roles),
            ..info
        };
        self.broadcast(ServerMessage::Server(self.info.clone()));
        log(format!("{} changed the server's settings", by.name));
        self.save()
    }

    pub fn edit_roles(&mut self, id: ClientId, mut roles: Vec<RoleInfo>) -> Answer {
        let by = self.allowed(id, Rights::SERVER)?;
        let old = &self.info.roles;
        let rank = self.info.rank(by.role);
        let own_rights = self.info.rights(by.role);
        if !(2..=MAX_ROLES).contains(&roles.len()) {
            return Err("There can be 2 to 32 roles.");
        }
        let mut next = old.iter().map(|r| r.id).max().unwrap_or(0).checked_add(1);
        let mut ids = HashSet::new();
        for role in &mut roles {
            role.name = nickname(&role.name).ok_or("That role name is not allowed.")?;
            if usize::from(role.icon) >= ROLE_ICONS.len() {
                role.icon = 0;
            }
            if role.id == 0 {
                role.id = next.ok_or("There were too many roles.")?;
                next = role.id.checked_add(1);
            } else if !old.iter().any(|r| r.id == role.id) {
                return Err("Somebody else has changed the roles. Try again.");
            }
            if !ids.insert(role.id) {
                return Err("A role cannot be there twice.");
            }
        }
        for (n, role) in roles.iter().enumerate() {
            if roles.iter().take(n).any(|other| same_name(&other.name, &role.name)) {
                return Err("There are two roles with that name.");
            }
        }
        // Else those who had none, or nobody, would suddenly have the rights of another role
        let ends = |roles: &[RoleInfo]| (roles.first().map(|r| r.id), roles.last().map(|r| r.id));
        if ends(&roles) != ends(old) {
            return Err("The first and the last role must stay where they are.");
        }
        if rank > 0 {
            let above = |roles: &[RoleInfo]| roles.iter().take(rank + 1).cloned().collect::<Vec<_>>();
            if above(&roles) != above(old) {
                return Err("You can change only roles below your own.");
            }
            if roles.iter().skip(rank + 1).any(|role| {
                let before = old.iter().find(|r| r.id == role.id).map_or(Rights::NONE, |r| r.rights);
                !own_rights.has(role.rights.without(before))
            }) {
                return Err("You cannot give rights that you do not have.");
            }
        }
        let everything = Rights::NAMED.iter().fold(Rights::NONE, |all, (_, right)| all.with(*right));
        for (n, role) in roles.iter_mut().enumerate() {
            role.rights = if n == 0 { Rights::ALL } else { Rights(role.rights.0 & everything.0) };
        }
        self.reshape(|state| state.use_roles(roles));
        self.broadcast(ServerMessage::Server(self.info.clone()));
        log(format!("{} changed the roles", by.name));
        self.save()
    }

    /// Whoever had a role that is gone falls back to the last one. What was reserved for it goes to the next higher one.
    fn use_roles(&mut self, roles: Vec<RoleInfo>) {
        let old = std::mem::replace(&mut self.info.roles, roles);
        let kept: HashSet<RoleId> = self.info.roles.iter().map(|r| r.id).collect();
        let mut heir = self.highest_role();
        let mut heirs = BTreeMap::new();
        for role in old {
            if kept.contains(&role.id) {
                heir = role.id;
            } else {
                heirs.insert(role.id, heir);
            }
        }
        for channel in self.channels.values_mut() {
            for role in [&mut channel.info.visible_to, &mut channel.info.speak_from] {
                *role = heirs.get(role).copied().unwrap_or(*role);
            }
        }
        self.people.retain(|_, p| kept.contains(&p.role));
        let gone: Vec<_> = self.members.values().filter(|m| !kept.contains(&m.info.role)).map(|m| m.info.id).collect();
        for id in gone {
            self.tell_role(id, self.lowest_role());
        }
        for channel in heirs.is_empty().then(Vec::new).unwrap_or_else(|| self.tree(0)) {
            self.announce(channel);
        }
    }

    fn tell_role(&mut self, client: ClientId, role: RoleId) {
        if let Some(member) = self.members.get_mut(&client) {
            member.info.role = role;
            let channel = member.info.channel;
            self.tell_about(channel, ServerMessage::ClientRole { client, role });
        }
    }

    pub fn list_people(&self, id: ClientId) -> Answer {
        self.allowed(id, Rights::ROLES)?;
        let person = |(uid, p): (&String, &Person)| PersonInfo { uid: uid.clone(), name: p.name.clone(), role: p.role };
        if let Some(member) = self.members.get(&id) {
            member.post(Arc::new(ServerMessage::People(self.people.iter().map(person).collect())));
        }
        Ok(())
    }

    pub fn set_role(&mut self, id: ClientId, uid: &str, role: RoleId) -> Answer {
        let by = self.allowed(id, Rights::ROLES)?;
        if by.uid == uid {
            return Err("You cannot change your own role.");
        }
        if !self.info.roles.iter().any(|r| r.id == role) {
            return Err("That role does not exist any more.");
        }
        let known = self.people.contains_key(uid) || self.members.values().any(|m| m.info.uid == uid);
        if !known {
            return Err("Nobody with that user ID is here or has a role.");
        }
        let lower = |role| self.info.outranks(by.role, role);
        if by.role != self.highest_role() && !(lower(role) && lower(self.role_of(uid))) {
            return Err("You can give only roles below your own, to people with a lower role.");
        }
        self.give_role(uid, role)?;
        log(format!("{} gave {uid} the role {role}", by.name));
        self.list_people(id)?;
        self.save()
    }

    fn give_role(&mut self, uid: &str, role: RoleId) -> Answer {
        let member = self.members.values().find(|m| m.info.uid == uid).map(|m| (m.info.id, m.info.name.clone()));
        if role == self.lowest_role() {
            self.people.remove(uid);
        } else {
            if self.people.len() >= MAX_PEOPLE && !self.people.contains_key(uid) {
                return Err("Too many people have a role.");
            }
            let before = self.people.get(uid).map(|p| p.name.clone());
            let name = member.as_ref().map(|(_, name)| name.clone()).or(before).unwrap_or_default();
            self.people.insert(uid.to_owned(), Person { name, role });
        }
        if let Some((client, _)) = member {
            self.reshape(|state| state.tell_role(client, role));
            if let Some(role) = self.info.role(role) {
                self.notice(client, &format!("Your role is {} now.", role.name));
            }
        }
        Ok(())
    }

    pub fn use_admin_key(&mut self, id: ClientId, key: &str) -> Answer {
        if self.admin_key.is_none() || self.admin_key.as_deref() != Some(key.trim()) {
            return Err("That is not this server's admin key. It is valid only until somebody is an admin.");
        }
        let Some(member) = self.members.get(&id).map(|m| m.info.clone()) else { return Ok(()) };
        self.give_role(&member.uid, self.highest_role())?;
        self.admin_key = None;
        log(format!("{} ({}) used the admin key", member.name, member.uid));
        self.save()
    }

    // ------------------------------------------------------------ the settings file

    fn role_name(&self, id: RoleId) -> String {
        self.info.roles.iter().find(|r| r.id == id).map_or_default(|r| r.name.clone())
    }

    fn channel_config(&self, parent: ChannelId) -> Vec<ChannelConfig> {
        let channels = self.inside(parent).into_iter().filter_map(|id| self.channels.get(&id));
        channels
            .filter(|c| !c.info.temporary)
            .map(|c| {
                let (password, password_key) = written(&c.password);
                ChannelConfig {
                    name: c.info.name.clone(),
                    topic: c.info.topic.clone(),
                    password,
                    password_key,
                    bitrate: c.info.bitrate,
                    max_clients: c.info.max_clients,
                    visible_to: self.role_name(c.info.visible_to),
                    speak_from: self.role_name(c.info.speak_from),
                    push_to_talk: c.info.push_to_talk,
                    away: c.info.away,
                    channels: self.channel_config(c.info.id),
                }
            })
            .collect()
    }

    pub fn config(&self) -> Config {
        let (password, password_key) = written(&self.password);
        let names = |rights: Rights| {
            Rights::NAMED.iter().filter(|(_, r)| rights.has(*r)).map(|(name, _)| (*name).to_owned()).collect()
        };
        let role = |(n, r): (usize, &RoleInfo)| Role {
            name: r.name.clone(),
            icon: ROLE_ICONS.get(usize::from(r.icon)).copied().unwrap_or("none").to_owned(),
            rights: if n == 0 { Vec::new() } else { names(r.rights) },
        };
        let person = |(uid, p): (&String, &Person)| PersonConfig {
            uid: uid.clone(),
            name: p.name.clone(),
            role: self.role_name(p.role),
        };
        Config {
            name: self.info.name.clone(),
            welcome: self.info.welcome.clone(),
            password,
            password_key,
            max_clients: self.info.max_clients,
            temporary_channels: self.info.temporary_channels,
            away_minutes: self.info.away_minutes,
            admins: Vec::new(),
            roles: self.info.roles.iter().enumerate().map(role).collect(),
            people: self.people.iter().map(person).collect(),
            channels: self.channel_config(0),
            ..self.base.clone()
        }
    }

    /// Writes the settings file, unless somebody has changed it since: their work would be lost.
    fn save(&mut self) -> Answer {
        let Some(path) = self.base.file.clone() else { return Ok(()) };
        let text = self.config().to_text();
        if std::fs::read_to_string(&path).is_ok_and(|now| now != self.file_text) {
            log(format!("{} was changed by hand, so changes from the app are not saved.", path.display()));
            return Err(
                "That works now, but it is not saved: somebody has changed the server's settings file since the \
                        server started. Restart the server first.",
            );
        }
        let temporary = path.with_extension("tmp");
        let written = std::fs::write(&temporary, &text)
            .and_then(|()| std::fs::set_permissions(&temporary, std::fs::metadata(&path)?.permissions()))
            .and_then(|()| std::fs::rename(&temporary, &path));
        if let Err(e) = written {
            log(format!("Could not save {}: {e}", path.display()));
            return Err("That works now, but the server could not save it. Its log says why.");
        }
        self.file_text = text;
        Ok(())
    }
}

/// The password as text, or else its key
fn written(password: &Password) -> (String, String) {
    match &password.key {
        Some(key) if password.written.is_empty() => (String::new(), key.to_hex()),
        _ => (password.written.clone(), String::new()),
    }
}
