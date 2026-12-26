// SPDX-License-Identifier: MPL-2.0
//! Company for testing alone: `bots <server> <speech.wav> [count]` (48 kHz, 16-bit, mono).
//! Each bot repeats the recording, taking turns.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_core::Manpack;
use manpack_core::dsp::to_f32;
use manpack_core::proto::FRAME;
use manpack_core::settings::{MicMode, Profile};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn main() {
    let mut arguments = std::env::args().skip(1);
    let (Some(server), Some(file)) = (arguments.next(), arguments.next()) else {
        eprintln!("usage: bots <server> <speech.wav> [count]");
        return;
    };
    let count: usize = arguments.next().and_then(|n| n.parse().ok()).unwrap_or(2);
    let bytes = std::fs::read(file).expect("a readable recording");
    let speech: Arc<[f32]> =
        bytes[44..].as_chunks::<2>().0.iter().map(|b| to_f32(i16::from_le_bytes([b[0], b[1]]))).collect();
    let bots: Vec<_> = (0..count)
        .map(|n| {
            let (server, speech) = (server.clone(), speech.clone());
            std::thread::spawn(move || {
                let folder = std::env::temp_dir().join(format!("manpack-bot-{n}"));
                let (manpack, mut engine) = Manpack::without_devices(Profile::open(folder).unwrap()).unwrap();
                manpack.shared.change_settings(|s| {
                    s.name = format!("Bot {}", n + 1);
                    s.mic_mode = MicMode::VoiceActivation;
                });
                manpack.connect(&server, "");
                let start = Instant::now();
                let turn = 5 * 100; // blocks
                for tick in 0..usize::MAX {
                    let mut block = [0f32; FRAME];
                    if (tick / turn) % count == n {
                        let at = tick * FRAME % (speech.len() - FRAME);
                        block.copy_from_slice(&speech[at..at + FRAME]);
                    }
                    engine.capture(&mut block);
                    let now = start.elapsed().as_secs_f64() * 1000.0;
                    engine.receive(now);
                    engine.render(now, 2, 3);
                    let due = start + Duration::from_millis(10 * (tick as u64 + 1));
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                }
            })
        })
        .collect();
    for bot in bots {
        let _ = bot.join();
    }
}
