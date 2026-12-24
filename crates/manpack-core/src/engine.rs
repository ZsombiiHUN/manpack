//! Everything between the devices and the network, in 10 ms steps. Knows neither, so tests can drive it.

use crate::dsp::{Limiter, MicChain, to_f32, to_i16};
use crate::echo::EchoCancel;
use crate::jitter::{JitterBuffer, Pull, Stats};
use crate::plugin::Plugins;
use crate::settings::MicMode;
use crate::shared::{AudioEvent, AudioView, Shared};
use manpack_proto::*;
use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, mpsc};

/// How long voice activation keeps sending after the last speech, in frames.
const HANGOVER: u32 = 35;

struct Remote {
    jitter: JitterBuffer,
    decoder: opus::Decoder,
    /// What everybody else was told
    talking: bool,
}

pub struct Engine {
    shared: Arc<Shared>,
    plugins: Arc<Plugins>,
    events: mpsc::Receiver<AudioEvent>,
    /// Only while switched on
    echo: Option<Box<EchoCancel>>,
    mic: MicChain,
    encoder: opus::Encoder,
    bitrate: i32,
    sequence: u32,
    /// The last block was sent
    sending: bool,
    hangover: u32,
    remotes: HashMap<ClientId, Remote>,
    sounds: Vec<(Vec<f32>, usize)>,
    monitor: Vec<f32>,
    limiter: Limiter,
    mix: Vec<f32>,
    mix16: Vec<i16>,
}

impl Engine {
    pub fn new(
        shared: Arc<Shared>,
        plugins: Arc<Plugins>,
        events: mpsc::Receiver<AudioEvent>,
    ) -> Result<Self, opus::Error> {
        let mut encoder = opus::Encoder::new(SAMPLE_RATE, opus::Channels::Mono, opus::Application::Voip)?;
        // Opus' own error correction would cost quality; every packet carries the frame before it instead.
        // The loss setting makes frames depend less on each other.
        encoder.set_packet_loss_perc(5)?;
        encoder.set_complexity(9)?;
        Ok(Self {
            shared,
            plugins,
            events,
            echo: None,
            mic: MicChain::default(),
            encoder,
            bitrate: 0,
            sequence: 0,
            sending: false,
            hangover: 0,
            remotes: HashMap::new(),
            sounds: Vec::new(),
            monitor: Vec::new(),
            limiter: Limiter::default(),
            mix: Vec::new(),
            mix16: Vec::new(),
        })
    }

    fn wants_to_send(&mut self, view: &AudioView, speech: f32) -> bool {
        let controls = &self.shared.controls;
        let gate = match view.mic_mode {
            MicMode::AlwaysOn => true,
            MicMode::PushToTalk => controls.push_to_talk.load(Relaxed),
            MicMode::VoiceActivation => {
                if speech >= view.voice_threshold {
                    self.hangover = HANGOVER;
                } else {
                    self.hangover = self.hangover.saturating_sub(1);
                }
                self.hangover > 0
            }
        };
        let allowed = !view.mic_blocked && view.online && !controls.mic_muted.load(Relaxed);
        controls.user_talking.store(gate && allowed, Relaxed);
        (gate || view.mic_open) && allowed
    }

    /// One block from the microphone.
    pub fn capture(&mut self, block: &mut [f32; FRAME]) {
        let view = self.shared.view();
        if view.echo_cancellation != self.echo.is_some() {
            self.echo = view.echo_cancellation.then(Box::default);
        }
        if let Some(echo) = &mut self.echo {
            echo.clean(block);
        }
        let level = self.mic.process(block, view.mic);
        self.shared.controls.set_level(level);
        self.sequence = self.sequence.wrapping_add(1);

        if self.shared.controls.mic_test.load(Relaxed) {
            self.monitor.extend_from_slice(block);
            // Never let the echo of one's own voice fall far behind
            let excess = self.monitor.len().saturating_sub(FRAME * 6);
            self.monitor.drain(..excess);
        } else {
            self.monitor.clear();
        }

        let mut samples = block.map(to_i16);
        let wanted = self.wants_to_send(&view, level.speech);
        let send = self.plugins.mic(&mut samples, wanted);
        if !send && !self.sending {
            return;
        }
        // Fade over the first and the last block, so that neither clicks
        if send != self.sending {
            for (i, s) in samples.iter_mut().enumerate() {
                let t = i as f32 / FRAME as f32;
                *s = (f32::from(*s) * if send { t } else { 1.0 - t }) as i16;
            }
        }
        if send && !self.sending {
            let _ = self.encoder.reset_state();
        }
        if self.bitrate != view.bitrate && self.encoder.set_bitrate(opus::Bitrate::Bits(view.bitrate)).is_ok() {
            self.bitrate = view.bitrate;
        }
        let mut payload = [0u8; MAX_VOICE - SEAL_OVERHEAD];
        if let Ok(length) = self.encoder.encode(&samples, &mut payload) {
            self.shared.send_voice(self.sequence, !self.sending, !send, &payload[..length]);
        }
        if send != self.sending {
            self.sending = send;
            self.shared.controls.transmitting.store(send, Relaxed);
            self.shared.set_talking(view.own_id, send);
        }
    }

    /// Takes in what arrived from the network. `now` is in milliseconds from any fixed point.
    pub fn receive(&mut self, now: f64) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                AudioEvent::Voice(from, frame) => {
                    let remote = match self.remotes.entry(from) {
                        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                        std::collections::hash_map::Entry::Vacant(e) => {
                            let Ok(decoder) = opus::Decoder::new(SAMPLE_RATE, opus::Channels::Mono) else { continue };
                            e.insert(Remote { jitter: JitterBuffer::default(), decoder, talking: false })
                        }
                    };
                    remote.jitter.push(frame, now);
                }
                AudioEvent::Left(client) => {
                    self.remotes.remove(&client);
                }
                AudioEvent::Reset => {
                    self.remotes.clear();
                    self.sending = false;
                    self.shared.controls.transmitting.store(false, Relaxed);
                    self.shared.controls.user_talking.store(false, Relaxed);
                }
                AudioEvent::Sound(sound) => self.sounds.push((sound, 0)),
            }
        }
    }

    /// The next block for the speakers, interleaved.
    pub fn render(&mut self, now: f64, channels: usize, speaker_mask: u32) -> &[f32] {
        let view = self.shared.view();
        let deafened = self.shared.controls.deafened.load(Relaxed);
        self.mix.clear();
        self.mix.resize(FRAME * channels, 0.0);

        for (&client, remote) in &mut self.remotes {
            let voice = remote.next(now);
            if remote.talking != voice.is_some() && self.shared.set_talking(client, voice.is_some()) {
                remote.talking = voice.is_some();
            }
            let Some(mut voice) = voice else { continue };
            if deafened || view.muted.contains(&client) {
                continue;
            }
            if let Some(gain) = view.gains.get(&client) {
                voice.iter_mut().for_each(|s| *s *= gain);
            }
            let stereo = self.plugins.voice(client, &voice.map(to_i16));
            for (frame, voice) in self.mix.chunks_mut(channels).zip(stereo.chunks(2)) {
                add_stereo(frame, to_f32(voice[0]), to_f32(voice[1]));
            }
        }

        for (sound, position) in &mut self.sounds {
            for (frame, s) in self.mix.chunks_mut(channels).zip(sound[*position..].as_chunks::<2>().0) {
                add_stereo(frame, s[0], s[1]);
            }
            *position = (*position + FRAME * 2).min(sound.len());
        }
        self.sounds.retain(|(sound, position)| *position + 1 < sound.len());

        self.limiter.process(&mut self.mix, channels);
        if view.online {
            self.mix16.clear();
            self.mix16.extend(self.mix.iter().map(|s| to_i16(*s)));
            self.plugins.mix(&mut self.mix16, channels as u32, speaker_mask);
            for (out, s) in self.mix.iter_mut().zip(&self.mix16) {
                *out = to_f32(*s);
            }
        }
        if deafened {
            self.mix.fill(0.0);
        }
        if self.monitor.len() >= FRAME {
            for (frame, s) in self.mix.chunks_mut(channels).zip(self.monitor.drain(..FRAME)) {
                add_stereo(frame, s, s);
            }
        }
        self.mix.iter_mut().for_each(|s| *s = (*s * view.output_gain).clamp(-1.0, 1.0));
        if let Some(echo) = &mut self.echo {
            echo.played(&self.mix, channels);
        }
        &self.mix
    }

    /// Delay in ms and counts, by client
    pub fn stats(&self) -> Vec<(ClientId, f64, Stats)> {
        self.remotes.iter().map(|(id, r)| (*id, r.jitter.delay_ms(), r.jitter.stats)).collect()
    }
}

fn add_stereo(frame: &mut [f32], left: f32, right: f32) {
    if let [mono] = frame {
        *mono += f32::midpoint(left, right);
    } else {
        frame[0] += left;
        frame[1] += right;
    }
}

impl Remote {
    fn next(&mut self, now: f64) -> Option<[f32; FRAME]> {
        let mut out = [0f32; FRAME];
        match self.jitter.pull(now) {
            Pull::Idle => return None,
            Pull::Frame { packet, squeeze } => {
                self.decode(&packet.opus, &mut out);
                if let Some(second) = squeeze {
                    // Blend two frames into the time of one: barely audible, and 10 ms less delay
                    let mut other = [0f32; FRAME];
                    self.decode(&second.opus, &mut other);
                    for (i, (a, b)) in out.iter_mut().zip(other).enumerate() {
                        let t = i as f32 / FRAME as f32;
                        *a = *a * (1.0 - t) + b * t;
                    }
                }
            }
            Pull::Lost => self.decode(&[], &mut out),
        }
        Some(out)
    }

    /// Anything but one 10 ms frame, for example from a hostile client, becomes invented sound instead.
    fn decode(&mut self, packet: &[u8], out: &mut [f32; FRAME]) {
        let regular = packet.is_empty() || matches!(opus::packet::get_nb_samples(packet, SAMPLE_RATE), Ok(FRAME));
        let packet = if regular { packet } else { &[] };
        if !matches!(self.decoder.decode_float(packet, out, false), Ok(FRAME)) {
            out.fill(0.0);
        }
    }
}
