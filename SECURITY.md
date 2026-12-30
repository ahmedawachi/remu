# Security policy

Remu grants one machine control of another. Please treat bugs here as security bugs by default.

## Reporting a vulnerability

Open a [private security advisory](https://github.com/remu-app/remu/security/advisories/new)
rather than a public issue. Please include a description, affected version or commit, and the
smallest reproduction you have. We aim to acknowledge within 72 hours.

Please do not test against relays or desks you do not own.

## What we consider a vulnerability

- Obtaining screen access or input control without the host accepting, or without a valid
  unattended-password proof.
- A relay operator, or anyone who can observe relay traffic, recovering the unattended password,
  session media, or transferred file contents.
- A connected peer reading or writing files outside the configured download directory, or escaping
  the permissions the host advertised.
- Crashing or hanging a host or relay with malformed protocol input.
- Registering at a relay under a desk ID that belongs to another desk's key, or learning a desk's
  private key from the relay or a peer.
- Guessing the unattended password faster than the limits in
  [docs/PROTOCOL.md](docs/PROTOCOL.md) §4 allow, or keeping a desk that has signed in with it before
  out for longer than they say.
- Any injected input reaching a host that has "allow remote keyboard & mouse" switched off.
- Making Remu install, or offer to install, a file that its update key did not sign, or an older version
  than the one running. See [docs/UPDATES.md](docs/UPDATES.md).
- Any way for another user of the computer, or for a program without an administrator's rights, to gain
  those rights through the Windows installer or an update.

## Known limits — by design, not bugs

These are documented trade-offs. Reports about them are welcome as discussion, but they are not
treated as vulnerabilities:

- **The unattended password is not a PAKE.** A host that is successfully impersonated can collect
  HMAC proofs and mount an offline dictionary attack against a weak password. Use a strong one, or
  leave it unset and accept prompts by hand. See [docs/PROTOCOL.md](docs/PROTOCOL.md) §4.
- **The relay learns metadata.** It sees which desk IDs are online and which of them connect to each
  other, along with the source IPs and the name each desk goes by: the one its user chose, or the
  computer's own. It cannot read media, files, chat or the password.
- **An ID is only as good as the relay's word.** Each desk proves its key to the relay, and the relay
  tells the two ends of a call who the other one is. The ends do not yet check each other's key, so
  a dishonest relay can still say a call comes from, or goes to, a desk it does not.
- **IDs from before 0.3 were never owned.** A desk running 0.2 has no key, so its number is only lent
  while it is connected, and anyone who knows it can borrow it while that desk is away. No key gets it
  for good until 30 days after it was last used. Update a desk to give it an ID of its own.
- **A desk's key lives in the operating system's secret store.** Whoever can read that store as you can
  be your desk. If the key is lost, the ID is lost with it and the desk gets a new one: there is no
  account to recover it with. If the key cannot be read, Remu uses a temporary ID and says so, and
  never replaces the key.
- **A new computer can be made to wait.** Wrong unattended passwords from desks never seen before share
  one budget, so someone guessing continuously can delay the owner's first sign-in from a new
  computer. Computers that have signed in before are not affected, and nor is asking the person at
  the desk.
- **Whoever controls the download site or the network can hold an update back.** They cannot forge one
  or bring back an old one, but they can go on answering with the notice Remu has already seen.
- **A build without an update key** learns of a newer version from the website's word alone. It shows the
  number and opens the download page, and does nothing else with it.
- **`AcceptPolicy::Always` disables the human check.** That is what it is for. It is off by default.
- **A compromised host is a compromised host.** Remu does not defend a machine against software
  already running on it with the user's privileges.

## Operating a relay

The relay ships with no TLS of its own. Terminate TLS in front of it (`wss://`) and set `--token` so
it does not hand desk IDs to anyone who connects. Both are one flag and one reverse-proxy block; a
relay exposed to the internet without them is an open directory of reachable desks.

Give it a `--data-dir` on a disk that survives restarts. That is where it keeps which desk key owns
which ID; without it every restart forgets them, and a number can then go to whoever asks first. If the
directory is lost, its desks get new numbers: a relay with a new one grants no number for the asking
for a month, because it cannot tell an owner from a thief. The
directory holds public keys, IDs, the dates they were used, and a shortened hash of the network each ID
was made from, which some four thousand IPv4 addresses share. It holds no secret, but whoever can write to
it can give one desk's ID to another, so keep it readable and writable by the relay alone, and back it
up. Run one relay per directory: two on the same one are not detected and can damage it. A relay
that finds the file damaged refuses to start instead of handing out IDs it is unsure of.

Set `--public-host` to the name your desks dial. Without it, whoever runs another relay that one of
your desks also connects to could use that desk's answer to register here as that desk.
