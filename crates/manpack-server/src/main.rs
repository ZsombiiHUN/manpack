// SPDX-License-Identifier: MPL-2.0
use manpack_proto::{Invite, spaced};
use manpack_server::port::{Reach, keep_open};
use manpack_server::{Config, Error, Server, load_certificate, log};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use tokio::sync::oneshot;

#[cfg(windows)]
mod service;

const HELP: &str = "Manpack voice server

Usage: manpack-server [folder]              run it in this window
       manpack-server install [folder]      Windows: run it always, starting with the PC
       manpack-server uninstall             Windows: stop doing that

The folder holds manpack-server.toml and the server's certificate. Both are created on
first start. Default: the current folder. On Linux, use the package or the container,
which bring their own service.";

fn main() -> Result<(), Error> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        ["-h" | "--help" | "/?"] => {
            println!("{HELP}");
            Ok(())
        }
        ["-V" | "--version"] => {
            println!("manpack-server {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        #[cfg(windows)]
        ["install"] => {
            said(service::install(Path::new(".")));
            Ok(())
        }
        #[cfg(windows)]
        ["install", folder] => {
            said(service::install(Path::new(folder)));
            Ok(())
        }
        #[cfg(windows)]
        ["uninstall"] => {
            said(service::uninstall());
            Ok(())
        }
        #[cfg(windows)]
        ["service", _] => service::run(),
        [] => in_window("."),
        [folder] if !folder.starts_with('-') => in_window(folder),
        _ => {
            eprintln!("{HELP}");
            std::process::exit(2);
        }
    }
}

/// Says what went wrong in plain words instead of the way in which Rust shows errors.
#[cfg(windows)]
fn said(result: Result<(), Error>) {
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn in_window(folder: &str) -> Result<(), Error> {
    let folder = PathBuf::from(folder);
    // Unlike println!, this goes on when whatever reads the output has gone
    let print = |line: &str| drop(writeln!(std::io::stdout(), "{line}"));
    manpack_server::log_to(print);
    tokio::runtime::Runtime::new()?.block_on(serve(&folder, async {
        print("Press Ctrl+C to stop.");
        until_stopped().await
    }))
}

/// Runs the server in that folder until `end`.
async fn serve(folder: &Path, end: impl Future<Output = std::io::Result<()>>) -> Result<(), Error> {
    std::fs::create_dir_all(folder)?;
    let config = Config::load(&folder.join("manpack-server.toml"))?;
    let (cert, key) = load_certificate(folder)?;
    let server = Server::start(&config, cert, key)?;
    log(format!("Manpack server is listening on UDP {}", server.address()));
    log(format!("Fingerprint: {}", spaced(server.fingerprint())));
    if config.password.is_empty() && config.password_key.is_empty() {
        log("There is no password, so anyone who finds the server can join.");
    }
    if let Some(key) = server.admin_key() {
        log(format!(
            "Nobody is an admin yet. To become one, join with the app, open the server menu, choose \"Use admin key\" and \
             enter:\n\n{key}\n"
        ));
    }
    let (stop, stopped) = oneshot::channel();
    let keeper = config.open_port.then(|| {
        let report = reporter(&server);
        tokio::spawn(keep_open(server.address(), stopped, move |reach| log(report(reach))))
    });
    end.await?;
    log("Stopping");
    let _ = stop.send(());
    let close_port = async {
        if let Some(keeper) = keeper {
            let _ = keeper.await;
        }
    };
    tokio::join!(server.stop(), close_port);
    Ok(())
}

/// Makes what to say about the way in, each time with the password as it is then.
fn reporter(server: &Server) -> impl Fn(&Reach) -> String + Send + 'static {
    let (address, password, fingerprint) = (server.address(), server.password(), server.fingerprint().to_owned());
    move |reach| {
        let (password, hidden) = password();
        let invite = Invite { address: String::new(), password, fingerprint: fingerprint.clone() };
        explain(reach, address, &invite, hidden)
    }
}

/// `hidden`: there is a password, but it was set in the app, which tells the server only what is derived from it.
fn explain(reach: &Reach, listen: SocketAddr, invite: &Invite, hidden: bool) -> String {
    let port = listen.port();
    match reach {
        Reach::Direct(ip) | Reach::Opened(ip) => {
            let how = match reach {
                Reach::Opened(_) => {
                    format!("The router lets players in on UDP {port}, for as long as this server runs.")
                }
                _ => format!("This machine is on the internet itself. Its firewall must let UDP {port} in."),
            };
            let invite = Invite { address: SocketAddr::new(*ip, port).to_string(), ..invite.clone() };
            let password = if invite.password.is_empty() { "" } else { ", with the same password" };
            let missing =
                if hidden { "The password is not in it, since it was set in the app. Tell them.\n\n" } else { "" };
            format!(
                "{how}\n\nInvite link. Send it only to people who may join, it lets them in:\n\n{invite}\n\n{missing}\
                 They paste it into Manpack as the server address. On this PC, connect to 127.0.0.1:{port}{password}.\n"
            )
        }
        Reach::BehindAnother(ip) => format!(
            "The router let UDP {port} in, but it has no internet address of its own, only {ip}: another router or the \
             internet provider stands in between. Players on the internet cannot join until that one passes UDP {port} \
             on, too. Ask the provider for a public address, use a VPN, or rent a server."
        ),
        Reach::Failed(reason) => format!(
            "Could not open UDP {port} for players on the internet: {reason}. Pass the port on to this PC in the \
             router's settings, or ignore this if everybody joins from this network or a VPN."
        ),
    }
}

/// Also when the window is closed, the user logs off, or a service manager asks for it. Otherwise the port would stay
/// open and players would not be told.
#[cfg(windows)]
async fn until_stopped() -> std::io::Result<()> {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_logoff, ctrl_shutdown};
    let (mut c, mut pause, mut close) = (ctrl_c()?, ctrl_break()?, ctrl_close()?);
    let (mut logoff, mut shutdown) = (ctrl_logoff()?, ctrl_shutdown()?);
    tokio::select! {
        _ = c.recv() => {}
        _ = pause.recv() => {}
        _ = close.recv() => {}
        _ = logoff.recv() => {}
        _ = shutdown.recv() => {}
    }
    Ok(())
}

#[cfg(unix)]
async fn until_stopped() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let (mut terminate, mut hang_up) = (signal(SignalKind::terminate())?, signal(SignalKind::hangup())?);
    tokio::select! {
        result = tokio::signal::ctrl_c() => result?,
        _ = terminate.recv() => {}
        _ = hang_up.recv() => {}
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a test may fail loudly")]
mod tests {
    use super::*;
    use common::{HONEST, login_as, start};
    use manpack_proto::{ClientMessage, Identity, NewPassword, PasswordKey, random_key};

    /// The server shows the link again when its internet address changes, and somebody may have changed the password
    /// in the app since.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_invite_link_never_holds_an_old_password() {
        let identity = Identity::generate();
        let server = start(|c| (c.password, c.admins) = ("old".into(), vec![identity.uid()]));
        let report = reporter(&server);
        let said = || report(&Reach::Opened([203, 0, 113, 5].into()));
        let without = "The password is not in it";
        assert!(said().contains("password=old") && !said().contains(without), "{}", said());

        let password = server.password()().0;
        let mut admin = login_as(&identity, &server, HONEST, "Admin", &password).await.unwrap().unwrap();
        let key = PasswordKey::new(&random_key(), server.fingerprint()).unwrap().unwrap();
        for (password, tells) in [(NewPassword::Set(key), true), (NewPassword::Remove, false)] {
            admin.send(ClientMessage::EditServer { info: admin.server.clone(), password }).await;
            admin.all().await;
            assert!(!said().contains("password=") && said().contains(without) == tells, "{}", said());
        }
    }
}
