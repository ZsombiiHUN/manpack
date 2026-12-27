// SPDX-License-Identifier: MPL-2.0
//! Tests nothing, but writes samples to start from into fuzz/corpus. Made by the program itself, so that they always fit
//! its messages.
#![no_main]
use manpack_proto::{Invite, VoicePacket};
use std::path::Path;

libfuzzer_sys::fuzz_target!(
    init: {
        write().unwrap();
        std::process::exit(0)
    },
    |_bytes: &[u8]| {}
);

fn write() -> std::io::Result<()> {
    let (server, app) = (manpack_server::fuzz::samples(), manpack_core::fuzz::samples());
    // Without the byte in front, these are messages as the network brings them
    let messages = server.iter().chain(&app).filter_map(|s| Some(s.get(1..)?.to_vec())).collect();
    let packet = |previous| VoicePacket { stream: 1, last: true, frame: vec![1; 40], previous }.encode();
    let invite =
        Invite { address: "voice.example.com:24800".into(), password: "a b".into(), fingerprint: "4f".repeat(32) };
    for (name, samples) in [
        ("messages", messages),
        ("server", server),
        ("app", app),
        ("voice", vec![packet(None), packet(Some(vec![2; 30]))]),
        ("invite", vec![invite.to_string().into_bytes(), b"[2001:db8::7]:24801".to_vec()]),
    ] {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus").join(name);
        std::fs::create_dir_all(&folder)?;
        for (n, sample) in samples.iter().enumerate() {
            std::fs::write(folder.join(format!("sample-{n:02}")), sample)?;
        }
    }
    Ok(())
}
