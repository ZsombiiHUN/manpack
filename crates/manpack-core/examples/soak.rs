//! Many people on one server for hours: `soak <manpack-server program> <new folder> [minutes] [people]`.
//!
//! In four channels somebody talks, five seconds out of six; everybody else there checks what arrives and when. Half
//! of the listeners have a bad connection. One person whispers to another, and the rest keep moving, leaving and coming
//! back. In the last tenth, the server is restarted again and again: not earlier, because that would hide whether its
//! memory grows. Each minute adds a line to `soak.csv` in the folder; at the end it says whether all was well.
#![allow(clippy::unwrap_used, clippy::panic, reason = "a test or tool may fail loudly")]

use manpack_core::proto::FRAME;
use manpack_core::settings::{Cues, MicMode, Profile, Settings};
use manpack_core::whisper::{Whisper, WhisperTarget};
use manpack_core::{Connection, Manpack};
use std::fmt::Write as _;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CHANNELS: usize = 4;
/// Everybody follows the same clock: a tone for the first part of each round, then silence.
const ROUND: f64 = 6.0;
const TALK: f64 = 5.0;
/// Until then, the tone may still be on its way
const SETTLED: f64 = 0.5;
const LEVEL: f32 = 0.3 * std::f32::consts::FRAC_1_SQRT_2;
/// On the way to and from people with a bad connection
const LOSS: f64 = 0.03;
const JITTER_MS: f64 = 20.0;
/// For coming back after a restart
const PATIENCE: Duration = Duration::from_secs(40);
/// Until the last client has noticed that the server crashed
const NOTICE: Duration = Duration::from_secs(20);
/// A minute in which this program itself was woken later than that says nothing about Manpack
const BUSY_MS: f64 = 30.0;

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Talker,
    Listener,
    /// Behind a network that loses and delays packets
    FarListener,
    Whisperer,
    /// Hears only the whisper
    Confidant,
    /// Comes, goes and changes channels
    Wanderer,
}

/// What one person heard since somebody last looked
#[derive(Default)]
struct Heard {
    good: u32,
    all: u32,
    delays: Vec<f64>,
    /// How late this program's own thread was woken
    late: Vec<f64>,
}

struct Person {
    name: String,
    part: Part,
    home: String,
    address: String,
    manpack: Manpack,
    heard: Arc<Mutex<Heard>>,
    /// Online and at home, so that what arrives counts
    ready: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    connecting: Option<Instant>,
}

impl Person {
    fn new(n: usize, part: Part, home: String, address: String, folder: &Path, start: Instant) -> Self {
        let name = format!("Person {}", n + 1);
        let profile = Profile::open(folder.join(&name)).unwrap();
        let settings = Settings {
            name: name.clone(),
            mic_mode: MicMode::PushToTalk,
            echo_cancellation: false,
            noise_suppression: false,
            auto_gain: false,
            // They would count as something heard
            cues: Cues { own: false, people: false, talking: false, ..Cues::default() },
            ..Settings::default()
        };
        profile.save_settings(&settings).unwrap();
        let (manpack, mut engine) = Manpack::without_devices(profile).unwrap();
        let (heard, ready, stop) = (Arc::<Mutex<Heard>>::default(), Arc::default(), Arc::default());
        let thread = std::thread::spawn({
            let (heard, ready, stop) = (heard.clone(), Arc::clone(&ready), Arc::clone(&stop));
            let shared = manpack.shared.clone();
            move || {
                let begin = Instant::now();
                let mut sample = 0u32;
                let mut waits = false;
                for tick in 1u64.. {
                    if AtomicBool::load(&stop, Relaxed) {
                        break;
                    }
                    let at = start.elapsed().as_secs_f64() % ROUND;
                    let talks = matches!(part, Part::Talker | Part::Whisperer) && at < TALK;
                    match part {
                        Part::Talker => shared.controls.push_to_talk.store(talks, Relaxed),
                        Part::Whisperer => shared.controls.whisper.store(u8::from(talks), Relaxed),
                        _ => {}
                    }
                    let mut block: [f32; FRAME] = std::array::from_fn(|i| {
                        let t = (sample + i as u32) as f32 / 48_000.0;
                        if talks { 0.3 * (2.0 * std::f32::consts::PI * 440.0 * t).sin() } else { 0.0 }
                    });
                    sample = (sample + FRAME as u32) % 48_000;
                    engine.capture(&mut block);
                    let now = begin.elapsed().as_secs_f64() * 1000.0;
                    engine.receive(now);
                    let out = engine.render(now, 2, 3);
                    let level = (out.iter().step_by(2).map(|x| x * x).sum::<f32>() / FRAME as f32).sqrt();

                    let at = start.elapsed().as_secs_f64() % ROUND;
                    let mut heard = heard.lock().unwrap();
                    if matches!(part, Part::Listener | Part::FarListener | Part::Confidant)
                        && AtomicBool::load(&ready, Relaxed)
                    {
                        if at >= TALK {
                            waits = true;
                        } else if waits && level > LEVEL / 2.0 {
                            waits = false;
                            heard.delays.push(at * 1000.0);
                        }
                        if (SETTLED..TALK).contains(&at) {
                            heard.all += 1;
                            heard.good += u32::from((LEVEL * 0.7..LEVEL * 1.4).contains(&level));
                        }
                    } else {
                        waits = false;
                    }
                    let due = begin + Duration::from_millis(10 * tick);
                    heard.late.push(Instant::now().saturating_duration_since(due).as_secs_f64() * 1000.0);
                    drop(heard);
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                }
            }
        });
        Self { name, part, home, address, manpack, heard, ready, stop, thread: Some(thread), connecting: None }
    }

    fn connect(&mut self) {
        self.manpack.connect(&self.address, "");
        self.connecting = Some(Instant::now());
    }

    fn connection(&self) -> Connection {
        self.manpack.shared.with_model(|m| m.connection.clone())
    }

    fn is_home(&self) -> bool {
        self.manpack
            .shared
            .with_model(|m| m.connection == Connection::Online && m.own_channel().is_some_and(|c| c.name == self.home))
    }

    fn go_to(&self, channel: &str) {
        let id = self.manpack.shared.with_model(|m| m.channels.iter().find(|c| c.name == channel).map(|c| c.id));
        if let Some(id) = id {
            self.manpack.join_channel(id, "");
        }
    }
}

impl Drop for Person {
    fn drop(&mut self) {
        self.manpack.disconnect();
        self.stop.store(true, Relaxed);
        let _ = self.thread.take().unwrap().join();
    }
}

struct ServerProgram {
    program: PathBuf,
    folder: PathBuf,
    child: Child,
}

impl ServerProgram {
    fn start(program: &Path, folder: &Path) -> Self {
        let log = std::fs::File::options().create(true).append(true).open(folder.join("server.log")).unwrap();
        let child = Command::new(program)
            .arg(folder)
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("the server program");
        Self { program: program.into(), folder: folder.into(), child }
    }

    /// Without a goodbye, like a crash
    fn restart(&mut self) {
        self.end();
        std::thread::sleep(Duration::from_secs(2));
        *self = Self::start(&self.program.clone(), &self.folder.clone());
    }

    fn end(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for ServerProgram {
    fn drop(&mut self) {
        self.end();
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn below(&mut self, end: usize) -> usize {
        (self.next() * end as f64) as usize
    }
}

/// Passes packets between one client and the server, and loses and delays some.
async fn bad_network(server: SocketAddr, seed: u64) -> SocketAddr {
    let front = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    back.connect(server).await.unwrap();
    let address = front.local_addr().unwrap();
    tokio::spawn(async move {
        let mut random = Random(seed);
        let mut client = None;
        let (mut up, mut down) = ([0; 2048], [0; 2048]);
        loop {
            let (data, to) = tokio::select! {
                got = front.recv_from(&mut up) => {
                    let Ok((n, from)) = got else { continue };
                    client = Some(from);
                    (up[..n].to_vec(), None)
                }
                got = back.recv(&mut down) => {
                    let (Ok(n), Some(client)) = (got, client) else { continue };
                    (down[..n].to_vec(), Some(client))
                }
            };
            if random.next() < LOSS {
                continue;
            }
            let wait = Duration::from_secs_f64(random.next() * JITTER_MS / 1000.0);
            let (front, back) = (front.clone(), back.clone());
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                let _ = match to {
                    Some(client) => front.send_to(&data, client).await,
                    None => back.send(&data).await,
                };
            });
        }
    });
    address
}

/// Memory in MB, handles and seconds of processor time of a program
fn usage(process: u32) -> (f64, f64, f64) {
    let script = format!(
        "$p = Get-Process -Id {process}; [string]::Format([cultureinfo]::InvariantCulture, '{{0}} {{1}} {{2}}', \
         $p.PrivateMemorySize64, $p.HandleCount, $p.TotalProcessorTime.TotalSeconds)"
    );
    let output = Command::new("powershell").args(["-NoProfile", "-Command", &script]).output();
    let text = output.map_or_default(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let mut numbers = text.split_whitespace().map(|n| n.parse().unwrap_or(f64::NAN));
    let mut next = || numbers.next().unwrap_or(f64::NAN);
    (next() / 1_048_576.0, next(), next())
}

/// The value that this share of all is not above
fn at_share(values: &mut [f64], share: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    values.get(((values.len().max(1) - 1) as f64 * share) as usize).copied().unwrap_or(f64::NAN)
}

/// Good blocks in percent and the delays of all people with that part
fn result(people: &[(Part, Heard)], part: Part) -> (f64, f64, Vec<f64>) {
    let those: Vec<_> = people.iter().filter(|p| p.0 == part && p.1.all > 0).map(|p| &p.1).collect();
    let share = |h: &Heard| f64::from(h.good) * 100.0 / f64::from(h.all);
    let (good, all) = those.iter().fold((0, 0), |sum, h| (sum.0 + h.good, sum.1 + h.all));
    let worst = those.iter().map(|h| share(h)).fold(f64::NAN, f64::min);
    (f64::from(good) * 100.0 / f64::from(all), worst, those.iter().flat_map(|h| h.delays.clone()).collect())
}

/// The mean of a tenth of the values, starting at that share of them
fn mean_from(values: &[f64], share: f64) -> f64 {
    let count = (values.len() / 10).max(1);
    let from = ((values.len() as f64 * share) as usize).min(values.len().saturating_sub(count));
    values[from..].iter().take(count).sum::<f64>() / count as f64
}

fn main() {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let [program, folder, rest @ ..] = &arguments[..] else {
        eprintln!("usage: soak <manpack-server program> <new folder> [minutes] [people]");
        std::process::exit(2);
    };
    let number = |n: usize, default: u64| rest.get(n).and_then(|a| a.parse().ok()).unwrap_or(default);
    let (minutes, count) = (number(0, 480).max(2), number(1, 40).max(16) as usize);
    let folder = std::path::absolute(folder).unwrap();
    assert!(!folder.exists(), "{} exists already", folder.display());
    let server_folder = folder.join("server");
    std::fs::create_dir_all(&server_folder).unwrap();

    let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let address: SocketAddr = ([127, 0, 0, 1], port).into();
    let channel = |n: usize| format!("Channel {}", n + 1);
    let mut config = format!(
        "listen = \"{address}\"\nopen_port = false\nmax_clients = {}\nmax_per_address = 0\n\
         [[channel]]\nname = \"Lobby\"\n[[channel]]\nname = \"Quiet\"\n",
        count + 10
    );
    for n in 0..CHANNELS {
        writeln!(config, "[[channel]]\nname = \"{}\"", channel(n)).unwrap();
    }
    std::fs::write(server_folder.join("manpack-server.toml"), config).unwrap();
    let mut server = ServerProgram::start(&std::path::absolute(program).unwrap(), &server_folder);
    std::thread::sleep(Duration::from_secs(1));

    let network = tokio::runtime::Runtime::new().unwrap();
    let start = Instant::now();
    let mut people = Vec::new();
    for n in 0..count {
        let part = match n {
            _ if n < CHANNELS => Part::Talker,
            4 => Part::Whisperer,
            5 => Part::Confidant,
            _ if n >= count - count / 4 => Part::Wanderer,
            _ if n % 2 == 0 => Part::Listener,
            _ => Part::FarListener,
        };
        let home = match part {
            Part::Whisperer | Part::Confidant => "Quiet".into(),
            // Both kinds of listeners in every channel
            _ => channel(if n < CHANNELS { n } else { n / 2 % CHANNELS }),
        };
        let route = if part == Part::FarListener {
            network.block_on(bad_network(address, 0x1234_5678_9ABC_DEFF + n as u64))
        } else {
            address
        };
        people.push(Person::new(n, part, home, route.to_string(), &folder, start));
        people[n].connect();
        // As people come: one after another
        std::thread::sleep(Duration::from_millis(100));
    }
    let trusted = people[5].manpack.uid();
    let name = people[5].name.clone();
    let whisper = Whisper { targets: vec![WhisperTarget::Person { uid: trusted, name }], ..Whisper::default() };
    people[4].manpack.shared.change_settings(|s| s.whispers = vec![whisper]);

    let mut table = std::fs::File::create(folder.join("soak.csv")).unwrap();
    let title = "minute,server MB,server handles,server CPU s,clients MB,clients handles,clients CPU s,near %,near worst %,\
                 far %,far worst %,whisper %,delay ms,delay 95 %,far delay ms,far delay 95 %,own lateness 99 % ms,\
                 online,events";
    writeln!(table, "{title}").unwrap();
    println!("{title}");
    let mut events = std::fs::File::create(folder.join("events.log")).unwrap();
    let event_count = AtomicU64::new(0);
    let mut event = |text: String| {
        event_count.fetch_add(1, Relaxed);
        let line = format!("{:.0} s: {text}", start.elapsed().as_secs_f64());
        println!("  {line}");
        let _ = writeln!(events, "{line}");
    };

    let mut random = Random(0xFEED_BEEF_1234_5678);
    // Nobody needs to be there before that
    let mut calm_from = Instant::now() + PATIENCE;
    // After a crash of the server, everybody still seems to be there for a while
    let mut noticed_from = Instant::now();
    let mut back = false;
    let restarts_from = minutes - (minutes / 10).max(1);
    let mut rows: Vec<[f64; 6]> = Vec::new();
    let mut busy = 0;
    for second in 1..=minutes * 60 {
        std::thread::sleep((start + Duration::from_secs(second)).saturating_duration_since(Instant::now()));
        let minute = second / 60;
        // Every three minutes; the last one leaves time to come back
        if minute >= restarts_from && (second - restarts_from * 60) % 180 == 5 && second + 50 <= minutes * 60 {
            people.iter().for_each(|p| p.ready.store(false, Relaxed));
            server.restart();
            calm_from = Instant::now() + PATIENCE;
            noticed_from = Instant::now() + NOTICE;
            back = false;
        }
        let stable = |p: &&mut Person| p.part != Part::Wanderer;
        let mut all_home = true;
        for person in people.iter_mut().filter(stable) {
            let home = person.is_home();
            all_home &= home;
            if back && home != person.ready.load(Relaxed) {
                person.ready.store(home, Relaxed);
                if !home {
                    event(format!("{} is gone: {:?}", person.name, person.connection()));
                }
            }
            if !home {
                person.go_to(&person.home.clone());
            }
        }
        if all_home && !back && Instant::now() > noticed_from {
            back = true;
            println!("  {second} s: everybody is there");
        } else if !back && Instant::now() > calm_from {
            let missing: Vec<_> = people.iter().filter(|p| p.part != Part::Wanderer && !p.is_home()).collect();
            let missing: Vec<_> = missing.iter().map(|p| format!("{} {:?}", p.name, p.connection())).collect();
            event(format!("not back in time: {}", missing.join(", ")));
            back = true;
        }

        let mut wanderers: Vec<_> = people.iter_mut().filter(|p| p.part == Part::Wanderer).collect();
        for person in &mut wanderers {
            if person.connection() == Connection::Online {
                person.connecting = None;
            } else if back && person.connecting.is_some_and(|since| since.elapsed() > PATIENCE) {
                event(format!("{} cannot come back: {:?}", person.name, person.connection()));
                person.connecting = None;
            }
        }
        if second % 3 == 0 {
            let chosen = random.below(wanderers.len());
            let person = &mut *wanderers[chosen];
            match person.connection() {
                Connection::Online if random.next() < 0.5 => person.go_to(&channel(random.below(CHANNELS))),
                Connection::Online => person.manpack.disconnect(),
                Connection::Offline | Connection::Failed(_) => person.connect(),
                _ => {}
            }
        }

        if second % 60 == 0 {
            let heard: Vec<_> =
                people.iter().map(|p| (p.part, std::mem::take(&mut *p.heard.lock().unwrap()))).collect();
            let (near, near_worst, mut delays) = result(&heard, Part::Listener);
            let (far, far_worst, mut far_delays) = result(&heard, Part::FarListener);
            let whisper = result(&heard, Part::Confidant).0;
            let mut late: Vec<f64> = heard.iter().flat_map(|h| h.1.late.iter().copied()).collect();
            let late = at_share(&mut late, 0.99);
            let (memory, handles, processor) = usage(server.child.id());
            let (own_memory, own_handles, own_processor) = usage(std::process::id());
            let online = people.iter().filter(|p| p.connection() == Connection::Online).count();
            let row = format!(
                "{minute},{memory:.1},{handles},{processor:.1},{own_memory:.1},{own_handles},{own_processor:.1},\
                 {near:.2},{near_worst:.2},{far:.2},{far_worst:.2},{whisper:.2},{:.0},{:.0},{:.0},{:.0},{late:.1},\
                 {online},{}",
                at_share(&mut delays, 0.5),
                at_share(&mut delays, 0.95),
                at_share(&mut far_delays, 0.5),
                at_share(&mut far_delays, 0.95),
                event_count.load(Relaxed)
            );
            writeln!(table, "{row}").unwrap();
            println!("{row}");
            // The first minutes fill caches, and after a restart nothing can be compared
            if late > BUSY_MS {
                busy += 1;
            } else if minute > 1 && minute < restarts_from {
                rows.push([memory, own_memory, near, far, whisper, at_share(&mut delays, 0.5)]);
            }
        }
    }

    let mut problems = Vec::new();
    let failed = event_count.load(Relaxed);
    if failed > 0 {
        problems.push(format!("{failed} events, see events.log"));
    }
    if rows.is_empty() {
        problems.push("too short, or the PC was too busy to judge".to_owned());
    } else {
        let column = |n: usize| rows.iter().map(|r| r[n]).collect::<Vec<_>>();
        for (n, what) in [(0, "the server"), (1, "the clients")] {
            // After a fifth of the time, everything that is kept on purpose should be there
            let (early, late) = (mean_from(&column(n), 0.2), mean_from(&column(n), 0.9));
            println!("memory of {what}: {early:.1} MB after a fifth, {late:.1} MB at the end");
            if late > early * 1.15 + 3.0 {
                problems.push(format!("the memory of {what} grows"));
            }
        }
        for (n, what, least) in [(2, "near", 99.0), (3, "far", 97.0), (4, "whispered", 99.0)] {
            let values = column(n);
            let mean = values.iter().sum::<f64>() / values.len() as f64;
            println!("{what}: {mean:.2} % heard well, {:.2} % in the worst minute", at_share(&mut column(n), 0.0));
            if mean.is_nan() || mean < least {
                problems.push(format!("{what} voices have gaps"));
            }
        }
        let (early, late) = (mean_from(&column(5), 0.0), mean_from(&column(5), 0.9));
        println!("delay: {early:.0} ms at the start, {late:.0} ms at the end");
        if late > early + 20.0 {
            problems.push("the delay grows".to_owned());
        }
    }
    println!("minutes in which this PC was too busy to judge: {busy}");
    drop(people);
    drop(server);
    network.shutdown_background();
    if problems.is_empty() {
        println!("all was well");
    } else {
        println!("PROBLEMS: {}", problems.join("; "));
        std::process::exit(1);
    }
}
