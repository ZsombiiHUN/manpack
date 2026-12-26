// SPDX-License-Identifier: MPL-2.0
//! The keyboard and the mouse, whatever window has the focus.
//!
//! Every system numbers its keys differently. Settings always hold Windows' virtual key codes, so that the default key
//! is the same everywhere; keys that Windows has no code for start at `OTHERS`.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(not(windows))]
mod names;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::{Keys, name};
#[cfg(target_os = "macos")]
pub use mac::{Keys, name};
#[cfg(windows)]
pub use windows::{Keys, name};

/// Shift, Ctrl, Alt and the like. They come first in a combination, because that is how people write it.
fn is_modifier(key: u16) -> bool {
    matches!(key, 0xA0..=0xA5 | 0x5B | 0x5C)
}

/// The window needs these itself: both main mouse buttons and Escape.
fn can_be_chosen(key: u16) -> bool {
    !matches!(key, 0..=3 | 0x1B)
}
