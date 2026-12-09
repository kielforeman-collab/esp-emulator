#!/usr/bin/env bash
# One-command setup for the CrowPanel browser demo: build rgb_panel.wasm
# and gt911.wasm and copy them plus crowpanel-demo.html into an unpacked
# release www/ folder, beside the browser runtime (pkg/esp_emu.js, cosim.js,
# part-worker.js, vendor/esp_cosim_pb.js) that ships in
# esp-emu-<version>-wasm.tar.gz.
#
# Usage:
#   tools/setup-crowpanel-web.sh /path/to/www
#
# Then, in that folder:
#   python3 serve.py 8080
# and open http://localhost:8080/crowpanel-demo.html — drop a CrowPanel
# firmware .bin on it (or put open-solar-esp32-crowpanel.bin beside the
# page first).
set -eu
cd "$(dirname "$0")/.."

WWW="${1:-}"
if [ -z "$WWW" ]; then
  echo "usage: tools/setup-crowpanel-web.sh /path/to/www" >&2
  exit 1
fi
if [ ! -d "$WWW" ]; then
  echo "setup-crowpanel-web: no such directory: $WWW" >&2
  exit 1
fi

echo "Building rgb_panel.wasm …"
cargo build --release --target wasm32-unknown-unknown \
  --manifest-path examples/parts/rgb_panel/Cargo.toml

cp examples/parts/rgb_panel/target/wasm32-unknown-unknown/release/rgb_panel.wasm "$WWW/"
cp examples/boards/crowpanel/crowpanel-demo.html "$WWW/"
echo "Copied to $WWW:"
ls -l "$WWW/rgb_panel.wasm" "$WWW/crowpanel-demo.html"

if [ -f examples/parts/gt911/target/wasm32-unknown-unknown/release/gt911.wasm ]; then
  cp examples/parts/gt911/target/wasm32-unknown-unknown/release/gt911.wasm "$WWW/"
  echo "Copied to $WWW:"
  ls -l "$WWW/gt911.wasm"
else
  echo "Building gt911.wasm …"
  cargo build --release --target wasm32-unknown-unknown \
    --manifest-path examples/parts/gt911/Cargo.toml
  cp examples/parts/gt911/target/wasm32-unknown-unknown/release/gt911.wasm "$WWW/"
  echo "Copied to $WWW:"
  ls -l "$WWW/gt911.wasm"
fi

for f in pkg/esp_emu.js cosim.js part-worker.js vendor/esp_cosim_pb.js; do
  if [ ! -f "$WWW/$f" ]; then
    echo "NOTE: $WWW/$f is missing — unpack esp-emu-<version>-wasm.tar.gz here first." >&2
  fi
done
if [ ! -f "$WWW/open-solar-esp32-crowpanel.bin" ]; then
  echo "NOTE: drop an ESP32-S3 firmware .bin onto the page, or copy one to $WWW/open-solar-esp32-crowpanel.bin to auto-run it." >&2
fi
echo "Serve it with: cd $WWW && python3 serve.py 8080"
