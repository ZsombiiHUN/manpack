//! Keys that work while the game has the focus: from the keyboard, the mouse, joysticks and other controllers. Reads
//! states only; it sees no typed text and installs no hook.

mod pads;

use crate::plugin::Task;
use crate::settings::{MicMode, Settings};
use crate::shared::{Shared, lock};
use crate::whisper::{OWN_WHISPERS, REPLY};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyNameTextW, GetLastInputInfo, LASTINPUTINFO, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
};

const POLL: Duration = Duration::from_millis(5);
/// Polls per second
const SECOND: u32 = 200;
/// More than this at once is somebody leaning on the keyboard
const MAX_INPUTS: usize = 4;

/// One key, mouse button or controller button
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Input {
    /// Windows virtual key code
    Key(u16),
    Pad {
        /// Maker and product, so that it is found again in another USB port
        device: u32,
        button: u16,
    },
}

impl From<Input> for String {
    fn from(input: Input) -> Self {
        match input {
            Input::Key(key) => format!("key:{key}"),
            Input::Pad { device, button } => format!("pad:{device:08x}:{button}"),
        }
    }
}

impl TryFrom<String> for Input {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let mut parts = text.split(':');
        let input = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some("key"), Some(key), None, None) => key.parse().ok().map(Self::Key),
            (Some("pad"), Some(device), Some(button), None) => u32::from_str_radix(device, 16)
                .ok()
                .zip(button.parse().ok())
                .map(|(device, button)| Self::Pad { device, button }),
            _ => None,
        };
        input.ok_or_else(|| format!("{text:?} is not a key"))
    }
}

impl fmt::Display for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(key) => f.write_str(&key_name(*key)),
            Self::Pad { device, button } => write!(f, "{} {}", pads::device_name(*device), pads::button_name(*button)),
        }
    }
}

/// Everything that must be held together. Empty if there is no key for something.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Binding(pub Vec<Input>);

impl Binding {
    pub fn key(key: u16) -> Self {
        Self(vec![Input::Key(key)])
    }

    fn held(&self, down: impl Fn(Input) -> bool) -> bool {
        !self.0.is_empty() && self.0.iter().all(|input| down(*input))
    }

    /// Contains the other one and more
    fn covers(&self, other: &Self) -> bool {
        self.0.len() > other.0.len() && other.0.iter().all(|input| self.0.contains(input))
    }
}

impl fmt::Display for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_str("None");
        }
        for (n, input) in self.0.iter().enumerate() {
            if n > 0 {
                f.write_str(" + ")?;
            }
            input.fmt(f)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// While held
    Talk,
    Mute,
    Deafen,
    /// Between push-to-talk and voice activation
    Mode,
    /// While held, in this stream
    Whisper(u8),
}

impl Action {
    /// Goes on when more keys are pressed
    fn is_held(self) -> bool {
        matches!(self, Self::Talk | Self::Whisper(_))
    }
}

fn bindings(settings: &Settings) -> Vec<(Action, &Binding)> {
    let keys = &settings.hotkeys;
    let whispers = settings.whispers.iter().take(OWN_WHISPERS).zip(1..).map(|(w, n)| (Action::Whisper(n), &w.key));
    let fixed = [
        (Action::Talk, &keys.talk),
        (Action::Mute, &keys.mute),
        (Action::Deafen, &keys.deafen),
        (Action::Mode, &keys.mode),
        (Action::Whisper(REPLY), &keys.reply),
    ];
    fixed.into_iter().chain(whispers).collect()
}

/// Tells pressing from holding.
#[derive(Default)]
struct Watcher {
    /// Held at the last look
    held: Vec<bool>,
}

impl Watcher {
    /// What is held now, and what was just pressed.
    fn look(&mut self, bindings: &[(Action, &Binding)], down: impl Fn(Input) -> bool) -> (Vec<Action>, Vec<Action>) {
        let held: Vec<bool> = bindings.iter().map(|(_, binding)| binding.held(&down)).collect();
        let (mut active, mut pressed) = (Vec::new(), Vec::new());
        for (n, (action, binding)) in bindings.iter().enumerate() {
            // With M for one thing and Ctrl+M for another, Ctrl+M must not do both. Talking goes on, though.
            let covered = bindings.iter().zip(&held).any(|((_, other), held)| *held && other.covers(binding));
            if held[n] && (!covered || action.is_held()) {
                active.push(*action);
                if !self.held.get(n).copied().unwrap_or(true) {
                    pressed.push(*action);
                }
            }
        }
        self.held = held;
        (active, pressed)
    }
}

/// The user choosing a new key in the settings
#[derive(Debug, Default, PartialEq)]
enum Capture {
    #[default]
    Off,
    /// Holds the most that was pressed together so far
    Waiting(Vec<Input>),
    Done(Binding),
}

impl Capture {
    fn look(&mut self, pressed: Vec<Input>) {
        if let Self::Waiting(most) = self {
            if pressed.len() > most.len() {
                *most = pressed.into_iter().take(MAX_INPUTS).collect();
            } else if pressed.is_empty() && !most.is_empty() {
                *self = Self::Done(Binding(std::mem::take(most)));
            }
        }
    }
}

/// Lets the window ask the thread that reads the keys for a new one.
#[derive(Default)]
pub struct Chooser(Mutex<Capture>);

impl Chooser {
    pub fn start(&self) {
        *lock(&self.0) = Capture::Waiting(Vec::new());
    }

    pub fn stop(&self) {
        *lock(&self.0) = Capture::Off;
    }

    /// What is held at the moment, while choosing
    pub fn so_far(&self) -> Option<Binding> {
        match &*lock(&self.0) {
            Capture::Waiting(most) => Some(Binding(most.clone())),
            _ => None,
        }
    }

    /// The new keys, once they were let go
    pub fn take(&self) -> Option<Binding> {
        let mut capture = lock(&self.0);
        if let Capture::Done(binding) = &mut *capture {
            let binding = std::mem::take(binding);
            *capture = Capture::Off;
            return Some(binding);
        }
        None
    }
}

/// Reads the keys until `quit` is set, and saves the settings now and then.
pub(crate) fn run(shared: &Shared, quit: &AtomicBool) {
    let mut pads = pads::Pads::open();
    if pads.is_none() {
        shared.log("Joysticks and other controllers cannot be read");
    }
    let mut watcher = Watcher::default();
    let mut active_at = Instant::now();
    for round in 0u32.. {
        if quit.load(Relaxed) {
            break;
        }
        if pads.as_mut().is_some_and(|pads| pads.read(round % SECOND == 0)) {
            active_at = Instant::now();
        }
        let on_pad = |device, button| pads.as_ref().is_some_and(|p| p.is_down(device, button));
        let down = |input: Input| match input {
            Input::Key(key) => is_down(key),
            Input::Pad { device, button } => on_pad(device, button),
        };
        let choosing = {
            let mut capture = lock(&shared.chooser.0);
            if matches!(*capture, Capture::Waiting(_)) {
                let on_pads = pads.iter().flat_map(pads::Pads::pressed);
                capture.look(pressed_keys().chain(on_pads).collect());
                shared.repaint();
            }
            *capture != Capture::Off
        };
        let (active, pressed) = shared.with_settings(|s| watcher.look(&bindings(s), down));
        shared.controls.push_to_talk.store(!choosing && active.contains(&Action::Talk), Relaxed);
        let whisper = active.iter().find_map(|a| if let Action::Whisper(n) = a { Some(*n) } else { None });
        shared.controls.whisper.store(whisper.filter(|_| !choosing).unwrap_or(0), Relaxed);
        if !choosing {
            pressed.into_iter().for_each(|action| perform(shared, action));
        }
        if round % SECOND == 0 {
            shared.save_settings();
            let _ = shared.plugin_tasks.send(Task::CheckFiles);
            if untouched_for() < Duration::from_secs(2)
                || shared.controls.transmitting.load(Relaxed)
                || shared.in_game()
            {
                active_at = Instant::now();
            }
            shared.set_idle(active_at.elapsed());
        }
        std::thread::sleep(POLL);
    }
}

fn perform(shared: &Shared, action: Action) {
    match action {
        Action::Talk => {}
        Action::Whisper(stream) => {
            if shared.whisper_reach(stream) == 0 {
                shared.notify(match stream {
                    REPLY => "Nobody has whispered to you who could hear an answer",
                    _ => "Nobody who is here hears that whisper",
                });
            }
        }
        Action::Mute => shared.set_mic_muted(!shared.controls.mic_muted.load(Relaxed)),
        Action::Deafen => shared.set_deafened(!shared.controls.deafened.load(Relaxed)),
        Action::Mode => {
            let mode = match shared.with_settings(|s| s.mic_mode) {
                MicMode::PushToTalk => MicMode::VoiceActivation,
                MicMode::VoiceActivation | MicMode::AlwaysOn => MicMode::PushToTalk,
            };
            shared.change_settings(|s| s.mic_mode = mode);
            shared.notify(match mode {
                MicMode::PushToTalk => "Hold the key to talk",
                _ => "Talks when you speak",
            });
        }
    }
}

/// How long nobody has used the mouse or the keyboard
#[cfg(windows)]
fn untouched_for() -> Duration {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: a struct of the size it says
    let known = unsafe { GetLastInputInfo(&raw mut last) } != 0;
    // SAFETY: always works. It starts over after 49 days, and so does the time in the struct.
    let now = unsafe { GetTickCount() };
    if known { Duration::from_millis(now.wrapping_sub(last.dwTime).into()) } else { Duration::ZERO }
}

#[cfg(not(windows))]
fn untouched_for() -> Duration {
    Duration::ZERO
}

#[cfg(windows)]
fn is_down(key: u16) -> bool {
    // SAFETY: takes any integer
    key != 0 && unsafe { GetAsyncKeyState(key.into()) } < 0
}

#[cfg(not(windows))]
fn is_down(_: u16) -> bool {
    false
}

/// All but the left and right mouse buttons and Escape, which the window needs.
fn pressed_keys() -> impl Iterator<Item = Input> {
    // Left and right Shift, Ctrl and Alt have codes of their own; without the general ones. Modifiers come first,
    // because that is how people write combinations.
    let codes = (0xA0..=0xA5).chain((0x04..=0xFE).filter(|k| !matches!(k, 0x07 | 0x10..=0x12 | 0x1B | 0xA0..=0xA5)));
    codes.filter(|key| is_down(*key)).map(Input::Key)
}

#[cfg(windows)]
fn key_name(key: u16) -> String {
    match key {
        0x04 => return "Middle mouse button".into(),
        0x05 => return "Mouse button 4".into(),
        0x06 => return "Mouse button 5".into(),
        _ => {}
    }
    // SAFETY: the buffer's true length is passed
    let text = unsafe {
        let scan = MapVirtualKeyW(key.into(), MAPVK_VK_TO_VSC_EX);
        let extended = (scan & 0xE000 != 0) || matches!(key, 0x21..=0x28 | 0x2D | 0x2E);
        let mut buffer = [0u16; 64];
        let length = GetKeyNameTextW(((scan & 0xFF) << 16 | u32::from(extended) << 24) as i32, buffer.as_mut_ptr(), 64);
        String::from_utf16_lossy(&buffer[..length.max(0) as usize])
    };
    if text.is_empty() { format!("Key {key}") } else { text }
}

#[cfg(not(windows))]
fn key_name(key: u16) -> String {
    format!("Key {key}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: Input = Input::Key(0xA2);
    const M: Input = Input::Key(0x4D);
    const FIRE: Input = Input::Pad { device: 0x044F_B10A, button: 1 };

    #[test]
    fn inputs_survive_saving() {
        for input in [CTRL, M, FIRE] {
            assert_eq!(Input::try_from(String::from(input)), Ok(input));
        }
        for wrong in ["", "key", "key:", "key:99999", "key:1:2", "pad:1", "pad:x:1", "pad:1:2:3", "mouse:1"] {
            assert!(Input::try_from(wrong.to_owned()).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_combination_does_not_set_off_its_parts() {
        let (talk, mute, deafen) = (Binding(vec![CTRL]), Binding(vec![M]), Binding(vec![CTRL, M]));
        let all = [(Action::Talk, &talk), (Action::Mute, &mute), (Action::Deafen, &deafen)];
        let mut watcher = Watcher::default();
        let mut look = |down: &[Input]| watcher.look(&all, |input| down.contains(&input));
        assert_eq!(look(&[]), (vec![], vec![]));
        assert_eq!(look(&[M]), (vec![Action::Mute], vec![Action::Mute]));
        assert_eq!(look(&[M]), (vec![Action::Mute], vec![]));
        assert_eq!(look(&[]), (vec![], vec![]));
        assert_eq!(look(&[CTRL]), (vec![Action::Talk], vec![Action::Talk]));
        assert_eq!(look(&[CTRL, M]), (vec![Action::Talk, Action::Deafen], vec![Action::Deafen]));
        // Letting go of Ctrl first is not pressing M
        assert_eq!(look(&[M]).1, vec![]);
    }

    #[test]
    fn a_key_held_at_the_start_does_nothing_and_no_key_is_never_held() {
        let (mute, none) = (Binding(vec![M]), Binding::default());
        let mut watcher = Watcher::default();
        let all = [(Action::Mute, &mute), (Action::Deafen, &none)];
        assert_eq!(watcher.look(&all, |_| true), (vec![Action::Mute], vec![]));
    }

    #[test]
    fn choosing_takes_everything_that_was_held_together() {
        let chooser = Chooser::default();
        let look = |pressed: &[Input]| lock(&chooser.0).look(pressed.to_vec());
        look(&[M]);
        assert_eq!((chooser.so_far(), chooser.take()), (None, None));
        chooser.start();
        look(&[]);
        look(&[CTRL]);
        look(&[CTRL, FIRE]);
        assert_eq!(chooser.so_far(), Some(Binding(vec![CTRL, FIRE])));
        look(&[FIRE]);
        assert_eq!(chooser.take(), None);
        look(&[]);
        assert_eq!(chooser.take(), Some(Binding(vec![CTRL, FIRE])));
        assert_eq!(chooser.take(), None);
    }
}
