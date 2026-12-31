// SPDX-License-Identifier: MPL-2.0
//! Microphone and speakers. One thread runs the engine; the system's audio callbacks only move samples
//! through lock-free rings.

use crate::dsp::Resampler;
use crate::engine::Engine;
use crate::shared::{DeviceStatus, Shared, lock};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use manpack_proto::{FRAME, SAMPLE_RATE};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Try again this long after a device failed.
const RETRY: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceName {
    pub id: String,
    pub name: String,
}

fn describe(device: &cpal::Device) -> Option<DeviceName> {
    Some(DeviceName { id: device.id().ok()?.to_string(), name: device.description().ok()?.name().to_owned() })
}

/// All microphones and all speakers.
pub fn list() -> (Vec<DeviceName>, Vec<DeviceName>) {
    let host = cpal::default_host();
    let inputs = host.input_devices().map_or_default(|d| d.filter_map(|d| describe(&d)).collect());
    let outputs = host.output_devices().map_or_default(|d| d.filter_map(|d| describe(&d)).collect());
    (inputs, outputs)
}

fn find(wanted: Option<&str>, default: Option<cpal::Device>) -> Result<cpal::Device, String> {
    match wanted {
        None => default.ok_or_else(|| "no device found".into()),
        Some(id) => {
            let id = id.parse().map_err(|_| "unknown device")?;
            cpal::default_host().device_by_id(&id).ok_or_else(|| "the chosen device is not connected".into())
        }
    }
}

/// Set by a stream that has to be opened again.
type Broken = Arc<AtomicBool>;

fn on_error(broken: &Broken) -> impl FnMut(cpal::Error) + Send + 'static {
    let broken = broken.clone();
    move |e| {
        use cpal::ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
        // These leave the stream running
        if !matches!(e.kind(), Xrun | RealtimeDenied | DeviceChanged) {
            broken.store(true, Relaxed);
        }
    }
}

struct Input {
    _stream: cpal::Stream,
    ring: rtrb::Consumer<f32>,
    resampler: Resampler,
    fresh: Vec<f32>,
    /// 48 kHz mono
    ready: Vec<f32>,
    broken: Broken,
    name: String,
}

macro_rules! by_format {
    ($format:expr, $build:ident ( $($arg:expr),* )) => {
        match $format {
            SampleFormat::F32 => $build::<f32>($($arg),*),
            SampleFormat::I16 => $build::<i16>($($arg),*),
            SampleFormat::I32 => $build::<i32>($($arg),*),
            SampleFormat::F64 => $build::<f64>($($arg),*),
            SampleFormat::U16 => $build::<u16>($($arg),*),
            SampleFormat::U8 => $build::<u8>($($arg),*),
            other => Err(format!("unsupported sample format {other}")),
        }
    };
}

fn build_input<T: SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut ring: rtrb::Producer<f32>,
    broken: &Broken,
) -> Result<cpal::Stream, String>
where
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let callback = move |data: &[T], _: &cpal::InputCallbackInfo| {
        for frame in data.chunks_exact(channels) {
            // Headset microphones often show up as two channels
            let used = channels.min(2);
            let sum: f32 = frame[..used].iter().map(|s| f32::from_sample_(*s)).sum();
            let _ = ring.push(sum / used as f32);
        }
    };
    device.build_input_stream(config, callback, on_error(broken), None).map_err(|e| e.to_string())
}

fn build_output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut ring: rtrb::Consumer<f32>,
    broken: &Broken,
    largest: Arc<AtomicUsize>,
) -> Result<cpal::Stream, String> {
    let channels = config.channels as usize;
    let callback = move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
        largest.fetch_max(data.len() / channels, Relaxed);
        take(&mut ring, data, channels);
    };
    device.build_output_stream(config, callback, on_error(broken), None).map_err(|e| e.to_string())
}

/// Fills what the device asks for from the ring, and the rest with silence. Only whole frames: the other thread may be
/// in the middle of writing one, and then left and right would change places for good.
fn take<T: SizedSample + FromSample<f32>>(ring: &mut rtrb::Consumer<f32>, data: &mut [T], channels: usize) {
    let ready = ring.slots() / channels * channels;
    for (n, s) in data.iter_mut().enumerate() {
        let sample = if n < ready { ring.pop().unwrap_or(0.0) } else { 0.0 };
        *s = T::from_sample_(sample);
    }
}

impl Input {
    fn open(wanted: Option<&str>) -> Result<Self, String> {
        let device = find(wanted, cpal::default_host().default_input_device())?;
        let name = describe(&device).map_or_default(|d| d.name);
        let supported = device.default_input_config().map_err(|e| e.to_string())?;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let rate = config.sample_rate;
        let (producer, ring) = rtrb::RingBuffer::new(rate as usize / 2);
        let broken = Broken::default();
        let stream = by_format!(format, build_input(&device, config, producer, &broken))?;
        stream.play().map_err(|e| e.to_string())?;
        let resampler = Resampler::new(rate, SAMPLE_RATE, 1)?;
        Ok(Self { _stream: stream, ring, resampler, fresh: Vec::new(), ready: Vec::new(), broken, name })
    }

    /// The next 10 ms, if they are here.
    fn next(&mut self) -> Option<[f32; FRAME]> {
        self.fresh.clear();
        while let Ok(s) = self.ring.pop() {
            self.fresh.push(s);
        }
        self.resampler.push(&self.fresh, &mut self.ready);
        // After a pause of this thread, drop old sound rather than stay behind for ever
        if self.ready.len() > FRAME * 12 {
            self.ready.drain(..self.ready.len() - FRAME * 2);
        }
        let block = self.ready.first_chunk::<FRAME>().copied()?;
        self.ready.drain(..FRAME);
        Some(block)
    }
}

struct Output {
    _stream: cpal::Stream,
    ring: rtrb::Producer<f32>,
    resampler: Resampler,
    converted: Vec<f32>,
    /// Channels of the device
    channels: usize,
    /// Channels the engine mixes
    mixed: usize,
    speaker_mask: u32,
    rate: u32,
    /// Most frames the device has asked for at once
    largest: Arc<AtomicUsize>,
    broken: Broken,
    name: String,
}

impl Output {
    fn open(wanted: Option<&str>) -> Result<Self, String> {
        let device = find(wanted, cpal::default_host().default_output_device())?;
        let name = describe(&device).map_or_default(|d| d.name);
        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let (rate, channels) = (config.sample_rate, config.channels as usize);
        // Windows' usual layouts; any other gets stereo in its first two channels
        let (mixed, speaker_mask) = match channels {
            1 => (1, 0x4),
            6 => (6, 0x60F),
            8 => (8, 0x63F),
            _ => (2, 0x3),
        };
        let (ring, consumer) = rtrb::RingBuffer::new(rate as usize / 2 * channels);
        let (broken, largest) = (Broken::default(), Arc::new(AtomicUsize::new(0)));
        let stream = by_format!(format, build_output(&device, config, consumer, &broken, largest.clone()))?;
        stream.play().map_err(|e| e.to_string())?;
        let resampler = Resampler::new(SAMPLE_RATE, rate, mixed)?;
        Ok(Self {
            _stream: stream,
            ring,
            resampler,
            converted: Vec::new(),
            channels,
            mixed,
            speaker_mask,
            rate,
            largest,
            broken,
            name,
        })
    }

    fn hungry(&self) -> bool {
        let waiting = (self.ring.buffer().capacity() - self.ring.slots()) / self.channels;
        // One device period, and 6 ms for this thread to wake up
        waiting < self.largest.load(Relaxed).max(self.rate as usize / 100) + self.rate as usize * 6 / 1000
    }

    fn write(&mut self, block: &[f32]) {
        self.converted.clear();
        self.resampler.push(block, &mut self.converted);
        for frame in self.converted.chunks_exact(self.mixed) {
            if self.ring.slots() < self.channels {
                break;
            }
            for c in 0..self.channels {
                let _ = self.ring.push(frame.get(c).copied().unwrap_or(0.0));
            }
        }
    }
}

/// Runs the engine until `quit`. Without a device, that side keeps ticking on a clock, so plugins and the
/// connection do not notice.
pub fn run(shared: &Shared, mut engine: Engine, quit: &AtomicBool) {
    raise_priority();
    let start = Instant::now();
    let (mut input, mut output): (Option<Input>, Option<Output>) = (None, None);
    let mut generation = None;
    let (mut retry_input, mut retry_output) = (start, start);
    let mut clock = start;
    while !quit.load(Relaxed) {
        let now = Instant::now();
        let current = shared.controls.device_generation.load(Relaxed);
        if generation != Some(current) {
            generation = Some(current);
            (input, output) = (None, None);
            (retry_input, retry_output) = (now, now);
        }
        if input.as_ref().is_some_and(|i| i.broken.load(Relaxed)) {
            input = None;
            retry_input = now + RETRY;
        }
        if output.as_ref().is_some_and(|o| o.broken.load(Relaxed)) {
            output = None;
            retry_output = now + RETRY;
        }
        if input.is_none() && now >= retry_input {
            retry_input = now + RETRY;
            let opened = Input::open(shared.settings().input_device.as_deref());
            let state = opened.as_ref().map(|i| i.name.clone()).map_err(Clone::clone);
            report(shared, |d| d.input = state);
            input = opened.ok();
        }
        if output.is_none() && now >= retry_output {
            retry_output = now + RETRY;
            let opened = Output::open(shared.settings().output_device.as_deref());
            let state = opened.as_ref().map(|o| o.name.clone()).map_err(Clone::clone);
            report(shared, |d| d.output = state);
            output = opened.ok();
            clock = Instant::now();
        }

        let ms = |t: Instant| (t - start).as_secs_f64() * 1000.0;
        while let Some(mut block) = input.as_mut().and_then(Input::next) {
            engine.capture(&mut block);
        }
        engine.receive(ms(Instant::now()));
        match &mut output {
            Some(output) => {
                // At most a few blocks per round, so that a stuck device cannot trap us here
                for _ in 0..8 {
                    if !output.hungry() {
                        break;
                    }
                    let block = engine.render(ms(Instant::now()), output.mixed, output.speaker_mask);
                    output.write(block);
                }
            }
            None => {
                while clock <= now {
                    engine.render(ms(clock), 2, 0x3);
                    clock += Duration::from_millis(10);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn report(shared: &Shared, change: impl FnOnce(&mut DeviceStatus)) {
    let mut devices = lock(&shared.devices);
    let before = devices.clone();
    change(&mut devices);
    let after = devices.clone();
    drop(devices);
    for (what, old, new) in [("Microphone", &before.input, &after.input), ("Speakers", &before.output, &after.output)] {
        if old != new {
            shared.log(match new {
                Ok(name) => format!("{what}: {name}"),
                Err(e) => format!("{what}: {e}"),
            });
        }
    }
}

#[cfg(windows)]
fn raise_priority() {
    use windows_sys::Win32::System::Threading::*;
    // SAFETY: no pointers involved. If it fails, audio still works at normal priority.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
}

#[cfg(not(windows))]
fn raise_priority() {}

#[cfg(test)]
mod tests {
    use super::*;

    /// The device may ask at any moment, also when the other thread has written only half a frame.
    #[test]
    fn left_and_right_never_change_places() {
        let (mut ours, mut theirs) = rtrb::RingBuffer::new(8);
        let mut heard = [9.0f32; 4];
        ours.push(0.5).unwrap();
        take(&mut theirs, &mut heard, 2);
        assert_eq!(heard, [0.0; 4]);
        for s in [-0.5, 0.5, -0.5] {
            ours.push(s).unwrap();
        }
        take(&mut theirs, &mut heard, 2);
        assert_eq!(heard, [0.5, -0.5, 0.5, -0.5]);
    }
}
