// SPDX-License-Identifier: MIT
//! Rust mirror of `include/manpack_plugin.h`, which holds the documentation.
//! A test in manpack-core compiles a C plugin against the header and checks that both agree.

use std::ffi::{c_char, c_void};

pub const API_VERSION: u32 = 1;
pub const FRAME: usize = 480;
pub const ENTRY: &[u8] = b"manpack_plugin\0";

pub const LOG_INFO: i32 = 0;
pub const LOG_WARNING: i32 = 1;
pub const LOG_ERROR: i32 = 2;

pub const CLIENT_CHANNEL: i32 = 1;
pub const CLIENT_TALKING: i32 = 2;
pub const CLIENT_MIC_MUTED: i32 = 3;
pub const CLIENT_DEAFENED: i32 = 4;
pub const CLIENT_MUTED_BY_PLUGIN: i32 = 5;

pub const CLIENT_NAME: i32 = 1;
pub const CLIENT_UID: i32 = 2;
pub const SERVER_NAME: i32 = 1;
pub const SERVER_UID: i32 = 2;
pub const CHANNEL_BITRATE: i32 = 1;
pub const CHANNEL_HAS_PASSWORD: i32 = 2;
pub const CHANNEL_PARENT: i32 = 3;
pub const CHANNEL_MAX_CLIENTS: i32 = 4;
pub const CHANNEL_TEMPORARY: i32 = 5;
pub const CHANNEL_NAME: i32 = 1;
pub const CHANNEL_TOPIC: i32 = 2;

pub const LOCAL_VOICE_ACTIVATION: i32 = 1;
pub const LOCAL_USER_MIC_MUTED: i32 = 2;
pub const LOCAL_DEAFENED: i32 = 3;
pub const LOCAL_USER_TALKING: i32 = 4;

type H = *const ManpackHost;

#[repr(C)]
pub struct ManpackHost {
    pub size: u32,
    pub api_version: u32,
    pub context: *mut c_void,
    pub log: unsafe extern "C" fn(H, i32, *const c_char),
    pub get_data_folder: unsafe extern "C" fn(H, *mut c_char, usize) -> usize,
    pub get_own_client: unsafe extern "C" fn(H) -> u32,
    pub get_clients: unsafe extern "C" fn(H, u32, *mut u32, usize) -> usize,
    pub get_client_int: unsafe extern "C" fn(H, u32, i32) -> i32,
    pub get_client_string: unsafe extern "C" fn(H, u32, i32, *mut c_char, usize) -> usize,
    pub get_server_string: unsafe extern "C" fn(H, i32, *mut c_char, usize) -> usize,
    pub get_channels: unsafe extern "C" fn(H, *mut u32, usize) -> usize,
    pub get_channel_int: unsafe extern "C" fn(H, u32, i32) -> i32,
    pub get_channel_string: unsafe extern "C" fn(H, u32, i32, *mut c_char, usize) -> usize,
    pub join_channel: unsafe extern "C" fn(H, u32, *const c_char),
    pub get_client_data: unsafe extern "C" fn(H, u32, *mut c_char, usize) -> usize,
    pub set_own_data: unsafe extern "C" fn(H, *const c_char) -> i32,
    pub send_message: unsafe extern "C" fn(H, *const u32, usize, *const c_void, usize) -> i32,
    pub set_clients_muted: unsafe extern "C" fn(H, *const u32, usize, i32),
    pub set_mic_blocked: unsafe extern "C" fn(H, i32),
    pub set_mic_open: unsafe extern "C" fn(H, i32),
    pub get_local_int: unsafe extern "C" fn(H, i32) -> i32,
    pub play_sound: unsafe extern "C" fn(H, *const i16, usize, u32, u32, f32) -> i32,
    pub set_in_game: unsafe extern "C" fn(H, i32),
}

#[repr(C)]
pub struct ManpackPlugin {
    pub size: u32,
    pub api_version: u32,
    pub id: *const c_char,
    pub name: *const c_char,
    pub version: *const c_char,
    pub author: *const c_char,
    pub voice_channels: u32,
    pub init: Option<unsafe extern "C" fn() -> i32>,
    pub shutdown: Option<unsafe extern "C" fn()>,
    pub on_connected: Option<unsafe extern "C" fn(u32)>,
    pub on_disconnected: Option<unsafe extern "C" fn()>,
    pub on_client_joined: Option<unsafe extern "C" fn(u32)>,
    pub on_client_left: Option<unsafe extern "C" fn(u32)>,
    pub on_client_moved: Option<unsafe extern "C" fn(u32, u32, u32)>,
    pub on_talking: Option<unsafe extern "C" fn(u32, i32)>,
    pub on_client_data: Option<unsafe extern "C" fn(u32)>,
    pub on_message: Option<unsafe extern "C" fn(u32, *const c_void, usize)>,
    pub on_mic_audio: Option<unsafe extern "C" fn(*mut i16, usize, *mut i32)>,
    pub on_voice_audio: Option<unsafe extern "C" fn(u32, *mut i16, usize, u32)>,
    pub on_mix_audio: Option<unsafe extern "C" fn(*mut i16, usize, u32, u32)>,
}

pub type EntryFn = unsafe extern "C" fn(*const ManpackHost) -> *const ManpackPlugin;
