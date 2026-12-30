#!/usr/bin/env bash
#
# Everything CI would run, in the order that fails fastest.
#
#   ./scripts/check.sh            format, lint, test
#   ./scripts/check.sh --hardware also run the tests that need a real display
#
# Tests needing a display, a keyboard or a network are marked #[ignore] so this
# passes on a headless box. --hardware runs those too, one at a time because
# they share one computer. It will move your mouse, press keys, capture your
# screen and its sound, overwrite your clipboard, show a notification and make
# a sound.
set -euo pipefail

cd "$(dirname "$0")/.."
HARDWARE=${1:-}

step() { printf '\n\033[1;34m==> %s\033[0m\n' "$1"; }

step "No TLS stack that needs cmake, nasm or OpenSSL"
# rustls with ring is the only TLS this project links. aws-lc needs cmake and
# nasm, which neither CI nor the release machines install; OpenSSL would make
# the relay's static musl build depend on a C library it does not ship.
if grep -nE '^name = "(aws-lc-rs|aws-lc-sys|openssl-sys|native-tls)"$' Cargo.lock; then
  echo "Cargo.lock pulls in a forbidden TLS crate (above); find who with: cargo tree -i <name>" >&2
  exit 1
fi

step "Formatting"
cargo fmt --all --check

step "Lints (warnings are errors)"
cargo clippy --workspace --all-targets -- -D warnings

step "Tests"
cargo test --workspace

if [ "$HARDWARE" = "--hardware" ]; then
  step "Hardware tests (use the mouse, keyboard, screen, sound and clipboard)"
  cargo test --workspace -- --ignored --test-threads=1
fi

step "Release build"
cargo build --workspace --release

printf '\n\033[1;32mAll checks passed.\033[0m\n'
printf 'Binaries: target/release/remu (desk app), target/release/remu-relay (server)\n'
