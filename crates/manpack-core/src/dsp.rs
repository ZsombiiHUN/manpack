// SPDX-License-Identifier: MPL-2.0
//! Microphone processing, limiting and resampling.

use manpack_proto::{FRAME, SAMPLE_RATE};
use nnnoiseless::DenoiseState;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Async, FixedAsync, Resampler as _, SincInterpolationParameters, SincInterpolationType, WindowFunction};

pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.max(1e-6).log10()
}

pub fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
}

pub fn to_i16(sample: f32) -> i16 {
    (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

pub fn to_f32(sample: i16) -> f32 {
    f32::from(sample) / 32768.0
}

/// Far above full scale: loud microphones may exceed 1, only nonsense exceeds this.
const SENSELESS: f32 = 100.0;

/// Silences samples that are no numbers or absurdly large, as a broken driver may deliver them. Filters would remember
/// them forever, and the noise suppressor's Fourier transform can end the program over them.
pub fn drop_senseless(samples: &mut [f32]) {
    for s in samples {
        // Also true for NaN, which is not in any range
        if !(-SENSELESS..=SENSELESS).contains(s) {
            *s = 0.0;
        }
    }
}

/// Second-order high-pass at 80 Hz against rumble, bumps and hum.
struct HighPass {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl HighPass {
    fn new() -> Self {
        let w = 2.0 * std::f32::consts::PI * 80.0 / SAMPLE_RATE as f32;
        let alpha = w.sin() / std::f32::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        let b = f32::midpoint(1.0, w.cos()) / a0;
        Self { b: [b, -2.0 * b, b], a: [-2.0 * w.cos() / a0, (1.0 - alpha) / a0], z: [0.0; 2] }
    }

    fn process(&mut self, samples: &mut [f32]) {
        for s in samples {
            let x = *s;
            let y = self.b[0] * x + self.z[0];
            self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
            self.z[1] = self.b[2] * x - self.a[1] * y;
            *s = y;
        }
    }
}

/// Turns the microphone down between sentences, where the noise suppressor leaves some hum and clicks.
/// Opens within one block, so that no word loses its start.
struct PauseCut {
    gain: f32,
    quiet_for: u32,
}

impl PauseCut {
    const CUT: f32 = 0.1; // -20 dB
    /// Blocks without speech before it closes
    const WAIT: u32 = 25;

    fn process(&mut self, samples: &mut [f32], speech: f32) {
        self.quiet_for = if speech > 0.35 { 0 } else { self.quiet_for.saturating_add(1) };
        let from = self.gain;
        // Closes over about a quarter of a second
        self.gain = if self.quiet_for < Self::WAIT { 1.0 } else { (from * 0.91).max(Self::CUT) };
        let n = samples.len() as f32;
        for (i, s) in samples.iter_mut().enumerate() {
            // The way up takes a quarter of a block
            let t = i as f32 / if self.gain > from { n / 4.0 } else { n };
            *s *= from + (self.gain - from) * t.min(1.0);
        }
    }
}

/// Slow gain that brings speech to a common level.
struct AutoGain {
    db: f32,
}

impl AutoGain {
    const TARGET_DB: f32 = -20.0;

    fn process(&mut self, samples: &mut [f32], speech: bool) {
        let before = self.db;
        if speech {
            let wanted = (Self::TARGET_DB - gain_to_db(rms(samples))).clamp(-12.0, 24.0);
            // Down in about half a second, up over some seconds
            let speed = if wanted < self.db { 0.02 } else { 0.004 };
            self.db += (wanted - self.db) * speed;
        }
        let (from, to) = (db_to_gain(before), db_to_gain(self.db));
        let n = samples.len() as f32;
        for (i, s) in samples.iter_mut().enumerate() {
            *s *= from + (to - from) * i as f32 / n;
        }
    }
}

/// Keeps peaks below full scale without distortion: turns down within a block, recovers slowly.
pub struct Limiter {
    gain: f32,
}

impl Default for Limiter {
    fn default() -> Self {
        Self { gain: 1.0 }
    }
}

impl Limiter {
    const CEILING: f32 = 0.97;

    /// `samples` is interleaved with `channels` channels.
    pub fn process(&mut self, samples: &mut [f32], channels: usize) {
        let peak = samples.iter().fold(0f32, |p, s| p.max(s.abs()));
        let wanted = if peak > Self::CEILING { Self::CEILING / peak } else { 1.0 };
        let from = self.gain;
        let to = if wanted < from { wanted } else { from + (wanted - from) * 0.05 };
        // Reach the lower gain quickly; what little still sticks out is clipped
        let ramp = (samples.len() / channels / 8).max(1);
        for (i, frame) in samples.chunks_mut(channels).enumerate() {
            let t = (i as f32 / ramp as f32).min(1.0);
            for s in frame {
                *s = (*s * (from + (to - from) * t)).clamp(-1.0, 1.0);
            }
        }
        self.gain = to;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MicOptions {
    pub noise_suppression: bool,
    pub auto_gain: bool,
    pub gain_db: f32,
}

pub struct MicChain {
    high_pass: HighPass,
    denoise: Box<DenoiseState<'static>>,
    pause_cut: PauseCut,
    auto_gain: AutoGain,
    limiter: Limiter,
}

/// What the microphone chain found out about a block.
#[derive(Clone, Copy, Debug, Default)]
pub struct MicLevel {
    pub db: f32,
    /// 0 to 1
    pub speech: f32,
}

impl Default for MicChain {
    fn default() -> Self {
        Self {
            high_pass: HighPass::new(),
            denoise: DenoiseState::new(),
            pause_cut: PauseCut { gain: 1.0, quiet_for: 0 },
            auto_gain: AutoGain { db: 0.0 },
            limiter: Limiter::default(),
        }
    }
}

impl MicChain {
    pub fn process(&mut self, block: &mut [f32; FRAME], options: MicOptions) -> MicLevel {
        drop_senseless(block);
        self.high_pass.process(block);
        // Always run it: its speech detection drives voice activation and gain
        let mut input = [0f32; FRAME];
        for (i, s) in input.iter_mut().zip(block.iter()) {
            *i = s * 32768.0;
        }
        let mut clean = [0f32; FRAME];
        let speech = self.denoise.process_frame(&mut clean, &input);
        if options.noise_suppression {
            for (s, c) in block.iter_mut().zip(clean) {
                *s = c / 32768.0;
            }
            self.pause_cut.process(block, speech);
        }
        if options.auto_gain {
            let talking = speech > 0.7 && rms(block) > 0.001;
            self.auto_gain.process(block, talking);
        }
        let gain = db_to_gain(options.gain_db);
        block.iter_mut().for_each(|s| *s *= gain);
        self.limiter.process(block, 1);
        MicLevel { db: gain_to_db(rms(block)), speech }
    }
}

/// Streaming sample rate converter for interleaved audio.
pub struct Resampler {
    inner: Option<Async<f32>>,
    channels: usize,
    chunk: usize,
    pending: Vec<f32>,
    out: Vec<f32>,
}

impl Resampler {
    pub fn new(from: u32, to: u32, channels: usize) -> Result<Self, String> {
        if channels == 0 {
            return Err("sound needs at least one channel".into());
        }
        let chunk = (from as usize / 200).max(1); // 5 ms
        let ratio = f64::from(to) / f64::from(from);
        let inner = if from == to {
            None
        } else {
            let parameters = SincInterpolationParameters {
                sinc_len: 128,
                f_cutoff: None,
                oversampling_factor: 256,
                interpolation: SincInterpolationType::Linear,
                window: WindowFunction::BlackmanHarris2,
            };
            Some(
                Async::new_sinc(ratio, 1.0, &parameters, chunk, channels, FixedAsync::Input)
                    .map_err(|e| e.to_string())?,
            )
        };
        let out = vec![0.0; ((chunk as f64 * ratio) as usize + 16) * channels];
        Ok(Self { inner, channels, chunk, pending: Vec::new(), out })
    }

    /// Converts what it can and appends it to `sink`.
    pub fn push(&mut self, input: &[f32], sink: &mut Vec<f32>) {
        let Some(inner) = &mut self.inner else {
            sink.extend_from_slice(input);
            return;
        };
        self.pending.extend_from_slice(input);
        let block = self.chunk * self.channels;
        let mut used = 0;
        while self.pending.len() - used >= block {
            let needed = inner.output_frames_next();
            if self.out.len() < needed * self.channels {
                self.out.resize(needed * self.channels, 0.0);
            }
            let frames_out = self.out.len() / self.channels;
            let made = InterleavedSlice::new(&self.pending[used..used + block], self.channels, self.chunk)
                .ok()
                .and_then(|from| {
                    let mut to = InterleavedSlice::new_mut(&mut self.out, self.channels, frames_out).ok()?;
                    inner.process_into_buffer(&from, &mut to, None).ok()
                });
            if let Some((_, frames)) = made {
                sink.extend_from_slice(&self.out[..frames * self.channels]);
            }
            used += block;
        }
        self.pending.drain(..used);
    }

    /// Converts a whole clip.
    pub fn convert(from: u32, to: u32, channels: usize, clip: &[f32]) -> Result<Vec<f32>, String> {
        let mut resampler = Self::new(from, to, channels)?;
        let mut out = Vec::new();
        resampler.push(clip, &mut out);
        if resampler.inner.is_some() {
            // Push the tail through the filter
            let silence = vec![0.0; (resampler.chunk * 2 + 128) * channels];
            resampler.push(&silence, &mut out);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, rate: u32, seconds: f32, amplitude: f32) -> Vec<f32> {
        (0..(rate as f32 * seconds) as usize)
            .map(|i| amplitude * (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin())
            .collect()
    }

    /// Energy of `hz` in the signal compared with everything else, in dB.
    fn purity(samples: &[f32], hz: f32, rate: u32) -> f32 {
        let (mut re, mut im) = (0f64, 0f64);
        for (i, s) in samples.iter().enumerate() {
            let p = 2.0 * std::f64::consts::PI * f64::from(hz) * i as f64 / f64::from(rate);
            re += f64::from(*s) * p.cos();
            im += f64::from(*s) * p.sin();
        }
        let n = samples.len() as f64;
        let tone = 2.0 * (re * re + im * im) / (n * n);
        let total = samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / n;
        10.0 * (tone / (total - tone).max(1e-15)).log10() as f32
    }

    #[test]
    fn resampling_is_clean_and_keeps_length() {
        for rate in [44_100, 16_000, 96_000, 192_000] {
            let input = sine(1000.0, rate, 1.0, 0.5);
            let mut resampler = Resampler::new(rate, 48_000, 1).unwrap();
            let mut out = Vec::new();
            for part in input.chunks(333) {
                resampler.push(part, &mut out);
            }
            assert!((out.len() as i64 - 48_000).abs() < 600, "{rate}: {}", out.len());
            let steady = &out[4800..4800 + 38_400];
            assert!(purity(steady, 1000.0, 48_000) > 60.0, "{rate}: {}", purity(steady, 1000.0, 48_000));
            assert!((rms(steady) - 0.3535).abs() < 0.01);
        }
    }

    #[test]
    fn limiter_never_exceeds_full_scale() {
        let mut limiter = Limiter::default();
        let mut loud = sine(300.0, 48_000, 0.5, 3.0);
        for block in loud.chunks_mut(960) {
            limiter.process(block, 2);
        }
        assert!(loud.iter().all(|s| s.abs() <= 1.0));
        assert!(rms(&loud[9600..]) > 0.6);
        // Quiet audio passes untouched
        let mut limiter = Limiter::default();
        let quiet = sine(300.0, 48_000, 0.02, 0.5);
        let mut processed = quiet.clone();
        limiter.process(&mut processed, 1);
        assert_eq!(quiet, processed);
    }

    /// Feeds steady noise at about -37 dB and returns the level of the last second.
    fn noise_through(options: MicOptions) -> (f32, f32) {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut chain = MicChain::default();
        let mut tail = Vec::new();
        let mut speech = 0f32;
        for n in 0..500 {
            let block = &mut [0f32; FRAME];
            for s in block.iter_mut() {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *s = ((seed >> 40) as f32 / (1u32 << 24) as f32 - 0.5) * 0.05;
            }
            let level = chain.process(block, options);
            if n >= 400 {
                tail.extend_from_slice(block);
                speech = speech.max(level.speech);
            }
        }
        (gain_to_db(rms(&tail)), speech)
    }

    #[test]
    fn noise_is_suppressed_and_not_taken_for_speech() {
        let run =
            |noise_suppression, auto_gain| noise_through(MicOptions { noise_suppression, auto_gain, gain_db: 0.0 });
        let results = [run(false, false), run(true, false), run(false, true), run(true, true)];
        println!("dB and speech: nothing, suppression, gain, both: {results:?}");
        assert!(results[1].0 < results[0].0 - 20.0, "suppression is weak");
        assert!((results[2].0 - results[0].0).abs() < 1.0, "gain reacts to noise");
        assert!(results[3].0 < results[0].0 - 20.0, "gain brings noise back");
        assert!(results.iter().all(|r| r.1 < 0.5), "noise taken for speech");
    }
}
