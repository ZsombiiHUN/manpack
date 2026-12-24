# Manpack

Self-hosted voice chat with an open plugin API, made for radio mods in games such as Arma 3.

**Status: early development.** Windows 64-bit. The protocol and the plugin API may still change. No radio mod
supports Manpack yet.

## Run it

Server: start `manpack-server`. It writes `manpack-server.toml` (name, port, password, channels) and its
certificate into the current folder. Players need UDP port 24800 open. Keep `server-key.der` secret, and keep both
`.der` files when you move the server: they are how players recognise it.

Client: start `manpack`, enter a name and the server's address. `manpack --connect host:port` joins at once, and
`manpack --profile folder` keeps a separate user with its own settings.

## Build it

Needs Rust, the Visual Studio C++ tools and CMake (it comes with Visual Studio).

    cargo build --release
    cargo test

To try it alone, `cargo run --example bots -- 127.0.0.1 speech.wav 3` adds talking bots to a server, and
`cargo run --example mic_lab -- speech.wav` scores the microphone processing. Both need a 48 kHz, 16-bit mono file.

## How it works

- **Network:** one QUIC connection per player, always encrypted between player and server. The server can hear
  what it relays. Voice uses datagrams, everything else a reliable stream. Each voice packet repeats the frame before
  it; the server drops that copy for listeners who lose no packets.
- **Identity:** a key pair on the player's PC, no accounts. Clients remember each server's certificate and warn when
  it changes.
- **Audio:** Opus in 10 ms frames, an adaptive jitter buffer, noise suppression, automatic gain and voice activation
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
