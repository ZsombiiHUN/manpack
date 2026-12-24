#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod settings_page;
mod theme;
mod updates;
mod widgets;

use eframe::egui;
use manpack_core::Manpack;
use manpack_core::settings::Profile;

fn main() {
    // First of all: the installer starts this program for its own purposes, too. Also installs an update that was
    // downloaded last time.
    velopack::VelopackApp::build().run();
    if let Err(e) = run() {
        report(&format!("Manpack could not start.\n\n{e}"));
        std::process::exit(1);
    }
}

fn run() -> Result<(), manpack_core::Error> {
    // Another profile is another user, for example to test with two copies on one PC
    let (mut folder, mut connect_to) = (Profile::default_folder(), None);
    let mut arguments = std::env::args_os().skip(1);
    while let Some(flag) = arguments.next() {
        match (flag.to_str(), arguments.next()) {
            (Some("--profile"), Some(value)) => folder = value.into(),
            (Some("--connect"), Some(value)) => connect_to = Some(value.to_string_lossy().into_owned()),
            _ => return Err("Usage: manpack [--profile <folder>] [--connect <address>]".into()),
        }
    }
    let manpack = Manpack::start(Profile::open(folder)?)?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Manpack")
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))?)
            .with_inner_size([460.0, 700.0])
            .with_min_inner_size([360.0, 440.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Manpack",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc, manpack, connect_to.as_deref())))),
    )
    .map_err(|e| e.to_string().into())
}

#[cfg(windows)]
fn report(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (text, title) = (wide(text), wide("Manpack"));
    // SAFETY: both strings are terminated and outlive the call
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_ICONERROR) };
}

#[cfg(not(windows))]
fn report(text: &str) {
    eprintln!("{text}");
}
