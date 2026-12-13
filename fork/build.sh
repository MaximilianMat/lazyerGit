#!/usr/bin/env bash
# Build the lazygit fork that talks to the lazyer daemon.
#
# Fetches lazygit at the pinned tag into fork/lazygit (not committed here),
# applies fork/patches/*.patch and builds:
#
#   target/lazygit-lazyer    lazygit, same UI, asks the daemon before running git
#   target/release/lazyer    the daemon
#
# Needs Go (the toolchain lazygit asks for is downloaded automatically) and
# Rust (cargo).
set -euo pipefail
TAG=v0.68.0
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT/fork"
# A checkout of another lazygit version (the pinned tag moved): keep it, with
# whatever was changed in it, under its own name and start afresh.
if [ -d lazygit/.git ]; then
  have="$(git -C lazygit describe --tags --exact-match HEAD 2>/dev/null || echo unknown)"
  if [ "$have" != "$TAG" ]; then
    rm -rf "lazygit-$have"
    mv lazygit "lazygit-$have"
    echo "fork/lazygit was $have: moved to fork/lazygit-$have, fetching $TAG" >&2
  fi
fi
if [ ! -d lazygit/.git ]; then
  git clone -q --depth 1 --branch "$TAG" https://github.com/jesseduffield/lazygit.git lazygit
fi
cd lazygit
if [ -z "$(git status --porcelain)" ]; then
  git apply --whitespace=nowarn "../patches/lazygit-$TAG-lazyer.patch"
else
  echo "fork/lazygit has local changes: building it as it is, patches not re-applied" >&2
fi
go build -o "$ROOT/target/lazygit-lazyer" .
cd "$ROOT"
# Homebrew's rustup is keg-only, so cargo is often not on PATH.
if ! command -v cargo >/dev/null 2>&1; then
  for dir in /opt/homebrew/opt/rustup/bin /usr/local/opt/rustup/bin "$HOME/.cargo/bin"; do
    if [ -x "$dir/cargo" ]; then
      PATH="$dir:$PATH"
      break
    fi
  done
fi
if ! command -v cargo >/dev/null 2>&1; then
  echo "cargo not found: install Rust (brew install rustup && rustup default stable) or add it to PATH" >&2
  exit 1
fi
cargo build --release -p lazyer
# End a running daemon: it still is the previous build. The next request
# starts the new one.
"$ROOT/target/release/lazyer" stop >/dev/null 2>&1 || true
echo "built target/lazygit-lazyer and target/release/lazyer"
