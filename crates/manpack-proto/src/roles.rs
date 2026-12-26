// SPDX-License-Identifier: MPL-2.0
//! Who may do what on a server.

use crate::ServerInfo;
use crate::text::tidy;
use serde::{Deserialize, Serialize};

pub type RoleId = u16;

/// A set of rights. Bits that this version does not know have no meaning.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rights(pub u32);

impl Rights {
    pub const NONE: Self = Self(0);
    pub const ALL: Self = Self(u32::MAX);
    pub const KICK: Self = Self(1);
    pub const BAN: Self = Self(1 << 1);
    /// Put others into another channel
    pub const MOVE: Self = Self(1 << 2);
    /// Silence somebody for everyone
    pub const MUTE: Self = Self(1 << 3);
    /// Make, change and remove permanent channels
    pub const CHANNELS: Self = Self(1 << 4);
    /// Join channels that are full or have a password
    pub const ENTER: Self = Self(1 << 5);
    /// Make temporary channels
    pub const CREATE: Self = Self(1 << 6);
    pub const WHISPER: Self = Self(1 << 7);
    /// The others get quieter while they talk
    pub const PRIORITY: Self = Self(1 << 8);
    /// Give people roles below their own
    pub const ROLES: Self = Self(1 << 9);
    /// Change the server's settings, and the roles below their own
    pub const SERVER: Self = Self(1 << 10);

    /// With their names in the server's settings
    pub const NAMED: [(&str, Self); 11] = [
        ("kick", Self::KICK),
        ("ban", Self::BAN),
        ("move", Self::MOVE),
        ("mute", Self::MUTE),
        ("channels", Self::CHANNELS),
        ("enter", Self::ENTER),
        ("create", Self::CREATE),
        ("whisper", Self::WHISPER),
        ("priority", Self::PRIORITY),
        ("roles", Self::ROLES),
        ("server", Self::SERVER),
    ];

    /// Whether all of these are in it
    pub fn has(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    #[must_use]
    pub fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

/// Pictures for roles, by their number in [`RoleInfo::icon`]
pub const ROLE_ICONS: [&str; 12] =
    ["none", "star", "shield", "crown", "medal", "flag", "wrench", "headset", "airplane", "cross", "tank", "robot"];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RoleInfo {
    /// Stays the same when roles change places; 0 for one that the server has yet to number.
    pub id: RoleId,
    pub name: String,
    pub icon: u8,
    pub rights: Rights,
}

impl RoleInfo {
    pub fn tidy(&mut self) {
        tidy(&mut self.name, crate::MAX_NAME);
    }
}

/// The highest role comes first and has every right. The last one is for everybody who has no other.
impl ServerInfo {
    /// 0 is the highest.
    pub fn rank(&self, role: RoleId) -> usize {
        self.roles.iter().position(|r| r.id == role).unwrap_or(self.roles.len().saturating_sub(1))
    }

    pub fn role(&self, role: RoleId) -> Option<&RoleInfo> {
        self.roles.iter().find(|r| r.id == role).or(self.roles.last())
    }

    pub fn rights(&self, role: RoleId) -> Rights {
        if self.rank(role) == 0 && !self.roles.is_empty() {
            return Rights::ALL;
        }
        self.role(role).map_or(Rights::NONE, |r| r.rights)
    }

    /// `needed` is 0 where every role will do.
    pub fn reaches(&self, role: RoleId, needed: RoleId) -> bool {
        needed == 0 || self.rank(role) <= self.rank(needed)
    }

    pub fn outranks(&self, role: RoleId, other: RoleId) -> bool {
        self.rank(role) < self.rank(other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_go_by_order_and_the_first_role_may_do_everything() {
        let role = |id, rights| RoleInfo { id, name: String::new(), icon: 0, rights };
        let server = ServerInfo {
            roles: vec![role(7, Rights::NONE), role(3, Rights::KICK.with(Rights::MOVE)), role(5, Rights::NONE)],
            ..ServerInfo::default()
        };
        assert!(server.rights(7).has(Rights::SERVER) && !server.rights(3).has(Rights::BAN));
        assert!(server.rights(3).has(Rights::KICK) && !server.rights(3).without(Rights::KICK).has(Rights::KICK));
        assert!(server.outranks(7, 3) && server.outranks(3, 5) && !server.outranks(3, 3));
        assert!(server.reaches(5, 0) && server.reaches(3, 3) && !server.reaches(5, 3));
        // A role that no longer exists is worth the least
        assert_eq!((server.rank(99), server.rights(99)), (2, Rights::NONE));
        assert_eq!(ServerInfo::default().rights(0), Rights::NONE);
    }
}
