# Phase 1b slice 1 — wasmi parts host + claim router

Plan: `docs/core-speed-plan.md` Phase 1b (3–6 human-weeks):
embed a `wasmi`-based `PART_ABI` host (`--cosim-board`, full
claim router for I2C/GPIO/SPI/UART/DSI/LCD) so
`examples/parts/*.wasm` run unchanged; benchmark panel-part
per-row conversion at 1b start, `wasmtime`/native fast path as
fallback. Exit (1b): parts run unchanged, panel parts included,
at measured throughput.

## Landed (slice 1)

- `tools/esp-parts-host`: wasmi 2 host. Full export surface
  checked at load (missing export refused by name), ABI version
  refused if not 1, shared-buffer protocol per
  `proto/PART_ABI.md` (buffer asked before every use, never
  over-written, over-long return reads as 0, 64 MiB memory cap
  via `StoreLimits`), configure → register, on_pins / on_bus /
  on_message / poll (≤256 drain) / on_input / state / render.
  A trap or undecodable reply fails that part by name; it is
  not called again; a bus transaction it was answering errors
  rather than faking a reply.
- Claim router: exclusive claims checked all-or-nothing at
  registration with the conflict named (I2C address+pads, GPIO
  drive mask, SPI chip-select pad, DSI virtual channel, LCD).
  Routed to the chip: I2C, GPIO drive/pulse (scheduled edges),
  DSI panel events, LCD panel events, SPI claim lookup.
  Recorded but not yet routed: UART, analog, I2S, DVP/CSI
  camera, EN, SPI-master, time, USB host, TWAI, SDIO — the
  part loads and its routed claims work; the bridge logs the
  unrouted kinds at load.
- Bridge: `--cosim-board` now actually loads the board
  (board.json; modules resolved from board dir,
  `ESP_PARTS_DIR`, cwd, or `examples/parts/<stem>` build
  output). I2C parts attach as byte-level `I2cDevice`s
  (transactions assembled, reads fetched in 64-byte
  `continues` chunks — esp32sim's device trait is
  byte-at-a-time and hides `read_len`; a write-only NACK
  cannot be retroactively withdrawn, logged). When a board
  provides I2C parts they replace the native GT911 model.
  Touch input routes to the board `touch` part via
  `part_on_input`; parts poll each run chunk; control-tcp
  `part list/state/input` serve board parts.

## Live proof (VM, Xvfb + lavapipe)

AGC touch firmware + GUI + bridge with
`examples/boards/dsi-touch/board.json` and `gt911.wasm`
(built from `examples/parts/gt911`, 101,872 B) through the
host — no native GT911 in the path:

- Firmware log: `touch: GT911 on I2C addr 0x5d`.
- Scripted tap/drag navigated to the INVERTER detail screen
  (screenshot `esp-live-runs/phase1b/agc-gt911-wasm/`).
- Status bar at capture: `recv 31 · pres 31 · coal 0`
  (identity exact), `input ack 69 err 0`, `parts: display,
  touch`. Bridge guest/wall 0.983× at 30 s, 1,762 DSI frames.
- Lavapipe `--secs` exit segfault is the known pre-existing
  caveat; identity read from the status bar in the capture.

## Panel-part benchmark (the plan's 1b-start gate)

`tools/esp-parts-host/examples/panel_bench.rs`: full-change
1280×800 RGB565 frames into `dsi_panel.wasm` (184,324 B)
through the host (DpiFormat + ≤64 KiB DpiRows pieces +
`part_render` drain), VM, 120 frames:

| dirty rows | wasmi ms/frame | fps |
|---|---|---|
| 100% | 19.92–20.20 | ~50 |
| 25% | 5.72 | 175 |
| 10% | 2.84 | 353 |

Native scalar RGB565→RGBA of the same frame: 4.45–4.62
ms/frame (the bridge/GUI AVX2 path measured 0.517 ms in
Phase 3). Verdict: **wasmi panel parts miss 60 fps at
full-change** (20 ms > 16.7 ms budget) and are fine at
realistic dirty fractions (≤25% rows ≈ 5.7 ms). The plan's
fallback is therefore triggered for the full-change case:
keep the native display path as the panel fast path (already
the case — GUI consumes cosim DsiEvent directly), and treat
`wasmtime` or a native panel-part shim as the priced option
if a board ever needs a wasm panel at sustained full-change
60 fps. I2C/GPIO parts are nowhere near this limit (GT911
live above at 0.983× paced).

## Tests

- esp-parts-host 3/3 (WAT part load/register/bus roundtrip,
  router conflict refusal, missing-export refusal), clippy
  `-D warnings` clean, fmt clean.
- Bridge 32/32 (3 ignored benches), fmt clean; one
  pre-existing clippy warning in shim.rs untouched.
- GUI unchanged by this slice (80/80 at slice 2).

## Remainder, priced (AI hours)

- Slice 2: UART + analog + EN routing (~3–5 h), SPI transfer
  routing through `spi_transfer_pins` (~2–4 h), dirty-row
  diffing for panel parts + render-to-GUI path (~3–5 h).
- Slice 3: I2S/camera/USB/TWAI/SDIO/time claims (~6–10 h,
  gated on esp32sim board callbacks existing per channel).
- Panel fallback if ever needed: wasmtime backend behind the
  same host API (~2–4 h) or native panel shim (~4–8 h).
- Exit (1b) full: every `examples/parts/*.wasm` on its board
  unchanged — slice 1 proves the host/router/GT911/panel
  path; remaining parts land with their claim channels above.
