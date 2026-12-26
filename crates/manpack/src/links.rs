// SPDX-License-Identifier: MPL-2.0
//! Invites that somebody clicks, and one window for each user.
//!
//! The system starts Manpack with the link from any web page, so it is untrusted: it counts only as the one and only
//! argument after `--invite`, since a link with quotes in it could otherwise add options. The app asks before it joins.
//! If Manpack runs already, the new copy hands the link over through a named pipe
//! or a socket and ends.

use manpack_core::proto::Invite;
use std::ffi::OsStr;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// Longer than any link that we make
const MAX_LINK: usize = 4096;
const ANSWER_TIME: Duration = Duration::from_secs(2);
const DONE: u8 = 6;

/// What another copy was started for
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Somebody started Manpack again and wants to see it
    Show,
    Join(Invite),
}

/// Whether the system started us for a link. An error if it is not exactly one.
pub fn clicked<S: AsRef<OsStr>>(arguments: &[S]) -> Option<Result<Invite, &'static str>> {
    let [flag, rest @ ..] = arguments else { return None };
    if flag.as_ref() != "--invite" {
        return None;
    }
    let link = if let [link] = rest { link.as_ref().to_str() } else { None };
    let invite = link.filter(|l| l.len() <= MAX_LINK).and_then(Invite::parse);
    Some(invite.ok_or("That invite link is damaged. Ask for a new one, or copy all of it into Manpack."))
}

/// The talk between two copies: a length, the link or nothing, and one byte as the answer.
mod talk {
    use super::*;
    use std::io;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    use tokio::time::timeout;

    pub fn runtime() -> io::Result<tokio::runtime::Runtime> {
        tokio::runtime::Builder::new_current_thread().enable_all().build()
    }

    /// Ends well only if the other side took the request.
    pub async fn ask(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), request: &Request) -> io::Result<()> {
        let text = match request {
            Request::Show => String::new(),
            Request::Join(invite) => invite.to_string(),
        };
        stream.write_u16(u16::try_from(text.len()).map_err(io::Error::other)?).await?;
        stream.write_all(text.as_bytes()).await?;
        if stream.read_u8().await? == DONE { Ok(()) } else { Err(io::ErrorKind::InvalidData.into()) }
    }

    /// False if the app is gone.
    pub async fn answer(
        stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
        requests: &Sender<Request>,
        wake: &impl Fn(),
    ) -> bool {
        let Ok(Ok(request)) = timeout(ANSWER_TIME, read(stream)).await else { return true };
        if requests.send(request).is_err() {
            return false;
        }
        wake();
        let _ = timeout(ANSWER_TIME, async {
            stream.write_u8(DONE).await?;
            // Until the other side has read it and is gone
            stream.read_u8().await
        })
        .await;
        true
    }

    async fn read(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Request> {
        let length = usize::from(stream.read_u16().await?);
        if length > MAX_LINK {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut text = vec![0; length];
        stream.read_exact(&mut text).await?;
        if text.is_empty() {
            return Ok(Request::Show);
        }
        let link = std::str::from_utf8(&text).ok().and_then(Invite::parse);
        link.map(Request::Join).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }
}

#[cfg(windows)]
mod place {
    use super::*;
    use std::io;
    use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
    use tokio::time::timeout;
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

    pub fn name(user: &str) -> String {
        format!(r"\\.\pipe\manpack-{user}")
    }

    /// Gives the request to the copy that runs already as this user. False if there is none that answers.
    pub fn hand_over(user: &str, request: &Request) -> bool {
        let send = async {
            // Does not let the other side act in our name
            let mut pipe = loop {
                match ClientOptions::new().open(name(user)) {
                    // It is there, but still with somebody else
                    Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.cast_signed()) => {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    result => break result?,
                }
            };
            allow_to_come_forward(&pipe);
            talk::ask(&mut pipe, request).await
        };
        let answer = talk::runtime().map(|r| r.block_on(async { timeout(ANSWER_TIME, send).await }));
        matches!(answer, Ok(Ok(Ok(()))))
    }

    /// Windows lets a program come to the front only if the one that the user just started allows it.
    fn allow_to_come_forward(pipe: &impl std::os::windows::io::AsRawHandle) {
        use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
        use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
        let mut process = 0;
        // SAFETY: an open pipe and a number to write to
        if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &raw mut process) } != 0 {
            // SAFETY: no pointers involved
            unsafe { AllowSetForegroundWindow(process) };
        }
    }

    /// Waits for other copies until the app is gone. Only this Windows user can write into the pipe, and nobody through
    /// the network.
    pub fn listen(user: &str, requests: Sender<Request>, wake: impl Fn() + Send + 'static) -> io::Result<()> {
        let name = name(user);
        let runtime = talk::runtime()?;
        let first = runtime.block_on(async { ServerOptions::new().first_pipe_instance(true).create(&name) })?;
        std::thread::Builder::new().name("links".into()).spawn(move || {
            runtime.block_on(async {
                let mut pipe = first;
                loop {
                    let connected = pipe.connect().await;
                    // The next one first, so that the name never becomes free
                    let Ok(next) = ServerOptions::new().create(&name) else { break };
                    let mut current = std::mem::replace(&mut pipe, next);
                    if connected.is_ok() && !talk::answer(&mut current, &requests, &wake).await {
                        break;
                    }
                }
            });
        })?;
        Ok(())
    }
}

#[cfg(unix)]
mod place {
    use super::*;
    use std::io;
    use std::path::PathBuf;
    use tokio::net::{UnixListener, UnixStream};
    use tokio::time::timeout;

    /// In a folder that only this user can open. Socket paths must be short, and part of the ID is enough to tell a
    /// few profiles of one user apart.
    pub fn name(user: &str) -> io::Result<PathBuf> {
        let folder = if cfg!(target_os = "macos") {
            Some(std::env::temp_dir())
        } else {
            std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
        };
        let folder = folder.filter(|f| f.is_absolute()).ok_or_else(|| io::Error::other("no XDG_RUNTIME_DIR"))?;
        Ok(folder.join(format!("manpack-{}.sock", user.get(..20).unwrap_or(user))))
    }

    /// Gives the request to the copy that runs already as this user. False if there is none that answers.
    pub fn hand_over(user: &str, request: &Request) -> bool {
        let send = async { talk::ask(&mut UnixStream::connect(name(user)?).await?, request).await };
        let answer = talk::runtime().map(|r| r.block_on(async { timeout(ANSWER_TIME, send).await }));
        matches!(answer, Ok(Ok(Ok(()))))
    }

    /// Waits for other copies until the app is gone.
    pub fn listen(user: &str, requests: Sender<Request>, wake: impl Fn() + Send + 'static) -> io::Result<()> {
        let path = name(user)?;
        // A socket stays behind after a crash, a lock does not
        let lock = std::fs::File::create(path.with_extension("lock"))?;
        lock.try_lock()?;
        let _ = std::fs::remove_file(&path);
        let runtime = talk::runtime()?;
        let listener = runtime.block_on(async { UnixListener::bind(&path) })?;
        std::thread::Builder::new().name("links".into()).spawn(move || {
            runtime.block_on(async {
                while let Ok((mut stream, _)) = listener.accept().await {
                    if !talk::answer(&mut stream, &requests, &wake).await {
                        break;
                    }
                }
            });
            drop(lock);
        })?;
        Ok(())
    }
}

pub use place::{hand_over, listen};

/// Tells the desktop about invite links. Only for the `AppImage`: a distribution's package brings such a file along.
#[cfg(target_os = "linux")]
mod registry {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const FILE: &str = "manpack-link.desktop";

    /// As the desktop entry specification wants a program's path
    pub fn quoted(program: &str) -> String {
        let mut quoted = String::from("\"");
        for c in program.chars() {
            match c {
                '\\' => quoted.push_str(r"\\\\"),
                '"' | '`' | '$' => quoted.extend([r"\\", c.encode_utf8(&mut [0; 4])]),
                '%' => quoted.push_str("%%"),
                c => quoted.push(c),
            }
        }
        quoted.push('"');
        quoted
    }

    pub fn entry(program: &str) -> String {
        format!(
            "[Desktop Entry]\nType=Application\nName=Manpack\nExec={} --invite %u\nNoDisplay=true\nTerminal=false\n\
             MimeType=x-scheme-handler/manpack;\n",
            quoted(program)
        )
    }

    /// From now on, the desktop opens `manpack://` links with this program.
    pub fn register() -> io::Result<()> {
        let program = std::env::var_os("APPIMAGE").ok_or_else(|| io::Error::other("this is no AppImage"))?;
        let program = program.to_str().filter(|p| Path::new(p).is_absolute() && !p.contains(['\n', '\r']));
        let entry = entry(program.ok_or_else(|| io::Error::other("the program's path cannot be used"))?);
        let home = || Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share"));
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(home);
        let folder = data.ok_or_else(|| io::Error::other("no home folder"))?.join("applications");
        let file = folder.join(FILE);
        // Once is enough, so that the user may choose another program later
        if std::fs::read_to_string(&file).is_ok_and(|old| old == entry) {
            return Ok(());
        }
        std::fs::create_dir_all(&folder)?;
        std::fs::write(file, entry)?;
        // Not on every desktop, and not needed on every one
        let _ = Command::new("update-desktop-database").arg("-q").arg(&folder).status();
        Command::new("xdg-mime").args(["default", FILE, "x-scheme-handler/manpack"]).status().map(drop)
    }
}

#[cfg(windows)]
mod registry {
    use std::io;
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
    };

    const SCHEME: &str = r"Software\Classes\manpack";
    const COMMAND: &str = r"Software\Classes\manpack\shell\open\command";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn set(key: &str, name: &str, value: &str) -> io::Result<()> {
        let (key, name, value) = (wide(key), wide(name), wide(value));
        let size = u32::try_from(value.len() * 2).map_err(io::Error::other)?;
        // SAFETY: terminated strings that outlive the call, and the size of the last one
        let result = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, value.as_ptr().cast(), size)
        };
        if result == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(result.cast_signed())) }
    }

    fn command() -> io::Result<String> {
        Ok(format!("\"{}\" --invite \"%1\"", std::env::current_exe()?.display()))
    }

    fn registered() -> Option<String> {
        let (key, name) = (wide(COMMAND), wide(""));
        let mut text = [0u16; 1024];
        let mut size = u32::try_from(size_of_val(&text)).ok()?;
        // SAFETY: a buffer with its size in bytes; Windows terminates what it writes there
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                text.as_mut_ptr().cast(),
                &raw mut size,
            )
        };
        let end = text.iter().position(|c| *c == 0)?;
        (result == 0).then(|| String::from_utf16_lossy(&text[..end]))
    }

    /// From now on, Windows opens `manpack://` links with this program.
    pub fn register() -> io::Result<()> {
        let command = command()?;
        if registered().as_ref() == Some(&command) {
            return Ok(());
        }
        set(SCHEME, "", "URL:Manpack invite")?;
        set(SCHEME, "URL Protocol", "")?;
        set(COMMAND, "", &command)
    }

    /// Unless the links belong to another copy by now
    pub fn unregister() {
        if registered().is_some_and(|r| command().is_ok_and(|c| c == r)) {
            let key = wide(SCHEME);
            // SAFETY: a terminated string that outlives the call
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
        }
    }
}

#[cfg(windows)]
pub use registry::unregister;

#[cfg(any(windows, target_os = "linux"))]
pub use registry::register;

/// macOS takes the links from the app's bundle, and hands them over in a way of its own.
#[cfg(target_os = "macos")]
#[allow(clippy::unnecessary_wraps, reason = "it may fail elsewhere")]
pub fn register() -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a test may fail loudly")]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::mpsc;

    fn connect(user: &str) -> impl Write {
        #[cfg(windows)]
        return std::fs::File::options().write(true).open(place::name(user)).unwrap();
        #[cfg(unix)]
        std::os::unix::net::UnixStream::connect(place::name(user).unwrap()).unwrap()
    }

    #[test]
    fn a_second_copy_hands_its_link_over() {
        let user = format!("test-{}", std::process::id());
        let invite =
            Invite { address: "voice.example.com".into(), password: "pw".into(), fingerprint: "ab".repeat(32) };
        assert!(!hand_over(&user, &Request::Show), "nobody is there yet");
        // What a crash leaves behind
        #[cfg(unix)]
        drop(std::os::unix::net::UnixListener::bind(place::name(&user).unwrap()).unwrap());
        assert!(!hand_over(&user, &Request::Show), "still nobody");
        let (sender, requests) = mpsc::channel();
        listen(&user, sender.clone(), || {}).unwrap();
        assert!(listen(&user, sender, || {}).is_err(), "only one may have the name");
        for request in [Request::Join(invite), Request::Show, Request::Show] {
            assert!(hand_over(&user, &request));
            assert_eq!(requests.recv().unwrap(), request);
        }
        // Nonsense gets no answer and does no harm
        for nonsense in [&b"\xff\xff"[..], b"\x00\x03abc", b"\x00"] {
            connect(&user).write_all(nonsense).unwrap();
            assert!(hand_over(&user, &Request::Show));
            assert_eq!(requests.recv().unwrap(), Request::Show);
        }
        assert!(requests.try_recv().is_err());
        // An app that is about to end does not swallow a link
        drop(requests);
        assert!(!hand_over(&user, &Request::Show));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn odd_paths_survive_in_the_desktop_file() {
        assert_eq!(registry::quoted("/home/a b/100%.AppImage"), r#""/home/a b/100%%.AppImage""#);
        assert_eq!(registry::quoted(r#"/a"$`\"#), r#""/a\\"\\$\\`\\\\""#);
        assert!(registry::entry("/m").contains("\nExec=\"/m\" --invite %u\n"));
    }

    #[test]
    fn a_link_cannot_bring_options_along() {
        let link = format!("manpack://voice.example.com?fingerprint={}", "ab".repeat(32));
        assert!(matches!(clicked(&["--invite", &link]), Some(Ok(_))));
        for bad in [
            &["--invite"][..],
            &["--invite", "manpack://x"],
            &["--invite", &link, "--profile", r"\\evil\share"],
            &["--invite", &link, &link],
            &["--invite", &format!("{link}{}", "a".repeat(MAX_LINK))],
        ] {
            assert!(matches!(clicked(bad), Some(Err(_))), "{bad:?}");
        }
        assert_eq!(clicked(&["--profile", "--invite"]), None);
        assert_eq!(clicked::<&str>(&[]), None);
    }
}
