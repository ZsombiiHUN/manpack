// SPDX-License-Identifier: MPL-2.0
//! Manpack without a window or audio devices: for bots that announce, answer or play something, and for testing
//! plugins. Whoever starts it writes one command per line to its standard input and reads from its standard output.
#![allow(clippy::unwrap_used, clippy::panic, reason = "it may fail loudly, whoever started it sees why")]

use manpack_core::dsp::{to_f32, to_i16};
use manpack_core::proto::{FRAME, Invite, same_name};
use manpack_core::settings::{Cues, MicMode, Profile};
use manpack_core::whisper::{Whisper, WhisperTarget};
use manpack_core::{Connection, Manpack};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HELP: &str = "Manpack without a window, for bots and tests

Usage: manpack-headless <server or invite link> <profile folder> [plugin]

The folder holds this bot's identity and settings, and gives it its name. The server's
password comes from the invite link or from the variable MANPACK_PASSWORD.

It reads one command per line, answers \"done <command>\" and prints its log as
\"log <line>\". On a server it says \"online\", and \"offline <reason>\" when that ends.

  mode ptt|voice|open     microphone mode; the sound is sent as it is, without processing
  key 0|1                 push-to-talk
  play <in.wav>           48 kHz, 16-bit, mono: holds the talk key, plays it and lets go
  say <in.wav>            the same without the key. Both are done at the end of the file
  mute 0|1                its microphone mute
  record                  starts to record what it hears
  stop <out.wav>          ends that and writes it, stereo
  join <channel>          by number or name
  whisper <name> ...      whom \"play whisper\" reaches; names with spaces in quotes
  play whisper <in.wav>   plays it only to them, wherever they are
  people                  prints \"person <id> <channel> <talking> <name>\" for everybody
  load <plugin> / unload <plugin>
  state                   prints \"state <own id> <channel> <transmitting> <talking> <in a game>\"
  quit";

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

/// Finds the sound in it, wherever the program that wrote it put it.
fn read_wav(path: &str) -> Result<Vec<f32>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let mut rest = bytes.get(12..).filter(|_| bytes.starts_with(b"RIFF")).ok_or("not a WAV file")?;
    let mut fits = false;
    while let Some((head, body)) = rest.split_at_checked(8) {
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let content = &body[..size.min(body.len())];
        match &head[..4] {
            // One channel, 48000 per second, 16 bits
            b"fmt " => {
                fits = content.get(2..4) == Some(&[1, 0])
                    && content.get(4..8) == Some(&48_000u32.to_le_bytes())
                    && content.get(14..16) == Some(&[16, 0]);
            }
            b"data" if fits => {
                return Ok(content.as_chunks::<2>().0.iter().map(|b| to_f32(i16::from_le_bytes(*b))).collect());
            }
            b"data" => return Err("the sound must be 48 kHz, 16-bit, mono".into()),
            _ => {}
        }
        // Each part ends at an even place
        rest = body.get(size + size % 2..).unwrap_or_default();
    }
    Err("there is no sound in it".into())
}

/// Words, with quotes around those that have spaces in them
fn words(text: &str) -> Vec<String> {
    let parts = text.split('"').enumerate();
    parts
        .flat_map(|(n, part)| match n % 2 {
            0 => part.split_whitespace().map(str::to_owned).collect(),
            _ => vec![part.to_owned()],
        })
        .collect()
}

fn write_wav(path: &str, stereo: &[i16]) -> Result<(), String> {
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
    std::fs::write(path, bytes).map_err(|e| format!("{path}: {e}"))
}

fn why(connection: &Connection) -> String {
    match connection {
        Connection::Failed(reason) => reason.clone(),
        Connection::Untrusted { .. } => "another server answers there than before".into(),
        Connection::Connecting { lost, .. } => lost.clone().unwrap_or_default(),
        _ => String::new(),
    }
}

fn wait(mut done: impl FnMut() -> bool) {
    while !done() {
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let (Some(server), Some(folder)) = (arguments.next(), arguments.next()) else {
        eprintln!("{HELP}");
        std::process::exit(2);
    };
    let (manpack, mut engine) = Manpack::without_devices(Profile::open(&folder).unwrap()).unwrap();
    manpack.shared.change_settings(|s| {
        s.name = PathBuf::from(&folder).file_name().unwrap_or_default().to_string_lossy().into_owned();
        s.mic_mode = MicMode::PushToTalk;
        s.echo_cancellation = false;
        s.noise_suppression = false;
        s.auto_gain = false;
        // They would end up in the recordings
        s.cues = Cues { people: false, own: false, talking: false, ..s.cues.clone() };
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
    let (server, password) = if let Some(invite) = Invite::parse(&server) {
        manpack.expect(&invite);
        (invite.address, invite.password)
    } else {
        (server, std::env::var("MANPACK_PASSWORD").unwrap_or_default())
    };
    manpack.connect(&server, &password);
    let connection = {
        let shared = manpack.shared.clone();
        move || shared.with_model(|m| m.connection.clone())
    };
    wait(|| !matches!(connection(), Connection::Connecting { .. } | Connection::Offline));
    if connection() != Connection::Online {
        say(&format!("offline {}", why(&connection())));
        quit.store(true, Relaxed);
        std::process::exit(1);
    }
    say("online");
    let watch_thread = std::thread::spawn({
        let quit = quit.clone();
        move || {
            let mut online = true;
            while !quit.load(Relaxed) {
                let now = connection();
                if online != (now == Connection::Online) {
                    online = !online;
                    say(&if online { "online".to_owned() } else { format!("offline {}", why(&now)) });
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    });
    let controls = &manpack.shared.controls;
    // Until all of it went into the microphone
    let speak = |path: &str| -> Result<(), String> {
        audio.lock().unwrap().speech = Some((read_wav(path)?, 0));
        wait(|| audio.lock().unwrap().speech.as_ref().is_none_or(|(speech, at)| *at == speech.len()));
        audio.lock().unwrap().speech = None;
        Ok(())
    };

    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let (command, rest) = line.split_once(' ').unwrap_or((&line, ""));
        let mut result: Result<(), String> = Ok(());
        match command {
            "mode" => {
                let mode = match rest {
                    "voice" => MicMode::VoiceActivation,
                    "open" => MicMode::AlwaysOn,
                    _ => MicMode::PushToTalk,
                };
                manpack.shared.change_settings(|s| s.mic_mode = mode);
            }
            "say" => result = speak(rest),
            "play" => {
                if let Some(path) = rest.strip_prefix("whisper ") {
                    controls.whisper.store(1, Relaxed);
                    result = speak(path);
                    controls.whisper.store(0, Relaxed);
                } else {
                    controls.push_to_talk.store(true, Relaxed);
                    result = speak(rest);
                    controls.push_to_talk.store(false, Relaxed);
                }
            }
            "whisper" => {
                let names = words(rest);
                let targets: Vec<_> = manpack.shared.with_model(|m| {
                    let meant = m.clients.values().filter(|c| names.iter().any(|n| same_name(n, &c.info.name)));
                    meant
                        .map(|c| WhisperTarget::Person { uid: c.info.uid.clone(), name: c.info.name.clone() })
                        .collect()
                });
                if targets.is_empty() {
                    result = Err("nobody here has that name".into());
                }
                let whisper = Whisper { targets, ..Whisper::default() };
                manpack.shared.change_settings(|s| s.whispers = vec![whisper]);
            }
            "people" => {
                let lines = manpack.shared.with_model(|m| {
                    let line = |c: &manpack_core::Client| {
                        let talking = u8::from(c.talking);
                        format!("person {} {} {talking} {}", c.info.id, c.info.channel, c.info.name)
                    };
                    m.clients.values().map(line).collect::<Vec<_>>()
                });
                lines.iter().for_each(|line| say(line));
            }
            "key" => controls.push_to_talk.store(rest == "1", Relaxed),
            "mute" => manpack.set_mic_muted(rest == "1"),
            "record" => audio.lock().unwrap().heard = Some(Vec::new()),
            "stop" => {
                let heard = audio.lock().unwrap().heard.take().unwrap_or_default();
                result = write_wav(rest, &heard);
            }
            "join" => {
                let named =
                    |m: &manpack_core::Model| m.channels.iter().find(|c| same_name(&c.name, rest)).map(|c| c.id);
                match rest.parse().ok().or_else(|| manpack.shared.with_model(named)) {
                    Some(channel) => manpack.join_channel(channel, ""),
                    None => result = Err("there is no such channel".into()),
                }
            }
            "load" => manpack.load_plugin(&PathBuf::from(rest)),
            "unload" => {
                let path = PathBuf::from(rest);
                manpack.unload_plugin(&path);
                wait(|| manpack.loaded_plugins().iter().all(|p| p.path != path));
            }
            "state" => {
                let (own, channel) =
                    manpack.shared.with_model(|m| (m.own_id, m.clients.get(&m.own_id).map_or(0, |c| c.info.channel)));
                let (sending, talking) = (controls.transmitting.load(Relaxed), controls.user_talking.load(Relaxed));
                let in_game = manpack.shared.in_game();
                say(&format!(
                    "state {own} {channel} {} {} {}",
                    u8::from(sending),
                    u8::from(talking),
                    u8::from(in_game)
                ));
            }
            "quit" => break,
            _ => {
                say(&format!("unknown {line}"));
                continue;
            }
        }
        match result {
            Ok(()) => say(&format!("done {line}")),
            Err(e) => say(&format!("failed {line}: {e}")),
        }
    }
    quit.store(true, Relaxed);
    drop(manpack);
    let _ = watch_thread.join();
    let _ = audio_thread.join();
    let _ = log_thread.join();
}
