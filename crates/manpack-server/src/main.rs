use manpack_proto::{Invite, spaced};
use manpack_server::port::{Reach, keep_open};
use manpack_server::{Config, Error, Server, load_certificate};
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::sync::oneshot;

const HELP: &str = "Manpack voice server

Usage: manpack-server [folder]

The folder holds manpack-server.toml and the server's certificate. Both are created on
first start. Default: the current folder.";

#[tokio::main]
async fn main() -> Result<(), Error> {
    let argument = std::env::args().nth(1);
    if matches!(argument.as_deref(), Some("-h" | "--help" | "/?")) {
        println!("{HELP}");
        return Ok(());
    }
    let folder = PathBuf::from(argument.unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&folder)?;
    let config = Config::load(&folder.join("manpack-server.toml"))?;
    let (cert, key) = load_certificate(&folder)?;
    let server = Server::start(&config, cert, key)?;
    println!("Manpack server is listening on UDP {}", server.address());
    println!("Fingerprint: {}", spaced(server.fingerprint()));
    if config.password.is_empty() && config.password_key.is_empty() {
        println!("There is no password, so anyone who finds the server can join.");
    }
    if let Some(key) = server.admin_key() {
        println!(
            "Nobody is an admin yet. To become one, join with the app, open the server menu, choose \"Use admin key\" and \
             enter:\n\n{key}\n"
        );
    }
    println!("Press Ctrl+C to stop.");
    let (stop, stopped) = oneshot::channel();
    let keeper = config.open_port.then(|| {
        let address = server.address();
        let invite = Invite {
            address: String::new(),
            password: config.password.clone(),
            fingerprint: server.fingerprint().to_owned(),
        };
        tokio::spawn(keep_open(address, stopped, move |reach| println!("{}", explain(reach, address, &invite))))
    });
    until_stopped().await?;
    println!("Stopping");
    let _ = stop.send(());
    let close_port = async {
        if let Some(keeper) = keeper {
            let _ = keeper.await;
        }
    };
    tokio::join!(server.stop(), close_port);
    Ok(())
}

fn explain(reach: &Reach, listen: SocketAddr, invite: &Invite) -> String {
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
            format!(
                "{how}\n\nInvite link. Send it only to people who may join, it lets them in:\n\n{invite}\n\n\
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
