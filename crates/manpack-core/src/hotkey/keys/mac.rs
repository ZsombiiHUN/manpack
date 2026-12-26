// SPDX-License-Identifier: MPL-2.0
//! Asks macOS what is held. For keys in other programs' windows it wants the user's permission, "Input Monitoring".

use super::names::{self, OTHERS};
use super::{can_be_chosen, is_modifier};
use std::time::Duration;

pub use names::name;

/// Everything that happens in the user's session, by hand or by program
const SESSION: i32 = 0;
const ANY_INPUT: u32 = u32::MAX;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    safe fn CGEventSourceKeyState(source: i32, key: u16) -> bool;
    safe fn CGEventSourceButtonState(source: i32, button: u32) -> bool;
    safe fn CGEventSourceSecondsSinceLastEventType(source: i32, kind: u32) -> f64;
    safe fn CGPreflightListenEventAccess() -> bool;
    safe fn CGRequestListenEventAccess() -> bool;
}

/// macOS's key numbers and Windows' for the same place on the keyboard
const CODES: &[(u16, u16)] = &[
    (0, 0x41),
    (1, 0x53),
    (2, 0x44),
    (3, 0x46),
    (4, 0x48),
    (5, 0x47),
    (6, 0x5A),
    (7, 0x58),
    (8, 0x43),
    (9, 0x56),
    (10, 0xE2),
    (11, 0x42),
    (12, 0x51),
    (13, 0x57),
    (14, 0x45),
    (15, 0x52),
    (16, 0x59),
    (17, 0x54),
    (18, 0x31),
    (19, 0x32),
    (20, 0x33),
    (21, 0x34),
    (22, 0x36),
    (23, 0x35),
    (24, 0xBB),
    (25, 0x39),
    (26, 0x37),
    (27, 0xBD),
    (28, 0x38),
    (29, 0x30),
    (30, 0xDD),
    (31, 0x4F),
    (32, 0x55),
    (33, 0xDB),
    (34, 0x49),
    (35, 0x50),
    (36, 0x0D),
    (37, 0x4C),
    (38, 0x4A),
    (39, 0xDE),
    (40, 0x4B),
    (41, 0xBA),
    (42, 0xDC),
    (43, 0xBC),
    (44, 0xBF),
    (45, 0x4E),
    (46, 0x4D),
    (47, 0xBE),
    (48, 0x09),
    (49, 0x20),
    (50, 0xC0),
    (51, 0x08),
    (53, 0x1B),
    (54, 0x5C),
    (55, 0x5B),
    (56, 0xA0),
    (57, 0x14),
    (58, 0xA4),
    (59, 0xA2),
    (60, 0xA1),
    (61, 0xA5),
    (62, 0xA3),
    (64, 0x80),
    (65, 0x6E),
    (67, 0x6A),
    (69, 0x6B),
    (71, 0x90),
    (72, 0xAF),
    (73, 0xAE),
    (74, 0xAD),
    (75, 0x6F),
    (78, 0x6D),
    (79, 0x81),
    (80, 0x82),
    (82, 0x60),
    (83, 0x61),
    (84, 0x62),
    (85, 0x63),
    (86, 0x64),
    (87, 0x65),
    (88, 0x66),
    (89, 0x67),
    (90, 0x83),
    (91, 0x68),
    (92, 0x69),
    (96, 0x74),
    (97, 0x75),
    (98, 0x76),
    (99, 0x72),
    (100, 0x77),
    (101, 0x78),
    (103, 0x7A),
    (105, 0x7C),
    (106, 0x7F),
    (107, 0x7D),
    (109, 0x79),
    (111, 0x7B),
    (113, 0x7E),
    (114, 0x2D),
    (115, 0x24),
    (116, 0x21),
    (117, 0x2E),
    (118, 0x73),
    (119, 0x23),
    (120, 0x71),
    (121, 0x22),
    (122, 0x70),
    (123, 0x25),
    (124, 0x27),
    (125, 0x28),
    (126, 0x26),
];

fn code(key: u16) -> u16 {
    CODES.iter().find(|(k, _)| *k == key).map_or(OTHERS + key, |(_, code)| *code)
}

pub struct Keys {
    down: Vec<u16>,
}

impl Keys {
    pub fn open() -> Result<Self, String> {
        // Asks the user, the first time. The answer counts from the next start on.
        if !CGPreflightListenEventAccess() && !CGRequestListenEventAccess() {
            return Err(
                "allow it in System Settings, Privacy & Security, Input Monitoring, and start Manpack again".into()
            );
        }
        Ok(Self { down: Vec::new() })
    }

    pub fn read(&mut self) {
        self.down = (0..128).filter(|key| CGEventSourceKeyState(SESSION, *key)).map(code).collect();
        let buttons = [(2, 0x04), (3, 0x05), (4, 0x06)];
        self.down.extend(buttons.iter().filter(|(b, _)| CGEventSourceButtonState(SESSION, *b)).map(|(_, k)| *k));
    }

    pub fn is_down(&self, key: u16) -> bool {
        self.down.contains(&key)
    }

    /// Everything held that can be chosen, modifiers first.
    pub fn pressed(&self) -> Vec<u16> {
        let mut held: Vec<u16> = self.down.iter().copied().filter(|k| can_be_chosen(*k)).collect();
        held.sort_by_key(|k| !is_modifier(*k));
        held
    }

    /// How long nobody has used the mouse or the keyboard
    #[expect(clippy::unused_self, reason = "elsewhere there is a connection to ask")]
    pub fn untouched_for(&self) -> Duration {
        Duration::try_from_secs_f64(CGEventSourceSecondsSinceLastEventType(SESSION, ANY_INPUT)).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_keys_never_count_as_one() {
        let mut all: Vec<_> = (0..128).map(code).collect();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 128);
    }
}
