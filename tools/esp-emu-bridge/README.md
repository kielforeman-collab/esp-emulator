# esp-emu-bridge — Phase 1a bridge + DSI slices, Phase 3 display fast path

Track A core-speed work (`docs/core-speed-plan.md`): a drop-in
replacement core process for `esp-emu-gui`, running firmware on
[esp32sim](https://github.com/mikroverk/esp32sim) (MIT, pinned
revision + the local patch set in `patches/esp32sim/`) behind the
frozen cosim/control contract
(`docs/protocol-freeze.md`). The GUI needs no changes: point its
`--esp-emu` at this binary.

## Build

esp32sim is a path dependency, checked out beside this repository
at the revision the Phase 0 spike measured:

```sh
git clone https://github.com/mikroverk/esp32sim ../esp32sim
git -C ../esp32sim checkout 09d6678441d15be65fe33c1a1f292c8996dc0d6a
git -C ../esp32sim apply "$PWD"/patches/esp32sim/*.patch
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
- **P4/muse + AGC**: boot past DSI init on the patched esp32sim
  MIPI-DSI model (`patches/esp32sim/`: DSI host + bridge registers,
  DW-GDMA linked-list scanout from PSRAM, vsync/underrun and DMA
  interrupts). Scanned-out frames stream to the GUI as cosim
  `DsiEvent` format + changed-rows bands (first frame whole,
  ≤64 KiB rows messages), host generic packets as `command`
  events; `part display render` also serves the latest frame.
  Pixels are the guest framebuffer's own bytes — never faked.
  GT911 touch model on I2C (0x5D/0x14, both buses; P4 bus 1 is
  I2C0, where muse/AGC firmware probes) fed by `part touch input
  down/move/up/tap`. AGC logs `touch: GT911 on I2C addr 0x5d` and
  taps navigate its UI; the muse firmware build has touch
  disabled, so muse proves the control path only.

Stubbed, honestly — not faked:

- **No `LcdEvent` over cosim-tcp** (RGB pixels flow over
  control-tcp; the GUI's RGB mode skips cosim). DSI `sim_time_ns`
  is not populated (the GUI decoder does not read it).
- **DSI model limits**: PHY is status-bits only (lock + lane stop
  states once powered; no ULPS/escape signalling), host command
  mode records generic packets and answers reads with zeros (no
  panel reply model), DPI timing is register storage + a frame
  period derived from programmed totals at an assumed 80 MHz
  pixel clock (pacing only), no tearing/partial-update fidelity,
  DW-GDMA executes only linked-list transfers into the bridge
  window (other destinations complete with a decode-error event).
- **No networking**: `--net user` is accepted for contract
  compatibility and logged as not bridged (P4 EMAC is Phase 1c).
- **Wasm parts host (Phase 1b slice 1)**: `--cosim-board`
  loads `examples/parts/*.wasm` through `tools/esp-parts-host`
  (I2C/GPIO/DSI/LCD claim routing; UART/analog/I2S/camera/EN/
  USB/TWAI/SDIO claims recorded unrouted). Board I2C parts
  replace the native GT911 model. See
  `docs/core-speed-phase1b-report.md`.

## Tests

```sh
cargo test --release --manifest-path tools/esp-emu-bridge/Cargo.toml
```

Unit tests cover the shim (spawn contract, flash/PSRAM sizing,
HEX conversion, P4 rev detection), dirty-band encoding, the
control-tcp contract replies, and the cosim handshake + DsiEvent
encoding (format/whole-first-frame/changed-rows/64 KiB chunking).

## Display fast path (Phase 3)

Scanout bytes move guest PSRAM -> cosim queue as one `Arc<[u8]>`
(patch 0004 owned scanout), shared with the control-tcp tap;
tap RGB565->RGBA conversion is lazy (render poll only). The
DsiEvent encoder appends framed messages into one buffer, bands
up to 256 KiB, one socket write per drain. Benchmarks and exit
numbers: `docs/core-speed-phase3-report.md`.
