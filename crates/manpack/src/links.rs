//! Invites that somebody clicks, and one window for each user.
//!
//! Windows starts Manpack with the link from any web page, so it is untrusted: it counts only as the one and only
//! argument after `--invite`, since a link with quotes in it could otherwise add options. The app asks before it joins.
//! If Manpack runs already, the new copy hands the link over through a named pipe and ends.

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

/// Whether Windows started us for a link. An error if it is not exactly one.
pub fn clicked<S: AsRef<OsStr>>(arguments: &[S]) -> Option<Result<Invite, &'static str>> {
    let [flag, rest @ ..] = arguments else { return None };
    if flag.as_ref() != "--invite" {
        return None;
    }
    let link = if let [link] = rest { link.as_ref().to_str() } else { None };
    let invite = link.filter(|l| l.len() <= MAX_LINK).and_then(Invite::parse);
    Some(invite.ok_or("That invite link is damaged. Ask for a new one, or copy all of it into Manpack."))
}

#[cfg(windows)]
mod pipe {
    use super::*;
    use std::io;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
    use tokio::time::timeout;
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;

    fn name(user: &str) -> String {
        format!(r"\\.\pipe\manpack-{user}")
    }

    fn runtime() -> io::Result<tokio::runtime::Runtime> {
        tokio::runtime::Builder::new_current_thread().enable_all().build()
    }

    /// Gives the request to the copy that runs already as this user. False if there is none that answers.
    pub fn hand_over(user: &str, request: &Request) -> bool {
        let text = match request {
            Request::Show => String::new(),
            Request::Join(invite) => invite.to_string(),
        };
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
            pipe.write_u16(u16::try_from(text.len()).map_err(io::Error::other)?).await?;
            pipe.write_all(text.as_bytes()).await?;
            pipe.read_u8().await
        };
        let answer = runtime().map(|r| r.block_on(async { timeout(ANSWER_TIME, send).await }));
        matches!(answer, Ok(Ok(Ok(DONE))))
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
        let runtime = runtime()?;
        let first = runtime.block_on(async { ServerOptions::new().first_pipe_instance(true).create(&name) })?;
        std::thread::Builder::new().name("links".into()).spawn(move || {
            runtime.block_on(async {
                let mut pipe = first;
                loop {
                    let connected = pipe.connect().await;
                    // The next one first, so that the name never becomes free
                    let Ok(next) = ServerOptions::new().create(&name) else { break };
                    let mut current = std::mem::replace(&mut pipe, next);
                    if connected.is_err() {
                        continue;
                    }
                    let Ok(Ok(request)) = timeout(ANSWER_TIME, read(&mut current)).await else { continue };
                    if requests.send(request).is_err() {
                        break;
                    }
                    wake();
                    let _ = timeout(ANSWER_TIME, async {
                        current.write_u8(DONE).await?;
                        // Until the other side has read it and is gone
                        current.read_u8().await
                    })
                    .await;
                }
            });
        })?;
        Ok(())
    }

    async fn read(pipe: &mut NamedPipeServer) -> io::Result<Request> {
        let length = usize::from(pipe.read_u16().await?);
        if length > MAX_LINK {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut text = vec![0; length];
        pipe.read_exact(&mut text).await?;
        if text.is_empty() {
            return Ok(Request::Show);
        }
        let link = std::str::from_utf8(&text).ok().and_then(Invite::parse);
        link.map(Request::Join).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    #[cfg(test)]
    #[allow(clippy::unwrap_used, reason = "a test may fail loudly")]
    mod tests {
        use super::*;
        use std::io::Write;
        use std::sync::mpsc;

        #[test]
        fn a_second_copy_hands_its_link_over() {
            let user = format!("test-{}", std::process::id());
            let invite =
                Invite { address: "voice.example.com".into(), password: "pw".into(), fingerprint: "ab".repeat(32) };
            assert!(!hand_over(&user, &Request::Show), "nobody is there yet");
            let (sender, requests) = mpsc::channel();
            listen(&user, sender.clone(), || {}).unwrap();
            assert!(listen(&user, sender, || {}).is_err(), "only one may have the name");
            for request in [Request::Join(invite), Request::Show, Request::Show] {
                assert!(hand_over(&user, &request));
                assert_eq!(requests.recv().unwrap(), request);
            }
            // Nonsense gets no answer and does no harm
            for nonsense in [&b"\xff\xff"[..], b"\x00\x03abc", b"\x00"] {
                std::fs::File::options().write(true).open(name(&user)).unwrap().write_all(nonsense).unwrap();
                assert!(hand_over(&user, &Request::Show));
                assert_eq!(requests.recv().unwrap(), Request::Show);
            }
            assert!(requests.try_recv().is_err());
            // An app that is about to end does not swallow a link
            drop(requests);
            assert!(!hand_over(&user, &Request::Show));
        }
    }
}

#[cfg(windows)]
pub use pipe::{hand_over, listen};

#[cfg(not(windows))]
pub fn hand_over(_: &str, _: &Request) -> bool {
    false
}

#[cfg(not(windows))]
pub fn listen(_: &str, _: Sender<Request>, _: impl Fn() + Send + 'static) -> std::io::Result<()> {
    Ok(())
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
pub use registry::{register, unregister};

#[cfg(not(windows))]
pub fn register() -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn unregister() {}

#[cfg(test)]
mod tests {
    use super::*;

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
