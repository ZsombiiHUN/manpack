//! A client without window or audio devices, for testing plugins: `headless <server> <profile folder> [plugin.dll]`.
//! Reads one command per line, answers `done <command>`, and prints Manpack's log as `log <line>`:
//!
//! ```text
//! mode ptt|voice|open     microphone mode; processing is off, so the recording is sent as it is
//! say <in.wav>            48 kHz, 16-bit, mono into the microphone once; silence otherwise. Done at its end
//! key 0|1                 push-to-talk
//! mute 0|1                the user's microphone mute
//! record                  starts recording what the speakers play
//! stop <out.wav>          ends it and writes it, stereo
//! join <channel>          by number
//! load <plugin.dll> / unload <plugin.dll>
//! state                   prints `state <own ID> <channel> <transmitting> <user talking>`
//! quit
//! ```
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_core::dsp::{to_f32, to_i16};
use manpack_core::proto::FRAME;
use manpack_core::settings::{MicMode, Profile};
use manpack_core::{Connection, Manpack};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Audio {
    /// The recording for the microphone and how much of it was said
    speech: Option<(Vec<f32>, usize)>,
    /// What the speakers played, while recording
    heard: Option<Vec<i16>>,
}

/// One call, one line: the log and the answers come from different threads.
fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn read_wav(path: &str) -> Vec<f32> {
    let bytes = std::fs::read(path).expect("a readable recording");
    bytes[44..].as_chunks::<2>().0.iter().map(|b| to_f32(i16::from_le_bytes(*b))).collect()
}

fn write_wav(path: &str, stereo: &[i16]) {
    let size = stereo.len() as u32 * 2;
    let mut bytes = Vec::with_capacity(44 + size as usize);
    bytes.extend(b"RIFF");
    bytes.extend((36 + size).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(48_000u32.to_le_bytes());
    bytes.extend(192_000u32.to_le_bytes());
    bytes.extend(4u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(size.to_le_bytes());
    bytes.extend(stereo.iter().flat_map(|s| s.to_le_bytes()));
    std::fs::write(path, bytes).expect("a writable recording");
}

fn wait(mut done: impl FnMut() -> bool) {
    while !done() {
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let (Some(server), Some(folder)) = (arguments.next(), arguments.next()) else {
        eprintln!("usage: headless <server> <profile folder> [plugin.dll]");
        std::process::exit(2);
    };
    let (manpack, mut engine) = Manpack::without_devices(Profile::open(&folder).unwrap()).unwrap();
    manpack.shared.change_settings(|s| {
        s.name = PathBuf::from(&folder).file_name().unwrap_or_default().to_string_lossy().into_owned();
        s.mic_mode = MicMode::PushToTalk;
        s.echo_cancellation = false;
        s.noise_suppression = false;
        s.auto_gain = false;
    });

    let audio = Arc::new(Mutex::new(Audio::default()));
    let quit = Arc::new(AtomicBool::new(false));
    let audio_thread = std::thread::spawn({
        let (audio, quit) = (audio.clone(), quit.clone());
        move || {
            let start = Instant::now();
            let mut tick = 0;
            while !quit.load(Relaxed) {
                let mut block = [0f32; FRAME];
                if let Some((speech, at)) = &mut audio.lock().unwrap().speech {
                    for (sample, spoken) in block.iter_mut().zip(&speech[*at..]) {
                        *sample = *spoken;
                    }
                    *at = (*at + FRAME).min(speech.len());
                }
                engine.capture(&mut block);
                let now = start.elapsed().as_secs_f64() * 1000.0;
                engine.receive(now);
                let out = engine.render(now, 2, 3);
                if let Some(heard) = &mut audio.lock().unwrap().heard {
                    heard.extend(out.iter().map(|s| to_i16(*s)));
                }
                tick += 1;
                let due = start + Duration::from_millis(10 * tick);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
            }
        }
    });
    let log_thread = std::thread::spawn({
        let (shared, quit) = (manpack.shared.clone(), quit.clone());
        move || {
            let mut shown = 0;
            while !quit.load(Relaxed) {
                // The log keeps 500 lines, far more than a test writes
                let lines = shared.log_lines();
                lines.iter().skip(shown).for_each(|line| say(&format!("log {line}")));
                shown = lines.len();
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    });

    if let Some(plugin) = arguments.next() {
        manpack.load_plugin(&PathBuf::from(plugin));
    }
    manpack.connect(&server, "");
    wait(|| manpack.shared.with_model(|m| m.connection == Connection::Online));
    say("online");

    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let (command, rest) = line.split_once(' ').unwrap_or((&line, ""));
        match command {
            "mode" => {
                let mode = match rest {
                    "voice" => MicMode::VoiceActivation,
                    "open" => MicMode::AlwaysOn,
                    _ => MicMode::PushToTalk,
                };
                manpack.shared.change_settings(|s| s.mic_mode = mode);
            }
            "say" => {
                audio.lock().unwrap().speech = Some((read_wav(rest), 0));
                wait(|| audio.lock().unwrap().speech.as_ref().is_none_or(|(speech, at)| *at == speech.len()));
                audio.lock().unwrap().speech = None;
            }
            "key" => manpack.shared.controls.push_to_talk.store(rest == "1", Relaxed),
            "mute" => manpack.set_mic_muted(rest == "1"),
            "record" => audio.lock().unwrap().heard = Some(Vec::new()),
            "stop" => {
                let heard = audio.lock().unwrap().heard.take().unwrap_or_default();
                write_wav(rest, &heard);
            }
            "join" => manpack.join_channel(rest.parse().unwrap_or(0), ""),
            "load" => manpack.load_plugin(&PathBuf::from(rest)),
            "unload" => {
                let path = PathBuf::from(rest);
                manpack.unload_plugin(&path);
                wait(|| manpack.loaded_plugins().iter().all(|p| p.path != path));
            }
            "state" => {
                let (own, channel) =
                    manpack.shared.with_model(|m| (m.own_id, m.clients.get(&m.own_id).map_or(0, |c| c.info.channel)));
                let controls = &manpack.shared.controls;
                let (sending, talking) = (controls.transmitting.load(Relaxed), controls.user_talking.load(Relaxed));
                say(&format!("state {own} {channel} {} {}", u8::from(sending), u8::from(talking)));
            }
            "quit" => break,
            _ => {
                say(&format!("unknown {line}"));
                continue;
            }
        }
        say(&format!("done {line}"));
    }
    drop(manpack);
    quit.store(true, Relaxed);
    let _ = audio_thread.join();
    let _ = log_thread.join();
}
