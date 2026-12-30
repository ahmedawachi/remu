# Updates

How a Remu that is running learns that there is a newer one, why it believes it, and what whoever
publishes a release has to do. The code is `crates/remu-update` (deciding and replacing),
`crates/remu-session/src/https.rs` (fetching) and `crates/remu-desk/src/updates.rs` (asking the user).

## The notice

`https://remu.guardyn.dev/download/update.json`, fetched fifteen seconds after Remu starts and once
a day after that:

```json
{
  "remuUpdate": 1,
  "release": "{\"version\":\"0.4.0\",\"folder\":\"0.4.0\",\"notes\":[\"Sound from the other desk\"],\"files\":{\"macos\":{\"name\":\"Remu-0.4.0-macos-universal.dmg\",\"size\":21702714,\"sha256\":\"…\"},\"windows\":{\"name\":\"Remu-Setup-0.4.0.exe\",\"size\":11209833,\"sha256\":\"…\"}}}",
  "signature": "…128 hex characters…"
}
```

`release` is a JSON text inside the JSON, and `signature` is Ed25519 over the bytes
`remu/update/v1`, a zero byte, and exactly that text. So nothing has to agree on how JSON is written
twice, and one file can never be half of one release and half of another. A file is at
`download/<folder>/<name>`.

`version` is the version the program reports (`0.4.0`), also when the files carry a longer name
(`0.4.0-dev.1a2b3c4`). At most eight notes of 240 characters each; names are letters, digits and
`.-_+`. A system this version does not know is ignored.

## What Remu believes

| | |
|---|---|
| Signed by a key this build knows | All of it |
| Not signed, or by another key | Nothing. Settings says that the check failed |
| This build knows no key | Only the version number, with a button to the download page |

- **Never older.** A version up to the one running is no update. The newest version ever seen
  signed is remembered, and a notice below it is refused: somebody who controls the web server or
  the network cannot bring back a version with a hole in it by replaying its notice. They can still hold
  an update back by answering with the notice you have already seen, which nothing without a clock
  both sides trust can prevent.
- **The file is what was signed.** It is refused as soon as it is longer than announced, read again
  from the disk when it is complete, and thrown away if one byte differs. On Windows it is then held
  open so that no other program can swap it before the installer has started, because that installer
  may be about to be given an administrator's rights.
- **On a Mac the new app is tried before the swap**: it must have Remu's identifier and the announced
  version, an intact signature, and be able to print its version. If the running copy is signed with a
  certificate, the new one must meet the same designated requirement, or macOS would forget its
  permissions. A copy signed ad hoc has nothing to keep, so it may be replaced by one signed with a
  certificate on the strength of the notice alone.

## Publishing a release

1. Run `release.yml` and download its files into one folder.
2. On the Mac that holds the certificate, sign the disk image:

   ```bash
   packaging/macos/resign.sh --identity <name or SHA-1> --keychain <file> \
     Remu-0.4.0-macos-universal.dmg signed/
   ```

   and use the result in place of the one from GitHub. Without this step every update costs
   Mac users their permissions.
3. Write and sign the notice. This comes after the step above: it holds the image's checksum.

   ```bash
   cargo run --release -p remu-update --example release-manifest -- sign \
     --key <key file> --dir <folder with the files> \
     --note "Sound from the other desk" --note "An installer for Windows" \
     --out update.json
   ```

   It finds `Remu-<version>-macos-universal.dmg` and `Remu-Setup-<version>.exe` in the folder, refuses
   a key that is not the one this source builds in, and reads its own result back the way Remu does.
4. Publish the files, then the page, then `update.json`. A desk that reads it goes for the files at
   once.

`release-manifest check update.json` says what a build of this source makes of a notice.

## Keys

The private key is a file with 32 random bytes as 64 hex characters and a line break, readable by
its owner alone. It belongs on no server, in no repository and in no CI secret: whoever has it can
hand every Remu a program of their own. Losing it is survivable but slow, because installed copies
believe only the keys they were built with.

`crates/remu-update/src/key.rs` holds the public half. **A fork** sets `REMU_UPDATE_KEY` when it builds:

```bash
(umask 077; openssl rand -hex 32 > ~/keys/my-remu)
cargo run -p remu-update --example release-manifest -- public ~/keys/my-remu   # prints the public half
REMU_UPDATE_KEY=<public half> cargo build --release
```

and points `SITE` in `crates/remu-update/src/lib.rs` at its own download site. `REMU_UPDATE_KEY=`,
set to nothing, builds a Remu without a key.

**Replacing a key** takes two releases: one built with both, separated by a comma, signed with the old
one; then sign with the new one, and drop the old key once nobody runs a version from before.

## What replacing looks like

**Windows.** `Remu-Setup-0.4.0.exe /SILENT /SUPPRESSMSGBOXES /SP- /NORESTART` with `/ALLUSERS` or
`/CURRENTUSER`, whichever the marker beside `remu.exe` says it was installed with. The installer asks
Windows for an administrator if it needs one; refused, nothing has changed and Remu is still
running. Then it runs `remu.exe --quit`, which reaches the running copy through the same loopback
door a second start uses, waits for it to end its session and let go of its lock, replaces the file
and opens Remu again as the user.

**macOS.** The image is mounted out of sight, the app copied into a hidden folder beside the installed
one, checked, and the two exchanged with `renameatx_np(RENAME_SWAP)`, so there is no moment without
a `Remu.app`. A small shell script outlives Remu, opens the new copy, and waits: the new copy writes its
process id as soon as it starts and removes `update-pending.json` once it is up. If it ends before that,
or shows no sign of life for two minutes, the script exchanges them back and opens the old one, which
says what happened. A keychain prompt can keep the new copy waiting for as long as it takes.
