<div align="center">

<img src="docs/media/banner.png" alt="Remu — remote desktop that owns its own pixels" width="100%">

Remu gives your machine a nine-digit number. Someone types it, you accept, and they are looking at
your screen and driving your mouse — peer to peer, end-to-end encrypted, through a relay **you**
run.

**No account. No service in the middle. No Electron.**

[![ci](https://github.com/ahmedawachi/remu/actions/workflows/ci.yml/badge.svg)](https://github.com/ahmedawachi/remu/actions/workflows/ci.yml)
[![tests](https://img.shields.io/badge/tests-797%20passing-34c878)](#tests)
[![platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux-2f7bff)](#platform-notes)
[![rust](https://img.shields.io/badge/rust-1.89%2B-2f7bff?logo=rust&logoColor=white)](#requirements)
[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-2f7bff)](#license)
[![status](https://img.shields.io/badge/status-alpha-f4b740)](#status)

</div>

---

<div align="center">

<img src="docs/media/screenshot-home.png" alt="Home: your desk ID, the desk you want to reach, and the desks you use" width="100%">

</div>

---

```bash
remu            # your desk, and the box you type someone else's ID into
remu-relay      # the server that introduces two desks to each other
```

Remu is an open-source **remote desktop** for **macOS, Windows and Linux** — the AnyDesk shape,
rebuilt in Rust so that the path from a captured pixel to a decoded one belongs to the application
instead of to a browser engine.

- **Nine-digit desk IDs** — read one out over the phone, no account, no directory
- **Peer to peer** over WebRTC, with **DTLS-SRTP** on every frame, keystroke and byte
- **A relay you host** — a single static binary that sees SDP and ICE and nothing else
- **Unattended access** that is replay-resistant, not a hash replayed on every connection
- **Streaming file transfer** on its own data channel, so a big file never freezes the cursor
- **Sound** — hear what the other computer plays, in stereo, with your own volume and mute
- **Native input injection**, physical keycodes, so a Linux desk can drive a Windows one
- **One binary, no runtime** — no Node, no Chromium, no 200 MB bundle

## Contents

- [Status](#status)
- [Why](#why)
- [Requirements](#requirements)
- [Install](#install)
- [Updating](#updating)
- [The app](#the-app)
- [The relay](#the-relay)
- [Security model](#security-model)
- [How it's built](#how-its-built)
- [Tests](#tests)
- [Platform notes](#platform-notes)
- [Known limits](#known-limits)
- [Troubleshooting](#troubleshooting)
- [License](#license)

## Status

**Alpha.** A session connects, and the whole path is exercised by an automated
end-to-end test: two engines, a real relay, real signalling, real WebRTC, real screen capture and
real H.264, asserting that a decoded frame comes out the far end.

```text
$ cargo test -p remu-desk --test end_to_end -- --ignored
host=284843641 controller=581297653
decoded a 3024x1964 frame (23756544 bytes)
test two_engines_complete_a_session_and_a_frame_arrives ... ok
```

| | Component | State |
|---|---|---|
| ✅ | **Relay server** | IDs, SDP/ICE forwarding, rate limits that work behind a proxy, connection caps, token auth, TURN credentials, IDs bound to desk keys and kept on disk, `/healthz`. 48 end-to-end tests over real WebSockets. |
| ✅ | **Protocol** | Signalling, control and bulk framing, replay-resistant unattended auth. |
| ✅ | **Screen capture** | ScreenCaptureKit / WGC / PipeWire. |
| ✅ | **H.264 codec** | Encode, decode, BT.601 conversion. |
| ✅ | **Input injection** | Exhaustive keycode map, held-key tracking, permission checks. |
| ✅ | **WebRTC transport** | Peer session, two data channels, streaming file transfer. |
| ✅ | **Desk app** | Every screen; settings and the address book persist, secrets in the OS keychain. |
| ✅ | **Runtime** | Capture → encode → send and receive → decode → present, wired both ways. |
| ✅ | **File transfer** | Both directions: a prompt on the receiving side, progress, cancel, drag and drop, verified by SHA-256 before the file is given its name. |
| ✅ | **Clipboard sync** | Text, pictures, files and folders, both directions, with the keyboard or with either desk's own menus. Each desk enforces its own setting. |
| ✅ | **Sound** | What the shared computer plays is heard on the controller's: Opus on a track of its own, with a buffer that follows the network and the two sound cards' clocks. The shared desk can switch it off at any time; the controller has a mute and a volume, and Remu remembers both. No microphone, on either side. |
| ✅ | **Multi-monitor** | The controller picks which of the host's displays it sees, when the host allows it, and controls any of them, wherever it stands and at whatever scale. They are drawn the way they stand on the host's desktop, one click or Ctrl+Alt+Shift+N apart. A display the host cannot place input on can still be watched, and the toolbar says which it is and why. |
| ✅ | **Shortcuts for the other system** | Command+C on a Mac copies on Windows, Ctrl+C on Windows copies on a Mac, and nothing opens the Start menu by accident. A Keys menu sends what the controller's own system would act on: Alt+Tab, the Windows key, Cmd+Space, Print Screen, locking the screen. It lists the host's shortcuts, and every key is released again. |
| ✅ | **The person there comes first** | Remote input stops as soon as somebody uses the mouse or keyboard of the computer being controlled, lets go of what it was holding, and goes on a second after they stop. The controller's toolbar says so. Their setting, on by default. |
| ✅ | **View only** | One click stops the keyboard, mouse and clipboard going out and releases what is held. |
| ✅ | **View sizes** | Fitted, actual size with panning, or full screen with nothing on it but the picture. The toolbar slides down from the top edge. |
| ✅ | **Notifications** | A message, a file, a request to connect, or a session that begins or ends by itself: over the picture while Remu is in front, and through the system, or a small window of Remu's own, while it is not. |
| ✅ | **Names** | A desk goes by the computer's name or one its user picks, on both screens. A name saved for a desk wins, and the ID stands beside a name wherever somebody decides who gets in. |
| ✅ | **Reconnecting** | A lost session says why and offers a way back; an unattended desk is called again by itself for a few minutes. A session someone ended is left alone. |
| ✅ | **Starting with the computer** | A per-user setting: LaunchAgent, `Run` key or XDG autostart. |
| ✅ | **Installing and updating** | A Windows installer that upgrades in place and runs silently for administrators. On Windows and macOS Remu fetches, checks and installs a new version on one click; every release notice is signed. |
| 🚧 | **Session recording** | Protocol support exists; the UI does not drive it yet. |

What this alpha label means in practice: the happy path works and is tested, but it has been run on
one developer's machines, not across the messy variety of real networks. Expect to need a TURN
server sooner than you would with a mature product, and please open issues.

## Why

A remote-desktop client built on a web runtime hands capture, video encoding and congestion control
to the browser engine, and cannot reach any of them. You get the encoder Chromium picked, at the
bitrate Chromium chose, fed by a capture path you cannot profile. That is why those apps burn CPU
and why remote text looks soft.

Remu exists to own that path end to end:

```
capture → colour convert → encode → send → receive → decode → present
```

One process, one language, no serialization boundary anywhere in it. Every other decision in the
project — the crate split, egui instead of a webview, two data channels instead of one — follows
from keeping that sequence intact. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) has the reasoning.

## Requirements

- [Rust](https://rustup.rs) **1.89+** (`rustup` installs everything else)
- A GPU or software adapter for `wgpu` — anything from the last decade
- **Linux only:** PipeWire and D-Bus headers, `clang` for the bindings generated from them, and the
  X11 and xkbcommon headers

```bash
# Debian / Ubuntu
sudo apt install pkg-config clang libclang-dev libpipewire-0.3-dev libspa-0.2-dev libdbus-1-dev \
  libxkbcommon-dev libxcb1-dev libxrandr-dev libxi-dev libxtst-dev
```

## Install

Ready-to-run downloads are at **[remu.guardyn.dev](https://remu.guardyn.dev)**, and each tagged
version publishes them on the GitHub Releases page too, with first-run notes for each platform.

| | Download | |
|---|---|---|
| **macOS** | `Remu-<version>-macos-universal.dmg` | Drag Remu into Applications |
| **Windows** | `Remu-Setup-<version>.exe` | For everyone on the computer, or only for you without an administrator |
| **Windows, nothing installed** | `remu-<version>-windows-x86_64.zip` | The same program in a folder you keep. Tells you about new versions, does not install them |
| **Linux** | `Remu-<version>-x86_64.AppImage` | Make it executable and run it |

<details>
<summary><strong>Windows installer: what it does, and installing on many computers</strong></summary>

It puts Remu in the Start menu, allows it through the Windows Firewall (UDP to `remu.exe`, only when
installing for everyone), and offers to start it when you sign in, which is the same switch as in
Remu's settings. A newer installer run over an older version asks the running Remu to quit, replaces
it and opens it again. Your desk ID, saved desks and settings are not in the program's folder: they
stay through upgrades, and someone moving from the zip to the installer keeps theirs. Uninstalling
asks before it removes them.

For administrators, everything runs without a question:

```powershell
Remu-Setup-0.4.0.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /ALLUSERS
```

| Flag | |
|---|---|
| `/VERYSILENT`, `/SILENT` | Without a window, or with only a progress bar |
| `/SUPPRESSMSGBOXES` | No error windows either; read the exit code |
| `/ALLUSERS`, `/CURRENTUSER` | Into Program Files, or into this user's own folder without an administrator. An upgrade stays where it was |
| `/MERGETASKS="desktopicon,!startup"` | A desktop shortcut, and no starting at sign-in. Only read on the first install: later both are the user's choice |
| `/DIR="D:\Remu"` | Somewhere else |
| `/LOG="C:\remu.log"` | What it did, step by step |
| `/FORCEDOWNGRADE` | Put an older version over a newer one, which is refused otherwise |

Exit code 0 is success, 1 means a newer version is already there or it could not start, 2 and 5
cancelled, 7 that it could not go on. To remove Remu, run `unins000.exe /VERYSILENT` in its folder;
`/REMOVESETTINGS` takes this user's settings, saved desks and ID as well.

Starting at sign-in is kept per user, so it is set for the account that runs the installer. Run as
SYSTEM, by a deployment tool, the installer closes a running Remu to upgrade it but cannot open it
again on somebody else's screen: it is back at the next sign-in, or when they open it.

`remu.exe` itself takes `--version`, `--quit`, `--start-at-sign-in on` or `off`, and
`--remove-settings`, which is what the installer uses.

</details>

To build from source instead:

```bash
git clone https://github.com/ahmedawachi/remu
cd remu
cargo build --release
```

Two binaries land in `target/release`:

| Binary | What it is |
|---|---|
| `remu` | The desk app you run on both machines |
| `remu-relay` | The server that introduces them |

## Updating

Remu asks `remu.guardyn.dev` once a day whether there is a newer version, and shows it on Home with
what is new. The request is a plain download of one small file, the same for everyone: no version, no
ID, nothing about the computer. **Settings → General → Updates** turns it off.

**Update now** downloads the new version, checks it, puts it in the place of the old one and opens
it again. It never does so by itself, and never while somebody is connected.

- **On Windows** it runs the installer over the installed copy. Installed for everyone, Windows asks
  for an administrator each time.
- **On a Mac** it replaces `Remu.app` in one step, keeps the old one until the new one is running,
  and puts it back if the new one does not start. It needs Remu in Applications and an account that may
  change that folder.
- **The zip, the AppImage and a build of your own** only say that there is a new version.

What may be installed is decided by a signature: the notice is signed with a key that is on no server,
and names the size and SHA-256 of each file. A notice older than one already seen is refused, and so
is a version older than the one running. [docs/UPDATES.md](docs/UPDATES.md) has the format, how a
release is signed, and how a fork uses its own key or none.

> **macOS and permissions.** macOS remembers Screen Recording and Accessibility together with a
> program's signature. A build signed **ad hoc**, which is what GitHub's builds and your own are, is
> a new program to macOS after **every** update: both permissions are lost, macOS asks for the keychain
> password again, and nobody can see or control that Mac until someone sitting at it has allowed them
> once more. Only a build signed with the same certificate every time keeps them, and a self-signed one is
> enough. Remu says which kind it is before you update.

## The app

```bash
./target/release/remu
```

<div align="center">
<img src="docs/media/screenshot-session.png" alt="A session: the other desk's screen, with the toolbar hanging from the top edge" width="100%">
</div>

A fresh install connects through Remu's public relay, `wss://remu.guardyn.dev`, with nothing to
set up; to use your own, enter its address under **Settings → Network**. Your desk ID is the
big number on Home, with a button to copy it. It belongs to a key kept in your system's secret store, so it stays the same
across restarts and no other desk can take it. On your own relay, give it a `--data-dir` so that holds
when the relay restarts too.
Type the other machine's ID under **Connect to a desk** and press Connect; a prompt appears on the far
side unless they have set an unattended password and you supplied it.

**Running two copies on one machine** — each needs its own config, or they share an identity:

```bash
REMU_CONFIG_DIR=/tmp/remu-a ./target/release/remu &
REMU_CONFIG_DIR=/tmp/remu-b ./target/release/remu
```

Without one of its own, a second copy only brings the first one's window forward and exits.

<table>
<tr>
<td width="50%"><img src="docs/media/screenshot-incoming.png" alt="An incoming request: who is asking, and what accepting lets them do"></td>
<td width="50%"><img src="docs/media/screenshot-home_light.png" alt="Home in the light theme"></td>
</tr>
<tr>
<td align="center"><em>Nobody gets in without this, unless you said otherwise</em></td>
<td align="center"><em>Light theme, from the same tokens</em></td>
</tr>
</table>

**Sound.** The controller hears what the shared computer plays, a little over a tenth of a second
behind. The prompt says so before anyone accepts, the screen of the desk being controlled says so for
as long as it lasts, and a switch there stops it at once; **Settings → Who can connect → Share this
computer's sound** is the same switch for every session. The controller's **Sound** button mutes it or turns it
down, there only. It never uses a microphone, so Bluetooth headphones stay in their good quality, and a
Mac asks for nothing beyond the Screen Recording permission that sharing the screen needs anyway.

Set `REMU_LOG=debug` for verbose logging.

## The relay

```bash
./target/release/remu-relay --port 8765
```

```
remu-relay listening   addr=0.0.0.0:8765 token_required=false
  local:   ws://localhost:8765
  health:  http://localhost:8765/healthz
  LAN:     ws://192.168.1.24:8765   <- share this with peers on this network
```

On a LAN that is all you need. **On the public internet, two things are not optional:**

```bash
REMU_RELAY_TOKEN=$(openssl rand -hex 32) ./remu-relay --port 8765
```

A relay reachable from the internet without a token is an open directory of reachable desks — it
will hand an ID to anyone who asks. Give every desk the same token under **Settings → Connection**.

The desk app speaks `wss://` (TLS, rustls) and plain `ws://`. Put a public relay behind a reverse
proxy with a certificate from a public authority such as Let's Encrypt, and give desks its
`wss://` address. Over plain `ws://` the signalling is readable on the path — desk IDs, aliases,
addresses, the token and session set-up, never media or input, which are encrypted peer to peer —
so keep `ws://` to your own machine, a LAN or a VPN.

<details>
<summary><strong>All relay options</strong></summary>

Every flag has an environment variable, so a systemd unit or container needs no command line.

| Flag | Env | Default | What it does |
|---|---|---|---|
| `--host` | `REMU_RELAY_HOST` | `0.0.0.0` | Bind address |
| `--port` | `REMU_RELAY_PORT` | `8765` | Port |
| `--token` | `REMU_RELAY_TOKEN` | *unset* | Shared secret required to register |
| `--trusted-proxy` | `REMU_RELAY_TRUSTED_PROXIES` | *unset* | Reverse proxy whose `X-Forwarded-For` is believed; repeat, or comma-separate the variable. Limits and logs then key on the real client, and a request from the proxy without the header is refused |
| `--stun-url` | `REMU_RELAY_STUN_URLS` | *unset* | STUN server offered to every desk, as given; repeat, or comma-separate |
| `--turn-url` | `REMU_RELAY_TURN_URLS` | *unset* | TURN server (`turn:`, UDP) offered with a short-lived credential; needs the secret file |
| `--turn-secret-file` | `REMU_RELAY_TURN_SECRET_FILE` | *unset* | First line is the secret shared with coturn (`use-auth-secret`, `static-auth-secret`); read once at start, never logged |
| `--turn-ttl-secs` | `REMU_RELAY_TURN_TTL_SECS` | `43200` | How long a minted credential is good for new allocations (600 to 86400) |
| `--data-dir` | `REMU_RELAY_DATA_DIR` | *unset* | Directory (created `0700`) where the relay keeps which desk owns which ID. Unset keeps it in memory, so a restart forgets it, and the relay says so at start |
| `--public-host` | `REMU_RELAY_PUBLIC_HOST` | *unset* | The name desks dial, with the port when it is not the usual one; repeat, or comma-separate. Desks with a key that dialled another name are refused, so no other relay can register in their place here |
| `--id-ttl-days` | `REMU_RELAY_ID_TTL_DAYS` | `180` | How long an ID is kept for a desk that does not connect; 30 days for one that has not been used on five separate days. The number then stays reserved for that desk for another year |
| `--max-ids` | `REMU_RELAY_MAX_IDS` | `1000000` | IDs kept in total (a full million is about 350 MB on disk and 1.2 GB in memory). Past it a new desk takes the place of the longest unused one not yet used on five days. The relay warns from 80%, and `/stats` says `nearlyFull` |
| `--max-ids-per-network` | `REMU_RELAY_MAX_IDS_PER_NETWORK` | `500` | IDs kept per client (IPv4, or IPv6 /48), and eight times that per IPv6 /40. Raise it for more desks than that behind one address; past it a new desk gets a number that is not kept; `0` disables |
| `--new-id-rate` | `REMU_RELAY_NEW_ID_RATE` | `6` | New IDs kept per client (IPv4, or IPv6 /48) per hour, and eight times that per IPv6 /40; past it a new desk still connects, with a number that is not kept; `0` disables |
| `--new-id-burst` | `REMU_RELAY_NEW_ID_BURST` | `64` | Per-client burst |
| `--store-skip-corrupt` | | | Start on a damaged data file, dropping the lines that cannot be read and the IDs they held |
| `--register-rate` | `REMU_RELAY_REGISTER_RATE` | `30` | Registrations per IP per minute; `0` disables |
| `--register-burst` | `REMU_RELAY_REGISTER_BURST` | `10` | Per-IP burst |
| `--message-rate` | `REMU_RELAY_MESSAGE_RATE` | `50` | Messages per IP per second; `0` disables |
| `--message-burst` | `REMU_RELAY_MESSAGE_BURST` | `200` | Per-IP burst |
| `--connect-rate` | `REMU_RELAY_CONNECT_RATE` | `10` | `connect` attempts per client per minute; past it the caller gets `rate-limited`; `0` disables |
| `--connect-burst` | `REMU_RELAY_CONNECT_BURST` | `20` | Per-client burst |
| `--max-connections` | `REMU_RELAY_MAX_CONNECTIONS` | `20000` | Open connections in total; past it upgrades get 503; `0` disables |
| `--max-connections-per-ip` | `REMU_RELAY_MAX_CONNECTIONS_PER_IP` | `64` | Open connections per IPv4 address or IPv6 /64; past it upgrades get 429; `0` disables |
| `--max-connections-per-ipv6-48` | `REMU_RELAY_MAX_CONNECTIONS_PER_IPV6_48` | `256` | Open connections per IPv6 /48, across all its /64s; past it upgrades get 429; `0` disables |
| `--register-timeout-secs` | `REMU_RELAY_REGISTER_TIMEOUT_SECS` | `10` | A connection that has not registered by then is closed; `0` disables |
| `--refusal-linger-secs` | `REMU_RELAY_REFUSAL_LINGER_SECS` | `30` | A refused `register` is held this long before the close, so a refused desk retries this often; `0` closes at once |
| `--heartbeat-secs` | `REMU_RELAY_HEARTBEAT_SECS` | `20` | Keepalive ping interval |
| `--pong-timeout-secs` | `REMU_RELAY_PONG_TIMEOUT_SECS` | `60` | Silence before a connection is dropped |
| `--send-queue` | `REMU_RELAY_SEND_QUEUE` | `64` | Messages queued for a slow client before it is dropped |
| `--log-level` | `REMU_RELAY_LOG_LEVEL` | `info` | `RUST_LOG` overrides it |

`GET /healthz` answers `{"status":"ok"}` and nothing else, for your monitoring. `GET /stats` returns
uptime, registered desks, sessions, limiter size and whether TURN is configured, but only to a request
made on the relay's own machine straight to its port: anything carrying `X-Forwarded-For`, which a
proxy adds, gets 404. Do not route `/stats` through your proxy.

</details>

## Security model

The full treatment is [docs/PROTOCOL.md](docs/PROTOCOL.md) §4. The short version:

- **The relay cannot read anything.** It sees desk IDs and the names desks go by, who connects to
  whom, and source IPs.
  Media, files, chat and the password are opaque to it.
- **Unattended access is challenge–response.** The host issues a fresh single-use nonce; the
  controller returns `HMAC-SHA256(password, nonce)`. A proof captured off the wire authenticates
  nothing else.
- **Secrets are not in the config file.** Your unattended password and relay token live in the OS
  keychain. Where no keychain is reachable they fall back to a `0600` file and Settings says
  so, in amber, rather than downgrading quietly.
- **Peer-supplied filenames are hostile input.** Path components stripped, reserved device names
  defused, nothing written outside the download directory or over an existing file.
- **Remote input is clamped** before it reaches the OS — a peer sending `x: 1e9` or `NaN` moves the
  cursor nowhere interesting.

> The Electron prototype this replaces sent a bare `sha256(password)` on every connection. That
> value never changed, so observing one offer was equivalent to knowing the password. Closing that
> hole is why there is a `connect`/`challenge` round trip before the offer.

Found something? [SECURITY.md](SECURITY.md).

## How it's built

A Cargo workspace whose split is not cosmetic: `remu-proto` depends on nothing so that one definition
of the wire format serves every client, and `remu-session` knows nothing about codecs so that
transport and media can be reasoned about separately.

| Crate | What it does |
|---|---|
| `remu-proto` | The wire protocol. No async, no I/O, no platform code — the single source of truth. |
| `remu-relay` | The signalling server. axum + tokio-tungstenite. |
| `remu-capture` | Screen capture: ScreenCaptureKit, Windows.Graphics.Capture, PipeWire. |
| `remu-codec` | H.264 via openh264, plus BT.601 colour conversion. |
| `remu-audio` | The system's sound captured, Opus, a jitter buffer, and playing it: ScreenCaptureKit and Core Audio, WASAPI, or the PulseAudio protocol. No C library. |
| `remu-input` | Input injection via enigo, keymap, OS permission checks. |
| `remu-win32` | The few Win32 calls no safe crate offers. Empty elsewhere. |
| `remu-autostart` | The per-user entry that starts Remu at sign-in, on each system. |
| `remu-clipboard` | This computer's clipboard: text, pictures and files, whether it changed, and whether looking would make macOS ask. |
| `remu-notify` | System notifications on macOS, Windows and Linux, and whether there are any. |
| `remu-update` | Which newer version there is, whether it is genuine, and putting it in place. No network, no screen. |
| `remu-session` | Relay client, WebRTC peer, file transfer. Transport only. |
| `remu-desk` | The app. egui on wgpu. |

```
              remu-proto  ← everything compiles against this
        ┌─────────┬────────┴──┬──────────┐
    remu-relay  -capture   -input   -session      remu-audio
                     │                  │              │
                  -codec                │              │
                     └────── remu-desk ─┴──────────────┘
```

Notable choices, with their costs stated in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): **egui,
not a webview** (a decoded frame becomes a GPU texture without crossing a language boundary);
**WebRTC, not bespoke QUIC** (ICE is the difference between working on a corporate network and
working on your desk); **two data channels** (one ordered channel meant a file transfer
head-of-line blocked every mouse move behind it).

## Tests

```bash
./scripts/check.sh              # format, lints, 1301 tests, release build
./scripts/check.sh --hardware   # also the 32 tests needing a real display, keyboard, clipboard, sound or network
```

1301 tests, and the interesting ones are not unit tests of getters:

- **One real session, end to end**, under `--hardware`: two engines, a real relay on an ephemeral
  port, real WebRTC, real capture, real H.264 — asserting a decoded frame arrives, that the stream
  keeps going rather than delivering one keyframe and stalling, that pasted text reaches the host's
  clipboard, that a file crosses byte-identical in each direction, and that teardown reaches the
  peer.
  It is the only test that can catch the layers disagreeing.

- **Losing a session and getting it back**, under `--hardware`, through a real relay and real WebRTC, without a screen: a
  scripted host vanishes, says goodbye, or predates the difference, and the controller calls back
  with a fresh proof of the password only when it should.
- **Copying on one computer and pasting on the other**, under `--hardware`, over the same relay and
  WebRTC with clipboards in memory: text, a picture and a folder go over, a file comes back, and what is
  typed after the paste waits for it.
- **48 relay integration tests** drive a real server on an ephemeral port with real WebSocket
  clients — full `connect → challenge → offer → answer → ice → bye`, ID reuse, attempts to steal an ID, a relay
  restart, token auth,
  oversized-message disconnects, and a peer learning its partner dropped.
- **109 rendered UI snapshots** through wgpu, dark, light and narrow, committed as PNGs. Two layout bugs — cards stretching
  to the window bottom, the ID chip clipped against the frame — passed every assertion we had and
  were only visible in a picture. `UPDATE_SNAPSHOTS=1` to re-baseline.
- **Codec tests assert exact BT.601 values** against an independent float reference, so the
  fixed-point matrices cannot be merely self-consistent, and check odd dimensions and padded strides.
- **Hostile-peer tests**: path traversal, `..`, Windows device names, right-to-left overrides in
  file names, oversized frames, truncated transfers, wrong digests, duplicate and out-of-order
  chunks, reused transfer ids, answers for files never offered, and floods of offers.
- Tests needing a display, a keyboard or a network are `#[ignore]`d and each says how to run it.

## Platform notes

| | Capture | Sound | Input | Notes |
|---|---|---|---|---|
| **macOS** | ScreenCaptureKit | ScreenCaptureKit | CGEvent | macOS 13.1+. The shared Mac needs Screen Recording **and** Accessibility; Settings requests both and shows live status. |
| **Windows** | Windows.Graphics.Capture | WASAPI loopback | SendInput | Windows 10 2004+. No permission to grant; input cannot reach elevated windows unless Remu is elevated too. |
| **Linux** | PipeWire | PulseAudio or PipeWire | XTest | Capture works on Wayland; **input injection needs X11** — the compositor blocks it otherwise. |

Fonts come from the OS at runtime — SF Pro on macOS, Segoe UI on Windows, Inter/Cantarell/DejaVu on
Linux — so the app looks native and no proprietary font ships in the binary.

## Known limits

- **No AnyDesk compatibility.** A different protocol entirely; Remu talks only to Remu.
- **Software H.264 only.** openh264 is the portable baseline. Hardware encoders belong behind the
  existing `VideoEncoder` trait — that is why the trait exists.
- **You supply TURN.** Only STUN is configured. Strict corporate NATs need a TURN server such as
  [coturn](https://github.com/coturn/coturn); set it in Settings.
- **Ctrl+Alt+Del cannot be sent to a Windows desk.** Windows takes it only from a keyboard or a
  privileged service. The Keys menu offers Task Manager (Ctrl+Shift+Esc) and says why.
- **Starting with the computer means at sign-in.** A computer that has restarted cannot be reached
  until someone signs in to it.
- **An update of a copy installed for everyone** needs an administrator at the computer each time:
  there is no service that could do it for them.
- **Downloads are not signed by a publisher Windows or Apple knows**, so SmartScreen and Gatekeeper
  ask once before the first launch.
- **Reconnecting** keeps the password in memory for up to ten minutes after a session is lost, and
  overwrites it as soon as the session is ended, closed or given up. It is never written down for this.
- **Session recording** has protocol support but is not driven by the UI yet.
- **File transfer** has no size limit and no free-space check: the prompt shows the size, and a disk
  that fills fails the transfer with the OS's own message. It takes files only; a folder crosses by
  copying and pasting it. Received files carry no quarantine or Mark-of-the-Web flag. A crash
  mid-transfer can leave a hidden `.remu-<id>.part` file in the download folder. On Linux the file
  picker needs an XDG desktop portal or zenity; dragging files onto the window works without either.
- **Clipboard sync** carries plain text, not its formatting. Files up to 4 GB cross when they are
  pasted; files copied on the other desk come over by themselves up to 32 MB, and with a click above
  that. Links inside a copied folder are left out.
- **A Mac may ask** before Remu can look at what another app copied. Until Remu is allowed to always do
  it, in System Settings → Privacy & Security → Paste from Other Apps, what you copy crosses when you
  press the paste shortcut and not before.
- **No LAN discovery**.
- **Sound goes one way**, from the shared computer to the one controlling it; there are no microphones
  and there is no talking. It trails the picture by up to about a tenth of a second and is not kept in
  exact step with it. On Windows, a program that takes the sound device for itself (exclusive mode) is
  not heard. On Linux the desktop needs PulseAudio or PipeWire's stand-in for it, which every mainstream
  one has. Both desks need a version of Remu that knows sound; with an older one the session works as it
  always did, without it.
- **Wayland input injection is blocked** by the compositor. Capture works; control needs X11.
- **On Wayland remote control does not pause** for the person at the computer: Wayland tells no
  application when the mouse and keyboard are used. Settings says so where it applies.
- **Trying Remu against itself on one computer** pauses remote control all the time, because the mouse
  you control with is that computer's own. Switch the pause off in Settings for that.
- **Two monitors of the same size on X11** can be watched and not controlled. The desktop portal hands
  over a picture and not which screen it is of, so Remu goes by its size, and would rather take no
  clicks than put them on the wrong screen.

## Troubleshooting

<details>
<summary><strong>macOS: the remote screen is black</strong></summary>

macOS records a Screen Recording grant against the app's code signature, and a build signed ad hoc
is a new app to it every time — so an update or a rebuild silently loses the grant while System
Settings still shows it switched on. A build signed with the same certificate as the one before
keeps it. In System Settings → Privacy & Security →
Screen Recording, remove Remu with the minus button, then click **Allow screen recording** in
Remu's Settings and quit and reopen Remu.
</details>

<details>
<summary><strong>macOS: my clicks land in the wrong place</strong></summary>

Almost always a DIP/physical pixel mismatch on a scaled display. Remu positions the cursor using
the capture backend's own physical dimensions for exactly this reason; if you see it anyway, please
open an issue with your display's resolution and scale factor.
</details>

<details>
<summary><strong>"No usable OS keychain"</strong></summary>

Settings, under Who can connect, says this in amber on a headless Linux box with no Secret Service running. Secrets
fall back to a `0600` file beside the config. Install `gnome-keyring` or `kwallet`, or accept the
file — but know that it is a file.
</details>

<details>
<summary><strong>The two desks never connect</strong></summary>

Both must reach the same relay — check `/healthz` from each. If both register but the session never
comes up, you are behind NATs that STUN cannot traverse; configure a TURN server in Settings.
</details>

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
