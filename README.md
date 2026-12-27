<div align="center">

<img src="crates/manpack/assets/icon.svg" width="112" alt="">

# Manpack

Self-hosted, end-to-end encrypted voice chat for games,<br>with an open plugin API for radio mods.

[![Release](https://img.shields.io/github/v/release/ZsombiiHUN/manpack?color=8FC74A)](https://github.com/ZsombiiHUN/manpack/releases/latest)
[![Test](https://github.com/ZsombiiHUN/manpack/actions/workflows/test.yml/badge.svg?branch=main)](https://github.com/ZsombiiHUN/manpack/actions/workflows/test.yml)
[![Licence: MPL-2.0](https://img.shields.io/badge/licence-MPL--2.0-blue)](LICENSE)

[Download](#download) · [Host a server](docs/server.md) · [Use the app](docs/app.md) · [Write a plugin](#plugins-and-bots) · [Security](SECURITY.md)

</div>

<img src="docs/screenshots.png" alt="Three Manpack windows: a server with squads in nested channels, the talk and whisper keys, and the rights of a role">

> [!NOTE]
> Manpack is in early development. The protocol and the plugin API may still change, nobody independent has audited the
> encryption, and no radio mod supports Manpack in a release yet.

## Features

- **Your own server.** One program on Windows, Linux or in Docker. Players join with an invite link and need no account.
- **Private.** Voice is encrypted from player to player. The server passes it on but cannot listen.
- **Whispers.** Extra talk keys reach chosen people, roles or channels anywhere on the server.
- **Keys that work in game.** Keyboard, mouse, joystick and throttle, also as combinations.
- **Clear sound.** Opus voice with noise suppression, echo cancellation and automatic gain.
- **Channels and roles.** Channels inside channels, roles with their own rights, and bans, all managed in the app.
- **Open to mods.** A plugin can change every voice, the microphone and the final sound.

## Download

| | App | Server |
|---|---|---|
| **Windows** 10, 11 | [Installer](https://github.com/ZsombiiHUN/manpack/releases/latest/download/Manpack-win-Setup.exe) or [portable](https://github.com/ZsombiiHUN/manpack/releases/latest/download/Manpack-win-Portable.zip) | [`manpack-server-…-windows.zip`](https://github.com/ZsombiiHUN/manpack/releases/latest) |
| **Linux** | [AppImage](https://github.com/ZsombiiHUN/manpack/releases/latest/download/Manpack.AppImage), or [next to Arma 3 in Proton](docs/app.md#next-to-arma-3-on-linux) | [`.deb`](https://github.com/ZsombiiHUN/manpack/releases/latest) or [Docker](docs/server.md) |
| **macOS** | [Build it](#build) | [Build it](#build) |

Windows warns about the installer, because it has no code signature yet: choose "More info", then "Run anyway".
Windows is tested the most, Linux less, and macOS only in automatic tests.

## Quick start

1. Start `manpack-server` in an empty folder. It shows an invite link and an admin key.
2. Start Manpack on the same PC and connect to `127.0.0.1:24800`.
3. Open the server menu, choose "Use admin key" and enter the key. Now you can set up channels, roles and a password.
4. Send the link to your friends, who paste it into Manpack. Send it only to them: it lets people in. If you set a password
   in the app, tell them that, too.

No invite link? Then the server could not open your router's port by itself. [Running a server](docs/server.md) explains
what to do, and how to start the server together with the PC.

## Plugins and bots

A plugin is a library (`.dll`, `.so` or `.dylib`) that uses one C header. It can change the microphone, each voice and the
final mix, mute players, and send messages to the same plugin on other PCs in the channel.

- [`manpack_plugin.h`](crates/manpack-plugin-api/include/manpack_plugin.h) is the whole API, with its documentation
- [`tone_plugin.c`](examples/tone-plugin/tone_plugin.c) is a small example to start from

Bots can be written in any language. `manpack-headless` is the real client without a window or sound devices, and takes
commands such as `join`, `play`, `record` and `whisper` on its standard input. Start it without arguments for the list.

## How it works

- **Encryption.** Every talker has their own key (SFrame, RFC 9605) and hands it to each listener (HPKE, RFC 9180), signed with their identity. Keys change when people join or leave.
- **Network.** One QUIC connection per player: TLS 1.3 with post-quantum key exchange, voice in datagrams.
- **Sound.** Opus in 10 ms frames, an adaptive jitter buffer, WebRTC's echo canceller.
- **Identity.** A key pair on the player's PC. The app remembers each server's certificate and warns when it changes.

The server still sees who is in which channel and who talks when, and it can read plugin messages.
[SECURITY.md](SECURITY.md) says exactly what is protected and what is not.

There are no statistics and no crash reports. The app connects only to the servers you join, and to GitHub for updates,
which you can switch off. [More about what leaves your PC](SECURITY.md#what-leaves-your-pc).

## Build

You need the current stable [Rust](https://rustup.rs), a C compiler and CMake:

| System | Install |
|---|---|
| Windows | Visual Studio's C++ tools, which bring both |
| Debian, Ubuntu | `build-essential cmake pkg-config libasound2-dev` |
| macOS | the Xcode command line tools and `cmake` |

```sh
git clone https://github.com/ZsombiiHUN/manpack.git
cd manpack
cargo build --release
```

## Contributing

Bug reports, ideas and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) explains the tests and the tools for
trying things out alone. Please report security holes [privately](https://github.com/ZsombiiHUN/manpack/security/advisories/new).

## Licence

[MPL-2.0](LICENSE). The plugin header and the example plugin are MIT, so a plugin can have any licence.

Manpack is not affiliated with Bohemia Interactive. Arma 3 is a trademark of Bohemia Interactive.
