# Manpack

Self-hosted voice chat with an open plugin API, made for radio mods in games such as Arma 3.

**Status: early development.** Windows 10 and 11, Linux and the Steam Deck; macOS is being tried out. The protocol and the plugin API may still change. No radio mod
supports Manpack in a release yet.

## Run a server

| Where | How |
|---|---|
| Windows, now and then | start `manpack-server` in the folder where its files should be |
| Windows, always | `manpack-server install`, as administrator. It then starts with the PC; `uninstall` ends that |
| Debian, Ubuntu | install the `.deb`; it starts by itself. Log: `sudo journalctl -u manpack-server` |
| Docker | `docker compose -f packaging/compose.yaml up -d`, or see `packaging/Dockerfile` |

The server writes `manpack-server.toml` with all settings explained, and its certificate. It asks your router (UPnP) to
open UDP port 24800 while it runs and then shows an invite link; without such a router, or in a container, open the port
yourself. `open_port = false` switches that off. Keep `server-key.der` secret, and keep both `.der` files when you move
the server: they are how players recognise it.

**Become an admin:** as long as there is none, the server shows an admin key when it starts. Join with the app, open the
server menu, choose "Use admin key". From then on everything can be done in the app, without a restart:

- **Roles** with their own rights and icons. Admin, Officer and Member are there at the start. Nobody can change
  people or roles at their own level or above.
- **Channels** inside channels, with a topic, password, limit and sound quality; hidden from lower roles, for listening
  only, push-to-talk only, or for people who are away. The server tells nobody about a channel that is hidden from
  them, nor about the people in it.
- **People:** move one or a whole channel (or drag them), mute for everyone, kick, ban with a reason and an end. Bans
  cover the identity, and the address unless somebody else is connected from it.
- A welcome message, the password, and how soon somebody counts as away.

Changes go into `manpack-server.toml`. If you edit that file while the server runs, it does not overwrite your version,
and the changes from the app are lost at the next start.

**Your own domain:** with the DNS record `_manpack._udp.example.com. SRV 0 0 24800 voice.example.com.` people only need to
enter `example.com`, and the port can be any.

## Run the app

| Where | How | Radio mods |
|---|---|---|
| Windows, 64-bit | the installer | yes |
| Linux, Steam Deck, with Arma 3 | Manpack for Windows next to the game in Proton, [see below](#next-to-arma-3-on-linux) | yes |
| Linux, only to talk | the AppImage, on X11 or with XWayland | no |
| macOS, only to talk | build it; there is no package yet | no: Arma 3 for the Mac cannot load them |

Run the installer, which needs no administrator rights, or build it. The first start helps to set up the microphone and
the talk key. Then enter a name and paste an invite link or the server's address. In the installed version, a click on
a `manpack://` link does the same and always asks before it joins. The link holds the address, the password and the
server's fingerprint, so send it only to people who may join.

- **Keys** for talking, muting, sound off and the way of talking, also as combinations and on joysticks and throttles.
- **Whisper:** more talk keys, for chosen people, roles or channels anywhere on the server, and one that answers whoever
  whispered last. Encrypted end to end like everything else, and in a game not touched by its mod.
- **For yourself:** everybody's volume, muting somebody only for you, sounds when people come and go, profiles for
  headset and speakers.
- **A small window** that stays in front and shows who talks (Settings, About). It is an ordinary window and does not
  touch the game, so it needs the game in borderless or window mode.

`manpack --connect host:port` joins at once, and `manpack --profile folder` keeps a separate user with its own settings.

The installed version looks for updates at every start and every six hours, downloads them and offers to
restart; you can switch that off under Settings, About. It takes only updates signed with the developers' key. The programs themselves have no Windows
code signature yet, so SmartScreen warns about the installer.

A mod may put its plugin into `%APPDATA%\Manpack\plugins`, or `~/.config/Manpack/plugins` on Linux. Manpack asks before it runs a new one, and loads it again
when the mod replaces the file.

### Next to Arma 3 on Linux

Arma 3 is a Windows program there, and so are its radio mods. They can reach only a voice app in the same Proton
"prefix". The script `manpack-arma` puts Manpack there. Start the game once with Proton, close it, and then:

    chmod +x manpack-arma
    ./manpack-arma install Manpack-win-Setup.exe

From then on it is in the menu as "Manpack for Arma 3", and opens clicked invites. Start it before or after the game. It
uses the Proton that the game was last started with. `manpack-arma uninstall` removes it, `manpack-arma where` shows
what it found. Steam from Flatpak is not supported yet, and in Proton TRE cannot add the sound of the battlefield to your
transmissions.

### Keys in the Linux app

Manpack learns about keys from the X server. So the talk key works while the game or Manpack has the focus, also under
Wayland, but not while another window that uses Wayland directly has it. Joysticks always work.

## Bots

`manpack-headless <server> <folder>` is the real client without a window or sound devices. It takes commands such as
`join`, `play`, `record`, `whisper` and `people` on its standard input, so a bot can be written in any language; start
it without arguments for the list. It works on Linux, too.

## Build it

Needs Rust, a C compiler and CMake: on Windows the Visual Studio C++ tools, which bring both, on Debian and Ubuntu
`build-essential cmake pkg-config libasound2-dev`, on macOS the Xcode command line tools and `cmake`.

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
- **Plugins:** libraries (`.dll`, `.so`, `.dylib`) that use one C header, `crates/manpack-plugin-api/include/manpack_plugin.h`. They can change the
  microphone, each voice and the final mix, mute players, work the microphone and send each other messages. See
  `examples/tone-plugin`.

| Crate | What it is |
|---|---|
| `manpack` | desktop app |
| `manpack-core` | what every client needs: network, sound processing, plugins |
| `manpack-headless` | client without a window, for bots and tests |
| `manpack-server` | server |
| `manpack-proto` | protocol, identity, encryption |
| `manpack-plugin-api` | plugin header |

## Licence

MPL-2.0. The plugin header and the example plugin are MIT, so a plugin can have any licence.
