// SPDX-License-Identifier: MPL-2.0
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod links;
mod server_page;
mod settings_page;
mod talk_window;
mod theme;
#[cfg(test)]
mod ui_test;
mod updates;
mod widgets;
#[cfg(windows)]
mod wine;

use links::Request;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, mpsc};

use eframe::egui;
use eframe::egui_wgpu::WgpuSetupCreateNew;
use eframe::wgpu::{DeviceDescriptor, MemoryHints};
use manpack_core::Manpack;
use manpack_core::settings::Profile;

fn main() {
    // First of all: the installer starts this program for its own purposes, too. Also installs an update that was
    // downloaded last time.
    let mut installer = velopack::VelopackApp::build();
    #[cfg(windows)]
    {
        installer = installer
            .on_after_install_fast_callback(|_| drop(links::register()))
            .on_after_update_fast_callback(|_| drop(links::register()))
            .on_before_uninstall_fast_callback(|_| links::unregister());
    }
    installer.run();
    if let Err(e) = run() {
        report(&format!("Manpack could not start.\n\n{e}"));
        std::process::exit(1);
    }
}

fn run() -> Result<(), manpack_core::Error> {
    // Another profile is another user, for example to test with two copies on one PC
    let (mut folder, mut connect_to) = (Profile::default_folder(), None);
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let invite = links::clicked(&arguments).transpose()?;
    let mut arguments = if invite.is_some() { Vec::new() } else { arguments }.into_iter();
    while let Some(flag) = arguments.next() {
        match (flag.to_str(), arguments.next()) {
            (Some("--profile"), Some(value)) => folder = value.into(),
            (Some("--connect"), Some(value)) => connect_to = Some(value.to_string_lossy().into_owned()),
            _ => return Err("Usage: manpack [--profile <folder>] [--connect <address>]".into()),
        }
    }
    let profile = Profile::open(folder)?;
    let user = profile.identity()?.uid();
    let request = invite.map_or(Request::Show, Request::Join);
    // Two copies of one user would throw each other off the server
    if connect_to.is_none() && links::hand_over(&user, &request) {
        return Ok(());
    }
    let (sender, requests) = mpsc::channel();
    let _ = sender.send(request);
    let manpack = Manpack::start(profile)?;
    let shared = manpack.shared.clone();
    if let Err(e) = links::listen(&user, sender, move || shared.repaint()) {
        manpack.shared.log(format!("Clicked invites will open another window: {e}"));
    }
    if updates::installed()
        && let Err(e) = links::register()
    {
        manpack.shared.log(format!("Invite links cannot be clicked: {e}"));
    }
    open_window(manpack, connect_to.as_deref(), requests)
}

/// Draws with OpenGL, which takes far less memory than wgpu. Where OpenGL does not work, wgpu takes over.
fn open_window(
    manpack: Manpack,
    connect_to: Option<&str>,
    requests: mpsc::Receiver<Request>,
) -> Result<(), manpack_core::Error> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))?;
    // Gives Manpack back if the renderer did not start, so that the next one can have it
    let open = |renderer, start: (Manpack, mpsc::Receiver<Request>)| {
        let mut waiting = Some(start);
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
        // X tells us about the keys only while an X window has the focus, so ours must be one, also under Wayland
        #[cfg(target_os = "linux")]
        if std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
            use winit::platform::x11::EventLoopBuilderExtX11;
            options.event_loop_builder = Some(Box::new(|builder| {
                builder.with_x11();
            }));
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            eframe::run_native(
                "Manpack",
                options,
                Box::new(|cc| {
                    let (manpack, requests) = waiting.take().ok_or("The window was already open")?;
                    theme::color_title_bar(cc);
                    #[cfg(windows)]
                    wine::guard_window(cc);
                    Ok(Box::new(app::App::new(&cc.egui_ctx, manpack, connect_to, requests)))
                }),
            )
        }));
        (result, waiting)
    };
    let (result, unused) = open(eframe::Renderer::Glow, (manpack, requests));
    let Some(start) = unused else {
        // OpenGL worked. Whatever happened later is not about the renderer.
        return finish(result);
    };
    let reason = match result {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(e)) => e.to_string(),
        // eframe panics when no pixel format fits
        Err(_) => "no usable pixel format".to_owned(),
    };
    start.0.shared.log(format!("OpenGL does not work here, drawing with wgpu instead: {reason}"));
    finish(open(eframe::Renderer::Wgpu, start).0)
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
