# esp-emu-bridge — Phase 1a bridge slice

Track A core-speed work (`docs/core-speed-plan.md`): a drop-in
replacement core process for `esp-emu-gui`, running firmware on
[esp32sim](https://github.com/mikroverk/esp32sim) (MIT, unmodified,
pinned revision) behind the frozen cosim/control contract
(`docs/protocol-freeze.md`). The GUI needs no changes: point its
`--esp-emu` at this binary.

## Build

esp32sim is a path dependency, checked out beside this repository
at the revision the Phase 0 spike measured:

```sh
git clone https://github.com/mikroverk/esp32sim ../esp32sim
git -C ../esp32sim checkout 09d6678441d15be65fe33c1a1f292c8996dc0d6a
cargo build --release --manifest-path tools/esp-emu-bridge/Cargo.toml
```

Mask ROM ELFs are Espressif's (esp-rom-elfs, Apache-2.0) and are
never vendored. Fetch them with esp32sim's pinned script and point
the bridge at them:

```sh
../esp32sim/tools/fetch-rom-elfs.sh ~/roms   # or any directory
export ESP32SIM_ROM_DIR=~/roms
```

## Run (CrowPanel RGB, the slice's milestone)

```sh
tools/esp-emu-gui/target/release/esp-emu-gui \
  --esp-emu tools/esp-emu-bridge/target/release/esp-emu-bridge \
  --firmware ~/workspace/open-solar-esp32-crowpanel.bin \
  --board examples/boards/crowpanel/board.json
```

The GUI spawns the bridge with the closed core's CLI
(`--chip --firmware --cosim-tcp --control-tcp --net user
[--cosim-board]`). The shim (`src/shim.rs`) converts Intel HEX
firmware to raw, sizes flash to at least the image (our images are
longer than esp32sim's defaults) and PSRAM to the board (S3 8 MiB,
P4 32 MiB), and detects the P4 silicon revision from the merged
image's bootloader header at flash offset 0x2000.

## What is real, what is stubbed

Real in this slice:

- **S3/CrowPanel**: full boot on esp32sim; LCD_CAM RGB frames
  tapped by the board model (`src/main.rs` `CrowPanelBoard`) and
  served over control-tcp `part display render` as the dirty band
  (`ok <hex>`, 8-byte header + RGBA rows, `ok` alone = nothing
  new; `part display input redraw` forces a full frame); GT911
  touch model on I2C (0x5D/0x14, both buses) fed by
  `part touch input down/move/up/tap`; `part list`, `part
  <name> state`, `part clock`, guest `reset`; real-time pacing
  (`--unpaced` to disable).
- **P4/muse**: boots on esp32sim (rev ≥ 3 model + ROM) to the
  DSI-init stall Phase 0 measured; console, clock and reset work.

Stubbed, honestly — not faked:

- **No `DsiEvent`/`LcdEvent` over cosim-tcp.** The cosim server
  does framing + Register/RegisterAck handshake only. RGB pixels
  flow over control-tcp (the GUI's RGB mode skips cosim); P4
  pixels need the MIPI-DSI DPI model, the next Phase 1a slice. A
  DSI-mode GUI registers and receives no frames yet.
- **No P4 GT911** (next slice, with the DSI model).
- **No networking**: `--net user` is accepted for contract
  compatibility and logged as not bridged (P4 EMAC is Phase 1c).
- **No wasm parts host**: `--cosim-board` is accepted and logged;
  display geometry comes from LCD_CAM frames (Phase 1b hosts
  `examples/parts/*.wasm`).

## Tests

```sh
cargo test --release --manifest-path tools/esp-emu-bridge/Cargo.toml
```

Unit tests cover the shim (spawn contract, flash/PSRAM sizing,
HEX conversion, P4 rev detection), dirty-band encoding, the
control-tcp contract replies, and the cosim handshake framing.
