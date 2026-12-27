// SPDX-License-Identifier: MPL-2.0
//! People send the server messages of every kind, in any order.
#![no_main]
libfuzzer_sys::fuzz_target!(|script: &[u8]| manpack_server::fuzz::run(script));
