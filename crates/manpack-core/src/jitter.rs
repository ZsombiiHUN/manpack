// SPDX-License-Identifier: MPL-2.0
//! Turns packets that arrive irregularly into a steady 10 ms stream.
//!
//! Every packet has a planned playout time: when it would arrive on the fastest path seen lately, plus a
//! delay that follows the measured lateness. The delay grows at once when packets come late, and shrinks
//! slowly when the network calms down.

use std::collections::BTreeMap;

const FRAME_MS: f64 = 10.0;
const MARGIN_MS: f64 = 8.0;
const MAX_DELAY_MS: f64 = 250.0;
/// Frames invented for a silent network before giving up on the transmission.
const MAX_STALL: i64 = 10;
/// A larger hole in the numbering is a new transmission rather than loss.
const MAX_GAP: i64 = 20;
const MAX_PACKETS: usize = 100;
/// How long the delay must be too long before a frame is squeezed out, and how much too long.
const SHRINK_AFTER: u32 = 20;
const SHRINK_MS: f64 = 15.0;
/// After so many packets in a row that all took this much longer than the fastest, the talker's clock has jumped, for
/// example because their microphone stood still for a moment.
const JUMP_AFTER: u32 = 50;
const JUMP_MS: f64 = 100.0;

/// One 10 ms Opus frame, decrypted.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// Counts 10 ms frames; also runs on between transmissions.
    pub sequence: u32,
    /// The last frame of a transmission.
    pub last: bool,
    /// Meant for us, not for the channel
    pub whisper: bool,
    pub opus: Vec<u8>,
    /// The frame before this one, if it came along.
    pub previous: Option<Vec<u8>>,
}

#[derive(Debug, PartialEq)]
pub enum Pull {
    /// Nobody is talking.
    Idle,
    /// Play this frame. With `squeeze`, blend both frames into one to catch up.
    Frame { packet: Frame, squeeze: Option<Frame> },
    /// A frame is missing; the decoder must invent one.
    Lost,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub played: u64,
    pub lost: u64,
    pub late: u64,
}

#[derive(Default)]
pub struct JitterBuffer {
    packets: BTreeMap<i64, Frame>,
    /// Unwrapped sequence number of the newest packet.
    newest: Option<i64>,
    /// Next frame to play while playing; otherwise the first one not yet played.
    next: i64,
    playing: bool,
    stalled: i64,
    /// Arrival time minus send time of the fastest recent packet.
    base: f64,
    lateness: f64,
    /// Slow packets in a row (`JUMP_MS`), and the transit time of the fastest of them
    slow: (u32, f64),
    long_for: u32,
    pub stats: Stats,
}

impl JitterBuffer {
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn delay_ms(&self) -> f64 {
        self.lateness + MARGIN_MS
    }

    pub fn push(&mut self, mut packet: Frame, now: f64) {
        // The copy of the frame before counts as that frame arriving late. So the delay grows by itself to
        // what repairing needs, as soon as something is lost.
        if let Some(opus) = packet.previous.take() {
            let sequence = packet.sequence.wrapping_sub(1);
            if self.newest.is_some_and(|_| self.misses(sequence)) {
                self.insert(Frame { sequence, last: false, whisper: packet.whisper, opus, previous: None }, now);
            }
        }
        self.insert(packet, now);
    }

    fn unwrap(&self, sequence: u32) -> i64 {
        match self.newest {
            None => i64::from(sequence),
            Some(newest) => newest + i64::from(sequence.wrapping_sub(newest as u32) as i32),
        }
    }

    /// A frame of the current transmission that has neither been played nor arrived
    fn misses(&self, sequence: u32) -> bool {
        let sequence = self.unwrap(sequence);
        sequence >= self.next && !self.packets.contains_key(&sequence)
    }

    fn insert(&mut self, packet: Frame, now: f64) {
        let sequence = self.unwrap(packet.sequence);
        let transit = now - sequence as f64 * FRAME_MS;
        match self.newest {
            // A pause can hide a clock drift or a new route; measure afresh when far off
            Some(_) if (transit - self.base).abs() < 1000.0 => self.base = transit.min(self.base + 0.02),
            _ => {
                self.base = transit;
                self.lateness = 0.0;
            }
        }
        // `base` follows a jump far too slowly by itself, and until then frames would be squeezed out all the time
        if transit - self.base > JUMP_MS {
            let (count, fastest) = self.slow;
            self.slow = (count + 1, if count == 0 { transit } else { transit.min(fastest) });
            if self.slow.0 >= JUMP_AFTER {
                self.base = self.slow.1;
                self.lateness = 0.0;
                self.slow.0 = 0;
            }
        } else {
            self.slow.0 = 0;
        }
        self.lateness = (transit - self.base).max(self.lateness - 0.05).min(MAX_DELAY_MS);
        self.newest = Some(self.newest.map_or(sequence, |n| n.max(sequence)));
        if self.stats.played == 0 {
            // Until the first one is played, the start may still overtake what followed it
            self.next = self.packets.first_key_value().map_or(sequence, |(&first, _)| first.min(sequence));
        }
        if sequence < self.next {
            self.stats.late += 1;
            return;
        }
        self.packets.insert(sequence, packet);
        while self.packets.len() > MAX_PACKETS {
            self.packets.pop_first();
        }
    }

    pub fn pull(&mut self, now: f64) -> Pull {
        if !self.playing {
            let Some((&first, _)) = self.packets.first_key_value() else { return Pull::Idle };
            if now < self.base + first as f64 * FRAME_MS + self.delay_ms() {
                return Pull::Idle;
            }
            self.next = first;
            self.playing = true;
            self.stalled = 0;
            self.long_for = 0;
        }
        if self.stalled > 0
            && let Some((&first, _)) = self.packets.first_key_value()
        {
            // The frames invented while waiting stand in for frames that never came
            self.next = first.min(self.next + self.stalled);
            self.stalled = 0;
        }
        if let Some(packet) = self.packets.remove(&self.next) {
            self.next += 1;
            self.stats.played += 1;
            self.playing = !packet.last;
            let squeeze = if self.playing { self.squeeze(now) } else { None };
            return Pull::Frame { packet, squeeze };
        }
        match self.packets.first_key_value() {
            None => {
                self.stalled += 1;
                if self.stalled > MAX_STALL {
                    self.playing = false;
                    return Pull::Idle;
                }
                self.stats.lost += 1;
                Pull::Lost
            }
            Some((&first, _)) if first - self.next > MAX_GAP => {
                self.playing = false;
                self.next = first;
                Pull::Idle
            }
            Some(_) => {
                self.next += 1;
                self.stats.lost += 1;
                Pull::Lost
            }
        }
    }

    fn squeeze(&mut self, now: f64) -> Option<Frame> {
        let delay = now - (self.base + self.next as f64 * FRAME_MS);
        if delay < self.delay_ms() + SHRINK_MS {
            self.long_for = 0;
            return None;
        }
        self.long_for += 1;
        if self.long_for < SHRINK_AFTER || self.packets.get(&self.next).is_none_or(|p| p.last) {
            return None;
        }
        self.long_for = 0;
        self.next += 1;
        self.stats.played += 1;
        self.packets.remove(&(self.next - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(sequence: u32) -> Frame {
        Frame { sequence, last: false, whisper: false, opus: vec![1], previous: None }
    }

    /// Small deterministic generator, 0 to 1
    fn noise(seed: &mut u64) -> f64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 11) as f64 / (1u64 << 53) as f64
    }

    struct Outcome {
        buffer: JitterBuffer,
        frames: u32,
        end_delay: f64,
    }

    /// `count` packets, each delayed by `delay(n)` ms or lost (None), pulled every 10 ms.
    fn run(first: u32, count: u32, mut delay: impl FnMut(u32) -> Option<f64>) -> Outcome {
        let mut arrivals: Vec<(f64, Frame)> = (0..count)
            .filter_map(|n| {
                let mut p = packet(first.wrapping_add(n));
                p.last = n == count - 1;
                delay(n).map(|d| (f64::from(n) * 10.0 + d, p))
            })
            .collect();
        arrivals.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut arrivals = arrivals.into_iter().peekable();
        let (mut buffer, mut frames, mut last_sequence, mut end_delay) = (JitterBuffer::default(), 0, None, 0.0);
        for tick in 0..count + 100 {
            let now = f64::from(tick) * 10.0 + 3.0;
            while arrivals.peek().is_some_and(|a| a.0 <= now) {
                let (at, p) = arrivals.next().unwrap();
                buffer.push(p, at);
            }
            if let Pull::Frame { packet, squeeze } = buffer.pull(now) {
                let sequence = squeeze.as_ref().unwrap_or(&packet).sequence.wrapping_sub(first);
                assert!(last_sequence.is_none_or(|l| sequence > l), "frames out of order");
                last_sequence = Some(sequence);
                end_delay = now - f64::from(sequence) * 10.0;
                frames += 1 + u32::from(squeeze.is_some());
            }
        }
        Outcome { buffer, frames, end_delay }
    }

    #[test]
    fn perfect_network_adds_little_delay() {
        let r = run(0, 1000, |_| Some(20.0));
        assert_eq!((r.frames, r.buffer.stats.lost), (1000, 0));
        assert!(r.end_delay <= 40.0, "{}", r.end_delay);
        assert!(!r.buffer.is_playing());
    }

    #[test]
    fn numbering_wraps() {
        let r = run(u32::MAX - 50, 200, |_| Some(5.0));
        assert_eq!((r.frames, r.buffer.stats.lost), (200, 0));
    }

    #[test]
    fn loss_is_reported_but_does_not_add_delay() {
        let mut seed = 7;
        let r = run(0, 3000, |n| (noise(&mut seed) > 0.05 || n == 0 || n == 2999).then_some(20.0));
        assert_eq!(u64::from(r.frames) + r.buffer.stats.lost, 3000);
        assert!((100..200).contains(&r.buffer.stats.lost), "{}", r.buffer.stats.lost);
        assert!(r.end_delay <= 50.0, "{}", r.end_delay);
    }

    #[test]
    fn copies_repair_single_losses() {
        let (mut buffer, mut seed, mut lost, mut played) = (JitterBuffer::default(), 7, 0, 0);
        for n in 0..3000u32 {
            let now = f64::from(n) * 10.0;
            if n == 0 || noise(&mut seed) > 0.05 {
                buffer.push(Frame { previous: (n > 0).then(|| vec![2]), ..packet(n) }, now);
            }
            match buffer.pull(now + 3.0) {
                Pull::Frame { .. } => played += 1,
                Pull::Lost => lost += 1,
                Pull::Idle => {}
            }
        }
        // 5 % are lost, and one in twenty of those together with the packet that could repair it
        assert!(lost < 20, "{lost} lost, {played} played");
        assert!(buffer.delay_ms() < 30.0, "{}", buffer.delay_ms());
    }

    #[test]
    fn jitter_is_absorbed() {
        let mut seed = 99;
        let r = run(0, 3000, |_| Some(20.0 + 40.0 * noise(&mut seed)));
        let bad = r.buffer.stats.lost + r.buffer.stats.late;
        assert!(bad < 30, "{bad} of 3000 disturbed");
        assert!(r.end_delay < 90.0, "{}", r.end_delay);
    }

    #[test]
    fn delay_recovers_after_a_spike() {
        // Everything sent during a 200 ms outage arrives at its end
        let r = run(0, 6000, |n| Some(if (500..520).contains(&n) { 20.0 + f64::from(520 - n) * 10.0 } else { 20.0 }));
        assert!(r.end_delay < 60.0, "{}", r.end_delay);
    }

    #[test]
    fn a_jump_of_the_talkers_clock_is_forgotten_soon() {
        // Their microphone stands still for a while, and the numbering with it
        for jump in [90.0, 150.0, 240.0, 300.0, 600.0, 940.0] {
            let mut seed = 5;
            let mut late = 0;
            let mut buffer = JitterBuffer::default();
            let mut arrivals: Vec<_> = (0..3000u32)
                .map(|n| {
                    let still = if n < 500 { 0.0 } else { jump };
                    (f64::from(n) * 10.0 + still + 20.0 + 40.0 * noise(&mut seed), n)
                })
                .collect();
            arrivals.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut arrivals = arrivals.into_iter().peekable();
            for tick in 0..3000 {
                let now = f64::from(tick) * 10.0;
                while let Some((at, n)) = arrivals.next_if(|a| a.0 <= now) {
                    buffer.push(packet(n), at);
                }
                if tick == 750 {
                    late = buffer.stats.lost + buffer.stats.late;
                }
                buffer.pull(now);
            }
            let bad = buffer.stats.lost + buffer.stats.late - late;
            assert!(bad < 30, "{bad} disturbed long after a jump of {jump} ms");
        }
    }

    #[test]
    fn silence_ends_a_transmission_whose_last_packet_was_lost() {
        let mut buffer = JitterBuffer::default();
        for n in 0..20 {
            buffer.push(packet(n), f64::from(n) * 10.0);
        }
        let idle = (0..60).filter(|t| buffer.pull(f64::from(*t) * 10.0) == Pull::Idle).count();
        assert!(!buffer.is_playing());
        assert!(idle >= 25, "{idle}");
        // The next one starts normally
        buffer.push(packet(300), 3000.0);
        assert_eq!(buffer.pull(3010.0), Pull::Frame { packet: packet(300), squeeze: None });
    }

    #[test]
    fn senseless_numbers_do_no_harm() {
        let (mut buffer, mut seed) = (JitterBuffer::default(), 3);
        for n in 0..200_000u32 {
            let wild = (noise(&mut seed) * f64::from(u32::MAX)) as u32;
            let sequence = if n % 3 == 0 { wild } else { n };
            let previous = (n % 2 == 0).then(|| vec![1]);
            buffer.push(Frame { last: wild.is_multiple_of(7), previous, ..packet(sequence) }, f64::from(n));
            buffer.pull(f64::from(n) + f64::from(wild % 50));
            assert!(buffer.packets.len() <= MAX_PACKETS && buffer.delay_ms() <= MAX_DELAY_MS + MARGIN_MS);
        }
    }
}
