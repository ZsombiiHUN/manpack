// SPDX-License-Identifier: MPL-2.0
use super::{can_be_chosen, is_modifier};
use std::time::Duration;
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyNameTextW, GetLastInputInfo, LASTINPUTINFO, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
};

/// Windows can be asked at any time.
pub struct Keys;

impl Keys {
    #[expect(clippy::unnecessary_wraps, reason = "it may fail elsewhere")]
    pub fn open() -> Result<Self, String> {
        Ok(Self)
    }

    #[expect(clippy::unused_self, reason = "elsewhere the keys are read all at once")]
    pub fn read(&mut self) {}

    #[expect(clippy::unused_self, reason = "elsewhere the keys are read all at once")]
    pub fn is_down(&self, key: u16) -> bool {
        // SAFETY: takes any integer
        key != 0 && unsafe { GetAsyncKeyState(key.into()) } < 0
    }

    /// Everything held that can be chosen, modifiers first.
    pub fn pressed(&self) -> Vec<u16> {
        // Left and right Shift, Ctrl and Alt have codes of their own; without the general ones
        let mut held: Vec<u16> =
            (1..=0xFE).filter(|k| can_be_chosen(*k) && !matches!(k, 0x07 | 0x10..=0x12) && self.is_down(*k)).collect();
        held.sort_by_key(|k| !is_modifier(*k));
        held
    }

    /// How long nobody has used the mouse or the keyboard
    #[expect(clippy::unused_self, reason = "elsewhere there is a connection to ask")]
    pub fn untouched_for(&self) -> Duration {
        let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: a struct of the size it says
        let known = unsafe { GetLastInputInfo(&raw mut last) } != 0;
        // SAFETY: always works. It starts over after 49 days, and so does the time in the struct.
        let now = unsafe { GetTickCount() };
        if known { Duration::from_millis(now.wrapping_sub(last.dwTime).into()) } else { Duration::ZERO }
    }
}

pub fn name(key: u16) -> String {
    match key {
        0x04 => return "Middle mouse button".into(),
        0x05 => return "Mouse button 4".into(),
        0x06 => return "Mouse button 5".into(),
        _ => {}
    }
    // SAFETY: the buffer's true length is passed
    let text = unsafe {
        let scan = MapVirtualKeyW(key.into(), MAPVK_VK_TO_VSC_EX);
        let extended = (scan & 0xE000 != 0) || matches!(key, 0x21..=0x28 | 0x2D | 0x2E);
        let mut buffer = [0u16; 64];
        let length = GetKeyNameTextW(((scan & 0xFF) << 16 | u32::from(extended) << 24) as i32, buffer.as_mut_ptr(), 64);
        String::from_utf16_lossy(&buffer[..length.max(0) as usize])
    };
    if text.is_empty() { format!("Key {key}") } else { text }
}
