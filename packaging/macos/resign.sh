#!/usr/bin/env bash
#
# Signs a finished disk image with a certificate of the owner's, on the Mac
# that holds it.
#
#   packaging/macos/resign.sh --identity <name or SHA-1> [--keychain <file>] \
#     <Remu-….dmg> <output folder>
#
# GitHub builds the image and signs it ad hoc, which makes it run and nothing
# more: macOS remembers the Screen Recording and Accessibility permissions by
# the hash of that one build, so every update loses them. A certificate gives
# every build the same identity. Even a self-signed one does that, though only
# a Developer ID also stops Gatekeeper asking on the first launch. The
# certificate stays on this Mac instead of going to GitHub, and this puts it on
# what GitHub built.
#
# The result has the same name, layout and content as the image that went in,
# with Remu.app and remu-relay signed anew. The image is converted to one that
# can be written to, changed in place and converted back, so whatever
# bundle.sh put in it is carried over without this script having to know.
#
# If codesign asks for a password, the keychain is locked:
#   security unlock-keychain <file>
#
# "-" as the identity signs ad hoc, to try the script without a certificate.
set -euo pipefail

readonly BUNDLE_ID=dev.remu.desk
readonly RELAY_ID=dev.remu.relay

step() { printf '\n\033[1;34m==> %s\033[0m\n' "$1"; }
note() { printf '    %s\n' "$1"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$1" >&2; exit 1; }
usage() { die "usage: $0 --identity <name or SHA-1> [--keychain <file>] <image.dmg> <output folder>"; }

IDENTITY=
KEYCHAIN=
IMAGE=
OUT=
while [ $# -gt 0 ]; do
  case "$1" in
    --identity) [ $# -ge 2 ] || usage; IDENTITY=$2; shift 2 ;;
    --keychain) [ $# -ge 2 ] || usage; KEYCHAIN=$2; shift 2 ;;
    --*) usage ;;
    *)
      if [ -z "$IMAGE" ]; then IMAGE=$1
      elif [ -z "$OUT" ]; then OUT=$1
      else usage; fi
      shift ;;
  esac
done
[ -n "$IDENTITY" ] && [ -n "$IMAGE" ] && [ -n "$OUT" ] || usage
[ -f "$IMAGE" ] || die "there is no $IMAGE"
[ -z "$KEYCHAIN" ] || [ -f "$KEYCHAIN" ] || die "there is no keychain $KEYCHAIN"
mkdir -p "$OUT"
RESULT=$(cd "$OUT" && pwd)/$(basename "$IMAGE")
[ ! "$IMAGE" -ef "$RESULT" ] || die "the output folder is where the image is; choose another"

WORK=$(mktemp -d)
MOUNTED=
unmount() {
  [ -n "$MOUNTED" ] || return 0
  hdiutil detach "$MOUNTED" >/dev/null 2>&1 ||
    hdiutil detach -force "$MOUNTED" >/dev/null 2>&1 ||
    note "could not unmount $MOUNTED"
  MOUNTED=
}
cleanup() {
  unmount
  rm -rf "$WORK" || true
}
trap cleanup EXIT

# In a folder of its own and out of Finder's sight: /Volumes/Remu may be an
# image somebody has open.
mount_at() { # <image> <folder> <-readonly|-readwrite>
  mkdir -p "$2"
  hdiutil attach "$1" "$3" -nobrowse -noautoopen -mountpoint "$2" >/dev/null 2>"$WORK/hdiutil" ||
    die "could not open $1: $(tail -1 "$WORK/hdiutil")"
  MOUNTED=$2
}

# Every file in an image but the signatures, by hash, so that two can be
# compared. What signing changes is compared with the signature taken off.
contents() { # <folder>
  (
    cd "$1"
    find . \( -name .fseventsd -o -name .Trashes -o -name _CodeSignature \) -prune -o \
      \( -type f -o -type l \) -print | LC_ALL=C sort | while IFS= read -r file; do
      case "$file" in
        ./Remu.app/Contents/MacOS/remu | ./remu-relay)
          cp "$file" "$WORK/bare"
          codesign --remove-signature "$WORK/bare"
          printf '%s %s %s\n' "$(code_hash "$WORK/bare")" "$(stat -f %Lp "$file")" "$file"
          ;;
        *)
          if [ -L "$file" ]; then
            printf 'link to %s %s\n' "$(readlink "$file")" "$file"
          else
            printf '%s %s %s\n' "$(shasum -a 256 <"$file" | cut -c1-64)" "$(stat -f %Lp "$file")" "$file"
          fi
          ;;
      esac
    done
  )
}

# The machine code of each architecture. The rest of the file moves about with
# the size of the signature that was in it.
code_hash() {
  local arch
  for arch in $(lipo -archs "$1"); do
    otool -arch "$arch" -s __TEXT __text -X "$1"
    otool -arch "$arch" -s __TEXT __const -X "$1"
    otool -arch "$arch" -s __DATA_CONST __const -X "$1"
  done | shasum -a 256 | cut -c1-64
}

# What macOS will know the program by.
requirement() { codesign -d -r- "$1" 2>/dev/null | sed -n 's/^#* *designated => //p'; }

step "Opening $(basename "$IMAGE")"
# A copy, because macOS does not mount an image twice, and the original may be
# open in Finder.
cp "$IMAGE" "$WORK/original.dmg"
mount_at "$WORK/original.dmg" "$WORK/before" -readonly
for item in Remu.app remu-relay; do
  [ -e "$WORK/before/$item" ] || die "there is no $item in it, so it is not one of Remu's images"
done
codesign --verify --deep --strict "$WORK/before/Remu.app" || die "Remu.app in it is damaged"
VERSION=$(plutil -extract CFBundleShortVersionString raw -o - "$WORK/before/Remu.app/Contents/Info.plist")
note "Remu $VERSION, known by: $(requirement "$WORK/before/Remu.app" | cut -c1-60)…"
contents "$WORK/before" >"$WORK/contents-before"
unmount

step "Signing"
hdiutil convert "$WORK/original.dmg" -format UDRW -o "$WORK/open.dmg" >/dev/null 2>"$WORK/hdiutil" ||
  die "could not make a copy to change: $(tail -1 "$WORK/hdiutil")"
# codesign writes the signed program beside the old one before it replaces it,
# and the image was made just large enough for what is in it.
hdiutil resize -size "$(($(stat -f %z "$WORK/open.dmg") / 1048576 * 2 + 32))m" "$WORK/open.dmg" \
  >/dev/null 2>"$WORK/hdiutil" || die "could not make room in it: $(tail -1 "$WORK/hdiutil")"
mount_at "$WORK/open.dmg" "$WORK/open" -readwrite
# As bundle.sh signs with a certificate, but without a timestamp: Apple's
# server gives none for a certificate it did not issue. No --deep, because
# nothing in the bundle needs a signature of its own.
sign() { # <identifier> <path>
  codesign --force --options runtime --timestamp=none --identifier "$1" \
    ${KEYCHAIN:+--keychain "$KEYCHAIN"} --sign "$IDENTITY" "$2" ||
    die "could not sign $(basename "$2")"
}
sign "$BUNDLE_ID" "$WORK/open/Remu.app"
sign "$RELAY_ID" "$WORK/open/remu-relay"
# macOS keeps notes on any volume it can write to; the one that was built has
# none.
rm -rf "$WORK/open/.fseventsd" "$WORK/open/.Trashes" "$WORK/open/.Spotlight-V100" 2>/dev/null || true
unmount

step "Packing it again"
hdiutil resize -size min "$WORK/open.dmg" >/dev/null 2>&1 || note "left with room to spare inside"
rm -f "$RESULT"
hdiutil convert "$WORK/open.dmg" -format UDZO -imagekey zlib-level=9 -o "$RESULT" \
  >/dev/null 2>"$WORK/hdiutil" || die "could not pack it: $(tail -1 "$WORK/hdiutil")"

step "Checking the result"
bad() { rm -f "$RESULT"; die "$1. $RESULT was removed."; }
hdiutil verify "$RESULT" >/dev/null 2>&1 || bad "the new image is damaged"
mount_at "$RESULT" "$WORK/after" -readonly
contents "$WORK/after" >"$WORK/contents-after"
if ! diff -u "$WORK/contents-before" "$WORK/contents-after"; then
  bad "the new image does not hold what the old one did (above)"
fi
note "holds the same $(wc -l <"$WORK/contents-after" | tr -d ' ') files, and the same code"
for item in Remu.app remu-relay; do
  codesign --verify --deep --strict "$WORK/after/$item" || bad "$item is not validly signed"
  case "$(codesign -dv "$WORK/after/$item" 2>&1)" in
    *flags=*runtime*) ;;
    *) bad "$item is not signed with the hardened runtime" ;;
  esac
  known=$(requirement "$WORK/after/$item")
  if [ "$IDENTITY" != - ]; then
    case "$known" in
      *cdhash* | "") bad "$item is still known by this one build only" ;;
    esac
  fi
  note "$item is known by: $(printf '%s' "$known" | cut -c1-110)"
done
# That they start at all is what a signature with the hardened runtime can get
# wrong. Remu has been able to say its version without opening since 0.4.0;
# anything older would come up on the screen.
"$WORK/after/remu-relay" --version >/dev/null || bad "the signed relay does not run"
if [ "$(printf '%s\n0.4.0\n' "$VERSION" | sort -V | head -1)" = 0.4.0 ]; then
  said=$(perl -e 'alarm 30; exec @ARGV' "$WORK/after/Remu.app/Contents/MacOS/remu" --version || true)
  [ "$said" = "Remu $VERSION" ] || bad "the signed Remu does not say it is $VERSION (it said '$said')"
  note "both start"
else
  note "the relay starts; Remu $VERSION cannot be tried without opening it"
fi
unmount

step "Done"
ls -lh "$RESULT"
note "SHA-256 $(shasum -a 256 "$RESULT" | cut -c1-64)"
