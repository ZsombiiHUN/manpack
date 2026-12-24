use manpack_server::{Config, Error, Server, load_certificate};
use std::path::PathBuf;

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
    println!("Fingerprint: {}", server.fingerprint());
    println!("Press Ctrl+C to stop.");
    tokio::signal::ctrl_c().await?;
    println!("Stopping");
    server.stop().await;
    Ok(())
}
