#!/usr/bin/env bash
# Install esp-emu-gui to ~/.local/bin (Phase 5 packaging).
#
# Usage:
#   tools/esp-emu-gui/install.sh [--generic] [--no-install]
#
# Default: a machine-tuned release build (RUSTFLAGS="-C
# target-cpu=native"), installed to ~/.local/bin/esp-emu-gui.
# --generic: a portable build without target-cpu=native, for
# sharing between machines. --no-install: build only, leave the
# binary in target/release/.
#
# After install, one-command launch from the fork root:
#   esp-emu-gui --firmware <bin> --board <board.json>
# Firmware, board, scaling and key bindings persist to
# $XDG_CONFIG_HOME/esp-emu-gui/config.toml (or
# ~/.config/esp-emu-gui/config.toml); the window size and zoom
# are saved on exit automatically.
set -eu
cd "$(dirname "$0")"

GENERIC=0
INSTALL=1
for arg in "$@"; do
  case "$arg" in
    --generic) GENERIC=1 ;;
    --no-install) INSTALL=0 ;;
    *) echo "usage: $0 [--generic] [--no-install]" >&2; exit 2 ;;
  esac
done

if [ "$GENERIC" -eq 1 ]; then
  echo "Building esp-emu-gui (generic release) …"
  cargo build --release
else
  echo "Building esp-emu-gui (release, target-cpu=native) …"
  RUSTFLAGS="-C target-cpu=native" cargo build --release
fi

BIN="target/release/esp-emu-gui"
ls -l "$BIN"
sha256sum "$BIN"

if [ "$INSTALL" -eq 1 ]; then
  mkdir -p ~/.local/bin
  cp "$BIN" ~/.local/bin/esp-emu-gui
  echo "Installed to ~/.local/bin/esp-emu-gui"
  echo "Launch: esp-emu-gui --firmware <bin> --board <board.json>"
fi
