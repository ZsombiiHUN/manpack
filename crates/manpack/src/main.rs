#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod server_page;
mod settings_page;
mod talk_window;
mod theme;
#[cfg(test)]
mod ui_test;
mod updates;
mod widgets;

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;

use eframe::egui;
use eframe::egui_wgpu::WgpuSetupCreateNew;
use eframe::wgpu::{DeviceDescriptor, MemoryHints};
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
    open_window(Manpack::start(Profile::open(folder)?)?, connect_to.as_deref())
}

/// Draws with OpenGL, which takes far less memory than wgpu. Where OpenGL does not work, wgpu takes over.
fn open_window(manpack: Manpack, connect_to: Option<&str>) -> Result<(), manpack_core::Error> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))?;
    // Gives Manpack back if the renderer did not start, so that the next one can have it
    let open = |renderer, manpack| {
        let mut waiting = Some(manpack);
        let mut options = eframe::NativeOptions {
            renderer,
            viewport: egui::ViewportBuilder::default()
                .with_title("Manpack")
                .with_icon(icon.clone())
                .with_inner_size([460.0, 700.0])
                .with_min_inner_size([360.0, 440.0]),
            ..Default::default()
        };
        options.wgpu_options.wgpu_setup = small_wgpu().into();
        let result = catch_unwind(AssertUnwindSafe(|| {
            eframe::run_native(
                "Manpack",
                options,
                Box::new(|cc| {
                    let manpack = waiting.take().ok_or("The window was already open")?;
                    theme::color_title_bar(cc);
                    Ok(Box::new(app::App::new(&cc.egui_ctx, manpack, connect_to)))
                }),
            )
        }));
        (result, waiting)
    };
    let (result, unused) = open(eframe::Renderer::Glow, manpack);
    let Some(manpack) = unused else {
        // OpenGL worked. Whatever happened later is not about the renderer.
        return finish(result);
    };
    let reason = match result {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(e)) => e.to_string(),
        // eframe panics when no pixel format fits
        Err(_) => "no usable pixel format".to_owned(),
    };
    manpack.shared.log(format!("OpenGL does not work here, drawing with wgpu instead: {reason}"));
    finish(open(eframe::Renderer::Wgpu, manpack).0)
}

fn finish(result: std::thread::Result<eframe::Result>) -> Result<(), manpack_core::Error> {
    match result {
        Ok(result) => result.map_err(|e| e.to_string().into()),
        Err(panic) => resume_unwind(panic),
    }
}

/// wgpu reserves memory in blocks meant for games unless told otherwise
fn small_wgpu() -> WgpuSetupCreateNew {
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    let usual = setup.device_descriptor;
    setup.device_descriptor =
        Arc::new(move |adapter| DeviceDescriptor { memory_hints: MemoryHints::MemoryUsage, ..usual(adapter) });
    setup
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
