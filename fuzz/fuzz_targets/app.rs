// SPDX-License-Identifier: MPL-2.0
//! A hostile server, and a person whose voice is no sound, send the app anything.
#![no_main]
libfuzzer_sys::fuzz_target!(|script: &[u8]| manpack_core::fuzz::run(script));
