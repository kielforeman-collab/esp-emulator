# dsi-touch — GT911-only board for the native GUI

Loads **only** the GT911 touch part (SDA GPIO7 / SCL GPIO8,
address 0x5D default). No `dsi_panel` part: the native GUI
(`tools/esp-emu-gui`) *is* the DSI panel — it claims DSI virtual
channel 0 itself over `--cosim-tcp`, and a board part claiming vc 0
would fight it (one consumer per virtual channel). The GT911 claims
I2C only, so it cannot fight the GUI's DSI claim.

## Setup

```sh
cargo build --release --target wasm32-unknown-unknown \
  --manifest-path examples/parts/gt911/Cargo.toml
cp examples/parts/gt911/target/wasm32-unknown-unknown/release/gt911.wasm \
  examples/boards/dsi-touch/
```

The module path in `board.json` resolves relative to this
directory, so `gt911.wasm` must sit next to it. The GUI passes
this board by default:

```sh
./tools/esp-emu-gui/target/release/esp-emu-gui \
  --firmware <touch-enabled AGC bin> \
  --board examples/boards/dsi-touch/board.json
```

The firmware must have touch enabled (the AGC build with PR #67,
e.g. `open-solar-esp32-agc-touch.bin`); the pre-touch AGC and Muse
opt bins log `touch: disabled` and will not respond to taps.
