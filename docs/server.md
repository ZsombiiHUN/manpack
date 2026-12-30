# Running a server

| Where | How |
|---|---|
| Windows, now and then | start `manpack-server` in the folder where its files should be |
| Windows, always | `manpack-server install`, as administrator. It then starts with the PC; `uninstall` ends that |
| Debian, Ubuntu | install the `.deb`; it starts by itself. Log: `sudo journalctl -u manpack-server` |
| Docker | `docker compose -f packaging/compose.yaml up -d`, or see [`packaging/Dockerfile`](../packaging/Dockerfile) |

The server writes `manpack-server.toml` with all settings explained, and its certificate. It asks your router (UPnP) to
open UDP port 24800 while it runs and then shows an invite link; without such a router, or in a container, open the port
yourself. `open_port = false` switches that off. Keep `server-key.der` secret, and keep both `.der` files when you move
the server: they are how players recognise it.

Update the server when a new version comes out, but not everybody has to do it at the same time: apps and servers from
0.3 on work together, whichever is newer. What is new in a version may need both to have it.

## Become an admin

As long as there is none, the server shows an admin key when it starts. Join with the app, open the server menu, choose
"Use admin key". From then on everything can be done in the app, without a restart:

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

## Your own domain

With the DNS record `_manpack._udp.example.com. SRV 0 0 24800 voice.example.com.` people only need to enter
`example.com`, and the port can be any.
