// SPDX-License-Identifier: MPL-2.0
//! Takes the sound of the user's own speakers out of the microphone, with WebRTC's echo canceller (AEC3).

use crate::dsp::drop_senseless;
use manpack_proto::{FRAME, SAMPLE_RATE};
use sonora::config::{EchoCanceller, TransparentModeType};
use sonora::{AudioProcessing, Config, StreamConfig};

pub struct EchoCancel {
    processing: AudioProcessing,
    speakers: [f32; FRAME],
    out: [f32; FRAME],
}

impl Default for EchoCancel {
    fn default() -> Self {
        let mono = StreamConfig::new(SAMPLE_RATE, 1);
        // This way of noticing headphones takes about 2 seconds of sound; the default takes up to 10, and turns the
        // user down until then
        let canceller = EchoCanceller { transparent_mode: TransparentModeType::Hmm, ..EchoCanceller::default() };
        let config = Config { echo_canceller: Some(canceller), ..Config::default() };
        let processing = AudioProcessing::builder().config(config).capture_config(mono).render_config(mono).build();
        Self { processing, speakers: [0.0; FRAME], out: [0.0; FRAME] }
    }
}

impl EchoCancel {
    /// What the speakers are about to play: one interleaved block.
    pub fn played(&mut self, block: &[f32], channels: usize) {
        for (mono, frame) in self.speakers.iter_mut().zip(block.chunks(channels)) {
            *mono = frame.iter().sum::<f32>() / channels as f32;
        }
        // Fails only for a wrong block size, which cannot happen here
        let _ = self.processing.process_render_f32(&[&self.speakers], &mut [&mut self.out]);
    }

    /// Cleans one block from the microphone. Finds the delay between speakers and microphone by itself.
    pub fn clean(&mut self, block: &mut [f32; FRAME]) {
        drop_senseless(block);
        if self.processing.process_capture_f32(&[&block[..]], &mut [&mut self.out]).is_ok() {
            *block = self.out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{gain_to_db, rms};

    /// Sounds a little like speech: noise with a moving colour, in syllables.
    struct Voice {
        seed: u64,
        low: [f32; 2],
        at: usize,
        colour: f32,
        /// Syllables per second
        pace: f32,
    }

    impl Voice {
        fn new(seed: u64, colour: f32, pace: f32) -> Self {
            Self { seed, low: [0.0; 2], at: 0, colour, pace }
        }

        fn next(&mut self) -> f32 {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 7;
            self.seed ^= self.seed << 17;
            let white = (self.seed >> 40) as f32 / (1u32 << 23) as f32 - 1.0;
            let t = self.at as f32 / SAMPLE_RATE as f32;
            self.at += 1;
            let cut = self.colour * (1.0 + 0.5 * (t * 7.0).sin());
            self.low[0] += (white - self.low[0]) * cut;
            self.low[1] += (self.low[0] - self.low[1]) * cut;
            let syllable = (t * std::f32::consts::TAU * self.pace).sin().max(0.0);
            self.low[1] * syllable
        }
    }

    /// Delay, two hard reflections and a tail of about 100 ms.
    fn room() -> Vec<(usize, f32)> {
        let mut paths = vec![(2900, 0.5), (3100, -0.25), (3500, 0.15)];
        let mut sign = 1.0;
        for n in 1..40 {
            sign = -sign;
            paths.push((3500 + n * 127, sign * 0.1 * (-(n as f32) / 12.0).exp()));
        }
        paths
    }

    /// Runs `seconds`; the user joins in after 40 % of them. About the last three, returns the levels in dB of echo,
    /// microphone and result, then the result and the user's voice.
    fn call(seconds: usize, talk: bool, speakers: bool) -> (f32, f32, f32, Vec<f32>, Vec<f32>) {
        let (mut far, mut near) = (Voice::new(0x1234_5678_9ABC, 0.15, 2.0), Voice::new(0xFEDC_BA98_7654, 0.3, 3.1));
        let (room, mut cancel) = (room(), EchoCancel::default());
        let mut played: Vec<f32> = Vec::new();
        let (mut echoes, mut mics, mut outs, mut own) = (vec![], vec![], vec![], vec![]);
        for block in 0..seconds * 100 {
            let far: [f32; FRAME] = std::array::from_fn(|_| far.next() * 2.0);
            cancel.played(&far.iter().flat_map(|s| [*s, *s]).collect::<Vec<_>>(), 2);
            played.extend(far);
            let first = block * FRAME;
            let heard = |i: usize| -> f32 {
                room.iter().filter(|(d, _)| first + i >= *d).map(|(d, g)| played[first + i - d] * g).sum()
            };
            let echo: [f32; FRAME] = std::array::from_fn(|i| if speakers { heard(i) } else { 0.0 });
            let voice: [f32; FRAME] =
                std::array::from_fn(|_| if talk && block >= seconds * 40 { near.next() } else { 0.0 });
            let mic: [f32; FRAME] = std::array::from_fn(|i| echo[i] + voice[i]);
            let mut out = mic;
            cancel.clean(&mut out);
            if block >= (seconds - 3) * 100 {
                echoes.extend(echo);
                mics.extend(mic);
                outs.extend(out);
                own.extend(voice);
            }
        }
        (gain_to_db(rms(&echoes)), gain_to_db(rms(&mics)), gain_to_db(rms(&outs)), outs, own)
    }

    /// 1 if both get louder and quieter together, in steps of 10 ms. The waveforms themselves differ: the canceller's
    /// filters shift phases, which nobody hears.
    fn likeness(a: &[f32], b: &[f32]) -> f32 {
        let levels = |x: &[f32]| x.as_chunks::<FRAME>().0.iter().map(|f| rms(f)).collect::<Vec<_>>();
        let (a, b) = (levels(a), levels(b));
        let mean = |x: &[f32]| x.iter().sum::<f32>() / x.len() as f32;
        let (ma, mb) = (mean(&a), mean(&b));
        let dot: f32 = a.iter().zip(&b).map(|(x, y)| (x - ma) * (y - mb)).sum();
        let size = |x: &[f32], m: f32| x.iter().map(|v| (v - m) * (v - m)).sum::<f32>().sqrt();
        dot / (size(&a, ma) * size(&b, mb)).max(1e-9)
    }

    #[test]
    fn the_speakers_go_and_the_user_stays() {
        let (echo, _, out, ..) = call(10, false, true);
        println!("echo {echo:.0} dB, left {out:.0} dB");
        assert!(out < echo - 30.0, "{echo} {out}");

        let (echo, mic, out, result, own) = call(10, true, true);
        let (before, after) = (gain_to_db(rms(&own)), likeness(&result, &own));
        println!(
            "both talk: echo {echo:.0} dB, own voice {before:.0} dB, mic {mic:.0} dB, out {out:.0} dB, {after:.2}"
        );
        assert!((out - before).abs() < 4.0 && after > 0.8, "{before} {out} {after}");

        // With headphones little may change. Real speech loses about 1 dB (examples/echo_lab.rs), this noise more
        let (.., out, result, own) = call(6, true, false);
        let (before, after) = (gain_to_db(rms(&own)), likeness(&result, &own));
        println!("headphones: own voice {before:.1} dB, out {out:.1} dB, {after:.2}");
        assert!((out - before).abs() < 2.5 && after > 0.75, "{before} {out} {after}");
    }
}
