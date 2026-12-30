# The Remu protocol

Version 2. Normative source: [`crates/remu-proto`](../crates/remu-proto). Where this document
and the code disagree, the code is right — but please file that as a bug.

Remu speaks three separate protocols, and it is worth being clear about which is which:

| Protocol | Between | Transport | Encoding |
|---|---|---|---|
| **Signalling** | client ↔ relay | WebSocket | JSON |
| **Control** | peer ↔ peer | WebRTC data channel `remu.ctrl` | JSON |
| **Bulk** | peer ↔ peer | WebRTC data channel `remu.bulk` | binary |

Media travels as WebRTC tracks, encrypted by DTLS-SRTP: the host's screen as H.264, and its
[sound](#sound) as Opus. The relay never sees either.

---

## 1. Roles

A session always has exactly two roles, and mixing them up is the most common way to misread this
document:

- **Host** — the machine being looked at. It shares its screen and receives input.
- **Controller** — the machine doing the looking. It receives video and sends input.

The controller is the one who *initiates*. "I connect to you" means "I control your desk", which is
the AnyDesk convention and the opposite of a screen-sharing call.

---

## 2. Identity

Every connected client gets a **nine-digit desk ID** (`PeerId`), allocated by the relay, in the range
`100000000..=999999999`. It is displayed grouped — `123 456 789` — and parsed leniently, so a user
can type it with spaces, dashes or nothing at all.

It is serialized as a JSON *string*, not a number. It is an identifier, not a quantity, and keeping
it a string stops any future JavaScript client from reformatting or rounding it.

### The desk key

A desk ID belongs to a **desk key**: an ed25519 key pair the desk makes once and keeps in the
operating system's secret store. The relay remembers which key owns which ID, and gives the ID to
nobody who cannot sign with that key. The public half is serialized as 64 lowercase hex digits, a
signature as 128.

What a desk signs at `register` is, byte for byte:

```
"remu/register/v1\0" || nonce (32 bytes) || public key (32 bytes) || audience (UTF-8)
```

- The **prefix** keeps this signature from ever meaning anything else the key may sign later. Any
  other use of the key must have a prefix of its own.
- The **nonce** is 32 random bytes the relay makes for this one connection and accepts one answer to,
  within 30 seconds, so a recorded signature is worth nothing on another connection.
- The **audience** is the relay the desk dialled: its host in lower case, with the port when it is not
  the scheme's usual one (`remu.guardyn.dev`, `192.0.2.7:8765`). A relay told its own name with
  `--public-host` refuses any other, which stops a second relay that a desk also uses from passing
  the challenge on and registering here as that desk. A relay without `--public-host` does not have
  that protection.

Signatures are checked strictly: weak keys and malleable signatures are refused.

A desk **without a key** (every version before 0.3) is lent an ID for as long as it is connected. It
can ask for a number and gets it if no key owns it and nobody is using it. It can never have a number
a key owns or lately owned, whether or not that desk is online. The relay remembers which numbers it
lent and when, and for 30 days after the last use gives none of them to a key, so a desk that is
asleep does not lose its number for good to whoever asks first.

A **session ID** (`SessionId`, a UUID) identifies one connection *attempt*. It exists so that a stale
`bye` or `ice` from an abandoned attempt cannot disturb a newer session with the same peer.

---

## 3. Signalling

The relay is a dumb forwarder. It allocates IDs and copies envelopes between two peers. It holds no
secret keys, sees no media, and cannot read the unattended password.

### 3.1 Handshake

```
controller                  relay                    host
    |-- register (key) ----->|
    |<-- register-challenge -|
    |-- register-proof ----->|
    |<----------- welcome ---|
    |                        |       (the host likewise)
    |                        |<------------ register -|
    |                        |-- welcome ------------>|
    |                        |                        |
    |-- connect ------------>|-- connect ------------>|
    |<---------- challenge --|<- challenge (nonce) ---|
    |-- offer (sdp, auth) -->|-- offer -------------->|   host verifies auth
    |<--------- answer (sdp)-|<- answer --------------|
    |<===== ice =============|======= ice ===========>|
    |<~~~~~~~ encrypted peer-to-peer media ~~~~~~~~~~>|
```

### 3.2 Client → relay

| Type | Meaning |
|---|---|
| `register` | First message on every connection. Carries `protocol`, optional `preferredId`, `alias`, `token`, and for a desk with a key `key` and `audience`, which go together, and `yield` (default false), which leaves the ID to another copy that is online. |
| `register-proof` | Answers `register-challenge`. Carries `signature`; see [the desk key](#the-desk-key). |
| `lookup` | Is this desk online? The relay never says what it is called: IDs can be guessed, and a name is for the two desks of a session. |
| `connect` | Controller asks to start a session. |
| `challenge` | Host answers with a fresh nonce. |
| `offer` | Controller's SDP offer, plus the auth proof if the host asked for one. |
| `answer` | Host's SDP answer. |
| `ice` | An ICE candidate, either direction. |
| `reject` | This attempt is refused; carries a `RejectReason`. |
| `bye` | This session is over. The relay also sends one itself, in the name of a desk that disconnected; see [Ending a session](#ending-a-session). |
| `ice-servers` | Ask for a fresh `ice-servers` answer. A bare `{"type":"ice-servers"}`; answered only after `register`. |
| `ping` | Liveness probe. |

### 3.3 Relay → client

The same set, with `to` rewritten to `from` (and `fromAlias` added where the variant carries it),
plus `register-challenge`, `welcome`, `lookup-result`, `error` and `pong`.

A `register` without a key is answered with `welcome { peerId, protocol, server }`. One with a key is
answered with `register-challenge { nonce }`, and with `welcome` once the proof checks out; that
`welcome` also carries `idStatus`:

| `idStatus` | Meaning |
|---|---|
| `kept` | The ID already belonged to this key. |
| `new` | It belongs to this key from now on: the `preferredId` it asked for, or a fresh one when it asked for none. |
| `reassigned` | It belongs to this key from now on, but it is not the one asked for, which was someone else's, in use, or held back. |
| `temporary` | The relay could not keep an ID for this key just now. The number works until the desk disconnects. |

A status the desk does not know decodes as `unknown`. A relay from before keys ignores `key` and sends
a `welcome` without `idStatus`.

`preferredId` only matters while the desk has no ID of its own at this relay. It is honoured if the
number is free, was never owned by another key, and was not lent to anyone else in the last 30 days.
A relay whose `--data-dir` is new grants none to a key for its first month: until then it cannot know
which numbers desks already use. Once a key owns an ID, it gets that one whatever it asks for.

One key is online once. When a second connection proves the same key, it takes the ID over: the first
is closed with code **4001**, and whoever was in a session through it gets a `bye`. A desk closed with
4001 must not simply reconnect, or two copies would evict each other forever. It may come back with
`yield` set: while another connection holds the ID the relay then refuses it with `in-use` and leaves
that connection alone, and once the ID is free it registers as usual. Remu asks every two minutes, so a
machine nobody is sitting at comes back by itself when a second copy is closed.

A relay keeps an ID for 180 days after its desk was last there, by default, and for 30 days until
the desk has been there on five separate days. After that the number is held back for a year more:
only the key that owned it gets it, and asking for it gives the same answer as when it was owned. Only
then can it go to someone else.

| Type | Meaning |
|---|---|
| `ice-servers` | The STUN and TURN servers this relay offers. Sent once after `welcome` and in answer to a request. Carries `stun` (URLs), `turn` (a list of `{ urls, username, credential }`) and `ttlSeconds`. Both lists may be empty: a relay with no TURN says so with nothing in them, so a desk can tell "none" from "not yet". |

```json
{"type":"ice-servers","stun":["stun:remu.guardyn.dev:3478"],
 "turn":[{"urls":["turn:remu.guardyn.dev:3478"],
          "username":"1798675200:5f0c9a1e7b3d2a48","credential":"q0Zt5nXcX0o9a8mM1l8v1J2x3yE="}],
 "ttlSeconds":43200}
```

The TURN credential is a coturn REST credential the relay mints from a secret it shares with the TURN
server (`use-auth-secret`): `username` is `"<unix expiry>:<label>"` and `credential` is
`base64(HMAC-SHA1(secret, username))`. The desk never sees the secret. The label is derived from the
desk's ID with the secret and is not the ID itself, because the username travels in clear in every
STUN message. `ttlSeconds` is how long the credential is good for creating a *new* allocation; an
allocation made in time lasts as long as the session.

A relay message of a type the desk does not know decodes as `unknown` and is ignored.

### 3.4 Rejection reasons

`declined`, `busy`, `peer-offline`, `bad-password`, `capture-failed`, `timeout`, `cancelled`,
`protocol-mismatch`, `other`, `rate-limited`. An optional free-text `detail` may accompany any of them; the enum is
what code branches on. `rate-limited` comes from the relay itself, in the target's name, when the
caller's network has made too many `connect` attempts lately (10 a minute, bursts of 20, by default), or
from the host, when there have been too many wrong passwords (§4). A reason the receiver does not know decodes as `unknown` and is shown with its
`detail`.

### 3.5 Relay error codes

`malformed-message`, `not-registered`, `already-registered`, `unsupported-protocol`, `unauthorized`,
`rate-limited`, `message-too-large`, `id-unavailable`, `peer-offline`, `in-use`. A code the desk does not know decodes as
`unknown` and is shown with the relay's `message`.

### 3.6 Limits

Messages over `MAX_SIGNALING_MESSAGE_BYTES` (256 KiB) are dropped and the sender disconnected. A
screen-share SDP runs a few kilobytes, so this never trips on a legitimate message, and it stops a
hostile client from exhausting relay memory.

A relay also refuses the following. "Client" means an IPv4 address or an IPv6 /64, and the numbers are
the defaults:

| Situation | The relay does |
|---|---|
| more than 64 open connections from one client | HTTP 429 on the upgrade |
| more than 256 open connections from one IPv6 /48, across its /64s | HTTP 429 on the upgrade |
| more than 20000 open connections in total | HTTP 503 on the upgrade |
| no `register` within 10 s of connecting | close 1008 `register timeout` |
| `register` refused as `unsupported-protocol` or `unauthorized` | the `error`, then close 1008 after 30 s |
| `register` refused as `rate-limited` | the `error`, then close 1013 after 30 s |
| more than 10 `connect` attempts a minute from one client, after a burst of 20 | a `reject` with `rate-limited` in the target's name |

| `register-proof` with a signature that does not check out, or later than 30 s | `unauthorized`, then close 1008 after 30 s |
| `register` with a key and an `audience` that is not one of `--public-host` | `unauthorized`, then close 1008 after 30 s |
| `register` with `yield` while another connection holds the key's ID | `in-use`, then close 1013 after 30 s |
| another connection proves the same key | close 4001 `replaced by a newer connection of the same desk` |
| more than 6 new IDs an hour from one client (here an IPv4 address or an IPv6 /48), after a burst of 64, or eight times that from an IPv6 /40 | a `temporary` ID |
| 500 IDs already kept for one client (again an IPv4 address or an IPv6 /48), or 4000 for an IPv6 /40 | a `temporary` ID to a desk with a new key |
| 1000000 IDs already kept | the longest unused ID of a desk that is offline and has not been here on five days is let go, and held back for its key; with none like that, a `temporary` ID |
| the disk cannot be written | a `temporary` ID to a desk with a new key; owned IDs are honoured as before |

1008 means a person has to change something before trying again helps; 1013 means wait and retry.
A refused connection is held open, and anything sent on it ignored, before the close: a desk
reconnects soon after a close, so the hold is what keeps a desk that will be refused again from
retrying twice a second. The version is checked before the registration budget is charged, so an
outdated desk does not spend the budget of current desks behind the same address.

---

## 4. Unattended access

When a host has an unattended password set, a controller must prove it knows the password before the
host will skip its accept prompt.

```
proof = HMAC-SHA256(key = password, message = "remu/unattended/v1" || nonce)
```

The nonce is 128 random bits, hex-encoded, **issued by the host**, single-use, and good for 60
seconds. The host keeps one for each calling desk, so one caller cannot cancel another's attempt.

Three properties follow, and they are the entire reason this exchange exists:

- The relay never sees the password, only a proof it cannot invert.
- A proof captured off the wire authenticates nothing else, because the nonce it is bound to is
  already spent.
- Because the *host* issues the nonce rather than the relay, a malicious relay cannot replay a proof
  by re-serving a nonce of its own choosing.

### Wrong passwords

An offer whose proof is wrong is refused with `bad-password`. It is not turned into an accept prompt;
an offer with no proof is.

The host limits wrong passwords, and is built so that a stranger using the limit up does not shut the
owner out:

- A desk that has signed in with the password before has a count of its own. After 5 wrong
  passwords in a row it waits 1 minute, then 2, 4, 8 and at most 15. A right password clears it.
- Desks that never have get the same count each, and on top of it share one budget: 5 wrong
  passwords at once, then one more every 30 seconds, or every 2 minutes once 20 have been wrong with
  no quiet hour in between.
- While a desk has to wait, a proof from it is refused with `rate-limited` before it is looked at, so
  the answer says nothing about the guess. The `detail` says how long the wait is.
- Asking the person at the desk, with no password, is never blocked by any of this.

The list of desks that have signed in survives a restart of the host; the counts do not. What is
left: while somebody is guessing continuously, a computer the owner has *never* used before competes
with them for the shared budget. The host goes by the caller ID the relay reports, so a dishonest
relay can also spend a known desk's tries, or simply not deliver its calls.

An accept prompt is withdrawn after 60 seconds without an answer (`timeout`). A caller who proves the
password while a prompt is open is let in, and the prompt's caller is told `busy`.

**What this is not.** It is not a PAKE. A host that is successfully impersonated can collect proofs
and mount an offline dictionary attack against a weak password. Use a strong unattended password, or
leave it unset and accept prompts by hand.

> The Electron predecessor sent a bare `sha256(password)` inside the offer. That value was identical
> on every connection, so observing a single offer was equivalent to knowing the password. The
> `connect`/`challenge` round trip exists to close exactly that hole — and it pays for itself
> anyway, since a busy host can now decline before the controller spends anything on ICE gathering.

---

## 5. The control channel — `remu.ctrl`

Ordered, reliable, JSON. One message per send. Tagged by `kind` in kebab-case.

| Kind | Direction | Meaning |
|---|---|---|
| `input` | controller → host | One `InputEvent`. |
| `chat` | either | Text plus the sender's Unix-ms timestamp. Remu shows when a message arrived, by the receiver's own clock. |
| `clipboard` | either | Short clipboard text; see [Clipboard](#clipboard). |
| `clipboard-offer` | either | The clipboard holds something else: long text, a picture, files. |
| `clipboard-fetch` | either | Send what was offered. |
| `clipboard-end` | either | Final chunk sent; carries the SHA-256. |
| `clipboard-ready` | either | It is on the receiver's clipboard now. |
| `clipboard-drop` | either | An offer is over, and why. |
| `input-status` | host → controller | Whether the host's system lets input through; see [When input does nothing](#when-input-does-nothing). |
| `cursor-pos` | host → controller | Where the host's real cursor is, normalized. |
| `display-list` | host → controller | Available displays and which is active; see [Displays](#displays). |
| `switch-display` | controller → host | Share a different display. |
| `display-switch-failed` | host → controller | The switch did not happen, and why. |
| `request-keyframe` | controller → host | Make the next picture a keyframe; see [Keyframes](#keyframes). |
| `desk-info` | either | What this desk runs; see [What a desk says about itself](#what-a-desk-says-about-itself). |
| `lock-screen` | controller → host | Lock the host's screen. |
| `lock-screen-failed` | host → controller | The lock asked for did not happen. |
| `input-held` | host → controller | The person at the host is using it, or has stopped; see [Whose turn it is](#whose-turn-it-is). |
| `goodbye` | either | This side is ending the session on purpose; see [Ending a session](#ending-a-session). |
| `permissions` | host → controller | What the host currently allows. |
| `sound` | host → controller | Whether the host's sound is on its way; see [Sound](#sound). |
| `stats` | host → controller | fps, bitrate, RTT, dropped frames. |
| `file-meta` | either | Announces an incoming file. |
| `file-accept` / `file-refuse` | either | Answer to `file-meta`. |
| `file-end` | either | Final chunk sent; carries the SHA-256. |
| `file-cancel` | either | Abandon a transfer, or report that a received one could not be kept. |
| `file-saved` | either | A received file is verified and in place, and where. |

`permissions` is sent as soon as the channel opens and again on every change, so the controller can
grey out what will not work instead of having its input silently dropped.

A serialized control message is at most 64 KiB (`MAX_CONTROL_MESSAGE_BYTES`), the SCTP message size
webrtc-rs negotiates by default. Senders refuse larger messages rather than let the transport fail
them; the size is the JSON's, after escaping, not the payload's.

`file-end` travels on this channel and the file's bytes on `remu.bulk`, and the two are ordered
separately: `file-end` can, and routinely does, arrive before the last chunks. A receiver holds it
until the declared size is in; see [the transfer, step by step](#the-transfer-step-by-step).

`file-refuse` and `file-cancel` carry a `reason`:

| Reason | Meaning |
|---|---|
| `not-permitted` | The receiver has file transfer switched off. |
| `declined` | The receiver's user said no, or it already holds as many open offers as it takes. |
| `too-large` | Over the receiver's size limit. Remu itself sets none, and never sends it. |
| `write-failed` | The receiver could not create or write the file — a full disk, a missing folder. |
| `checksum-mismatch` | The right number of bytes arrived, and they do not hash to the digest in `file-end`. |
| `malformed` | The bytes did not match their announcement: more or fewer than the declared size, or chunks out of sequence. |
| `cancelled` | Either side abandoned the transfer. |

`malformed` was added without a version bump: no build before it exchanged file messages at all, so
no deployed peer can meet a value it does not know.

### What a desk says about itself

Each side sends `desk-info` as soon as the channels open, and again if it is renamed meanwhile:

```json
{"kind":"desk-info","os":"windows","unattended":true,"clipboardOffers":true,"name":"IT-1.OFFICE"}
```

`os` is `macos`, `windows`, `linux` or `other`; a name the receiver does not know decodes as `other`.
The controller needs it because a shortcut only means something to the system it is pressed on: Remu's
Keys menu, which sends the combinations the controller's own system would act on, lists the host's.
`clipboardOffers` says that this desk understands `clipboard-offer`; without it, it is sent none.
`unattended` is the host saying it let this session in without asking anyone. A controller sends
`false`, and a host ignores it.

`name` is what the desk calls itself: the name its user chose, or the computer's own, which since 0.4
is also what a desk registers as its `alias` when its user chose none. It is optional,
and absent from every build before 0.4. It is a claim, like the `alias` that reaches a host through the
relay, and a receiver treats it as hostile: `claimed_name` cuts it to one line of 64 visible
characters, without bidirectional-text controls, and drops one that could be read as a desk ID. Remu
shows it where the user has saved no name of their own for that desk, and wherever it decides who gets
in, the ID stands beside it and the screen says that the name is the caller's own.

The keys themselves are ordinary `input` events: a `release-all`, each `key-down` in order, and
60 ms later each `key-up` in reverse. Ctrl+Alt+Del is not offered for a Windows host: Windows takes it
from a keyboard or a service holding the right privilege and discards it from anything else.

Shortcuts typed on the controller's keyboard are translated there, before they are sent, and only
when the host has said what it runs. From a Mac to Windows or Linux, Command is sent as Ctrl, and
Option as Ctrl with the keys that move or delete by a word. From Windows or Linux to a Mac, the left
Ctrl is sent as Command with letters, digits, signs, Enter and clicks, as Option with the arrows,
Backspace and Delete, and as itself with the rest; the right Ctrl is always Ctrl. What arrives is
ordinary `input`, and a host neither knows nor needs to know. A user can switch this off.

Win+L is refused the same way, so locking has a message of its own. On `lock-screen` a host whose user
allows input locks itself, with `LockWorkStation` on Windows, `loginctl lock-session` on Linux and
Ctrl+Cmd+Q on macOS, and answers only if it could not, with `lock-screen-failed`. Both are bare kinds.

A host that never sends `desk-info` predates all of this and drops `lock-screen` unanswered, so a
controller must not offer it there. Adding the kinds needed no version bump; see
[Versioning](#8-versioning).

### Whose turn it is

The person at the host comes first. While they use its mouse or keyboard, the host drops the
controller's `input`, and tells it so:

```json
{"kind":"input-held","by":"mouse"}
{"kind":"input-held"}
```

`by` is `mouse` or `keyboard`; a value the receiver does not know still means held. Without `by` the
person has stopped, and input counts again. The host sends it on every change, and once more when the
channels open if it is held then, since the person has often just pressed Accept.

What the host does about it does not depend on the controller, or on it knowing the message:

- When the person starts, the host releases every key and button the controller holds there. Events
  that arrive from then on are dropped, not queued.
- It takes 8 pixels of movement within 400 ms, a click, a turn of the wheel or a key to start, so a
  knock on the desk does not. It ends one second after the last of them, or ten while a mouse button
  is still down. Only the hardware counts, never what the host injects.
- Afterwards a `key-up` or `mouse-up` for something that is not down is dropped, so a drag that was
  under way is over and not half pressed. A `key-down` that says it comes with a modifier the
  controller has not pressed again is dropped as well: half of Ctrl+W is a `w`.

So a controller goes on sending `mouse-up`, and a `key-up` it still owes, while its input is held, and
need not send anything else. Once it is over it sends a modifier its user still holds down again
before the next key that needs it, and does not go on repeating a key held since before: a Backspace
would delete what the person there has just written. A controller that predates `input-held` drops it and its input is held all the same; a
host that predates it never sends it. The host's user can switch this off, and a host on Wayland cannot
do it: Wayland tells no application when the hardware is used.

### Ending a session

A relay `bye` does not say why. The relay sends the same one when a desk hangs up and when its
connection to the relay drops, and a controller that calls a lost desk back has to tell them apart.
So a desk ending a session on purpose, by its user's choice or because Remu is quitting, sends
`goodbye`, a bare kind, as its last control message and keeps the connection open about 300 ms for it
to leave. If the other side has sent `desk-info`, it also gets a relay `reject` with the reason
`cancelled` in place of a `bye`, in case the peer connection was already gone. A side that has not
sent `desk-info` gets the plain `bye` it has always had.

| What arrives | From a desk that sent `desk-info` | From one that did not |
|---|---|---|
| `goodbye`, or `reject` / `cancelled` for a session that is up | ended on purpose | |
| relay `bye` | the desk vanished | ended on purpose |
| the peer connection closes with neither | lost | lost |

After a session is lost the controller may call again. That is an ordinary attempt with a new session
ID, a new nonce and a new proof of the password: nothing on the wire marks it as a second one. Remu
does it by itself only when the host said `unattended`, with growing pauses (2, 4, 8, 16, 30, 60 and
60 seconds) that restart only after a session has lasted 30 seconds. `declined`, `bad-password`,
`cancelled` and `protocol-mismatch` stop it, and so does an offer left unanswered, which means someone
is being asked. A side that notices the loss first sends the other a relay `bye`, so that a host still
holding the dead session is free for the next attempt; until then it answers `busy`.

### Clipboard

What is copied on one desk can be pasted on the other: text, a picture, files and folders. When it
crosses:

- **Controller to host**, when the window showing the host gets the keyboard, and when the clipboard
  changes while it has it. So it is there before anybody pastes, and a paste chosen from a menu of
  the host's own finds it. Files cross only when the user pastes, or asks for it by hand.
- **Host to controller**, when the host's clipboard changes within 3 seconds of a key or a click the
  controller sent. What the host's own user copies meanwhile stays there: from the moment they
  [take their turn](#whose-turn-it-is), nothing the controller pressed before counts for this.

A desk asks its system *whether* the clipboard changed, never on a clock what is on it. macOS can ask
its user about every read of what another app copied; where it has said it will, Remu does not look
until the user presses the paste shortcut.

Text whose `clipboard` message fits the control channel is sent in one. The receiver puts it on its
clipboard before it acts on the next message, so a paste keystroke that follows finds it there.
Everything else takes four steps, and none of them for a desk whose `desk-info` did not say
`clipboardOffers`:

```
sender                                receiver
  |-- clipboard-offer {id, content, size, items, label} ->|
  |<------------------------------ clipboard-fetch {id} --|
  |== bulk chunks, transfer id = the offer's id =========>|
  |-- clipboard-end {id, sha256} ------------------------>|   checked, put on the clipboard
  |<------------------------------ clipboard-ready {id} --|
```

| `content` | What the bytes are | Limit |
|---|---|---|
| `text` | UTF-8 | 16 MiB |
| `image` | one PNG file, at most 16384 pixels a side and 64 Mi pixels | 32 MiB |
| `files` | a [bundle](#bundles) | 4 GiB and 10000 entries |

`size` is exact and in bytes, `items` counts what was copied, a folder being one, and `label` is the
name of the first, for people. A receiver holds an offer against these limits, its own "Share the
clipboard" setting and, for files, its own file setting, and answers `clipboard-drop` instead of
fetching. It fetches at once, except that a controller asks its user before it fetches more than
32 MiB of files: copying on the host may well be meant for the host. A receiver takes at most 60
offers a minute, and a newer offer ends an older one in the same direction.

A setting that is switched off while something is offered or on its way ends it from that side, with
`not-permitted`: a sender stops streaming, a receiver takes no more of it and keeps none of what had
arrived.

`clipboard-drop` carries a `reason`: `not-permitted`, `too-large`, `replaced` (something newer was
copied), `cancelled`, `failed`. One this build does not know decodes as `other`.

**A paste waits for what it pastes.** The controller sends the paste keystroke after the `clipboard`
message, or once `clipboard-ready` has come. What its user types meanwhile is held back for up to a
second, so that "paste, Enter" arrives in that order. After that the keyboard goes ahead, and if
anything was typed or clicked before the contents arrived, the paste is not pressed at all: the user
is somewhere else by then, and is told that it is ready. An `input-held` in between has the same
effect, because the person at the host may have another window in front by then.

Files land in a private folder in the receiver's cache, a new one for every offer, and their paths go
on its clipboard. The last three sets are kept, for a day at most.

#### Bundles

Files copied together cross as one stream, so that a folder of small files does not cost a round trip
for each. It is entries back to back, folders before what is in them:

```
0       1             3                  3+n                 11+n
+-------+-------------+------------------+-------------------+------------ ...
| kind  | n (u16 BE)  |  path (UTF-8)    |  size (u64 BE)    |  the file
+-------+-------------+------------------+-------------------+------------ ...
```

`kind` is 1 for a folder, whose size is 0, and 2 for a file. A path is relative, has `/` between its
parts on every system, and is at most 4096 bytes and 64 folders deep. Links inside a folder, and
anything that is neither file nor folder, are left out by the sender.

The receiver trusts none of it. Each part of a path is made safe by itself as in
[Receiving files safely](#receiving-files-safely), except that a leading dot stays; nothing is written
over; more entries, bytes or top-level names than were announced end the transfer, and so does a digest
that does not match. What had arrived by then is removed.

### When input does nothing

A system can take input from Remu and not act on it, or not take it at all, and the controller sees
only a keyboard that seems broken. A host that finds out sends `input-status` with `blocked`, and
sends it again without when it is over:

| `blocked` | Meaning |
|---|---|
| `not-allowed` | The system has not allowed Remu to use the keyboard and mouse: Accessibility on a Mac. |
| `elevated` | The window in front runs with more rights than Remu, and Windows keeps input out of it. |
| `unavailable` | There is no way in at all. |

A reason this build does not know decodes as `other`. The controller goes on sending: the host looks
again when input arrives.

### Displays

One display is shared at a time, and the host decides which. `display-list` names every display the
host has and `active`, the one whose frames are on the video track now. It is sent when the channels
open, after every completed switch — for which it is the acknowledgement — when the shared display
goes away and the host falls back to another, and when the shared display changes size.

Each entry carries the size its frames are streamed at, which is smaller than the display when the
host scales it down to fit the encoder and `0` when the host cannot know before it starts capturing,
and `acceptsInput`: whether the host can place input on that display while it is shared. A display
that does not accept input can be watched and not controlled; a controller holds its input back
there rather than have it land on another screen. Hosts that predate the field only ever shared
their primary display, so an absent field means yes.

`name` is what the host's system calls the monitor, for a person to read. It is empty where there is
no such name, and the controller then goes by the display's place in the list. A Windows host before
0.4 sends the device path of the output instead, `\\.\DISPLAY1`; a controller takes a name that
starts with `\\.\` for no name.

A display that does not accept input also carries `inputBlock`, the reason, for the controller to
show:

| `inputBlock` | Meaning |
|---|---|
| `place-unknown` | The host's system does not say where on its desktop the display is. |
| `two-alike` | More than one of the host's screens could be the one shown. The Linux portal hands over a picture and not which screen it is of, so an X11 host goes by its size. |
| `not-a-screen` | It is a window, or part of a screen. |

A reason this build does not know decodes as a generic one. A host before 0.4 sends none, and one of
those on Windows cannot place input on any display but its primary.

An entry may also carry `bounds`, `{"x":0,"y":0,"width":1728,"height":1117}`: the display's rectangle on
the host's desktop, in the desktop's own units, which need not be the pixels it is streamed at. A
controller uses it only to draw the displays the way they stand, and to know which one lies past which
edge. It is absent when the host does not know, and from every build before 0.4; a controller then
draws the displays in a row.

`switch-display` carries a `sourceId` from the last `display-list`. The host acts on it only when
its own "Let the other desk choose which display it sees" setting allows it —
`permissions.displaySwitch` tells the controller, and is never what the host relies on — and only
for an id it announced itself, so nothing a peer invents reaches the operating system. A request
that is not acted on is answered with `display-switch-failed` and a `reason`:

| Reason | Meaning |
|---|---|
| `not-permitted` | The host does not let the controller choose. |
| `no-such-display` | Not a display the host announced, or not one it has any more. |
| `busy` | A switch is already under way, or the last request was under 250 ms ago. |
| `too-large` | Too large to stream, and the host cannot scale it down. |
| `capture-failed` | The host tried and could not start sharing it. |

A reason this build does not know decodes as a generic failure. After a failure the display in the
last `display-list` is still the one shared. A request for the display already shared is answered
with the list again.

### Keyframes

The controller can only start decoding at a keyframe, and the host sends one when a stream starts,
after a switch and after a resize, and otherwise only when asked. The opening one can be lost before
it leaves the host: capture starts before the media path is keyed, and a picture written in that
window is dropped by the sender, which the controller cannot see as loss. The controller still sends
RTCP picture-loss reports, but the WebRTC stack a Remu host runs on never hands them to the
application. So the controller asks on this channel as well, with `request-keyframe`, which has no
fields:

- as soon as the channels open, and then once a second until a picture decodes;
- after a picture fails to decode or arrives with packets missing, at most once a second.

The host answers with its next picture encoded as a keyframe, or, when the screen is still and the
capturer has nothing new, with its last picture encoded again, so an answer comes within a frame or
two either way. It forces at most one keyframe every 500 ms, holding a request that arrives sooner
until then, so a peer that asks continuously costs it two keyframes a second and no more. A host also
asks itself once when the channels open. A host that predates the message drops it as an unknown
kind, and the controller's requests then go unanswered, as they did before.

### Sound

The controller can hear what the host plays. It is one way: a host never plays anything a controller
sends, and there is no message with which a controller could ask for sound. Microphones are not
involved on either side.

The controller's offer carries one more section, after the picture's and in the same BUNDLE group, so
sound needs no port and no ICE of its own:

```
m=audio 9 UDP/TLS/RTP/SAVPF 111
a=rtpmap:111 opus/48000/2
a=fmtp:111 minptime=10;useinbandfec=1
a=recvonly
```

The host answers it with `a=sendonly` whether or not its user shares sound, so that switching it on or
off in the middle of a session needs no second negotiation. Two versions that differ meet like this:

| Controller | Host | |
|---|---|---|
| has the section | older than sound | answers the section with port 0, and the session has no sound |
| older than sound | knows sound | the offer has no such section, and the answer is what it was before there was sound |

Each packet carries one Opus frame of 20 ms: 960 samples at 48 kHz, two channels, at most 1275 bytes.
A controller drops anything else, and holds at most 64 packets however fast they come. The timestamp
counts samples. A host sends nothing while its computer is silent; through such a pause the timestamp
moves on with the clock and the sequence numbers do not, so a pause is not mistaken for loss, and the
first packet after one has the marker bit. Lost packets are concealed and never sent again.

`permissions.sound` says whether the host's user shares sound. A host that predates it leaves it out,
which means no. What became of it is a message of its own, sent when capturing has started or failed
and again whenever that changes:

```json
{"kind":"sound","state":"on"}
{"kind":"sound","state":"off"}
{"kind":"sound","state":"failed","reason":"no-device"}
```

| Reason | Meaning |
|---|---|
| `permission-denied` | The host's system has not allowed Remu to capture sound. |
| `no-sound-server` | Linux with neither PulseAudio nor PipeWire's stand-in for it. |
| `no-device` | The host has no sound output. |
| `unsupported-format` | Its sound device uses a sample format Remu cannot read. |
| `capture-failed` | Anything else. |

A host that says `failed` keeps trying, and says `on` when a device comes back. A state or a reason
this build does not know decodes as a generic one. Muting and the volume are the controller's own
business and are not sent.

---

## 6. The bulk channel — `remu.bulk`

Ordered, reliable, **binary**. File bytes only.

```
0        1                          17                   25
+--------+--------------------------+--------------------+----------- ...
| version|   transfer id (uuid)     |  sequence (u64 BE) |  payload
+--------+--------------------------+--------------------+----------- ...
```

Payload is at most 16 KiB, so a frame never exceeds 16409 bytes. 16 KiB is the largest message every
SCTP implementation accepts without negotiating fragmentation, browsers included — worth staying
under so a future web client needs no second framing path. Throughput is governed by the send window
in the transfer loop, not by chunk size.

The sequence number is explicit even though the channel is ordered: it makes a truncated or
duplicated write *detectable* rather than silently corrupting the received file.

### Why two channels

The Electron predecessor multiplexed files and input onto one channel. Because the channel is
ordered, a large file head-of-line blocked every mouse move queued behind it and the remote cursor
visibly froze. Two SCTP streams means a transfer can saturate the link while the session stays
responsive.

The two are not fully independent on the receiving side. webrtc-rs applies receive back-pressure to
the whole association, so a receiver whose disk is slower than the link slows `remu.ctrl` too. Remu
keeps disk writes off the loop that reads both channels, which keeps that to the rare disk slower
than the network.

### The transfer, step by step

1. The sender announces the file with `file-meta`. Remu keeps at most 8 of its files announced and
   unfinished at once; the rest wait, queued, and are announced as earlier ones finish.
2. The receiver answers `file-accept` or `file-refuse`. Remu asks its user — except on a host whose
   session began without asking (an unattended password, or "accept everything"), where there may
   be nobody to ask, and the file is accepted straight away. It declines offers beyond 16 open at
   once or 256 in one session.
3. No chunk is sent before `file-accept`. A receiver drops, unwritten, any chunk for a transfer that
   is unknown, not yet accepted, or already over.
4. After the last chunk the sender sends `file-end` with the SHA-256 of every byte it sent. The
   receiver finishes once it has both the digest and the declared size, waiting up to 30 seconds
   after the last thing that arrived; past that the transfer fails as `malformed`.
5. A receiver that cannot keep a file after the last byte — a digest that does not match, a disk that
   fills — says so with `file-cancel` and the reason. One that kept it says so with `file-saved`:
   the name it was given, and the name of the folder it is in, never the whole path. A receiver from
   before 0.4 says nothing, and its sender knows only that every byte left.

Files stream one at a time, in the order they were accepted. Clipboard contents use the same channel
beside them and do not wait for their turn. `mime` is always
`application/octet-stream`, and receivers ignore it: the file's name decides how it is opened.

### Receiving files safely

The sending peer controls the filename, so the receiver treats it as hostile. `sanitize_filename`
reduces it to a single path component and strips control characters, bidirectional-text controls
(a right-to-left override would let `invoice\u{202E}fdp.exe` display as `invoiceexe.pdf` in the prompt), shell-hostile
punctuation, leading dots and Windows reserved device names; a name that reduces to nothing becomes
`download`. Chunks stream straight to a temp file — never accumulated in memory — the SHA-256 from
`file-end` is verified, and only then is the file renamed into place, never over an existing one.
Only regular files are sent: a folder, pipe, socket or device is refused before anything is
announced.

---

## 7. Input events

Pointer positions are normalized to `0.0..=1.0` of the **shared display**, not pixels. The two
machines rarely share a resolution, and normalizing at the source means the host never needs to know
the controller's window size.

Keys are identified by a platform-neutral `KeyCode` enum naming the *physical position* by its
US-QWERTY legend. A Linux controller can therefore drive a Windows host without either knowing the
other's scancode table. Modifiers are left/right distinct: collapsing them loses AltGr on European
layouts, and a host that released the wrong one would strand the other in a held state.

A key names a place and the host decides what to press. While no shortcut is held it wants the
character that place has on a US keyboard, which is what the controller's user typed: it presses the
key that gives it under the layout in use there, and types the character as text when the layout, an
Arabic one for instance, has no such key. With Ctrl, Alt or Command held it presses the key.

`key-down` may repeat for a key that is already down. Neither Windows nor macOS repeats a key that a
program holds, so the controller passes its own keyboard's repeats on to them. To a Linux host, where X
repeats it, it does not.

Every event is clamped by the host via `InputEvent::sanitized()` before use. A peer that sends
`x: 1e9` or `NaN` gets a clamped value, not a cursor flung off-screen or an overflowed conversion.

`release-all` has no equivalent in the predecessor, which is why ending a session there while
holding a modifier left it stuck down on the host until a human pressed and released it locally. The
controller sends it on session end and on window focus loss.

---

## 8. Versioning

`PROTOCOL_VERSION` is sent in `register` and echoed in `welcome`. A mismatch is reported at the
handshake with a clear message rather than tolerated into a session that fails halfway through.

The current version is **2**. Version 2 added the `unknown` fallbacks for relay message types, reject
reasons and relay error codes, and the `ice-servers` messages. A version 1 desk fails to parse any relay
message it does not know, so the change that added the fallbacks could not itself be compatible; a v2
relay answers a v1 `register` with `unsupported-protocol`, and the reverse holds too. From version 2
on, a new relay message type, reject reason or error code is a compatible addition: an older desk
ignores the message, or shows the reason or code with its free text. `lookup-result`'s `online` is
optional to a v2 desk for the same reason, so a later relay can report presence in another field
without breaking it.

Desk keys came in with 0.3 and are such an addition, so the version is still 2. A 0.2 desk ignores
`idStatus` and is never sent a `register-challenge`; a 0.2 relay ignores `key`.

Adding an optional field is a compatible change. Adding a control message kind is compatible too: a
receiver drops any control message it cannot decode, an unknown `kind` included, logs it and carries
on with the session. An older peer therefore ignores a newer kind rather than failing, so a feature
built on one has to degrade when its messages go unanswered. Changing a field's meaning or the bulk
framing is a breaking change and must bump the version. The relay checks the version at `register`,
so a bump means every relay and every desk upgrade together.
