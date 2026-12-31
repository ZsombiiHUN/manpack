// SPDX-License-Identifier: MPL-2.0
//! Two bots as somebody else's program would use them: through their standard input and output.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test may fail loudly")]

use manpack_server::{Config, Server};
use std::io::{BufRead, BufReader, Lines, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Bot {
    child: Child,
    commands: ChildStdin,
    answers: Lines<BufReader<ChildStdout>>,
}

impl Bot {
    fn new(server: &str, folder: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_manpack-headless"))
            .args([server.as_ref(), folder.as_os_str()])
            .env("MANPACK_PASSWORD", "door")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (commands, answers) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        Self { child, commands, answers: BufReader::new(answers).lines() }
    }

    /// Reads up to a line that starts like that, and returns it.
    fn until(&mut self, start: &str) -> String {
        self.answers.by_ref().map(Result::unwrap).find(|line| line.starts_with(start)).unwrap_or_else(|| {
            panic!("no {start:?}");
        })
    }

    fn ask(&mut self, command: &str) {
        writeln!(self.commands, "{command}").unwrap();
        self.until(&format!("done {command}"));
    }
}

impl Drop for Bot {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wav(path: &Path, samples: &[i16]) {
    let size = samples.len() as u32 * 2;
    let mut bytes = b"RIFF\0\0\0\0WAVELIST\x03\0\0\0abc\0fmt \x10\0\0\0\x01\0\x01\0".to_vec();
    bytes.extend(48_000u32.to_le_bytes());
    bytes.extend(96_000u32.to_le_bytes());
    bytes.extend([2, 0, 16, 0]);
    bytes.extend(b"data");
    bytes.extend(size.to_le_bytes());
    bytes.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    std::fs::write(path, bytes).unwrap();
}

fn loudest(path: &Path) -> i16 {
    std::fs::read(path).unwrap()[44..].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).max().unwrap_or(0)
}

#[test]
fn bots_hear_each_other() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let config = Config { listen: "127.0.0.1:0".parse().unwrap(), password: "door".into(), ..Config::default() };
    let (certificate, key) = manpack_core::proto::generate_certificate().unwrap();
    let server = runtime.block_on(async { Server::start(&config, certificate, key) }).unwrap();
    let folder: PathBuf = std::env::temp_dir().join(format!("manpack-bots-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    // With soft edges: a tone that is cut off is not a tone, and the codec makes a click of it
    let tone = |n: u16| {
        let edge = f32::from(n.min(24_000 - n)) / 2400.0;
        (f32::from(n) / 48_000.0 * 440.0 * std::f32::consts::TAU).sin() * 9000.0 * edge.min(1.0)
    };
    let tone: Vec<i16> = (0..24_000).map(|n| tone(n) as i16).collect();
    let (input, output) = (folder.join("in.wav"), folder.join("out.wav"));
    wav(&input, &tone);
    let address = server.address().to_string();
    let [mut radio, mut listener] = ["Radio bot", "Listener"].map(|name| Bot::new(&address, &folder.join(name)));
    radio.until("online");
    listener.until("online");
    let seen = |bot: &mut Bot, name: &str| {
        for _ in 0..100 {
            writeln!(bot.commands, "people").unwrap();
            let lines = bot.answers.by_ref().map(Result::unwrap).take_while(|l| l != "done people");
            if lines.filter(|l| l.starts_with("person")).any(|l| l.ends_with(name)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("{name} did not come");
    };
    seen(&mut listener, "Radio bot");
    seen(&mut radio, "Listener");

    let mut hears = |radio: &mut Bot, command: &str| {
        listener.ask("record");
        radio.ask(command);
        std::thread::sleep(std::time::Duration::from_millis(300));
        listener.ask(&format!("stop {}", output.display()));
        loudest(&output)
    };
    let play = format!("play {}", input.display());
    let heard = hears(&mut radio, &play);
    // Nothing but the tone, at the level at which it was played
    // GitHub's Macs keep time so badly that there are gaps, and what the codec fills them with is up to a quarter louder
    let highest = if cfg!(target_os = "macos") { 11_500 } else { 9300 };
    assert!((8800..highest).contains(&heard), "{heard}");
    // Without the key, nobody hears it
    assert_eq!(hears(&mut radio, &format!("say {}", input.display())), 0);
    // In another channel, only a whisper arrives
    radio.ask("join arma");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(hears(&mut radio, &play), 0);
    radio.ask("whisper \"Listener\"");
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(hears(&mut radio, &format!("play whisper {}", input.display())) > 6000);

    writeln!(radio.commands, "play nothing.wav").unwrap();
    radio.until("failed play nothing.wav");
    writeln!(radio.commands, "quit").unwrap();
    assert!(radio.child.wait().unwrap().success());
    runtime.block_on(server.stop());
    listener.until("offline");
    drop(listener);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The log keeps only so many lines, but a bot runs for a long time.
#[test]
fn a_bot_prints_its_whole_log() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let config = Config { listen: "127.0.0.1:0".parse().unwrap(), ..Config::default() };
    let (cert, key) = manpack_core::proto::generate_certificate().unwrap();
    let server = runtime.block_on(async { Server::start(&config, cert, key) }).unwrap();
    let folder = std::env::temp_dir().join(format!("manpack-log-{}", std::process::id()));
    let mut bot = Bot::new(&server.address().to_string(), &folder);
    bot.until("online");
    let printed: Vec<_> = (0..600)
        .map(|n| {
            writeln!(bot.commands, "load missing{n}").unwrap();
            // Whichever comes first, so that a missing line fails this test instead of stopping it
            std::thread::sleep(std::time::Duration::from_millis(12));
            writeln!(bot.commands, "state").unwrap();
            let lines = bot.answers.by_ref().map(Result::unwrap);
            lines.take_while(|l| l != "done state").filter(|l| l.starts_with("log Could not load")).count()
        })
        .collect();
    // The last ones may still be on their way
    assert!(printed.iter().sum::<usize>() > 590, "{printed:?}");
    drop(bot);
    runtime.block_on(server.stop());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn failed_recording_does_not_end_the_session() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let config = Config { listen: "127.0.0.1:0".parse().unwrap(), ..Config::default() };
    let (cert, key) = manpack_core::proto::generate_certificate().unwrap();
    let server = runtime.block_on(async { Server::start(&config, cert, key) }).unwrap();
    let folder = std::env::temp_dir().join(format!("manpack-record-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    // A missing parent makes the save fail even when the test runs as an administrator.
    let mut child = Command::new(env!("CARGO_BIN_EXE_manpack-headless"))
        .current_dir(&folder)
        .args([server.address().to_string(), "Recorder".into()])
        .env_remove("MANPACK_PASSWORD")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"record\nstop missing/out.wav\nstate\nquit\n").unwrap();
    let output = child.wait_with_output().unwrap();
    runtime.block_on(server.stop());
    std::fs::remove_dir_all(&folder).unwrap();
    let answers = String::from_utf8_lossy(&output.stdout);
    assert!(answers.contains("done record"), "{answers}");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(answers.contains("failed stop missing/out.wav") && answers.contains("done state"), "{answers}");
}
