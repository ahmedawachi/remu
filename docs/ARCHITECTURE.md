# Architecture

## The one decision everything else follows from

Remu owns its media path.

That sentence is the whole design. A remote-desktop client built on a web runtime hands capture,
encoding and congestion control to the browser engine and cannot reach any of them. You get the
encoder Chromium picked, at the bitrate Chromium chose, fed by a capture path you cannot profile.
That is why such apps burn CPU and why remote text looks soft.

Everything below — the crate split, the choice of GUI toolkit, even which data crosses which
channel — exists so that the sequence

```
capture → colour convert → encode → send → receive → decode → present
```

stays inside one process, in one language, with no serialization boundary anywhere in it.

## Crate graph

```
                          ┌──────────────────┐
                          │  remu-proto   │  wire types, auth, settings
                          │  (no deps: no    │  the single source of truth
                          │  async, no I/O)  │
                          └────────┬─────────┘
             ┌─────────────┬───────┼────────┬──────────────┐
             │             │       │        │              │
      ┌──────┴─────┐ ┌─────┴────┐ ┌┴──────┐ ┌──────┴─────┐ │
      │  -relay    │ │ -capture │ │-input │ │  -session  │ │
      │  (server)  │ │  screen  │ │ enigo │ │  webrtc +  │ │
      │            │ │  scap    │ │       │ │  signalling│ │
      └────────────┘ └─────┬────┘ └───┬───┘ └──────┬─────┘ │
                           │          │            │       │
                     ┌─────┴──────┐   │            │       │
                     │  -codec    │   │            │       │
                     │  openh264  │   │            │       │
                     └─────┬──────┘   │            │       │
                           └──────────┴────────────┴───────┘
                                       │
                               ┌───────┴────────┐
                               │  remu-desk  │  egui + wgpu
                               │  the app       │
                               └────────────────┘
```

`remu-audio`, `remu-clipboard`, `remu-notify` and `remu-autostart` are left out of the picture because
they touch none of it: they depend on no crate here, and only the app depends on them.

Three constraints keep this graph honest:

**`remu-proto` depends on nothing.** No async runtime, no platform crates, no I/O. It is the one
definition of the wire format that the relay, the desk app and any future third-party client all
compile against, rather than three copies that drift.

**Remu's own unsafe code for Windows is in `remu-win32`.** Where a monitor is and what it is called, a
pointer move that reaches all of them, telling a hand on the mouse from an injected event, and with
what rights the program in front runs are Win32 calls no safe crate offers. They are there, with no
decisions in them, so that `remu-capture` and `remu-input`, which make the decisions, can go on
forbidding unsafe code. It is not in the graph above because it exists on one platform only.

**`remu-session` is transport only.** It does not depend on `remu-codec` or `remu-capture`;
it moves opaque encoded samples. The wiring between "a frame was captured" and "bytes went on the
wire" lives in the app, not buried in the transport. That is also what let all five engine crates be
written in parallel.

## Why egui and not a webview

The session screen is a video surface with a thin toolbar over it. What it needs is to get a decoded
frame onto the GPU 60 times a second and map a click back to a normalized coordinate.

With egui on wgpu, a decoded frame is uploaded as a texture and drawn. With a webview, the frame has
to cross a process and language boundary every time — or you give the webview's own WebRTC stack the
media back, which forfeits the reason for the rewrite.

The cost is real and worth stating: the Svelte UI was rebuilt rather than carried over, and egui
needs deliberate styling to not look like a debug tool.

## Why WebRTC and not a bespoke QUIC protocol

QUIC would be less code and has better congestion control out of the box. WebRTC was chosen for one
thing it provides that is brutal to write yourself: **ICE**.

NAT traversal is the difference between a tool that works on a corporate network and a demo that
works on your desk. STUN gets most peers connected directly; TURN relays the rest. Adopting WebRTC
means adopting a tested implementation of all of it, plus DTLS-SRTP, plus SDP — which keeps the door
open for a browser client later, since the signalling shape is already what a browser expects.

The costs, stated plainly: encoded frames must be packetized into RTP by hand, and webrtc-rs's
congestion control is weaker than Chromium's. Bitrate adaptation is therefore driven from connection
stats in the app rather than trusted to the stack.

## The two data channels

`remu.ctrl` carries input, chat and short clipboard text. `remu.bulk` carries file bytes, and whatever
else is on a clipboard. Both are ordered and reliable, but they are separate SCTP streams.

The predecessor used one channel for everything. Because it was ordered, a file transfer
head-of-line blocked every mouse move behind it and the remote cursor froze. Splitting the streams
means a transfer can saturate the link while the session stays responsive.

That holds without qualification for sending. Receiving has one: webrtc-rs applies receive
back-pressure per association, not per stream, so a receiver whose disk cannot keep up with the link
slows `remu.ctrl` along with `remu.bulk`. Each incoming file is written by a task of its own, behind
a bounded inbox, so the loop reading both channels only waits when the disk is genuinely slower than
the network — and then it slows the sender rather than filling memory.

## The clipboard

Three modules, cut so that the part with the hard cases needs no clipboard, disk or network to try:

- `remu-clipboard` reads and writes the system's clipboard, and says whether it changed and whether
  looking would make macOS ask its user. It packs pictures as PNG and refuses to unpack one that claims
  too much. One thread owns it, because on every system some call can block for seconds.
- `exchange` decides: what to send when, what a paste waits for, what is refused. It is told what
  happened and returns what to do.
- `exchange_io` does it, over a trait that the peer connection implements and the tests do too.

## The keyboard

`keyboard`, in the app, turns what egui reports into key presses for the host. egui reports the same
keystroke as a key and as text, swallows copy, cut and paste, and says nothing about a paste without
text, so all of that is put back together there, along with the translation between a Mac's shortcuts
and everyone else's. Its one invariant is tested with random input: when nothing is down here, nothing
is down there.

## Session lifecycle

```
 idle ──connect──► offering ──challenge──► authenticating ──offer/answer──► negotiating
                                                                                  │
                                                                              ice │
                                                                                  ▼
   closed ◄──bye/failure── connected ◄──────────────────────────────────── ice complete
```

The host decides at `challenge` time whether it will require a password, before the controller
spends anything on ICE gathering. A busy host declines there too.

## Sound beside the picture

Sound is a second WebRTC track on the same connection, and not messages on a data channel: both channels
are ordered and reliable, so one lost datagram would hold back all the sound behind it. The controller
always offers a place for the track and the host always answers it, whatever its setting says, so the
switch works in the middle of a session without a second negotiation.

It lives in `remu-audio`, which knows nothing of sessions or sockets, and has one thread on each side
between a callback of the operating system's that may never wait and a network that keeps nobody's time:

```
host         system mix ─callback→ ring → resample, 20 ms packets, silence left out, Opus → reactor
controller   reactor → jitter buffer → Opus → resample → ring ─callback→ default output device
```

Three decisions shape it:

- **The device's clock is the only clock.** The player keeps the device a few milliseconds ahead and
  decodes when it runs low. Two sound cards never run at quite the same speed, so it also plays up to half
  a percent faster or slower to hold the delay where the network needs it. Nobody hears that; everybody
  hears a buffer that runs dry every few minutes.
- **Silence costs nothing.** A quiet host sends no packets, and a controller with nothing to play closes
  its output device, which would otherwise keep the computer awake and wireless headphones to itself.
- **Failing is quiet.** A missing, unplugged or replaced device is silence, one sentence where the user
  looks for sound, and another try every few seconds. No sound problem ends a session or slows the picture.

Received packets skip the engine's event queue, which waits for slow disks and sheds when it is full: a
tap in the session hands them to the player straight from the socket.

`cpal`, the usual crate for this, is used on Windows only. On Linux it needs ALSA's headers. On macOS it
names Core Audio functions that came with 14.2, and a program that names them does not start on 13.1,
which Remu supports; there the default-output audio unit is used directly, and follows the user from
speakers to headphones by itself.

## What runs where

| | Host | Controller |
|---|---|---|
| Screen capture | ✅ `remu-capture` | |
| H.264 encode | ✅ `remu-codec` | |
| H.264 decode | | ✅ `remu-codec` |
| Sound capture, Opus encode | ✅ `remu-audio` | |
| Opus decode, playing | | ✅ `remu-audio` |
| Input injection | ✅ `remu-input` | |
| Input capture | | ✅ egui event loop |
| Start at sign-in | ✅ `remu-autostart` | |
| Notifications | ✅ `remu-notify` | ✅ `remu-notify` |
| Video track | sends | receives |
| Sound track | sends, when its user shares it | receives |
| Control channel | both | both |

A single running app can be either, and can be a host to one peer while it is a controller of
another — the roles are per-session, not per-install.

## Threading

The GUI runs on the main thread; egui redraws on demand and continuously while a session is live.
The capture-encode loop runs on its own thread so a slow encode never stalls a frame of UI, and so do
capturing and playing sound. The tokio runtime owns the WebSocket and all WebRTC I/O. These talk over
channels, never over shared locks on the frame path — a decoded frame is moved, not shared.

A hosted session has two more. One applies the controller's input, in order, and asks four times a
second at most where the shared display is, so that a monitor moved mid-session is still where the
clicks land. The other watches this computer's own mouse and keyboard, because the person at it comes
first. It exists only while a session is hosted and that setting is on, and it does nothing but pass
on that something was moved or pressed: on Windows the person's own pointer waits for it. Whose turn it
is, and what of the controller's input still counts afterwards, are two small state machines in
`remu-input` that are handed the time and never ask for it.

## Being noticed

`remu-desk`'s `attention` module decides what to do about something that happened: nothing if it is
on the screen in front of somebody, a notice over the picture if Remu is in front, and otherwise the
system's notifications. It is plain data in and out, so the rules, above all how a peer that sends a
thousand messages is kept to a handful of notices, are tested without a screen. A desk this user has not
saved goes by its number there, with the name it gives itself quoted as its own word.

`remu-notify` only delivers. It reports whether the system will show anything, because the usual
conditions do not all hold for a program downloaded as a zip:

| | What it needs | Without it |
|---|---|---|
| macOS | a signed `Remu.app` (ad-hoc is enough) and the user's yes, asked for once, when the first session opens | the small window |
| Windows | an application identity, which Remu writes to `HKCU\Software\Classes\AppUserModelId`, needing neither an installer nor a shortcut | the small window |
| Linux | a notification server on the session bus | the small window |

The small window is Remu's own: it comes up over the others and does not take the keyboard from them.
On Wayland a program can place neither itself nor its windows on top, so there it is an ordinary one.

## Replacing itself

An update runs on a thread of its own (`updates.rs`), apart from the engine, and touches neither the
session nor the relay connection. Three things are kept apart on purpose. `remu-update` decides what is
genuine and does the replacing, with no network and no screen, so that all of it can be tested with
throwaway keys and folders. `remu-session` fetches, because that is where TLS already is. The shell
asks the user, and is the only one that knows whether somebody is connected: an update waits for that
to be over. [UPDATES.md](UPDATES.md) has the rest.

## Deliberate non-goals

- **AnyDesk wire compatibility.** Remu cannot talk to an AnyDesk client and never will.
- **A hosted relay.** The project ships a relay you run yourself. There is no Remu service.
- **Hardware encoding, for now.** openh264 is the portable baseline and it is honest about what it
  is: software H.264. VideoToolbox / Media Foundation / VAAPI paths belong behind the existing
  `VideoEncoder` trait, which is why that trait exists.
