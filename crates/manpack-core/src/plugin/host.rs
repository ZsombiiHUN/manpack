// SPDX-License-Identifier: MPL-2.0
//! The functions that plugins call.
//!
//! SAFETY for this whole file: plugins pass the host pointer they were given, and buffers and strings as the header
//! describes them. Null pointers are tolerated.
#![expect(clippy::undocumented_unsafe_blocks, reason = "they all rely on the one reason above")]

use super::Context;
use crate::dsp::{Resampler, to_f32};
use crate::shared::{AudioEvent, Shared, lock};
use manpack_plugin_api as api;
use manpack_plugin_api::ManpackHost;
use manpack_proto::*;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

type H = *const ManpackHost;

pub(super) fn host(context: *mut c_void) -> ManpackHost {
    ManpackHost {
        size: size_of::<ManpackHost>() as u32,
        api_version: api::API_VERSION,
        context,
        log,
        get_data_folder,
        get_own_client,
        get_clients,
        get_client_int,
        get_client_string,
        get_server_string,
        get_channels,
        get_channel_int,
        get_channel_string,
        join_channel,
        get_client_data,
        set_own_data,
        send_message,
        set_clients_muted,
        set_mic_blocked,
        set_mic_open,
        get_local_int,
        play_sound,
        set_in_game,
    }
}

unsafe fn context<'a>(host: H) -> (&'a Arc<Shared>, String) {
    let context = unsafe { &*(*host).context.cast::<Context>() };
    (&context.shared, lock(&context.id).clone())
}

unsafe fn string(text: *const c_char) -> String {
    if text.is_null() { String::new() } else { unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned() }
}

unsafe fn put_string(text: Option<String>, buffer: *mut c_char, capacity: usize) -> usize {
    let Some(text) = text else { return 0 };
    let text = CString::new(text.replace('\0', "")).unwrap_or_default();
    let bytes = text.as_bytes_with_nul();
    if !buffer.is_null() && capacity > 0 {
        // Cut between characters
        let mut fits = bytes.len().min(capacity) - 1;
        while fits > 0 && bytes[fits] & 0xC0 == 0x80 {
            fits -= 1;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr().cast(), buffer, fits);
            *buffer.add(fits) = 0;
        }
    }
    bytes.len()
}

unsafe fn put_ids(ids: &[u32], buffer: *mut u32, capacity: usize) -> usize {
    if !buffer.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(ids.as_ptr(), buffer, ids.len().min(capacity)) };
    }
    ids.len()
}

unsafe fn take_ids(ids: *const u32, count: usize) -> Vec<ClientId> {
    if ids.is_null() || count == 0 {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(ids, count) }.iter().filter_map(|id| ClientId::try_from(*id).ok()).collect()
}

unsafe extern "C" fn log(host: H, level: i32, text: *const c_char) {
    let (shared, id) = unsafe { context(host) };
    let level = match level {
        api::LOG_WARNING => "warning: ",
        api::LOG_ERROR => "error: ",
        _ => "",
    };
    shared.log(format!("[{id}] {level}{}", unsafe { string(text) }));
}

unsafe extern "C" fn get_data_folder(host: H, buffer: *mut c_char, capacity: usize) -> usize {
    let (shared, id) = unsafe { context(host) };
    let folder = shared.profile.plugin_data(&id).to_string_lossy().into_owned();
    unsafe { put_string(Some(folder), buffer, capacity) }
}

unsafe extern "C" fn get_own_client(host: H) -> u32 {
    unsafe { context(host) }.0.with_model(|m| m.own_id.into())
}

unsafe extern "C" fn get_clients(host: H, channel: u32, ids: *mut u32, capacity: usize) -> usize {
    let found: Vec<u32> = unsafe { context(host) }.0.with_model(|m| {
        let wanted = |c: &&crate::shared::Client| channel == 0 || c.info.channel == channel;
        m.clients.values().filter(wanted).map(|c| c.info.id.into()).collect()
    });
    unsafe { put_ids(&found, ids, capacity) }
}

unsafe extern "C" fn get_client_int(host: H, client: u32, field: i32) -> i32 {
    let (shared, plugin) = unsafe { context(host) };
    let Ok(client) = ClientId::try_from(client) else { return -1 };
    if field == api::CLIENT_MUTED_BY_PLUGIN {
        return i32::from(shared.with_wishes(&plugin, |w| w.muted.contains(&client)));
    }
    shared.with_model(|m| {
        let Some(c) = m.clients.get(&client) else { return -1 };
        match field {
            api::CLIENT_CHANNEL => c.info.channel as i32,
            api::CLIENT_TALKING => i32::from(c.talking && !c.whispering),
            api::CLIENT_MIC_MUTED => i32::from(c.info.status.mic_muted),
            api::CLIENT_DEAFENED => i32::from(c.info.status.deafened),
            _ => -1,
        }
    })
}

unsafe extern "C" fn get_client_string(
    host: H,
    client: u32,
    field: i32,
    buffer: *mut c_char,
    capacity: usize,
) -> usize {
    let text = unsafe { context(host) }.0.with_model(|m| {
        let c = m.clients.get(&ClientId::try_from(client).ok()?)?;
        match field {
            api::CLIENT_NAME => Some(c.info.name.clone()),
            api::CLIENT_UID => Some(c.info.uid.clone()),
            _ => None,
        }
    });
    unsafe { put_string(text, buffer, capacity) }
}

unsafe extern "C" fn get_server_string(host: H, field: i32, buffer: *mut c_char, capacity: usize) -> usize {
    let text = unsafe { context(host) }.0.with_model(|m| match field {
        _ if m.own_id == 0 => None,
        api::SERVER_NAME => Some(m.server.name.clone()),
        api::SERVER_UID => Some(m.server_uid.clone()),
        _ => None,
    });
    unsafe { put_string(text, buffer, capacity) }
}

unsafe extern "C" fn get_channels(host: H, ids: *mut u32, capacity: usize) -> usize {
    let found: Vec<u32> = unsafe { context(host) }.0.with_model(|m| m.channels.iter().map(|c| c.id).collect());
    unsafe { put_ids(&found, ids, capacity) }
}

unsafe extern "C" fn get_channel_int(host: H, channel: u32, field: i32) -> i32 {
    unsafe { context(host) }.0.with_model(|m| {
        let Some(c) = m.channels.iter().find(|c| c.id == channel) else { return -1 };
        match field {
            api::CHANNEL_BITRATE => c.bitrate as i32,
            api::CHANNEL_HAS_PASSWORD => i32::from(c.has_password),
            api::CHANNEL_PARENT => c.parent as i32,
            api::CHANNEL_MAX_CLIENTS => i32::from(c.max_clients),
            api::CHANNEL_TEMPORARY => i32::from(c.temporary),
            _ => -1,
        }
    })
}

unsafe extern "C" fn get_channel_string(
    host: H,
    channel: u32,
    field: i32,
    buffer: *mut c_char,
    capacity: usize,
) -> usize {
    let text = unsafe { context(host) }.0.with_model(|m| {
        let c = m.channels.iter().find(|c| c.id == channel)?;
        match field {
            api::CHANNEL_NAME => Some(c.name.clone()),
            api::CHANNEL_TOPIC => Some(c.topic.clone()),
            _ => None,
        }
    });
    unsafe { put_string(text, buffer, capacity) }
}

unsafe extern "C" fn join_channel(host: H, channel: u32, password: *const c_char) {
    unsafe { context(host) }.0.join_channel(channel, &unsafe { string(password) });
}

unsafe extern "C" fn get_client_data(host: H, client: u32, buffer: *mut c_char, capacity: usize) -> usize {
    let (shared, plugin) = unsafe { context(host) };
    let text = shared.with_model(|m| m.clients.get(&ClientId::try_from(client).ok()?)?.info.data.get(&plugin).cloned());
    unsafe { put_string(text, buffer, capacity) }
}

unsafe extern "C" fn set_own_data(host: H, text: *const c_char) -> i32 {
    let (shared, plugin) = unsafe { context(host) };
    let value = unsafe { string(text) };
    if value.len() > MAX_CLIENT_DATA {
        return 0;
    }
    let changed = shared.with_wishes(&plugin, |w| std::mem::replace(&mut w.data, value.clone()) != value);
    if changed {
        shared.send(ClientMessage::SetData { plugin, value });
    }
    1
}

unsafe extern "C" fn send_message(host: H, ids: *const u32, count: usize, data: *const c_void, length: usize) -> i32 {
    let (shared, plugin) = unsafe { context(host) };
    if length > MAX_PLUGIN_MESSAGE || (data.is_null() && length > 0) || count > ClientId::MAX as usize {
        return 0;
    }
    let data = if length == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(data.cast::<u8>(), length) }.to_vec()
    };
    let target = if ids.is_null() { Target::Channel } else { Target::Clients(unsafe { take_ids(ids, count) }) };
    i32::from(shared.send(ClientMessage::PluginMessage { plugin, target, data }))
}

unsafe extern "C" fn set_clients_muted(host: H, ids: *const u32, count: usize, muted: i32) {
    let (shared, plugin) = unsafe { context(host) };
    shared.set_muted(&plugin, &unsafe { take_ids(ids, count) }, muted != 0);
}

unsafe extern "C" fn set_mic_blocked(host: H, blocked: i32) {
    let (shared, plugin) = unsafe { context(host) };
    shared.with_wishes(&plugin, |w| w.mic_blocked = blocked != 0);
}

unsafe extern "C" fn set_mic_open(host: H, open: i32) {
    let (shared, plugin) = unsafe { context(host) };
    shared.with_wishes(&plugin, |w| w.mic_open = open != 0);
}

unsafe extern "C" fn set_in_game(host: H, in_game: i32) {
    let (shared, plugin) = unsafe { context(host) };
    shared.with_wishes(&plugin, |w| w.in_game = in_game != 0);
}

unsafe extern "C" fn get_local_int(host: H, field: i32) -> i32 {
    let (shared, _) = unsafe { context(host) };
    match field {
        api::LOCAL_VOICE_ACTIVATION => i32::from(shared.view().mic_mode != crate::settings::MicMode::PushToTalk),
        api::LOCAL_USER_MIC_MUTED => i32::from(shared.controls.mic_muted.load(Relaxed)),
        api::LOCAL_DEAFENED => i32::from(shared.controls.deafened.load(Relaxed)),
        api::LOCAL_USER_TALKING => i32::from(shared.controls.user_talking.load(Relaxed)),
        _ => -1,
    }
}

unsafe extern "C" fn play_sound(
    host: H,
    samples: *const i16,
    frames: usize,
    channels: u32,
    sample_rate: u32,
    gain: f32,
) -> i32 {
    let (shared, _) = unsafe { context(host) };
    let valid = !samples.is_null()
        && (1..=2).contains(&channels)
        && (8_000..=192_000).contains(&sample_rate)
        && frames <= sample_rate as usize * 600
        && gain.is_finite();
    if !valid {
        return 0;
    }
    let samples = unsafe { std::slice::from_raw_parts(samples, frames * channels as usize) };
    let stereo: Vec<f32> = if channels == 1 {
        samples.iter().flat_map(|s| [to_f32(*s) * gain; 2]).collect()
    } else {
        samples.iter().map(|s| to_f32(*s) * gain).collect()
    };
    match Resampler::convert(sample_rate, SAMPLE_RATE, 2, &stereo) {
        Ok(sound) => i32::from(shared.audio.send(AudioEvent::Sound(sound)).is_ok()),
        Err(_) => 0,
    }
}
