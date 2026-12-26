// SPDX-License-Identifier: MPL-2.0
//! Everything between the devices and the network, in 10 ms steps. Knows neither, so tests can drive it.

use crate::cue::Cue;
use crate::dsp::{Limiter, MicChain, rms, to_f32, to_i16};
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
/// About -45 dB: an open microphone in a quiet room does not silence the others.
const AUDIBLE: f32 = 0.0056;
const AUDIBLE_FOR: u32 = 40;
/// 12 dB quieter
const DUCKED: f32 = 0.25;
/// Per block; from one end to the other in 100 ms
const DUCK_STEP: f32 = 0.075;

struct Remote {
    jitter: JitterBuffer,
    decoder: opus::Decoder,
    /// What everybody else was told
    talking: bool,
    /// What they say is for us and not for the channel
    whisper: bool,
    /// Blocks for which they still count as heard, after a pause for breath
    audible: u32,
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
    /// Where to: 0 for the channel, or a whisper
    stream: u8,
    /// How many more blocks to send without speech, or without the key
    hangover: u32,
    remotes: HashMap<ClientId, Remote>,
    sounds: Vec<(Vec<f32>, usize)>,
    cues: Vec<(Vec<f32>, usize)>,
    monitor: Vec<f32>,
    limiter: Limiter,
    mix: Vec<f32>,
    mix16: Vec<i16>,
    /// Gain of the others while somebody with priority talks
    duck: f32,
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
            stream: 0,
            hangover: 0,
            remotes: HashMap::new(),
            sounds: Vec::new(),
            cues: Vec::new(),
            monitor: Vec::new(),
            limiter: Limiter::default(),
            mix: Vec::new(),
            mix16: Vec::new(),
            duck: 1.0,
        })
    }

    /// Whether to send this block, and in which stream.
    fn wants_to_send(&mut self, view: &AudioView, speech: f32) -> (bool, u8) {
        let controls = &self.shared.controls;
        let allowed = !view.mic_blocked && view.online && !controls.mic_muted.load(Relaxed);
        let key = controls.push_to_talk.load(Relaxed);
        let whisper = controls.whisper.load(Relaxed);
        if whisper > 0 {
            // At least one more block, which ends the whisper
            self.hangover = view.release_blocks.max(1);
        } else if self.stream > 0 && self.hangover > 0 && !key {
            self.hangover -= 1;
        } else if self.stream > 0 {
            self.hangover = 0;
        }
        if whisper > 0 || (self.stream > 0 && self.hangover > 0) {
            controls.user_talking.store(false, Relaxed);
            return (allowed, if whisper > 0 { whisper } else { self.stream });
        }
        let (open, after) = match view.mic_mode {
            MicMode::AlwaysOn => (true, 0),
            MicMode::PushToTalk => (key, view.release_blocks),
            MicMode::VoiceActivation => (speech >= view.voice_threshold, HANGOVER - 1),
        };
        let gate = open || self.hangover > 0;
        self.hangover = if open { after } else { self.hangover.saturating_sub(1) };
        let allowed = allowed && !view.speechless;
        controls.user_talking.store(gate && allowed, Relaxed);
        ((gate || view.mic_open) && allowed, 0)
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
        let (wanted, stream) = self.wants_to_send(&view, level.speech);
        let send = if stream == 0 {
            self.plugins.mic(&mut samples, wanted)
        } else {
            // A plugin's radio has nothing to do with it, but the plugin still wants to know the time
            self.plugins.mic(&mut samples.clone(), false);
            wanted
        };
        // What was said to some may not run on to others: end it with this block, and start anew with the next
        let send = send && (!self.sending || stream == self.stream);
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
            self.stream = stream;
        }
        if self.bitrate != view.bitrate && self.encoder.set_bitrate(opus::Bitrate::Bits(view.bitrate)).is_ok() {
            self.bitrate = view.bitrate;
        }
        let mut payload = [0u8; MAX_VOICE - SEAL_OVERHEAD];
        if let Ok(length) = self.encoder.encode(&samples, &mut payload) {
            self.shared.send_voice(self.stream, self.sequence, !self.sending, !send, &payload[..length]);
        }
        if send != self.sending {
            self.sending = send;
            self.shared.controls.transmitting.store(send, Relaxed);
            self.shared.cue(if send { Cue::TalkStart } else { Cue::TalkEnd });
            self.shared.controls.whispering.store(send && self.stream > 0, Relaxed);
            self.shared.set_talking(view.own_id, send, self.stream > 0);
            if !send && stream != self.stream {
                self.stream = stream;
            }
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
                            e.insert(Remote {
                                jitter: JitterBuffer::default(),
                                decoder,
                                talking: false,
                                whisper: false,
                                audible: 0,
                            })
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
                    self.shared.controls.whispering.store(false, Relaxed);
                    self.shared.controls.user_talking.store(false, Relaxed);
                }
                AudioEvent::Sound(sound) => self.sounds.push((sound, 0)),
                AudioEvent::Cue(sound) => self.cues.push((sound, 0)),
            }
        }
    }

    /// The next block for the speakers, interleaved.
    pub fn render(&mut self, now: f64, channels: usize, speaker_mask: u32) -> &[f32] {
        let view = self.shared.view();
        let deafened = self.shared.controls.deafened.load(Relaxed);
        self.mix.clear();
        self.mix.resize(FRAME * channels, 0.0);

        let matters = |id: &ClientId, r: &Remote| r.audible > 0 && !r.whisper && view.priority.contains(id);
        let ducked = self.remotes.iter().any(|(id, r)| matters(id, r) && !view.muted.contains(id));
        let before = self.duck;
        self.duck = if ducked { (before - DUCK_STEP).max(DUCKED) } else { (before + DUCK_STEP).min(1.0) };

        for (&client, remote) in &mut self.remotes {
            let was_whisper = remote.whisper;
            let voice = remote.next(now);
            let changed = remote.talking != voice.is_some() || was_whisper != remote.whisper;
            if changed && self.shared.set_talking(client, voice.is_some(), remote.whisper) {
                remote.talking = voice.is_some();
            }
            let loud = voice.is_some_and(|v| rms(&v) > AUDIBLE);
            remote.audible = if loud { AUDIBLE_FOR } else { remote.audible.saturating_sub(1) };
            let Some(mut voice) = voice else { continue };
            let refused = if remote.whisper { &view.unwanted } else { &view.muted };
            if deafened || refused.contains(&client) {
                continue;
            }
            if let Some(gain) = view.gains.get(&client) {
                voice.iter_mut().for_each(|s| *s *= gain);
            }
            if remote.whisper {
                for (frame, s) in self.mix.chunks_mut(channels).zip(voice) {
                    add_stereo(frame, s, s);
                }
                continue;
            }
            if (before < 1.0 || self.duck < 1.0) && !view.priority.contains(&client) {
                for (i, s) in voice.iter_mut().enumerate() {
                    *s *= before + (self.duck - before) * i as f32 / FRAME as f32;
                }
            }
            let stereo = self.plugins.voice(client, &voice.map(to_i16));
            for (frame, voice) in self.mix.chunks_mut(channels).zip(stereo.chunks(2)) {
                add_stereo(frame, to_f32(voice[0]), to_f32(voice[1]));
            }
        }

        play(&mut self.sounds, &mut self.mix, channels);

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
        play(&mut self.cues, &mut self.mix, channels);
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

/// Adds the next block of each sound, and forgets those that are over.
fn play(sounds: &mut Vec<(Vec<f32>, usize)>, mix: &mut [f32], channels: usize) {
    for (sound, position) in &mut *sounds {
        for (frame, s) in mix.chunks_mut(channels).zip(sound[*position..].as_chunks::<2>().0) {
            add_stereo(frame, s[0], s[1]);
        }
        *position = (*position + FRAME * 2).min(sound.len());
    }
    sounds.retain(|(sound, position)| *position + 1 < sound.len());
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
                self.whisper = packet.whisper;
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
