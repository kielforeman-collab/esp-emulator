# crowpanel board — virtual parallel-RGB LCD display

Board for the `rgb_panel.wasm` part, wired as the Elecrow CrowPanel 7.0-inch
HMI Basic (ESP32-S3, 800x480 RGB TFT, EK9716BD3 + EK73002ACGB, GT911
touch): the panel takes its size (800x480, RGB565) from the firmware's
`DpiFormat` once the firmware starts streaming, and the touch part sits on
the CrowPanel I2C bus (SDA=GPIO19, SCL=GPIO20, address 0x5D default).

## Run it (CrowPanel firmware, embedded rev-3 ROM, no `--rom` / `--efuse`)

```sh
esp-emu --chip esp32s3 --firmware ~/workspace/opensolarpi/firmware/open-solar-esp32/crowpanel/open-solar-esp32-crowpanel.bin \
    --cosim-board examples/boards/crowpanel/board.json --control-tcp 127.0.0.1:5556
```

Second terminal:

```sh
printf 'part display state\npart display render\n' | nc -N 127.0.0.1 5556
```

Expect `part display state` to show `width=800 height=480
format=rgba-rows dpi_format=rgb565 backlight=true`, and `part display render`
to return the full 800x480 RGBA screen in **one call** (`ok <hex>`), then `ok`
alone while still. `part display input redraw` followed by `part display
render` re-emits the static frame immediately.

## Explicit overrides

```json
"display": { "module": "rgb_panel.wasm",
             "pins": { "W": 800, "H": 480, "FORMAT": 1, "BL": 2, "VSYNC": 40 } }
```

- `W` / `H`: pre-boot geometry hint (defaults 800 / 480).
- `FORMAT`: pre-boot pixel format, `1` = RGB565_LE, `2` = BGR888 (default 1).
- `BL`: backlight GPIO (default 2). Low renders opaque black.
- `VSYNC`: VSYNC GPIO (default 40). Rising edges are counted as
  `vsync_frames` in `part display state`.

The firmware's `DpiFormat` overrides the hint on arrival, so a board that
says 640x480 adapts cleanly to 800x480 when the firmware starts, and any
size up to 4096x4096 works.

## Build the parts first

```sh
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/parts/rgb_panel/Cargo.toml
cp examples/parts/rgb_panel/target/wasm32-unknown-unknown/release/rgb_panel.wasm examples/boards/crowpanel/
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/parts/gt911/Cargo.toml
cp examples/parts/gt911/target/wasm32-unknown-unknown/release/gt911.wasm examples/boards/crowpanel/
```

## Browser demo

```sh
tools/setup-crowpanel-web.sh /path/to/www
cd /path/to/www && python3 serve.py 8080
```

Open http://localhost:8080/crowpanel-demo.html and drop a CrowPanel
firmware `.bin` on it (or put `open-solar-esp32-crowpanel.bin` beside the
page first).

## Browser (esp32sim web UI, patch 0042)

The patched esp32sim core also carries a native `crowpanel` board model
(800x480 RGB frame + GT911 at 0x5D/0x14 on I2C0), so the firmware runs in
esp32sim's own web page — no cosim parts involved:

```sh
tools/setup-crowpanel-esp32sim-web.sh            # stage firmware+ROM, build wasm
python3 -m http.server --bind 127.0.0.1 -d ../esp32sim/web 8790
# open http://127.0.0.1:8790/run.html?wasm&fw=crowpanel
```

`--serve` on the setup script serves directly. Loopback-only, no auth:
anyone who can reach the port can fetch the firmware image, so LAN/tailnet
exposure needs a deliberate bind change. Click/drag on the panel is GT911
touch. The firmware `.bin` and mask ROM ELF are local files copied into
`web/wasm/fw/`; neither is committed.

## Notes

- **Core gap (2026-12-09):** the emulator core does not yet emit
  `LcdEvent`s — FEATURES.md says LCD RGB "works" at firmware level but
  frames are not exposed to any consumer. Until the core gains an LCD_CAM
  frame emitter, `part display render` returns nothing (no `DpiFormat`
  has arrived) and the demo page shows only the pre-boot hint. The part,
  the protocol and the `esp-part` hook are staged and ready; this board
  needs no change when the emitter lands.
- The EK9716 driver takes no init sequence (pin-strapped defaults, DE
  mode, 800x480 — see the `rgb_panel` README for the register trace).
  The 15 MHz Elecrow PCLK is below the EK9716 datasheet §6.6.1 minimum
  of 28.2 MHz for 800x480 — flagged, not resolved; it does not gate the
  emulator part, which consumes already-aggregated rows.
- One consumer per LCD_CAM host: do not run a second RGB panel part (or
  `dsi-view`) against the same host at the same time as this board.
