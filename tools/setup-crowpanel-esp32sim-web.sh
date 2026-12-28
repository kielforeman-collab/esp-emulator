#!/bin/sh
# Stage the CrowPanel firmware in the patched esp32sim tree and build its
# WebAssembly emulator, so the OpenSolarPi CrowPanel firmware runs in a
# browser tab through esp32sim's own web UI (patch 0042: `crowpanel` board
# model + `run.html?wasm&fw=crowpanel` manifest).
#
# Usage:
#   tools/setup-crowpanel-esp32sim-web.sh [--serve] [firmware.bin] [esp32sim-dir]
#
# Defaults: firmware ~/workspace/open-solar-esp32-crowpanel.bin (the merged
# 4 MiB flash image), esp32sim the sibling checkout ../esp32sim with
# patches/esp32sim/*.patch applied (see patches/esp32sim/README.md).
# The mask ROM ELF comes from $ESP32SIM_ROM_DIR, ~/workspace/esp-roms, or
# ~/.espressif/tools/esp-rom-elfs/*/ — it and the firmware are copied into
# esp32sim's web/wasm/fw/ as local files only; neither is redistributed.
#
# Serving is loopback-only and unauthenticated: anyone who can reach the
# port can fetch the firmware image. Do not change the bind address to
# LAN/tailnet without deciding that exposure deliberately.
set -eu
cd "$(dirname "$0")/.."
FORK="$PWD"

SERVE=0
if [ "${1:-}" = "--serve" ]; then SERVE=1; shift; fi
FW="${1:-$HOME/workspace/open-solar-esp32-crowpanel.bin}"
SIM="${2:-$FORK/../esp32sim}"

if [ ! -f "$FW" ]; then
  echo "setup-crowpanel-esp32sim-web: no firmware image at $FW" >&2
  echo "pass the merged CrowPanel .bin as the first argument" >&2
  exit 1
fi
if [ ! -f "$SIM/web/wasm/fw/crowpanel.json" ]; then
  echo "setup-crowpanel-esp32sim-web: $SIM has no crowpanel manifest" >&2
  echo "apply the patch set first (patches/esp32sim/README.md):" >&2
  echo "  git -C \"$SIM\" checkout 60e94fc398c7" >&2
  echo "  git -C \"$SIM\" apply \"$FORK\"/patches/esp32sim/*.patch" >&2
  exit 1
fi

ROM=""
for d in "${ESP32SIM_ROM_DIR:-}" "$HOME/workspace/esp-roms" "$HOME"/.espressif/tools/esp-rom-elfs/*; do
  if [ -n "$d" ] && [ -f "$d/esp32s3_rev0_rom.elf" ]; then ROM="$d/esp32s3_rev0_rom.elf"; break; fi
done
if [ -z "$ROM" ]; then
  echo "setup-crowpanel-esp32sim-web: esp32s3_rev0_rom.elf not found" >&2
  echo "set ESP32SIM_ROM_DIR to the directory holding the mask ROM ELFs" >&2
  exit 1
fi

cp "$FW" "$SIM/web/wasm/fw/crowpanel-opensolarpi.bin"
cp "$ROM" "$SIM/web/wasm/fw/esp32s3_rev0_rom.elf"
echo "Staged in $SIM/web/wasm/fw/: crowpanel-opensolarpi.bin ($(wc -c < "$FW") bytes), esp32s3_rev0_rom.elf"

(cd "$SIM" && tools/wasm-build.sh)

echo
echo "Serve loopback-only (no auth; Ctrl-C stops it):"
echo "  python3 -m http.server --bind 127.0.0.1 -d \"$SIM/web\" 8790"
echo "then open http://127.0.0.1:8790/run.html?wasm&fw=crowpanel"

if [ "$SERVE" = 1 ]; then
  echo "Serving on 127.0.0.1:8790 — Ctrl-C to stop"
  exec python3 -m http.server --bind 127.0.0.1 -d "$SIM/web" 8790
fi
