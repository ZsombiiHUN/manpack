// SPDX-License-Identifier: MPL-2.0
//! Scores echo cancellation with real speech: `echo_lab speech.wav` (48 kHz, 16-bit, mono, 44-byte header).
//! One half of the recording comes from the speakers in a simulated room, the other half is the user.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_core::dsp::{gain_to_db, rms, to_f32};
use manpack_core::echo::EchoCancel;
use manpack_core::proto::FRAME;

fn main() {
    let path = std::env::args().nth(1).expect("usage: echo_lab speech.wav");
    let bytes = std::fs::read(path).unwrap();
    let speech: Vec<f32> = bytes[44..].as_chunks::<2>().0.iter().map(|b| to_f32(i16::from_le_bytes(*b))).collect();
    let half = speech.len() / 2;
    let blocks = 2000;
    println!("echo compared to the voice | echo removed | voice kept while both talk | microseconds a block");
    for echo_db in [0.0f32, -10.0, -20.0, f32::NEG_INFINITY] {
        let gain = 10f32.powf(echo_db / 20.0);
        let mut cancel = EchoCancel::default();
        let mut played = Vec::new();
        let (mut alone_in, mut alone_out, mut both_voice, mut both_out) = (vec![], vec![], vec![], vec![]);
        let mut inside = std::time::Duration::ZERO;
        for block in 0..blocks {
            let at = block * FRAME;
            let far: [f32; FRAME] = std::array::from_fn(|i| speech[(at + i) % half]);
            // The user joins in after 8 seconds
            let voice: [f32; FRAME] =
                std::array::from_fn(|i| if block > 800 { speech[half + (at + i) % half] } else { 0.0 });
            played.extend(far);
            let heard = |n: usize, delay: usize| if n >= delay { played[n - delay] } else { 0.0 };
            let mut mic: [f32; FRAME] = std::array::from_fn(|i| {
                let n = at + i;
                let room = 0.8 * heard(n, 2900) - 0.4 * heard(n, 3130) + 0.25 * heard(n, 3611) - 0.15 * heard(n, 4507);
                voice[i] + gain * room
            });
            let before = mic;
            let start = std::time::Instant::now();
            cancel.played(&far, 1);
            cancel.clean(&mut mic);
            inside += start.elapsed();
            if (400..800).contains(&block) {
                alone_in.extend(before);
                alone_out.extend(mic);
            } else if block > 900 {
                both_voice.extend(voice);
                both_out.extend(mic);
            }
        }
        println!(
            "{echo_db:>5} dB | {:>5.1} dB | {:>5.1} dB | {:.0}",
            gain_to_db(rms(&alone_in)) - gain_to_db(rms(&alone_out)),
            gain_to_db(rms(&both_out)) - gain_to_db(rms(&both_voice)),
            inside.as_micros() as f64 / blocks as f64
        );
    }
}
