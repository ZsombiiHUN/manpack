# Manpack

Self-hosted voice chat with an open plugin API, made for radio mods in games such as Arma 3.

**Status: early development.** Windows 64-bit. The protocol and the plugin API may still change. No radio mod
supports Manpack in a release yet.

## Run it

Server: start `manpack-server`. It writes `manpack-server.toml` (name, port, password, channels) and its certificate
into the current folder. Channels can have channels inside, a topic, a password and a limit; players can add temporary
ones, unless you switch that off. The server asks your router (UPnP) to open UDP port 24800 while it runs and then shows
an invite link; without such a router, open the port yourself. `open_port = false` switches that off. Keep
`server-key.der` secret, and keep both `.der` files when you move the server: they are how players recognise it.

Admins can kick and ban from the app: put their user IDs (Settings, Identity) into `admins`. Bans are kept in
`manpack-bans.toml`. They cover the identity, and the address unless somebody else is connected from it.

Client: run the installer, which needs no administrator rights, or build it. Start `manpack`, enter a name and paste an
invite link or the server's address. The link holds the address, the password and the server's fingerprint, so send it
only to people who may join. `manpack --connect host:port` joins at once, and `manpack --profile folder` keeps a
separate user with its own settings.

The installed version looks for updates at every start and every six hours, downloads them and offers to restart; you can switch that off
under Settings, About. It takes only updates signed with the developers' key. The programs themselves have no Windows
code signature yet, so SmartScreen warns about the installer.

A mod may put its plugin into `%APPDATA%\Manpack\plugins`. Manpack asks before it runs a new one, and loads it again
when the mod replaces the file.

## Build it

Needs Rust, the Visual Studio C++ tools and CMake (it comes with Visual Studio).

    cargo build --release
    cargo test

To try it alone, `cargo run --example bots -- 127.0.0.1 speech.wav 3` adds talking bots to a server, and
`cargo run --example mic_lab -- speech.wav` scores the microphone processing, `echo_lab` the echo cancellation. They need a 48 kHz, 16-bit mono file.

`release.ps1` builds the installer, the update files and the server; it needs the .NET SDK.

## How it works

- **Encryption:** voice is encrypted end to end, from one player to the others in the channel, so the server cannot
  listen. Every talker has their own key (SFrame, RFC 9605) and gives it to each listener with HPKE (RFC 9180), signed
  with their identity. The keys move on when somebody joins and are replaced a few seconds after somebody leaves. The
  server still sees who is in which channel and who talks when, and it can read plugin messages. Nobody independent has
  audited it yet. [SECURITY.md](SECURITY.md) lists the standards in use and what is and is not protected.
- **Network:** one QUIC connection (TLS 1.3 with post-quantum key exchange) per player. Voice uses datagrams,
  everything else a reliable stream. Each voice packet repeats the frame before it; the server drops that copy for
  listeners who lose no packets.
- **Identity:** a key pair on the player's PC, no accounts. Clients remember each server's certificate and warn when
  it changes.
- **Audio:** Opus in 10 ms frames, an adaptive jitter buffer, echo cancellation (WebRTC's AEC3), noise suppression, automatic gain and voice activation
  by speech detection.
- **Plugins:** DLLs that use one C header, `crates/manpack-plugin-api/include/manpack_plugin.h`. They can change the
  microphone, each voice and the final mix, mute players, work the microphone and send each other messages. See
  `examples/tone-plugin`.

| Crate | What it is |
|---|---|
| `manpack` | desktop app |
| `manpack-core` | client without the window |
| `manpack-server` | server |
| `manpack-proto` | protocol, identity, encryption |
| `manpack-plugin-api` | plugin header |

## Licence

MPL-2.0. The plugin header and the example plugin are MIT, so a plugin can have any licence.
