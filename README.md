# Manpack

[![Test](https://github.com/ZsombiiHUN/manpack/actions/workflows/test.yml/badge.svg?branch=main)](https://github.com/ZsombiiHUN/manpack/actions/workflows/test.yml)
[![Licence: MPL-2.0](https://img.shields.io/badge/licence-MPL--2.0-blue)](LICENSE)

Self-hosted voice chat with an open plugin API, made for radio mods in games such as Arma 3.

<img src="docs/app.png" width="333" alt="The Manpack window: a server with five channels and three people in the lobby">

- **Your own server**, on Windows, Linux or in a container. It opens the router's port by itself and gives you an invite
  link. No accounts.
- **Encrypted end to end:** the server passes voice on but cannot listen.
- **Made for games:** talk keys on keyboard, mouse and joystick, whispers to people anywhere on the server, a short
  delay, noise suppression and echo cancellation.
- **Open to mods:** one C header lets a plugin change every voice, the microphone and the final sound.
- **Run from the app:** nested channels, roles with rights, bans.

**Status: early development.** The protocol and the plugin API may still change, nobody independent has audited the
encryption, and no radio mod supports Manpack in a release yet. Windows is tried out the most, Linux less, and macOS only
in automatic tests.

## Try it

From the [latest release](https://github.com/ZsombiiHUN/manpack/releases/latest):

| | App | Server |
|---|---|---|
| Windows | `Manpack-win-Setup.exe` | `manpack-server-<version>-windows.zip` |
| Linux | the `.AppImage` | the `.deb` for Debian and Ubuntu, or a [container](docs/server.md) |

There is no package for macOS yet, so [build it](#build-it) there. Windows warns about the installer, because it has no
code signature yet.

1. Start `manpack-server` in an empty folder. It shows an invite link and an admin key.
2. Start Manpack and paste the link.
3. Send the link to somebody. It contains the password, so only to people who may join.

More: [running a server](docs/server.md) and [using the app](docs/app.md), also next to Arma 3 on Linux.

## Build it

Needs the current stable Rust, a C compiler and CMake:

| System | Install |
|---|---|
| Windows | Visual Studio's C++ tools, which bring both |
| Debian, Ubuntu | `build-essential cmake pkg-config libasound2-dev` |
| macOS | the Xcode command line tools and `cmake` |

    cargo build --release

[CONTRIBUTING.md](CONTRIBUTING.md) has the tests and the tools for trying things out alone.

## Write a plugin

Plugins are libraries (`.dll`, `.so`, `.dylib`) that use one C header,
[`manpack_plugin.h`](crates/manpack-plugin-api/include/manpack_plugin.h), which also is the documentation. They can
change the microphone, each voice and the final mix, mute players, work the microphone and send each other messages.
[`examples/tone-plugin`](examples/tone-plugin/tone_plugin.c) is a small one to start from.

For **bots**, `manpack-headless <server> <folder>` is the real client without a window or sound devices. It takes
commands such as `join`, `play`, `record`, `whisper` and `people` on its standard input, so a bot can be written in any
language; start it without arguments for the list.

## How it works

- **Encryption:** every talker has their own key (SFrame, RFC 9605) and gives it to each listener with HPKE (RFC 9180),
  signed with their identity. The keys move on when somebody joins and are replaced a few seconds after somebody leaves.
  The server still sees who is in which channel and who talks when, and it can read plugin messages.
  [SECURITY.md](SECURITY.md) lists the standards in use and what is and is not protected.
- **Network:** one QUIC connection (TLS 1.3 with post-quantum key exchange) per player. Voice uses datagrams,
  everything else a reliable stream. Each voice packet repeats the frame before it; the server drops that copy for
  listeners who lose no packets.
- **Identity:** a key pair on the player's PC. Clients remember each server's certificate and warn when it changes.
- **Audio:** Opus in 10 ms frames, an adaptive jitter buffer, echo cancellation (WebRTC's AEC3), noise suppression,
  automatic gain and voice activation by speech detection.

| Crate | What it is |
|---|---|
| `manpack` | desktop app |
| `manpack-core` | what every client needs: network, sound processing, plugins |
| `manpack-headless` | client without a window, for bots and tests |
| `manpack-server` | server |
| `manpack-proto` | protocol, identity, encryption |
| `manpack-plugin-api` | plugin header |

## Privacy

No accounts, no statistics, no crash reports. The app connects to the servers you join and to GitHub for updates, which you
can switch off. [SECURITY.md](SECURITY.md#what-leaves-your-pc) has the details.

## Licence

[MPL-2.0](LICENSE). The plugin header and the example plugin are MIT, so a plugin can have any licence.

Manpack is not affiliated with Bohemia Interactive. Arma 3 is a trademark of Bohemia Interactive.
