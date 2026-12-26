// SPDX-License-Identifier: MPL-2.0
//! Short sounds that tell what happened, for people who look at a game and not at our window. Made here, not recorded.

use crate::dsp::db_to_gain;
use manpack_proto::SAMPLE_RATE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    /// Somebody came into our channel
    Joined,
    Left,
    Connected,
    /// The connection was lost, or somebody ended it for us
    Lost,
    MicOff,
    MicOn,
    SoundOff,
    SoundOn,
    /// Somebody whispers to us
    Whisper,
    TalkStart,
    TalkEnd,
}

/// Which switch in the settings a cue belongs to
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    People,
    Own,
    Talking,
}

/// Up means on or here, down means off or gone, so that nobody has to learn them.
const LOW: f32 = 392.0;
const MIDDLE: f32 = 523.25;
const HIGH: f32 = 659.25;

impl Cue {
    pub fn kind(self) -> Kind {
        match self {
            Self::Joined | Self::Left => Kind::People,
            Self::TalkStart | Self::TalkEnd => Kind::Talking,
            _ => Kind::Own,
        }
    }

    /// Pitch in Hz and length in ms
    fn notes(self) -> &'static [(f32, u32)] {
        match self {
            Self::Joined => &[(MIDDLE, 70), (HIGH, 110)],
            Self::Left => &[(HIGH, 70), (MIDDLE, 110)],
            Self::Connected => &[(LOW, 80), (MIDDLE, 80), (HIGH, 140)],
            Self::Lost => &[(HIGH, 110), (MIDDLE, 110), (LOW, 220)],
            Self::MicOff => &[(LOW, 110)],
            Self::MicOn => &[(HIGH, 110)],
            Self::SoundOff => &[(LOW, 80), (LOW / 2.0, 140)],
            Self::SoundOn => &[(LOW, 80), (HIGH, 140)],
            Self::Whisper => &[(HIGH, 60), (HIGH, 90)],
            Self::TalkStart => &[(880.0, 28)],
            Self::TalkEnd => &[(587.33, 28)],
        }
    }

    /// Stereo, 48 kHz
    pub fn sound(self, volume_db: f32) -> Vec<f32> {
        let gain = db_to_gain(volume_db - 20.0);
        let mut sound = Vec::new();
        for (pitch, ms) in self.notes() {
            let length = (SAMPLE_RATE / 1000 * ms) as usize;
            let fade = SAMPLE_RATE as f32 * 0.004;
            for i in 0..length {
                let t = i as f32 / SAMPLE_RATE as f32;
                let wave = |n: f32| (std::f32::consts::TAU * pitch * n * t).sin();
                // Fades in fast and dies away like something struck; the end reaches exactly zero
                let rest = (length - i) as f32;
                let envelope = (i as f32 / fade).min(rest / fade).min(1.0) * (-3.0 * i as f32 / length as f32).exp();
                sound.extend([gain * envelope * (wave(1.0) + 0.25 * wave(2.0)); 2]);
            }
        }
        sound
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cues_are_short_soft_and_do_not_click() {
        use Cue::*;
        for cue in [Joined, Left, Connected, Lost, MicOff, MicOn, SoundOff, SoundOn, Whisper, TalkStart, TalkEnd] {
            let sound = cue.sound(0.0);
            assert!(sound.len() <= SAMPLE_RATE as usize, "{cue:?} takes longer than half a second");
            let loudest = sound.iter().fold(0f32, |m, s| m.max(s.abs()));
            assert!((0.03..0.2).contains(&loudest), "{cue:?} {loudest}");
            let left: Vec<_> = sound.iter().step_by(2).collect();
            let jump = left.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
            assert!(jump < 0.03 && left[0].abs() < 1e-6 && left[left.len() - 1].abs() < 0.002, "{cue:?} {jump}");
        }
    }
}
