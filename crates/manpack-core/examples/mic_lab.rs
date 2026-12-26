// SPDX-License-Identifier: MPL-2.0
//! Scores the microphone chain: `mic_lab speech.wav` (48 kHz, 16-bit, mono, 44-byte header).
//! Mixes noises into the speech and compares levels in pauses and in words, before and after.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_core::dsp::{MicChain, MicOptions, gain_to_db, rms, to_f32};
use manpack_core::proto::FRAME;

fn main() {
    let path = std::env::args().nth(1).expect("usage: mic_lab speech.wav");
    let bytes = std::fs::read(path).unwrap();
    let speech: Vec<f32> =
        bytes[44..].as_chunks::<2>().0.iter().map(|b| to_f32(i16::from_le_bytes([b[0], b[1]]))).collect();
    let frames = speech.len() / FRAME;
    let level: Vec<f32> = speech.as_chunks::<FRAME>().0.iter().map(|f| gain_to_db(rms(f))).collect();
    let words: Vec<bool> = level.iter().map(|l| *l > -35.0).collect();
    // Pauses count from 100 ms after to 50 ms before a word
    let pauses: Vec<bool> =
        (0..frames).map(|i| level[i.saturating_sub(10)..(i + 6).min(frames)].iter().all(|l| *l < -55.0)).collect();
    println!("{frames} frames, {} in words, {} in pauses", count(&words), count(&pauses));
    println!(
        "{:<8} {:>5} | pauses in, out, cut | words, starts change | speech in pauses, words | words over 0.6",
        "noise", "dB"
    );
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut white = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 40) as f32 / (1u32 << 23) as f32 - 1.0
    };
    for name in ["none", "white", "fan", "hum", "clicks"] {
        for target in [-50.0f32, -40.0, -30.0] {
            let (mut low, mut phase) = (0f32, 0f32);
            let mut noise: Vec<f32> = (0..speech.len())
                .map(|i| match name {
                    "white" => white(),
                    "fan" => {
                        low += (white() - low) * 0.05;
                        low
                    }
                    "hum" => {
                        phase += 2.0 * std::f32::consts::PI * 100.0 / 48_000.0;
                        phase.sin() + 0.5 * (3.0 * phase).sin() + 0.2 * white()
                    }
                    "clicks" => white() * (-((i % 7200) as f32) / 150.0).exp(),
                    _ => 0.0,
                })
                .collect();
            let gain = 10f32.powf(target / 20.0) / rms(&noise).max(1e-9);
            noise.iter_mut().for_each(|n| *n *= gain);
            let mut chain = MicChain::default();
            let options = MicOptions { noise_suppression: true, auto_gain: false, gain_db: 0.0 };
            let (mut quiet_in, mut quiet_out, mut loud_in, mut loud_out) = (vec![], vec![], vec![], vec![]);
            let (mut start_in, mut start_out) = (vec![], vec![]);
            let (mut p_quiet, mut p_loud, mut hits) = (0f32, 0f32, 0);
            for i in 0..frames - 1 {
                let range = i * FRAME..(i + 1) * FRAME;
                let mut block: [f32; FRAME] = std::array::from_fn(|k| speech[range.start + k] + noise[range.start + k]);
                let before = block;
                let found = chain.process(&mut block, options);
                if pauses[i] {
                    quiet_in.extend_from_slice(&before);
                    quiet_out.extend_from_slice(&block);
                    p_quiet += found.speech;
                }
                // The first 50 ms of a word after a pause; the suppressor is one block late
                if i > 0 && (i.saturating_sub(6)..i).any(|k| words[k] && k > 0 && pauses_before(&level, k)) {
                    start_in.extend_from_slice(&speech[range.start - FRAME..range.start]);
                    start_out.extend_from_slice(&block);
                }
                if words[i] {
                    loud_in.extend_from_slice(&speech[range]);
                    loud_out.extend_from_slice(&block);
                    p_loud += found.speech;
                    hits += usize::from(found.speech > 0.6);
                }
            }
            let db = |v: &Vec<f32>| gain_to_db(rms(v));
            println!(
                "{name:<8} {target:>5} | {:>6.1} {:>6.1} {:>5.1} | {:>5.1} {:>5.1} | {:.2} {:.2} | {:.0} %",
                db(&quiet_in),
                db(&quiet_out),
                db(&quiet_in) - db(&quiet_out),
                db(&loud_out) - db(&loud_in),
                db(&start_out) - db(&start_in),
                p_quiet / count(&pauses) as f32,
                p_loud / count(&words) as f32,
                100.0 * hits as f32 / count(&words) as f32
            );
            if name == "none" {
                break;
            }
        }
    }
}

fn pauses_before(level: &[f32], i: usize) -> bool {
    i >= 15 && level[i - 15..i].iter().all(|l| *l < -35.0)
}

fn count(flags: &[bool]) -> usize {
    flags.iter().filter(|f| **f).count()
}
