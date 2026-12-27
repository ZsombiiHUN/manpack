# Security

Found a hole? Please report it privately under [Security, Report a vulnerability](https://github.com/ZsombiiHUN/manpack/security/advisories/new)
on GitHub, not as an issue. Say what an attacker needs, and how to see the problem. Only the newest version gets fixes.

## Standards

| What | Standard |
|---|---|
| Transport | QUIC: RFC 9000, 9001, 9002; voice in datagrams: RFC 9221 |
| TLS 1.3 | RFC 9846, which replaced RFC 8446 |
| Key exchange | X25519 with ML-KEM-768, and nothing weaker |
| Login bound to the connection | `tls-exporter`, RFC 9266 |
| Identities and signatures | Ed25519, RFC 8032 |
| Voice encryption | SFrame, RFC 9605, with AES-256-GCM and sender keys (section 5.1) |
| Handing out voice keys | HPKE, RFC 9180 |
| Passwords | Argon2id, RFC 9106 (64 MiB, 3 passes, 4 lanes); HMAC, RFC 2104; typed forms, RFC 8265 |
| Names | Nicknames, RFC 8266, with current Unicode data |
| Voice codec | Opus, RFC 6716 |

RFC 9846 keeps the version number of TLS 1.3 and tightens its rules. Manpack goes by them: no older version, a fresh key
share for every connection, and new keys before a key has been used too often (inside QUIC, RFC 9001 section 6 governs
that). There are no session tickets and no early data. It uses the freedom that section 9.1 gives applications in one
point: it offers only the key exchange above, not P-256, since both ends are always Manpack.

No RFC covers the format of the control messages ([postcard](https://postcard.jamesmunns.com/wire-format)) or the way the
pieces fit together. That is in `crates/manpack-proto/src`.

## Downloads

GitHub builds every release from the public source and records which commit and workflow each file came from
([SLSA](https://slsa.dev) provenance), and which libraries are inside (CycloneDX). With the
[GitHub CLI](https://cli.github.com), check a file like this:

    gh attestation verify <file> --repo ZsombiiHUN/manpack

Automatic updates must also carry a signature made with a key that is not on GitHub.

## What is protected

- **From people on the network:** everything. On the first visit to a server the app has no way to know its certificate,
  and remembers the one it gets, unless you join with an invite link, which contains the right fingerprint.
  Without one, compare the fingerprint that the server prints if that matters.
- **From the server:** what is said, in a channel or whispered. Each whisper has keys of its own, which only the people
  it is for receive. It cannot listen, forge a voice, or play an old recording as if it were live.
- **From people below a role:** the server does not tell them that a hidden channel exists or who is in it, checks every
  right itself, and lets nobody give or change what they do not have.
- **From web pages:** an invite link that is clicked can only fill in a server, and the app asks before it joins.
- **From other players:** the server limits what one player and one internet connection can use up, slows floods down,
  and refuses names that only look like somebody else's.

## What is not

- An invite link contains the password: whoever gets it can join. Change the password to make old links useless.
- While it runs, the server asks the router to open its port to the internet (`open_port`). Give it a password.
- The admin key that a new server shows makes an admin of the first who uses it. It works once.
- The server sees who is in which channel, who talks when and who whispers to whom, and reads plugin messages. It could introduce a stranger
  under a familiar name; compare user IDs.
- Somebody in the channel who works together with the server could imitate a voice there, because all listeners hold the
  talker's key. SFrame has this property by design.
- Letters of different alphabets that look alike, such as Latin and Cyrillic "A", are not told apart.
- An attack from many internet connections at once can still fill or overload a server.
- Plugins run with all the rights of the app. Install only those you trust.
- Nobody independent has audited Manpack.

## What leaves your PC

Manpack has no accounts, no statistics and no crash reports. These are all the connections it makes:

- **The app** connects to the servers you join, and asks your DNS server where they are. The installed version for Windows
  and the AppImage look for updates on GitHub, which then sees your internet address; you can switch that off under
  Settings, About. Plugins may do more; that is up to them.
- **The server** talks to those who join, and asks the router in its own network to open the port. `open_port = false`
  switches that off.

## Tests

`crates/manpack-server/tests/attacks.rs` attacks a real server, and `crates/manpack-proto/tests/hostile_bytes.rs` feeds
everything that reads foreign bytes with millions of damaged messages. `crates/manpack-server/tests/rights.rs`
tries out what each role must not do and see, also with random changes. All run on every change.

`fuzz/` holds fuzzers, which learn from each attempt which input gets further. Five of them run on changes to the code they
test and for longer every night. In the biggest one, six people send a server any messages in any order, and after each of
them it checks that everybody knows exactly what they may know. Another plays a hostile server that attacks the app.

On every change and every week, CodeQL looks for holes in the code and zizmor in the workflows, and cargo-deny looks for
libraries with known ones.
