// SPDX-License-Identifier: MPL-2.0
//! Asks the X server what is held. That needs no special rights, and through `XWayland` it also works in a Wayland
//! session, as long as the window with the focus is an X window: games are, also in Proton, and so is Manpack's own.
//! While a true Wayland window has the focus, the compositor tells nobody else about keys.

use super::names::{self, OTHERS};
use super::{can_be_chosen, is_modifier};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::screensaver::{self, ConnectionExt as _};
use x11rb::protocol::xinput::ConnectionExt as _;
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

/// X counts the kernel's key numbers from here.
const FIRST: u16 = 8;
/// The pointer that all mice move together, unless somebody set up more
const POINTER: u16 = 2;

/// The kernel's key numbers and Windows' for the same place on the keyboard
const CODES: &[(u16, u16)] = &[
    (1, 0x1B),
    (12, 0xBD),
    (13, 0xBB),
    (14, 0x08),
    (15, 0x09),
    (26, 0xDB),
    (27, 0xDD),
    (28, 0x0D),
    (29, 0xA2),
    (39, 0xBA),
    (40, 0xDE),
    (41, 0xC0),
    (42, 0xA0),
    (43, 0xDC),
    (51, 0xBC),
    (52, 0xBE),
    (53, 0xBF),
    (54, 0xA1),
    (55, 0x6A),
    (56, 0xA4),
    (57, 0x20),
    (58, 0x14),
    (69, 0x90),
    (70, 0x91),
    (71, 0x67),
    (72, 0x68),
    (73, 0x69),
    (74, 0x6D),
    (75, 0x64),
    (76, 0x65),
    (77, 0x66),
    (78, 0x6B),
    (79, 0x61),
    (80, 0x62),
    (81, 0x63),
    (82, 0x60),
    (83, 0x6E),
    (86, 0xE2),
    (87, 0x7A),
    (88, 0x7B),
    (97, 0xA3),
    (98, 0x6F),
    (99, 0x2C),
    (100, 0xA5),
    (102, 0x24),
    (103, 0x26),
    (104, 0x21),
    (105, 0x25),
    (106, 0x27),
    (107, 0x23),
    (108, 0x28),
    (109, 0x22),
    (110, 0x2D),
    (111, 0x2E),
    (113, 0xAD),
    (114, 0xAE),
    (115, 0xAF),
    (119, 0x13),
    (125, 0x5B),
    (126, 0x5C),
    (127, 0x5D),
    (163, 0xB0),
    (164, 0xB3),
    (165, 0xB1),
    (166, 0xB2),
];
/// Rows of keys whose kernel numbers follow each other
const ROWS: [(u16, &[u8]); 4] = [(2, b"1234567890"), (16, b"QWERTYUIOP"), (30, b"ASDFGHJKL"), (44, b"ZXCVBNM")];

fn code(kernel: u16) -> u16 {
    if let Some((_, code)) = CODES.iter().find(|(k, _)| *k == kernel) {
        return *code;
    }
    for (first, row) in ROWS {
        if let Some(letter) = kernel.checked_sub(first).and_then(|n| row.get(usize::from(n))) {
            return u16::from(*letter);
        }
    }
    match kernel {
        59..=68 => 0x70 + kernel - 59,
        183..=194 => 0x7C + kernel - 183,
        _ => OTHERS + kernel,
    }
}

/// What is really written on the keys, where that depends on the language of the keyboard
static WRITTEN: OnceLock<HashMap<u16, String>> = OnceLock::new();

pub fn name(key: u16) -> String {
    WRITTEN.get().and_then(|w| w.get(&key)).cloned().unwrap_or_else(|| names::name(key))
}

/// Letters and signs only; X describes all others less clearly than we do.
fn sign(symbol: u32) -> Option<char> {
    let sign = match symbol {
        0x21..=0x7E | 0xA1..=0xFF => char::from_u32(symbol),
        0x0100_0100..=0x0110_FFFF => char::from_u32(symbol - 0x0100_0000),
        // Hungarian and other Central European letters have older numbers
        0x1F5 => Some('ő'),
        0x1FB => Some('ű'),
        _ => None,
    }?;
    // Not ß, which would become two
    let mut upper = sign.to_uppercase();
    Some(if upper.len() == 1 { upper.next()? } else { sign })
}

pub struct Keys {
    x: RustConnection,
    root: u32,
    /// The server can tell when somebody last used the PC. `XWayland` sees only part of it.
    knows_idle: bool,
    down: Vec<u16>,
}

impl Keys {
    pub fn open() -> Result<Self, String> {
        Self::connect().map_err(|e| format!("no X server ({e})"))
    }

    fn connect() -> Result<Self, Box<dyn std::error::Error>> {
        let (x, screen) = RustConnection::connect(None)?;
        let root = x.setup().roots.get(screen).ok_or("it has no screen")?.root;
        x.xinput_xi_query_version(2, 2)?.reply()?;
        let on_wayland = x.query_extension(b"XWAYLAND")?.reply()?.present;
        let knows_idle = !on_wayland && x.extension_information(screensaver::X11_EXTENSION_NAME)?.is_some();

        let (first, last) = (x.setup().min_keycode, x.setup().max_keycode);
        let map = x.get_keyboard_mapping(first, last - first + 1)?.reply()?;
        let mut written = HashMap::new();
        for (n, symbols) in map.keysyms.chunks(usize::from(map.keysyms_per_keycode).max(1)).enumerate() {
            let key = code((u16::from(first) + n as u16).saturating_sub(FIRST));
            // The number pad has the same signs as other keys
            if !(0x60..=0x6F).contains(&key)
                && let Some(sign) = symbols.first().and_then(|s| sign(*s))
            {
                written.insert(key, sign.to_string());
            }
        }
        let _ = WRITTEN.set(written);
        Ok(Self { x, root, knows_idle, down: Vec::new() })
    }

    pub fn read(&mut self) {
        // If the server is gone, so is our window
        self.down = self.held().unwrap_or_default();
    }

    fn held(&self) -> Result<Vec<u16>, x11rb::errors::ReplyError> {
        let keys = self.x.query_keymap()?;
        let pointer = self.x.xinput_xi_query_pointer(self.root, POINTER)?;
        let keys = keys.reply()?.keys;
        let mut down: Vec<u16> = (FIRST + 1..256)
            .filter(|k| keys[usize::from(k / 8)] >> (k % 8) & 1 == 1)
            .map(|k| code(k - FIRST))
            .collect();
        // A mouse with other buttons does not matter here, but a missing answer must not hide the keyboard
        if let Ok(pointer) = pointer.reply() {
            let mask = pointer.buttons.first().copied().unwrap_or(0);
            down.extend([(2, 0x04), (8, 0x05), (9, 0x06)].iter().filter(|(b, _)| mask >> b & 1 == 1).map(|(_, k)| *k));
        }
        Ok(down)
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
    pub fn untouched_for(&self) -> Duration {
        let ask = || self.x.screensaver_query_info(self.root).ok()?.reply().ok();
        let known = if self.knows_idle { ask() } else { None };
        known.map_or(Duration::ZERO, |info| Duration::from_millis(info.ms_since_user_input.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_the_codes_and_names_that_windows_gives_them() {
        for (kernel, key, name) in [
            (16, 0x51, "Q"),
            (11, 0x30, "0"),
            (50, 0x4D, "M"),
            (58, 0x14, "Caps Lock"),
            (59, 0x70, "F1"),
            (88, 0x7B, "F12"),
            (183, 0x7C, "F13"),
            (240, OTHERS + 240, "Key #240"),
        ] {
            assert_eq!((code(kernel), names::name(key).as_str()), (key, name));
        }
        let mut all: Vec<_> = (1..248).map(code).collect();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 247, "two keys must not count as one");
    }

    #[test]
    fn letters_of_other_languages_are_shown() {
        for (symbol, shown) in [(0x7A, 'Z'), (0xE9, 'É'), (0x1FB, 'Ű'), (0xDF, 'ß'), (0x0100_0444, 'Ф')] {
            assert_eq!(sign(symbol), Some(shown));
        }
        assert_eq!(sign(0xFFE1), None, "Shift has no sign");
    }
}
