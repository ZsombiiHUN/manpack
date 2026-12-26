// SPDX-License-Identifier: MPL-2.0
//! What must be different when the Windows version runs on Linux, next to a game in Proton.

use eframe::CreationContext;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, GWLP_WNDPROC, SetWindowLongPtrW, WM_GETOBJECT,
};
use windows_sys::core::{s, w};

/// What handled the main window's messages before `ignore`
static NEXT: AtomicIsize = AtomicIsize::new(0);

fn is_here() -> bool {
    // SAFETY: terminated strings, and ntdll is always loaded
    unsafe { GetProcAddress(GetModuleHandleW(w!("ntdll.dll")), s!("wine_get_version")) }.is_some()
}

/// Proton runs a helper that asks every window for its accessible content, and with Wine's half of that interface the
/// answer ends the whole app. No screen reader comes through Wine, so there the window has none. Call it before the
/// window is first shown.
pub fn guard_window(cc: &CreationContext<'_>) {
    if !is_here() {
        return;
    }
    let Ok(handle) = cc.window_handle() else { return };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return };
    let new: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT = ignore;
    // SAFETY: our own window, on its thread, and a function that lives as long as the program
    let old = unsafe { SetWindowLongPtrW(handle.hwnd.get() as HWND, GWLP_WNDPROC, new as *const () as isize) };
    NEXT.store(old, Relaxed);
}

unsafe extern "system" fn ignore(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let next = NEXT.load(Relaxed);
    if message == WM_GETOBJECT || next == 0 {
        // SAFETY: passes on what Windows gave us
        return unsafe { DefWindowProcW(window, message, w, l) };
    }
    // SAFETY: SetWindowLongPtrW returned exactly this kind of function for this window
    unsafe {
        let next = std::mem::transmute::<isize, windows_sys::Win32::UI::WindowsAndMessaging::WNDPROC>(next);
        CallWindowProcW(next, window, message, w, l)
    }
}
