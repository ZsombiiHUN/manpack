# Using the app

| Where | How | Radio mods |
|---|---|---|
| Windows 10 and 11, 64-bit | the installer, which needs no administrator rights | yes |
| Linux, Steam Deck, with Arma 3 | Manpack for Windows next to the game in Proton, [see below](#next-to-arma-3-on-linux) | yes |
| Linux, only to talk | the AppImage, on X11 or with XWayland | no |
| macOS, only to talk | build it; there is no package yet | no: Arma 3 for the Mac cannot load them |

The first start helps to set up the microphone and the talk key. Then enter a name and paste an invite link or the
server's address. In the installed version, a click on a `manpack://` link does the same and always asks before it
joins. The link holds the address, the password and the server's fingerprint, so send it only to people who may join.

- **Keys** for talking, muting, sound off and the way of talking, also as combinations and on joysticks and throttles.
- **Whisper:** more talk keys, for chosen people, roles or channels anywhere on the server, and one that answers whoever
  whispered last. Encrypted end to end like everything else, and in a game not touched by its mod.
- **For yourself:** everybody's volume, muting somebody only for you, sounds when people come and go, profiles for
  headset and speakers.
- **A small window** that stays in front and shows who talks (Settings, About). It is an ordinary window and does not
  touch the game, so it needs the game in borderless or window mode.

`manpack --connect host:port` joins at once, and `manpack --profile folder` keeps a separate user with its own settings.

## Updates

The installed version looks for updates at every start and every six hours, downloads them and offers to restart; you can
switch that off under Settings, About. It takes only updates signed with the developers' key. The programs themselves
have no Windows code signature yet, so SmartScreen warns about the installer.

## Plugins

A mod may put its plugin into `%APPDATA%\Manpack\plugins`, or `~/.config/Manpack/plugins` on Linux. Manpack asks before
it runs a new one, and loads it again when the mod replaces the file. Plugins run with all the rights of the app, so
allow only those you trust.

## Next to Arma 3 on Linux

Arma 3 is a Windows program there, and so are its radio mods. They can reach only a voice app in the same Proton
"prefix". The script [`manpack-arma`](../packaging/linux/manpack-arma) puts Manpack there. Start the game once with
Proton, close it, and then:

    chmod +x manpack-arma
    ./manpack-arma install Manpack-win-Setup.exe

From then on it is in the menu as "Manpack for Arma 3", and opens clicked invites. Start it before or after the game. It
uses the Proton that the game was last started with. `manpack-arma uninstall` removes it, `manpack-arma where` shows
what it found.

This has not been tried with the real game on a real Linux PC yet, so reports are welcome. Steam from Flatpak is not
supported, and plugins cannot record the game's own sound in Proton.

## Keys in the Linux app

Manpack learns about keys from the X server. So the talk key works while the game or Manpack has the focus, also under
Wayland, but not while another window that uses Wayland directly has it. Joysticks always work.
