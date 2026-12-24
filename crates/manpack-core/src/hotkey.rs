//! Push-to-talk that works while the game has the focus. Reads key states only; it sees no typed text
//! and installs no hook.

#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyNameTextW, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
};

#[cfg(windows)]
pub fn is_down(key: u16) -> bool {
    // SAFETY: takes any integer
    key != 0 && unsafe { GetAsyncKeyState(key.into()) } < 0
}

#[cfg(not(windows))]
pub fn is_down(_: u16) -> bool {
    false
}

/// The key or mouse button being held, except the left and right mouse buttons and Escape.
pub fn pressed() -> Option<u16> {
    // Left/right variants of Shift, Ctrl and Alt come after their general codes; prefer them
    (0xA0..=0xA5).chain(0x04..=0xFE).find(|k| !matches!(k, 0x07 | 0x10..=0x12 | 0x1B) && is_down(*k))
}

#[cfg(windows)]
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

#[cfg(not(windows))]
pub fn name(key: u16) -> String {
    format!("Key {key}")
}
