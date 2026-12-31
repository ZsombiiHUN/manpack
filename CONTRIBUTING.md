# Contributing

Bug reports, ideas and pull requests are welcome. Please keep to the [Code of Conduct](.github/CODE_OF_CONDUCT.md).
Report security holes [privately](https://github.com/ZsombiiHUN/manpack/security/advisories/new), not as an issue.

## Reporting a bug

[Open an issue](https://github.com/ZsombiiHUN/manpack/issues/new/choose) and fill in the form. The app's log is under
Settings, About, "Copy the log". Look through it first: it can contain names and addresses. Never post an invite link, a
`.der` or a `.key` file.

## Pull requests

1. For anything bigger than a small fix, open an issue first, so we agree on the way before you spend time on it.
2. Branch off `main`, for example `fix/jitter-after-gap`.
3. Add a test that fails without your change, where that is possible.
4. Say what you tested and what you did not, above all with real microphones, real games and on which system.

Every pull request must pass the checks on GitHub. Locally these are:

    cargo fmt --all --check
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo test --workspace --locked
    cargo deny check

The tests need no microphone and open no window. Some measure milliseconds and fail while the PC is busy; run those
alone before you believe them:

    cargo test --test end_to_end -- --test-threads 1 loss_and_jitter delay_through channel_rules priority_speaker

Some tests try random messages for four seconds, other ones in each run. When one of them fails, it prints a line like
`MANPACK_SEED=123`; set that variable to repeat the run. Then add a test for just that case, so that it stays fixed.

For changes to what reads foreign bytes, let the fuzzers run for a while, too. They need Linux and the unstable compiler:

    rustup toolchain install nightly && cargo install cargo-fuzz
    cargo +nightly fuzz run --sanitizer none samples
    cargo +nightly fuzz run --sanitizer none --jobs 4 server -- -max_len=4096

## Things to know

- **What strangers send** is read in `manpack-proto` and `manpack-server`. Nothing there may panic, use unlimited memory
  or trust a client. New messages belong in `tests/hostile_bytes.rs` and in the
  samples of the two `fuzz.rs`, new rights in `tests/rights.rs`.
- **Standards:** where an RFC exists, Manpack follows it. [SECURITY.md](SECURITY.md) lists them.
- **The protocol** has a version like 5.1, `PROTOCOL` in `manpack-proto`. All programs with the same major version must
  work together, whichever is newer; so what exists never changes, and new things only come at the end:
  - Never change, move or remove a message, a field, or anything inside them, not even to add a field. That goes for
    limits like `MAX_VOICE`, too: a larger one is refused by those who have the old one.
  - Something new is a new message, as the last of its enum. Raise `KINDS` and the minor version, say in
    `ServerMessage::since` which one it came with, and add its line to `tests/wire_format.txt`. Programs from 5.1 on skip
    messages that they do not know; 5.0 hangs up, so the server does not send it any.
  - An app must not send a new message to a server with a lower minor version, and has to work without it.
  - `packaging/compatibility.py` tries a build together with a released version. GitHub does that on every pull request.

  A new major version locks out everybody who has not updated. That needs an issue first.
- **The plugin header** is used by programs we do not build. Adding to it is fine; changing what is there needs an issue.
- **New dependencies** must have a licence that is allowed in `deny.toml`.

## Trying things out alone

They need a 48 kHz, 16-bit mono WAV file with speech.

| Command | What it does |
|---|---|
| `cargo run --example bots -- 127.0.0.1 speech.wav 3` | adds three talking bots to a server |
| `cargo run --example mic_lab -- speech.wav` | scores the microphone processing |
| `cargo run --example echo_lab -- speech.wav` | scores the echo cancellation |

On Windows, `MANPACK_SHOTS=<folder> cargo test -p manpack ui_test` in Git Bash saves a picture of every page of the app.

## Releases

GitHub builds releases, and the maintainer signs them. The key for that never goes to GitHub, so nobody who gets into the
account there can send an update to installed copies.

1. In a pull request, raise the version in `Cargo.toml` and describe it in `CHANGELOG.md`.
2. After the merge, tag that commit on `main`: `git tag v0.3.1`, `git push origin v0.3.1`. GitHub builds everything,
   records publicly where each file came from, and makes a draft release.
3. `.\release.ps1` checks those records, signs the lists of update files and adds the signatures to the draft.
4. Try the draft out and publish it. From then on it cannot be changed; a mistake needs a new version.

`packaging\windows.ps1` and `packaging/linux/appimage.sh` build the same packages on your own PC, unsigned. They need Python
and the .NET SDK.

## Licence

Your contribution is licensed under the [MPL-2.0](LICENSE) like the rest, and under MIT in `crates/manpack-plugin-api`
and `examples/tone-plugin`. New source files start with an `SPDX-License-Identifier` line.
