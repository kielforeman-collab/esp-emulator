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

## Slice 2 — UART + analog + EN, SPI transfers, panel diffing

Landed against the priced scope (UART/analog/EN ~3–5 h, SPI
~2–4 h, panel diffing + render-to-GUI ~3–5 h):

- Claim router: UART pads, analog pads and EN are routed
  (no longer recorded unrouted); exclusive-claim conflicts
  for UART pads (either direction) and analog pads (vs
  another analog claim or another part's GPIO drive) are
  refused at registration with the conflict named. Malformed
  claims refused at load per PART_ABI.md: UART without both
  pads / same pad twice, SPI without chip select, panel
  buffer under 131072, edge_pins buffer under 2581.
  board.json `"RESET": "EN"` pin values land in
  `PartConfig.en_pins`.
- UART (S3): esp32sim `uart_tx` route callback → `UartTx`
  to the part claiming that TX pad (byte pieces, ABI-legal),
  poll right after; `UartRx` from poll queues to the
  `uart_rx` callback on the claimed RX pad at the baud the
  firmware programmed (from the TX route; before any TX the
  baud is unknown and bytes drop, as on a board). 128-byte
  chunking both ways.
- Analog (S3): `AnalogDrive`/`AnalogWave` from a part that
  claimed the pad → `SocBus::analog_set` (Const / Wave
  volts, clamped 3300 mV, wave ≤4096 voltages refused whole
  past that); unclaimed drives dropped and said once; held
  levels re-applied after a chip reset. PART_ABI has no DAC
  channel (analog is part → ADC pad only), so nothing routes
  chip → part here.
- EN (both chips, bridge-level; esp32sim has no EN
  callback): `EnDrive` from an EnClaim part, open-drain
  holder set, scheduled at its `sim_time_ns`; low holds the
  guest (board time advances by wall time while held, parts
  keep polling so a queued release lands), `EnLevel`
  broadcasts to every part, release reboots as from
  power-on and part time restarts. `part_on_pins` now
  carries driven output levels merged over input levels, so
  a watchdog sees its WDI toggles.
- SPI (S3): `spi_transfer_pins` selected-CS mask routes the
  transfer to the claiming part as `SpiTransfer` (bus, tx,
  rx_len); reply pads/truncates to rx_len with 0xFF,
  ack=false and multi-CS and unclaimed CS answer undriven,
  write-only (rx_len 0) needs no reply and is not a failure.
  esp32sim's SpiPins carries pads, not the CS slot or pin
  levels, so `cs_slot`/`pin_levels` are 0 (D/C readers use
  on_pins); cs_active_high manual-CS is not decoded by
  esp32sim's mask (GPIO-low only).
- Panel: `PanelFeed` dirty-row diffing in esp-parts-host —
  only changed rows cross to DSI/LCD panel parts, coalesced
  runs split at 64 KiB, still screen is no call, first frame
  and post-reset frame whole, format on change. Render-to-
  GUI: with a board panel part, control-tcp
  `part display render` serves the part's `part_render`
  bands (the rgba-rows layout the GUI already parses), one
  band per poll, `redraw` handed to the part; generic
  `part <name> render` added. Cosim DsiEvent stays the
  native fast path (slice 1 verdict).

Gated, with evidence (esp32sim-neon = pristine 09d6678 +
patches 0001..0009; no new esp32sim patch needed): ESP32-P4
has no UART board callback/pin-route decode, its
`spi_transfer` carries no CS pads, and `analog_set` is the
trait-default no-op (no ADC model). UART/SPI/analog claims
on P4 log the gate at board load and transfers answer
undriven — never silently dropped or faked. S3 exposes all
three callbacks and routes fully.

### Panel benchmark with diffing

`panel_bench` now feeds through PanelFeed (moving dirty
band, diffing decides what crosses; prime frame untimed),
VM, 120 frames, dsi_panel.wasm 184,324 B:

| dirty rows | slice 1 ms/frame | slice 2 ms/frame | fps |
|---|---|---|---|
| 100% | 19.92–20.20 | 19.67 | 51 |
| 25% | 5.72 | 5.10 | 196 |
| 10% | 2.84 | 2.22 | 451 |
| 5% | — | 1.21 | 823 |
| 1% | — | 0.35 | 2855 |

Full-change still misses 60 fps in wasmi (native display
remains the fast path, as slice 1 concluded); realistic
dirty fractions are 0.35–5.1 ms including the diff itself.

### Live proof (VM, Xvfb + lavapipe; esp-live-runs/phase1b-slice2/)

- Real parts through the host (`channel_proof` example, all
  PASS): mhz19b UartTx read → UartRx 400 ppm, then
  set:co2=1200 → 1200 ppm; tmp123 SPI word 0x0C80 (25 °C),
  warmer → 0x0D00, write-only no-reply; potentiometer
  AnalogDrive GPIO3 1650 → 1980 mV; watchdog EnDrive low at
  3.1 s with release queued 3.3 s; dsi_panel diffed rows
  800/0/80 and render band header 1280×800.
- EN firmware live: test_apps/en_watchdog built for ESP32-P4
  (IDF v5.5.5; this VM has no Xtensa GCC, so no S3 firmware
  builds — UART/SPI/analog firmware-level proof is gated on
  that toolchain, host/bridge proof above stands). Watchdog
  board: EN low at part t=3.000 s, held, released 3.200 s,
  reboot `reset_reason=1 (POWERON)`, repeating; control
  `part wdt state` → `cause=late resets=2`. Caveat: the
  firmware's kick loop does not progress on the P4 model
  (no `kicked` print even with no board), so the trip is the
  startup window, not kick-then-hang.
- CrowPanel GUI (S3, rgb_panel + gt911 + potentiometer +
  mhz19b on console pads): parts loaded with no unrouted
  kinds, `UART0 TX routed to part co2 (baud 115211)`,
  `analog drive applied on GPIO3: Const(1.65 V)`,
  `touch: GT911 on I2C addr 0x5d`, 608 LCD frames at
  0.66×, input ack 165 err 0. Screen itself is black in
  this firmware run (native tap render is equally black —
  pre-existing, also in the gui-b2-slice2 capture).
- AGC GUI regression (P4, dsi board: dsi_panel + gt911):
  tap/drag to INVERTER screen, status `recv 34 · pres 34 ·
  coal 0` (identity exact), `input ack 80 err 0`,
  `parts: display, touch`, guest/wall 0.982× at 30 s,
  1,760 DSI frames. Headless control check: panel-part
  `part display render` band 800 rows with real pixels,
  next poll `ok` (nothing new). Lavapipe `--secs` exit
  segfault is the known pre-existing caveat.

### Tests (slice 2)

- esp-parts-host 7/7 (4 new: UART/analog conflicts,
  malformed-claim refusal, PanelFeed changed rows, 64 KiB
  splitting), clippy `-D warnings` clean, fmt clean.
- Bridge 35/35, 3 ignored benches (3 new channel tests:
  EN open-drain, SPI CS routing, analog clamp), fmt clean;
  the one pre-existing clippy warning in shim.rs untouched.
- No esp32sim patch: callbacks already existed on S3;
  P4 gaps gated above instead of faked.

## Remainder after slice 2, priced (AI hours)

- Slice 3: I2S/camera/USB/TWAI/SDIO/time claims (~6–10 h,
  gated on esp32sim board callbacks per channel; P4
  UART/SPI-pin-decode/ADC callbacks would un-gate slice 2
  channels there, ~3–6 h if wanted).
- S3 firmware-level UART/SPI/analog proof once an Xtensa
  toolchain is available (~1 h: build test_apps for S3, run
  co2/thermometer/analog boards).
- Panel fallback if ever needed: wasmtime backend behind
  the same host API (~2–4 h) or native panel shim (~4–8 h).
- Exit (1b) full: every `examples/parts/*.wasm` on its
  board unchanged — remaining parts land with slice 3
  channels.
