# Changelog

The text of each version is also the text of its release on GitHub.

## 0.4.1

An update with fixes, found in a review of the whole code. **Please update both the app and the server.** The installed app for Windows and the AppImage update themselves.

Fixes for the app:

- After somebody left a channel and several others came in, a talker could become silent for a listener until the next change of the voice key.
- Left and right no longer change places after the sound card had to wait for sound.
- After a lost connection, the app finds the way back to its channel also when the server numbers its channels anew, when the channel is inside another one, when it has a password, and when it got another name in the meantime.
- The server's settings show what was saved. Until now the page went back to the old values, and the next "Save" undid the one before.
- Removing a whisper while choosing its key no longer switches off the talk keys until the settings are closed.
- The list of recent servers no longer shows the same server twice when its address was typed with other capitals.
- What a plugin reports as a warning or an error is shown to the user, as the plugin API promises.
- A ninth plugin that publishes data, or a plugin that names thousands of people at once, no longer ends the connection.
- A plugin can no longer spoil all sound with an extremely loud one.
- The headless client prints its whole log, not only the first 500 lines.

Fixes for the server:

- When a change to a channel is refused, its password stays as it was, too.
- **The server no longer starts with some mistakes in its settings file:** `max_clients = 0`, a password that is too long for the app, or a damaged `password_key`. It says which one it is. Until now it started, but nobody could get into that server or channel.
- With 5000 people in the list, those who are in it can still get another role, and an admin key is not used up in vain.
- A channel that is moved out of a hidden one no longer loses its place in the app of those inside for a moment.
- An invite link that the server shows after its internet address changed no longer holds an old password.
- The server goes on when whatever reads its output has gone.
- A few more invisible characters are not allowed in names.

0.4.1 works together with 0.4.0 and 0.3, so not everybody has to update at the same time.

**This is early development.** The protocol and the plugin API may still change, nobody independent has audited the encryption, and no radio mod supports Manpack in a release yet.

### Downloads

| For | File |
|---|---|
| Windows 10 and 11, app | `Manpack-win-Setup.exe` |
| Windows, app without installing | `Manpack-win-Portable.zip` |
| Windows, server | `manpack-server-0.4.1-windows.zip` |
| Linux, app, only to talk | the `.AppImage` |
| Linux, next to Arma 3 in Proton | `manpack-arma` together with `Manpack-win-Setup.exe` |
| Debian and Ubuntu, server | the `.deb`, `amd64` or `arm64` |

The `.nupkg`, `.json` and `.sig` files are for the automatic updates. You do not need them.

Windows warns about the installer, because it has no code signature yet: choose "More info", then "Run anyway".

Every file was built by GitHub from the public source. With the [GitHub CLI](https://cli.github.com) you can check that:

    gh attestation verify <file> --repo ZsombiiHUN/manpack

### Known limits

- Not yet tried with the real Arma 3 on a real Linux PC or Steam Deck.
- There is no package for macOS; it has only been tried in automatic tests.

Found a problem? [Open an issue](https://github.com/ZsombiiHUN/manpack/issues/new/choose). Report security holes [privately](https://github.com/ZsombiiHUN/manpack/security/advisories/new).

## 0.4.0

From this version on, not everybody has to update at the same time. **Please still update both the app and the server.** The installed app for Windows and the AppImage update themselves.

- Apps and servers of different versions work together from now on, whichever is newer, and also with 0.3. Until now, the next change to what they say to each other would have made everybody update at the same time.
- When an app and a server really do not fit together, the message says which of the two has to be updated.
- The right to move people no longer lets somebody into a channel with a password without knowing it. Moving others there still works, and the right to join every channel is still there for those who should have it.

**This is early development.** The protocol and the plugin API may still change, nobody independent has audited the encryption, and no radio mod supports Manpack in a release yet.

### Downloads

| For | File |
|---|---|
| Windows 10 and 11, app | `Manpack-win-Setup.exe` |
| Windows, app without installing | `Manpack-win-Portable.zip` |
| Windows, server | `manpack-server-0.4.0-windows.zip` |
| Linux, app, only to talk | the `.AppImage` |
| Linux, next to Arma 3 in Proton | `manpack-arma` together with `Manpack-win-Setup.exe` |
| Debian and Ubuntu, server | the `.deb`, `amd64` or `arm64` |

The `.nupkg`, `.json` and `.sig` files are for the automatic updates. You do not need them.

Windows warns about the installer, because it has no code signature yet: choose "More info", then "Run anyway".

Every file was built by GitHub from the public source. With the [GitHub CLI](https://cli.github.com) you can check that:

    gh attestation verify <file> --repo ZsombiiHUN/manpack

### Known limits

- Not yet tried with the real Arma 3 on a real Linux PC or Steam Deck.
- There is no package for macOS; it has only been tried in automatic tests.

Found a problem? [Open an issue](https://github.com/ZsombiiHUN/manpack/issues/new/choose). Report security holes [privately](https://github.com/ZsombiiHUN/manpack/security/advisories/new).

## 0.3.2

A small update with fixes. **Please update both the app and the server.** The installed app for Windows and the AppImage update themselves.

- A dishonest server can no longer replay old speech as if it were live.
- The server no longer passes on a voice key that somebody sent to themselves, which made their app warn of a false key.
- A server's welcome text no longer ends in an empty line.
- The server and the headless client for Windows say what they are in their file properties.
- Strange and damaged messages are now tried out on the app and the server every night, and the Windows installer is tested, too.
- Newer libraries for screen readers on Linux, which repair two known holes.

0.3.1 and 0.3.2 understand each other, so not everybody has to update at the same time.

**This is early development.** The protocol and the plugin API may still change, nobody independent has audited the encryption, and no radio mod supports Manpack in a release yet.

### Downloads

| For | File |
|---|---|
| Windows 10 and 11, app | `Manpack-win-Setup.exe` |
| Windows, app without installing | `Manpack-win-Portable.zip` |
| Windows, server | `manpack-server-0.3.2-windows.zip` |
| Linux, app, only to talk | the `.AppImage` |
| Linux, next to Arma 3 in Proton | `manpack-arma` together with `Manpack-win-Setup.exe` |
| Debian and Ubuntu, server | the `.deb`, `amd64` or `arm64` |

The `.nupkg`, `.json` and `.sig` files are for the automatic updates. You do not need them.

Windows warns about the installer, because it has no code signature yet: choose "More info", then "Run anyway".

Every file was built by GitHub from the public source. With the [GitHub CLI](https://cli.github.com) you can check that:

    gh attestation verify <file> --repo ZsombiiHUN/manpack

### Known limits

- Not yet tried with the real Arma 3 on a real Linux PC or Steam Deck.
- There is no package for macOS; it has only been tried in automatic tests.

Found a problem? [Open an issue](https://github.com/ZsombiiHUN/manpack/issues/new/choose). Report security holes [privately](https://github.com/ZsombiiHUN/manpack/security/advisories/new).

## 0.3.1

The first public release of Manpack: self-hosted, end-to-end encrypted voice chat with an open plugin API, made for radio mods in games such as Arma 3.

**This is early development.** The protocol and the plugin API may still change, nobody independent has audited the encryption, and no radio mod supports Manpack in a release yet.

### Downloads

| For | File |
|---|---|
| Windows 10 and 11, app | `Manpack-win-Setup.exe` |
| Windows, app without installing | `Manpack-win-Portable.zip` |
| Windows, server | `manpack-server-0.3.1-windows.zip` |
| Linux, app, only to talk | the `.AppImage` |
| Linux, next to Arma 3 in Proton | `manpack-arma` together with `Manpack-win-Setup.exe` |
| Debian and Ubuntu, server | the `.deb`, `amd64` or `arm64` |

The `.nupkg`, `.json` and `.sig` files are for the automatic updates. You do not need them.

Windows warns about the installer, because it has no code signature yet: choose "More info", then "Run anyway".

Every file was built by GitHub from the public source. With the [GitHub CLI](https://cli.github.com) you can check that:

    gh attestation verify <file> --repo ZsombiiHUN/manpack

### Start

1. Start `manpack-server` in an empty folder. It shows an invite link and an admin key.
2. Start Manpack and paste the link.
3. Send the link to the others. It contains the password, so only to people who may join.

More: [running a server](https://github.com/ZsombiiHUN/manpack/blob/main/docs/server.md) and [using the app](https://github.com/ZsombiiHUN/manpack/blob/main/docs/app.md).

### If you tested 0.3.0

- After a lost connection you go back to the channel you were in.
- Joining no longer hangs now and then until it times out. This needs the new server.
- A short pause in somebody's microphone no longer makes their voice choppy for minutes.
- A server without enough memory for its passwords says so instead of crashing.

0.3.0 and 0.3.1 understand each other, but update the server too.

### Known limits

- Not yet tried with the real Arma 3 on a real Linux PC or Steam Deck.
- There is no package for macOS; it has only been tried in automatic tests.

Found a problem? [Open an issue](https://github.com/ZsombiiHUN/manpack/issues/new/choose). Report security holes [privately](https://github.com/ZsombiiHUN/manpack/security/advisories/new).
