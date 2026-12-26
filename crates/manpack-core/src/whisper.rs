// SPDX-License-Identifier: MPL-2.0
//! Talking to chosen people wherever they are on the server.

use crate::hotkey::Binding;
use crate::shared::Model;
use manpack_proto::{ChannelId, ClientId, MAX_WHISPER, Rights, WHISPERS, same_name};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// How many whispers people can set up. The last stream is for answering.
pub const OWN_WHISPERS: usize = WHISPERS as usize - 1;
pub const REPLY: u8 = WHISPERS;

/// Whom a whisper is for. Goes by names, since numbers are different on every server and after every restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhisperTarget {
    Everyone,
    /// With this role or a higher one
    Role(String),
    /// With the channels inside it
    Channel(String),
    Person {
        uid: String,
        name: String,
    },
}

/// One whisper key and whom it reaches
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Whisper {
    pub key: Binding,
    pub targets: Vec<WhisperTarget>,
}

impl Model {
    /// This channel, the one it is in, and so on. Ends even if a server describes a circle.
    fn upwards(&self, channel: ChannelId) -> impl Iterator<Item = &manpack_proto::ChannelInfo> {
        let find = |id| self.channels.iter().find(move |c| c.id == id);
        std::iter::successors(find(channel), move |c| find(c.parent)).take(manpack_proto::MAX_DEPTH)
    }

    /// Whether somebody else knows of a channel. The same rule as on the server.
    fn seen_by(&self, viewer: &manpack_proto::ClientInfo, channel: ChannelId) -> bool {
        self.upwards(channel).all(|c| {
            self.server.reaches(viewer.role, c.visible_to) || self.upwards(viewer.channel).any(|own| own.id == c.id)
        })
    }

    /// Everybody whom a whisper to these reaches right now
    pub fn whisper_listeners(&self, targets: &[WhisperTarget]) -> BTreeSet<ClientId> {
        let Some(own) = self.clients.get(&self.own_id).map(|c| &c.info) else { return BTreeSet::new() };
        if !self.may(Rights::WHISPER) {
            return BTreeSet::new();
        }
        let meant = |c: &manpack_proto::ClientInfo| {
            targets.iter().any(|target| match target {
                WhisperTarget::Everyone => true,
                WhisperTarget::Role(name) => {
                    let role = self.server.roles.iter().find(|r| same_name(&r.name, name));
                    role.is_some_and(|r| self.server.reaches(c.role, r.id))
                }
                WhisperTarget::Channel(name) => self.upwards(c.channel).any(|c| same_name(&c.name, name)),
                WhisperTarget::Person { uid, .. } => *uid == c.uid,
            })
        };
        let others = self.clients.values().map(|c| &c.info).filter(|c| c.id != own.id && c.status.whispers);
        others.filter(|c| meant(c) && self.seen_by(c, own.channel)).map(|c| c.id).take(MAX_WHISPER).collect()
    }
}
