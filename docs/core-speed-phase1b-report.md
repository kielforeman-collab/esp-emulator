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

## Slice 3 — I2S, camera DVP, time; P4 UART/SPI/I2S-TX; honest gates

Every claim kind now either routes or is gated at board load
with the reason logged — nothing is silently dropped. Routed
new: I2S (S3 both directions, P4 transmit), camera DVP (S3),
time (both chips, bridge-level), and on the P4 the slice-2
gates for UART and SPI are lifted by esp32sim patch 0010.
Gated, with evidence in the load log: CSI, TWAI, USB host,
SPI-master, SDIO and SDIO-host on both chips (no esp32sim
model to route to); DVP and analog on the P4 (camera receiver
and ADC unmodelled); I2S receive on the P4 (I2S1 RX has no
DMA pump, I2S0 unmodelled). No example part claims
spi-master, time, usb-host, sdio or sdio-host, so those gates
are for future parts; the router still validates and
conflict-checks their claims.

### Router (esp-parts-host)

- `unrouted` is gone; load logs print each part's claim kinds.
- Malformed claims refused at load: I2S with no data pad or
  dout == din, DVP data_pins != 8, TWAI missing rx or
  tx == rx, SPI-master without CS, empty claim; SDIO requires
  the part_on_bus ABI, SPI-master/time/SDIO-host require
  part_on_message.
- Conflicts refused named, including a part claiming the
  same channel twice: I2S pad+direction (a part may hold one
  dout and one din pad), DVP pclk exclusive and one per part,
  CSI exclusive, SPI-master CS (also against a plain SPI
  claim's CS) and one per part, USB-host port and one per
  part, TWAI pads, SDIO/SDIO-host one per chip; time may be
  held by several parts but not twice by one.
- Lookups for the bridge: parts_with / has_kind / i2s_out_part
  / i2s_in_part / dvp_part / csi_part / twai_part.

### Bridge

- `gate_reason(chip, kind)` is the single gate table; board
  load logs one line per gated part/kind (plus the P4
  I2S-receive line), e.g. `part ecu twai claim gated on
  esp32p4: esp32sim has no TWAI controller model (clock-gate
  names only)`. Messages for gated kinds are dropped and
  said once, never faked.
- I2S: format sent on change, matched by claimed pad against
  the decoded dout/din pad; TX PCM forwarded in whole-frame
  pieces of at most 4096 B; RX samples from the part are
  converted from the claimed container width to [i16; 2] and
  pushed through `i2s_input`. Capture is switched on only
  when the board has I2S claims.
- DVP: `DvpFormat` on capturing change with a session counter
  (xclk_hz = 0 — the bridge does not decode the camera clock
  divider, and says so rather than guessing); CamFrame pieces
  are assembled in order, validated against the DVP claimant,
  queued at most 4 deep (oldest dropped) for the LCD_CAM DMA
  pull.
- Time: guest time advances only through TimeGrant budgets
  (least holder wins, chunked to 8 ms of guest time via
  `run_until_cycle`); exhaustion polls parts, sends
  TimeWaiting once per stop, and waits. No example part
  claims time, so this path is unit-covered only, not
  live-proven.
- P4 board hooks from patch 0010: UART TX/RX by pad, SPI
  transfers by chip select, I2S1 TX capture.

### esp32sim patch 0010

`0010-board-channels-i2s-camera-p4-uart-spi.patch` (8 files):
`I2sPortState` + `SocBus::i2s_ports/i2s_capture/i2s_tx_take/
camera_capturing`; opt-in raw I2S TX capture in esp-periph
(whole DMA frames, 256 KiB ring, off by default); S3 I2S0/1
state (SD signals 25/30, IDF v5.5.5 gpio_sig_map.h) and
camera_capturing from LCD_CAM; P4 UART pad routing (signals
10+3·port, native U0 pads GPIO37/38), GPSPI2 pin decode
(CK/Q/D/CS signals 53/54/55/62–67, software CS from GPIO
output state), I2S1 state (SD signal 34) + TX capture.
Verified 2026-12-14: pristine 09d6678 + 0001–0009 (fetched
from main; the local tree's 0007 was stale) + 0010 applies
clean and matches the build tree byte-for-byte except the
0006 SMP-stats lines the local build tree lacks; esp-periph
149/149 and esp32p4 50/50 lib tests on that stack, clippy
`-D warnings` clean on esp-soc/esp-periph/esp32s3/esp32p4.

### Exit inventory — all 29 parts

`part_inventory` example loads every board (plus
analog/thermistor.json and sc101iot on a temporary board —
it has no board file) and prints claim kinds; all 29 wasm
parts load unchanged. panel_common is a library, no wasm.

| part | kinds | board(s) | routed / gated |
|---|---|---|---|
| bmi270 | i2c | mosaico | routed |
| bq27220 | i2c | mosaico | routed |
| co5300 | spi, gpio | mosaico | routed (S3; P4 SPI by CS) |
| cst9220 | i2c, gpio | mosaico | routed |
| dht22 | gpio, gpio | dht | routed |
| dsi_panel | dsi | dsi | routed |
| eeprom93c46 | spi, gpio, gpio | eeprom | routed |
| es8311 | i2c, i2s | mosaico | i2c routed; i2s dout52/din40 routed S3, TX-only P4 |
| gt911 | i2c | crowpanel, dsi, dsi-touch | routed |
| inmp441 | i2s | audio | routed S3; RX gated P4 |
| ky040 | gpio | encoder | routed |
| max98357a | i2s | audio | routed S3 + P4 TX |
| mhz19b | uart | co2 | routed S3 + P4 (patch 0010) |
| mosaico_interact | i2c, gpio, analog | mosaico | analog gated P4 |
| ntc_thermistor | analog | analog/thermistor | routed S3; gated P4 |
| obd2 | twai | obd2 | routed both chips (patch 0015) |
| ov2640 | i2c, dvp | camera, camera-p4 | dvp routed S3; gated P4 |
| ov5647 | i2c, csi | camera-p4 | csi routed P4 (patch 0016); gated S3 |
| potentiometer | analog | analog | routed S3; gated P4 |
| pushbutton | gpio | button, oled | routed |
| rgb_panel | lcd, gpio | crowpanel | routed |
| sc101iot | i2c, dvp | (no board file) | dvp routed S3; gated P4 |
| sg90 | gpio | servo | routed |
| sht31 | i2c | sensor | routed |
| ssd1306 | i2c | oled | routed |
| tmp123 | spi | thermometer | routed S3 + P4 by CS |
| vs1838b | gpio | ir | routed |
| watchdog | gpio, en | watchdog | routed |
| ws2812 | gpio | ws2812 | routed |

27 of 29 parts run fully routed on their board's chip (26 of
29 after slice 3; obd2 un-gated by patch 0015 below);
ov5647 loads with its CSI claim gated (its I2C side still
routes), and the P4 gates above apply when those boards are
run on the P4.

### Live proof (VM; esp-live-runs/phase1b-slice3/)

- channel_proof (real wasm, host-driven): all channels PASS.
  I2S inmp441 16k/2ch/32b -> 17,920 B in 100 ms, 6,674
  nonzero; max98357a state playing=true, 500 Hz, -9 dBFS.
  DVP ov2640: SCCB QVGA program + capturing session 1 ->
  153,600 B 320x240 frame. TWAI obd2 part side: PID 0x0C ->
  id 0x7e8, 3000 rpm. Mosaico 6 parts load; camera-p4 claims
  load.
- P4 firmware (IDF v5.5.5, esp32p4): uart_mhz19b on a P4-pin
  co2 board (TX33/RX32): `UART1 TX routed to part co2`,
  three reads `co2=400 crc=ok`, done; guest/wall 1.000x.
  Decoded baud reads 14400 for a 9600 guest setting — the
  divider decode assumes the 20 MHz default source clock;
  routing is unaffected, the number is reported, not hidden.
- spi_tmp123 on thermometer board: `SPI2 transfer routed to
  part thermometer by chip select`; polling and interrupt
  reads raw=0x0C80 t=25.0000. The DMA read returns 0x0000
  and the firmware's SPI3 leg then spins (GPSPI3 is not
  modelled; guest 4.178 s / wall 20 s) — pre-existing
  esp32sim limits, not slice-3 regressions.
- i2s_amp (new test firmware, I2S1 TX 16k/2ch/16b, DOUT
  GPIO6) on audio board: RX gate logged at load, `I2S1 TX
  format to part amp: 16000 Hz 2ch 16bit`, PCM delivered
  (296 B first delivery), 200 rounds written, done, 1.000x.
- Gate logs verified live on P4: obd2/twai, camera-p4
  dvp+csi, analog — exact lines in gate-*.log.
- AGC GUI regression (dsi board, agc-touch firmware, 45 s):
  GT911 found on I2C 0x5d, 2,360 DSI frames in 40 s guest
  39.456 s / wall 40 s = 0.986x; status bar recv 38 = pres
  38, coal 0 — identity exact. Lavapipe `--secs` exit
  segfault (139) is the known pre-existing caveat.
- CrowPanel GUI (S3, 40 s): GT911 found, analog drive on
  GPIO3, UART0 TX routed to co2 part, 646 LCD frames, guest
  0.700x; screen black and recv 0 / pres 1 / coal 0 as in
  slice 2 (pre-existing).

### Tests (slice 3)

- esp-parts-host 9/9 (2 new: slice-3 conflicts, malformed
  claims), clippy `-D warnings` clean, fmt clean.
- Bridge 36/36, 3 ignored benches (1 new: gate table by
  chip), fmt clean; the one pre-existing clippy warning in
  shim.rs untouched.
- esp32sim patch 0010 stack: esp-periph 149/149, esp32p4
  50/50; clippy clean on the four touched crates.

## Slice 3 remainder — TWAI controller (patch 0015, 2026-12-14)

The gated TWAI claim now routes on both chips; obd2 is the
27th fully routed part, ov5647 (CSI) the only gated one left.

### esp32sim patch 0015

`0015-twai-controller.patch` (8 files, +924/−3): shared
classic-CAN model `esp-periph/src/twai.rs` (SJA1000-style
PeliCAN register file as the ESP TWAI is: MOD/CMR/SR/IR/IER/
BTR0/BTR1/ALC/ECC/EWL/RXERR/TXERR/RMC/RBSA/CDR, ACR/AMR
acceptance filter single + dual, TX/RX buffer window;
offsets and bits from IDF v5.5.5 twai_reg.h / twai_ll.h,
cited in the code), `TwaiPortState` + defaulted
`SocBus::twai_ports/twai_tx_take/twai_receive/
twai_receive_error/twai_set_bus_ack` in esp-soc, mounts:
S3 one controller at 0x6002B000 IRQ source 37, signal 116,
APB 80 MHz source; P4 TWAI0/1/2 at
0x500D7000/8000/9000 IRQ sources 40/41/42, signals
80/83/86, XTAL 40 MHz source (IDF v5.5.5 reg_base.h /
interrupts.h / gpio_sig_map.h). Bitrate decodes as
source / (brp x (1+tseg1+tseg2)), brp = 2x(field+1).
Transmission completes after the frame's wire time
(47+8·dlc bits standard, 67+8·dlc extended, no stuff
bits); no acknowledgement in normal mode is an ACK error
(ECC other/ACK-slot, BEI, TEC += 8, automatic retry),
single-shot frees the buffer with TCS clear, TEC > 255 is
bus-off (forced reset mode, TEC reads 128) with the
128x11-bit recovery sequence on leaving reset; receive
runs the acceptance filter into a 64-frame FIFO (overrun
sets DOS/MS/DOI), listen-only freezes the error counters,
self-test/self-reception and abort are modelled, config
registers write only in reset mode. Idle cost is zero: the
device reports no clock domain and no deadline until a
transmission or recovery is pending.

Honest stubs, labelled in the model header: no arbitration
between simultaneous transmitters (a board-reported loss
via `arbitration_lost` restarts the frame; nothing
generates one), no bit stuffing/CRC/form error generation
(error frames arrive only when a part injects one or an FD
frame reaches the classic controller), no sample-point or
synchronisation modelling, SR.RS never set, RBSA reads 0
(the IDF HAL does not support it either), P4
standby/timestamp/idle registers from 0x80 are register
RAM, CAN FD is not modelled (the S3/P4 controllers are
classic-only in hardware too).

### Bridge + parts host

- `gate_reason` no longer gates `twai` on either chip; the
  remaining gates are CSI/USB-host/SPI-master/SDIO/SDIO-host
  both chips and P4 analog/I2S-RX/DVP.
- A claim resolves to the controller whose RX pad the GPIO
  matrix routes from the claim's rx_pin (TX pad checked when
  named). `TwaiBus` goes to the part on resolve and on every
  online/listen-only/bitrate change; completed transmissions
  go as `TwaiTx` with the acknowledgement the bus gave;
  `TwaiRx` injects at its scheduled start-of-frame plus the
  wire time, through the acceptance filter; an FD frame or
  the error flag injects a bus error. A non-silent claim
  acknowledges its controller; silent or unresolved leaves
  it alone on the bus (ACK errors, TEC climb, bus-off).
  Scheduled TwaiRx drop on chip reset, per proto.
- While a claim is unresolved or its controller off the
  bus the bridge runs 10k-insn chunks instead of 2M, so
  resolution and acknowledgement land between chunks
  before the guest transmits — at 2M a sleeping guest's
  whole 200 ms transmit timeout of ACK-error retries
  elapsed inside one chunk (first read timed out, TEC 6).
- Parts host: `twai_claims()` / `twai_claim(part, rx_pin)`
  lookups beside `twai_part`; load validation and TWAI pad
  conflict checks unchanged. channel_proof wording updated
  (part side; firmware exchange is the bridge run below).

### Live proof (VM, 2026-12-14)

P4 firmware `test_apps/twai_obd2` built with ESP-IDF
v5.5.5 for esp32p4 (stock `esp_driver_twai`, TX GPIO4 /
RX GPIO5, 500 kbit/s), bridge `--chip esp32p4
--cosim-board examples/boards/obd2/board.json`, real
obd2.wasm part. Exact lines (guest console is duplicated
by the bridge's two console drains; counts below are
unique):

```
[parts-host] loaded part ecu (obd2) ...: 1 claim(s), kinds: twai
[bridge] TWAI bus to part ecu: controller 0 online=true listen_only=false bitrate=500000
[bridge] TWAI0 TX id=0x7df ... data=[02, 01, 0c, 00, 00, 00, 00, 00] acked=true -> part ecu
[bridge] TWAI0 RX id=0x7e8 ... data=[04, 41, 0c, 0d, 48, 00, 00, 00] -> FIFO
OBD2: read=0 from=7e8 rpm=850
OBD2: read=1 from=7e8 rpm=850
OBD2: read=2 from=7e8 rpm=850
OBD2: tec=0 rec=0
TWAI_OBD2: done
```

Then `part ecu input set:rpm=3000` on control-tcp answered
`ok` and the next exchange was TX 0x7df / RX 0x7e8
`[04, 41, 0c, 2e, e0, 00, 00, 00]`, firmware `RPM: 3000`:
4 TX and 4 RX frames total, 3 reads at the part's 850 rpm
default, 1 at 3000 after the control input, error counters
0/0. S3 has no Xtensa toolchain on this VM, so its proof is
bus-level: a unit test programs the IDF register sequence
at 0x6002B000 (500 kbit/s from APB), transmits 0x7DF,
checks TI + the IRQ line, injects 0x7E8 and checks RMC and
the RX buffer; the P4 has the same test on TWAI1.

### Tests (TWAI)

- esp-periph 156/156 (7 new TWAI model tests: wire-time
  completion exact at 111 bits/500 kbit/s, filter/FIFO/
  release, single+dual filters, no-ack retry to bus-off to
  recovery, single-shot/self-test/abort, overrun/error/
  extended/remote, config-only-in-reset + listen-only).
- esp32p4 59/59, esp32s3 173/173 (1 new bus-level TWAI
  test each). esp-soc 623/630: the 7 failures are
  `nat::tests` UDP tests failing `PermissionDenied` binding
  sockets in this sandbox, unrelated to TWAI.
- esp-parts-host 9/9, bridge 38/38 + 3 ignored (2 new:
  claim resolution by routed pads, frame conversion/FD
  refusal; gate table updated). channel_proof: all
  channels PASS, TWAI part-side line now un-gated wording.
- Clippy `-D warnings` clean on esp-periph/esp-soc/
  esp32p4/esp32s3 and esp-parts-host; bridge keeps the one
  pre-existing shim.rs clippy warning, untouched. fmt clean
  on bridge + parts-host (2 pre-existing EMAC hunks in
  main.rs reformatted by the current rustfmt).
- Patch 0015 verified applying byte-for-byte onto the
  pre-change esp32sim tree (all 8 files cmp-identical to
  the build tree). Pristine 09d6678 + 0001–0015 was not
  re-verified from a fresh clone: a new clone this session
  tripped the execution-risk check and was abandoned
  untouched, so the stack claim rests on the local tree
  carrying 0013/0014 (lacking 0006 SMP lines and 0009/0011
  x64 files, which do not touch the TWAI files), same
  caveat shape as 0011/0013/0014.

## Slice 3 remainder — MIPI CSI host (patch 0016, 2026-12-14)

The gated CSI claim now routes on the P4; ov5647 is the
28th fully routed part. Recount exact: 29 wasm parts
(panel_common is a library), 28 fully routed on their
board's chip; the remaining partials are P4-specific gates
on boards whose chip is the S3 (analog, I2S RX, DVP), plus
USB-host/SPI-master/SDIO/SDIO-host claim kinds no example
part claims.

### esp32sim patch 0016

`0016-esp32p4-mipi-csi-host.patch` (7 files, +332/−4): P4
CSI host + bridge (`esp32p4/src/csi.rs`, new; host
0x5009F000, bridge +0x800, IRQ sources 85/87; IDF v5.5.5
mipi_csi_{host,bridge}_struct.h, mipi_csi_*_ll.h). PHY
power/reset with stop-state readback, lanes (n_lanes =
lanes−1), bridge enable/geometry/byte-endian, bridge
interrupt raw/clr/ena. esp-soc hooks
`BoardModel::csi_frame` / `SocBus::csi_capturing`
(defaulted). DW-GDMA: a shadow transfer sourced at the
bridge window (0x50104000) completes only with a sensor
frame in hand (1 ms retry), landing it verbatim
(byte-swapped per word when programmed). Honest stubs,
labelled in the header: D-PHY signalling/ULPS/deskew,
CSI-2 packet framing (ECC/CRC neither generated nor
checked, host fatal interrupts never raise), virtual
channels, scrambling, ISP colour management, line-level
flow control — frames move whole, paced by the sensor.

### Bridge

- `gate_reason`: `csi` routes on esp32p4, gated on esp32s3
  (no CSI host there). Remaining gates: USB-host/
  SPI-master/SDIO/SDIO-host both chips; P4 analog/I2S-RX/DVP.
- CamFrame assembly is per claim kind: DVP frames queue for
  `camera_frame`, CSI frames for `csi_frame` (both boards'
  BoardModel impls); `CsiFormat` (capturing, lanes, session)
  goes to the claimant on change, mirroring DvpFormat.
- Found and fixed en route: the format-notify blocks bound
  the router lock guard in an `if let` scrutinee, which in
  edition 2021 lives through the body — re-locking inside
  deadlocked the bridge on first boot with a CSI board.
  The DVP block had the same latent shape; both now bind
  the index first.

### Live proof (VM, 2026-12-14)

P4 firmware `test_apps/camera_part` built with ESP-IDF
v5.5.5 (stock `esp_driver_cam` CSI controller, 320x240
RAW8, two lanes, 200 Mbit/s/lane), bridge `--chip esp32p4
--cosim-board examples/boards/camera-p4/board.json`, real
ov5647.wasm + ov2640.wasm parts. The firmware is a CSI-only
variant of the test app (DVP/JPEG phases dropped — DVP is
gated on P4 — and one DVP config field the IDF v5.5.5
header lacks removed); the CSI phase is the test app's own.
Exact lines (console duplicated by the bridge's two drains;
unique counts):

```
[parts-host] loaded part csi (ov5647) ...: 2 claim(s), kinds: i2c, csi
[bridge] part camera dvp claim gated on esp32p4: ...
[bridge] CSI capturing=false lanes=1 session 0 to part csi
OV5647: id=5647
CSI frame 0: size=76800 bars ok
CSI frame 1: size=76800 bars ok
CSI frame 2: size=76800 bars ok
CAMERA_PART PASSED
```

Frame stats: 3 frames, 76,800 B each (320x240 RAW8 GBRG),
colour bars verified by the firmware at bar centres, SCCB
probe id 0x5647 over the part's I2C claim. Log:
`esp-live-runs/csi/bridge.log`.

### Tests (CSI)

- esp32p4 63/63 (4 new: HAL bring-up capturing on two
  lanes, bridge interrupt raise/clear, byte-swap/lanes,
  bus-level shadow transfer waits for a frame then lands
  it with BLOCK_TFR_DONE | DMA_TFR_DONE). Clippy
  `-D warnings` clean esp32p4 + esp-soc.
- Bridge 38/38 + 3 ignored (gate table updated: csi routed
  P4 / gated S3); esp-parts-host 9/9. channel_proof
  camera-p4 wording updated (csi routed, dvp gated).
- Patch 0016 verified applying byte-for-byte onto the
  pre-change esp32sim tree (all 7 files identical).
  Pristine 09d6678 + 0001–0016 not re-verified from a
  fresh clone (execution-risk approval needed), same
  caveat shape as 0011/0013/0014/0015.


## Slice 3 remainder — USB host async queue (patch 0017, 2026-12-14)

The gated usb-host claim now routes on both chips. Recount
exact: 30 wasm parts (panel_common is a library; usb_host is
new with this slice), 29 fully routed on their board's chip;
the remaining partials are P4-specific gates on boards whose
chip is the S3 (analog, I2S RX, DVP), plus SPI-master/SDIO/
SDIO-host claim kinds no example part claims. The part is
the host, the chip the device: it enumerates the firmware's
USB device itself and runs every transfer.

### esp32sim patch 0017

`0017-usb-host-async-queue.patch` (4 files, +843/−45). The
cable (`esp-periph/src/usb_otg/link.rs`) carried one request
at a time for the synchronous script host; it now also
carries one tagged transfer per endpoint at once
(`submit_tagged`; completions queued oldest-first with tag
and bytes-sent; `cancel_tag`; partial IN data on
Cancelled/Disconnected), transactions wire-serialized and
frame-budgeted exactly as before, NAK retry at the next
(micro)frame. The script host's one-at-a-time `submit` is
unchanged. New `esp-soc/src/usb_host/queue.rs` is the async
queue the proto describes: it powers the port, debounces a
pull-up (100 ms), resets the bus and reports UsbLink
attached at the reset's speed; transfers queue per endpoint
in order, different endpoints side by side, up to 64
waiting, timeout from submission (0 = until detach), every
transfer answered exactly once (Ok/Stall/Timeout/NoDevice/
Overflow/Refused — malformed, duplicate-id and over-cap
refused, detached NoDevice). Endpoint packet sizes are
snooped from the descriptors the part reads (EP0 from the
device descriptor, bulk/interrupt from the configuration);
its SET_CONFIGURATION and CLEAR_FEATURE(ENDPOINT_HALT)
reset data toggles. Only port 0 is modelled (S3 full-speed,
P4 high-speed DWC2; the P4 full-speed controller has no
model), so a claim on another port gates at board load and
its transfers are refused, said once. Honest stubs: no
suspend/resume/remote-wakeup from the part, isochronous
served like bulk with none of its timing, no hubs, cable
never pulled except by the firmware detaching or a chip
reset (which cycles VBUS and re-enumerates).

### Bridge, SDK, example part

- `gate_reason`: usb-host routes both chips; remaining
  gates SPI-master/SDIO/SDIO-host both chips, CSI/DVP/analog
  per chip as before. The bridge attaches the cable on first
  service, submits due UsbTransfers, delivers UsbLink/
  UsbResult to the claimant, answers unclaimed/unmodelled-
  port transfers Refused, and resets the queue on chip reset
  (transfers NoDevice, detached, VBUS cycle).
- esp-part SDK gains the USB surface: `usb_host(port)`
  claim, `Device::on_usb_link`/`on_usb_result`,
  `usb_transfer(...)` from poll.
- New example part `examples/parts/usb_host` (174,804 B
  wasm) + `examples/boards/usb-host`: enumerates the device
  (device descriptor, SET_ADDRESS, configuration,
  SET_CONFIGURATION), then pings the first bulk OUT/IN pair;
  state shows stage/speed/VID:PID/endpoints/received;
  `part host input ping` repeats the exchange.

### Live proof (VM, 2026-12-14)

ESP-IDF v5.5.5 `tusb_serial_device` (TinyUSB CDC-ACM echo)
built for ESP32-P4, bridge `--chip esp32p4 --unpaced
--cosim-board examples/boards/usb-host/board.json`, real
usb_host.wasm. Exact lines:

```
[parts-host] loaded part host (usb_host) ...: 1 claim(s), kinds: usb-host
[bridge] usb-host claim by part host: cable attached on port 0, part enumerates the device
I (42) TinyUSB: TinyUSB Driver installed on port 1
[bridge] usb-host link attached (Some(High)) to part host
[bridge] usb-host transfer 1 Ok: 18 bytes in, 0 sent
[bridge] usb-host transfer 4 Ok: 75 bytes in, 0 sent
[bridge] usb-host transfer 6 Ok: 0 bytes in, 28 sent
[bridge] usb-host transfer 7 Ok: 28 bytes in, 0 sent
part host state => ok config=1 endpoints=0x81/3:8 0x02/2:512 0x82/2:512
  pid=0x4001 received=ping from the usb_host part sent=28
  speed=2 stage=Done vid=0x303a
```

Enumeration exact: VID 0x303a PID 0x4001, configuration 1,
interrupt IN 0x81 (8 B), bulk OUT 0x02 / IN 0x82 (512 B,
high speed), 28-byte ping echoed by the CDC firmware.
Log: `esp-live-runs/usb-host/bridge.log`. S3 has no Xtensa
toolchain on this VM, so its proof is the queue's fake
full-speed device tests plus the DWC2 register tests; the
S3 cable is the same link code at full speed.

### Tests (USB host)

- esp-soc queue 2/2 new (fake full-speed device:
  NoDevice/Refused before attach, debounce+reset attach,
  descriptor enumeration with MPS snooping, SET_CONFIGURATION,
  bulk OUT+IN side by side past NAKs; timeout, detach
  answering every transfer with the link event first).
  esp-periph 156/156, esp32p4 63/63, esp32s3 173/173.
  Clippy `-D warnings` clean esp-periph + esp-soc.
- Bridge 38/38 + 3 ignored (gate table: usb-host routed);
  esp-parts-host 9/9; usb_host part 1/1 (enumeration state
  machine against canned results); esp-part tests pass, its
  one clippy error (`manual_is_multiple_of`, line 557) is
  pre-existing on this toolchain and untouched.
  channel_proof: all channels PASS, USB part-side line added.
- Patch 0017 verified applying byte-for-byte onto the
  pre-change tree (4 files cmp-identical). Pristine 09d6678
  + 0001–0017 not re-verified from a fresh clone
  (execution-risk approval needed), same caveat shape as
  0011/0013/0014/0015/0016.

## Remainder after slice 3, priced (AI hours)

- TWAI depth beyond patch 0015: bit-level arbitration and
  stuff/CRC/form error generation between simultaneous
  transmitters (~4–8 h), CAN FD controller for parts that
  claim it (~6–10 h; no example part does), TWAI on
  ESP32-C3/C6 mounts (~1–2 h; the bridge runs S3/P4 only).
- CSI depth beyond patch 0016: D-PHY/ULPS states, CSI-2
  packet ECC/CRC error injection, ISP colour management
  (~4–8 h together, gated on firmware need). P4 LCD_CAM
  DVP receiver remains the camera gap (~4–6 h, below).
- USB depth beyond patch 0017: P4 full-speed controller
  (port 1) model (~3–5 h), suspend/resume/remote-wakeup
  from the part (~1–2 h), isochronous scheduling (~2–4 h);
  SPI slave model (~3–5 h); SDIO function attach
  CMD52/53 (~3–5 h) and SDIO slave controller (~4–6 h). No
  example part needs these yet.
- P4: LCD_CAM camera receiver (~4–6 h), GPSPI3 +
  SPI DMA-to-board path (~2–4 h), UART baud source-clock
  decode (~1 h), HP continuous/DMA ADC (~3–5 h), I2S2
  (~1–2 h).
- S3 firmware-level proof once an Xtensa toolchain is
  available (~1–2 h: I2S/DVP/UART/SPI/analog boards).
- Time-claim live proof needs a part that claims time
  (~1 h with a WAT test part).
- Panel fallback if ever needed: wasmtime backend behind
  the same host API (~2–4 h) or native panel shim (~4–8 h).

## Slice 3 remainder — P4 ADC + I2S RX (patch 0018, 2026-12-14)

The analog claim and I2S receive now route on the P4 too.
Recount exact: 30 wasm parts, 29 fully routed on their
board's chip; the remaining partial is the P4 DVP gate
(camera-p4 board), plus SPI-master/SDIO/SDIO-host claim
kinds no example part claims. CSI stays gated on S3, DVP
on P4; analog and I2S route on both chips.

### esp32sim patch 0018

`0018-esp32p4-adc-i2s0-rx.patch` (7 files, +408/−52). New
`esp32p4/src/adc.rs`: LP_ADC at 0x50127000, the RTC SAR
controller stock `adc_oneshot` drives (the HP digital ADC
at 0x500DE000, continuous/DMA, stays register RAM and is
labelled unmodelled). Both units: meas/atten/reader
registers, ADC1 ch0–7 = GPIO16–23, ADC2 ch0–5 =
GPIO49–54 with pad bitmap and attenuation field shifted
by 2, conversion on START rising edge, DONE bit, LP_ADC
IRQ source 9 while done + int_en, data-invert bits,
lowest set pad wins, undriven pad reads 0. Calibration:
IDF v5.5.5 `curve_fitting_coefficients.c` version-1
two-term coefficients, default zero-eFuse point digi
2300/2300/2350/2350 at 600/800/1200/2300 mV for
attenuations 0–3, both units — a driven voltage reads
back through the firmware's own calibration. I2S0 is
modelled beside I2S1, both ports TX and RX:
HP_SYS_CLKRST PERI_CLK_CTRL11–17 decoded for all four
directions, RX samples scatter via the AHB-GDMA IN chain
(EOF length writeback + IN_SUC_EOF), reboot carries both
RX inputs and the analog drives. The v2 receiver also
stopped refusing the default A-law PCM config while
PCM_BYPASS is set — IDF leaves it that way, and the old
refused-mask would have dropped every stock RX stream.
I2S2 remains unmodelled.

### Bridge and boards

- `gate_reason`: analog routes on P4; remaining gates are
  SPI-master/SDIO/SDIO-host both chips, CSI on S3, DVP on
  P4. The P4 I2S-receive gated log is gone.
- Deadlock fix found by the live proof: the RX-format
  lookup held the router lock guard in the `if let`
  scrutinee through the block, deadlocking the board-name
  lookup inside (same bug class as the CSI slice). Bound
  first now.
- New board `examples/boards/analog-p4`: potentiometer
  wiper on GPIO20 (ADC1 channel 4), knob at 1650 mV,
  `part knob input more` -> 1980 mV. The audio board
  (mic SD GPIO7, amp DIN GPIO6) is unchanged and now
  works on the P4, since `i2s_echo` uses I2S_NUM_0.

### Live proof (VM, 2026-12-14)

ESP-IDF v5.5.5 `adc_oneshot` and `i2s_echo` built for
ESP32-P4, bridge `--chip esp32p4 --unpaced`, real part
wasm. Exact lines:

```
[bridge] analog drive applied on GPIO20: Const(1.65 V)
ADC_ONESHOT: gpio=20 unit=1 channel=4
ADC: read=0 raw=1685 mv=1650
ADC_ONESHOT: done
(part knob input more -> ok millivolts=1980 position=60)
ADC: raw=2023 mv=1980

[bridge] I2S0 RX format to part mic: 16000 Hz 2ch 32bit
[bridge] I2S0 TX format to part amp: 16000 Hz 2ch 32bit
I2S_ECHO: started rate=16000 bits=32 slots=2
I2S_ECHO: tone=440 Hz peak=-12 dBFS silent=0 ms
```

1650 mV and 1980 mV read back exact through the
firmware's calibration; the mic's 440 Hz −12 dBFS tone
echoes with 0 ms silence (first report 435 Hz / 10 ms
while the stream filled). Logs:
`esp-live-runs/adc-i2s-p4/{adc,adc-more,i2s}.log`.

### Tests (P4 ADC + I2S RX)

- esp-periph 158/158 (+P4 calibration round-trip, +v2 PCM
  bypass), esp32p4 66/66 (+LP_ADC oneshot both units,
  +I2S clock decode, +I2S0 RX DMA scatter), esp32s3
  173/173. Clippy `-D warnings` clean esp-periph +
  esp32p4 (all targets).
- Bridge 38/38 + 3 ignored (gate table: analog routed on
  P4); esp-parts-host 9/9; channel_proof all PASS with
  the analog-p4 line (GPIO20 = 1650 mV). Bridge clippy:
  one pre-existing warning untouched.
- Patch 0018 verified applying byte-for-byte onto the
  pre-change tree (7 files cmp-identical). Pristine
  09d6678 + 0001–0018 not re-verified from a fresh clone
  (execution-risk approval needed), same caveat shape as
  0011/0013/0014/0015/0016/0017.

## Slice 3 remainder — P4 LCD_CAM DVP receiver (patch 0019, 2026-12-14)

The dvp claim now routes on the P4 too — the last
P4-specific gate. Recount exact: 30 wasm parts, 29 fully
routed on their board's chip (ov2640 and sc101iot dvp
included on both chips now); the only remaining partial
is CSI gated on S3 (no CSI host there), plus
SPI-master/SDIO/SDIO-host claim kinds no example part
claims. No P4-specific gate remains.

### esp32sim patch 0019

`0019-esp32p4-lcd-cam-dvp.patch` (5 files, +377/−2). New
`esp32p4/src/lcd_cam.rs` models the camera side of LCD_CAM
(0x500DC000, IRQ source 36; register layout from IDF
v5.5.5 hw_ver3 lcd_cam_reg.h, matching the S3's):
CAM_CTRL/CAM_CTRL1 with self-clearing CAM_UPDATE,
CAM_RESET and CAM_AFIFO_RESET, LC_DMA interrupt
raw/enable/status/clear, and frame delivery mirroring the
S3's `dma_cam_step` — sensor VSYNC precedes capture,
CAM_VSYNC_INT at each frame boundary, the frame scatters
through the AXI-GDMA IN chain bound to trigger 0
(SOC_GDMA_TRIG_PERIPH_CAM0 on SOC_GDMA_BUS_AXI,
gdma_channel.h), GDMA EOF at the next VSYNC when
CAM_VS_EOF_EN is set (cam_hal.c always sets it) or after
CAM_REC_DATA_BYTELEN + 1 bytes, CAM_BIT_ORDER byte
reversal. Capture gates on the module clock (HP_SYS_CLKRST
PERI_CLK_CTRL119 REG_CAM_CLK_EN, cam_ll_enable_clk);
`SocBus::camera_capturing`/`camera_frames` now answer on
P4. Not modelled: the LCD side (RGB/I80 registers are
register RAM), the RGB/YUV converter, 16-bit data width
and VH/DE mode (frames dropped and counted, as on S3),
PCLK/VSYNC/HREF pin signalling and inversion, the VSYNC
filter, line interrupts, XCLK generation.

### Bridge

- `gate_reason`: dvp routes on both chips; remaining
  gates are SPI-master/SDIO/SDIO-host both chips and CSI
  on S3.
- Bug found by the live proof: `DsiPanelBoard` (the P4
  board model) never implemented `camera_frame`/
  `camera_dvp_pins` — only the S3's CrowPanelBoard did —
  so assembled DVP frames queued and were never pulled.
  Both added, mirroring the S3 board.
- `test_apps/camera_part`: dropped the
  `output_data_color_type` config field the IDF v5.5.5
  DVP header no longer has, so the full app (DVP + JPEG +
  CSI phases) builds as-is; the CSI slice had built a
  local CSI-only variant instead.

### Live proof (VM, 2026-12-14)

P4 firmware `test_apps/camera_part` built with ESP-IDF
v5.5.5 (stock `esp_driver_cam` DVP + CSI controllers,
320x240 RGB565 low-byte-first on DVP, RAW8 on CSI),
bridge `--chip esp32p4 --unpaced
--cosim-board examples/boards/camera-p4/board.json`, real
ov2640.wasm + ov5647.wasm parts. Exact lines (console
duplicated by the bridge's two drains; unique counts):

```
OV2640: pid=26 ver=42
DVP frame 0: size=153600 bars ok
DVP frame 1: size=153600 bars ok
DVP frame 2: size=153600 bars ok
OV2640: jpeg ok
JPEG: no picture shown, skipped
OV5647: id=5647
CSI frame 0: size=76800 bars ok
CSI frame 1: size=76800 bars ok
CSI frame 2: size=76800 bars ok
CAMERA_PART PASSED
```

Frame stats: DVP 3 frames, 153,600 B each (320x240
RGB565), colour bars verified by the firmware at bar
centres; JPEG phase skipped as designed (no picture
shown); CSI unchanged. Log:
`esp-live-runs/dvp-p4/bridge.log`.

### Tests (P4 DVP)

- esp32p4 71/71 (5 new: HAL bring-up capturing when
  clocked and started, reset self-clears and drops the
  frame, VSYNC interrupt raw/status/clear, frame cadence,
  bus-level frame lands through AXI-GDMA with VSYNC EOF
  and descriptor length/SUC_EOF writeback). Clippy
  `-D warnings` clean esp32p4 (all targets).
- Bridge 38/38 + 3 ignored (gate table: dvp routed on
  both chips); esp-parts-host 9/9; channel_proof all
  PASS (camera-p4: both routed on P4). Bridge clippy:
  one pre-existing shim.rs warning untouched.
- Patch 0019 verified applying byte-for-byte onto the
  pre-change tree (5 files cmp-identical). Pristine
  09d6678 + 0001–0019 not re-verified from a fresh clone
  (execution-risk approval needed), same caveat shape as
  0011/0013/0014/0015/0016/0017/0018.

### Remainder after patch 0019, priced (AI hours)

- SPI slave model (~3–5 h); SDIO function attach
  CMD52/53 (~3–5 h) and SDIO slave controller (~4–6 h).
  No example part claims these.
- Depth beyond the routed models: TWAI arbitration/error
  generation (~4–8 h), CAN FD (~6–10 h), CSI D-PHY/ECC-CRC
  injection/ISP (~4–8 h), USB P4 full-speed port (~3–5 h),
  suspend/resume (~1–2 h), isochronous (~2–4 h), LCD_CAM
  LCD side + RGB/YUV converter + 16-bit/VH-DE DVP modes
  (~4–8 h together).
- P4: GPSPI3 + SPI DMA-to-board (~2–4 h), UART baud
  source-clock decode (~1 h), HP continuous/DMA ADC
  (~3–5 h), I2S2 (~1–2 h).
- S3 firmware-level proof once an Xtensa toolchain is
  available (~1–2 h); time-claim live proof (~1 h);
  panel wasmtime fallback (~2–4 h) if ever needed.

## SPI slave routing (patch 0020, 2026-12-14)

Semantics clarified from PART_ABI/proto: the **part is the SPI
master, the chip its slave** (`SpiMasterClaim` names the CS pad
the firmware's `spi_slave` driver listens on; the part clocks
`SpiMasterTransfer`, answered by `SpiMasterResult`). This was
the last gated claim kind with a controller model missing on
both chips.

### Landed

- Patch `0020-spi-slave.patch` (9 files, +282/−4): GP-SPI
  full-duplex slave in the shared model — SLAVE_MODE +
  DOUTDIN, CMD.USR arms, external clocking in pieces
  (hold-CS continues one transaction), MISO from W0..W15 or
  gathered DMA TX, MOSI to W0..W15 or DMA RX scatter,
  SLV_DATA_BITLEN + TRANS_DONE at CS rise, soft-reset
  disarms, 32,767-byte cap, unarmed slave clocked all the
  same. `SocBus::spi_slave_ports/clock/finish`: S3 SPI2/SPI3
  (CS signals 110/71), P4 GPSPI2 (CS signal 62, AXI-GDMA
  trigger 1). Half-duplex (`spi_slave_hd`) selects nothing.
- Bridge: spi-master gate lifted both chips; claim resolves
  by routed CS pad + slave mode, transfers serialise per
  master, result sent at CS fall stamped with rise, firmware
  completion lands at rise (wire time from sck_hz), reset
  answers pending selected=false, fast chunks while claimed.
- esp-part SDK: `spi_master(cs)` claim, `spi_master_transfer`,
  `Device::on_spi_result`. New example part `spi_master`
  (158,290 B wasm) + `examples/boards/spi-master` (CS GPIO10,
  handshake GPIO14): clocks 32 B on handshake rise.
- Recount: **31 wasm parts, 30 fully routed** on their
  board's chip. Remaining partial: CSI gated on S3 (no host
  there); SDIO/SDIO-host kinds no example part claims.

### Live proof (P4, IDF v5.5.5)

`test_apps/spi_slave_receiver` (stock `spi_slave`, SPI2,
MOSI 11/SCLK 12/MISO 13/CS 10/handshake 14) through the
bridge `--chip esp32p4 --unpaced
--cosim-board examples/boards/spi-master/board.json`, real
spi_master.wasm. Two CPU-buffer transactions, bus freed and
re-initialised with DMA, then DMA repeats:

```
SPI_SLAVE: cpu n=0 trans_len=256 received="Hello from the spi_master part!!"
SPI_SLAVE: cpu n=1 trans_len=256 received="Hello from the spi_master part!!"
SPI_SLAVE: dma n=2 trans_len=256 received="Hello from the spi_master part!!"
SPI_SLAVE: dma n=3 trans_len=256 received="Hello from the spi_master part!!"
SPI_SLAVE: done
```

Part state over control-tcp (MISO direction verified):
`received=Slave reply number 8499........ selected=8500
transfers=8501` (one early unselected transfer before the
driver armed). Log: `esp-live-runs/spi-slave/bridge.log`.
S3 proof is model/bus unit tests only (no Xtensa toolchain
on the VM, labelled).

### Tests (SPI slave)

- esp-periph 162/162 (4 new slave tests: armed exchange +
  TRANS_DONE, hold-CS pieces, unarmed/HD/master selection,
  DMA TX/RX); esp32p4 71/71; esp32s3 173/173; clippy
  `-D warnings` clean esp-periph/esp-soc/esp32p4/esp32s3.
- Bridge 38/38 + 3 ignored (gate table: spi-master routed
  both chips); esp-parts-host 9/9; spi_master part 2/2;
  channel_proof all PASS incl. spi-master part side;
  part_inventory 31 distinct parts. Bridge clippy: one
  pre-existing shim.rs warning untouched.
- Patch 0020 verified applying byte-for-byte onto the
  pre-change tree (9 files cmp-identical). Pristine
  09d6678 + 0001–0020 not re-verified from a fresh clone
  (execution-risk approval needed), same caveat shape as
  0011/0013–0019.

### Remainder after patch 0020, priced (AI hours)

- SDIO function attach CMD52/53 (~3–5 h) and SDIO slave
  controller (~4–6 h). No example part claims these.
- Depth: spi_slave_hd half-duplex command set (~3–5 h),
  TWAI arbitration/error generation (~4–8 h), CAN FD
  (~6–10 h), CSI D-PHY/ECC-CRC/ISP (~4–8 h), USB P4
  full-speed port (~3–5 h), LCD_CAM LCD side (~4–8 h).
- P4 GPSPI3 (~2–4 h); S3 firmware-level proof once an
  Xtensa toolchain is available (~1–2 h).

## SDIO function attach (patch 0021)

The `sdio` claim routes on both chips; `sdio-host` (part as
host of the chip's SDIO slave controller) remains gated —
that controller model is the remainder below.

- Patch `0021-sdio-function-attach.patch` (3 files, +25/−0):
  `BoardModel::sdio_devices`, fresh after every reset as
  `i2c_devices` are. P4 wires the function at the ESP-Hosted
  slot-1 pins (CLK 18, CMD 19, D0-D3 14-17); S3 routes it to
  the slot whose clock the firmware puts on a pad. DAT1 is
  sampled with the device tick on both chips, not only after
  a command — a function asserting between commands (the
  part's poll schedule) otherwise never raises the slot's
  RINTSTS SDIO bit or the P4 D1 pad level, and
  `sdmmc_io_wait_int` times out. That was found by the live
  proof below, not by unit tests.
- Bridge: the card shell answers identification
  (CMD5/CMD3/CMD7, RCA 1, one function) and function 0
  (CCCR/FBR/CIS, IOE/IOR/IEN, bus width, block sizes, abort
  and I/O reset); CMD52/CMD53 to function 1 forward to the
  part as `SdioTransfer` (CMD53 write dispatched whole at
  the end of the data phase, read fetched whole at its
  start; ack false is no-response on CMD52, a data timeout
  on CMD53 read, a missing CRC status on CMD53 write).
  `SdioInterrupt` poll messages drive DAT1, gated by the
  CCCR interrupt enables as on a card — firmware must write
  CCCR IEN itself; `sdmmc_io_enable_int` only configures
  the host pin (also found live).
- esp-part SDK: `sdio()` claim, `sdio_interrupt(asserted,
  at_ns)`. New example part `sdio_function` (97,796 B wasm)
  + `examples/boards/sdio-function`: function 1 ID/version,
  interrupt register, 512-byte CMD53 scratch echo.
- Recount: **32 wasm parts, 31 fully routed** on their
  board's chip. Remaining partial: CSI gated on S3 (no host
  there); sdio-host kind no example part claims.

### Live proof (P4, IDF v5.5.5)

`test_apps/sdio_function` (stock sdmmc IO driver, slot 1,
4-bit, CLK 18/CMD 19/D0-D3 14-17) through the bridge
`--chip esp32p4 --cosim-board
examples/boards/sdio-function/board.json`, real
sdio_function.wasm, paced:

```
SDIO: io_functions=1
SDIO: id=S ver=1
SDIO: cmd53 byte echo ok
SDIO: cmd53 block echo ok
SDIO: wait_int=ESP_OK pending=1
SDIO_FUNCTION PASSED
```

CMD53 byte mode 64 B and block mode 512 B echo through the
scratch window; DAT1 triggered by register write, waited
with `sdmmc_io_wait_int`, cleared by register write. Log:
`esp-live-runs/sdio-function/bridge.log`. S3 proof is
model/bus unit tests only (no Xtensa toolchain on the VM,
labelled).

### Tests (SDIO attach)

- esp32p4 71/71, esp32s3 173/173, esp-soc 625 pass (7 NAT
  sandbox failures, known); clippy `-D warnings` clean
  esp-soc/esp32p4/esp32s3.
- Bridge 38/38 + 3 ignored (gate table: sdio routed both
  chips, sdio-host gated); esp-parts-host 9/9;
  sdio_function part 2/2; channel_proof all PASS incl.
  SDIO part side.
- Patch 0021 verified applying byte-for-byte onto the
  pre-change tree (3 files cmp-identical). Pristine
  09d6678 + 0001–0021 not re-verified from a fresh clone
  (execution-risk approval needed), same caveat shape as
  0011/0013–0020.

### Remainder after patch 0021, priced (AI hours)

- SDIO slave controller (~4–6 h): the `sdio-host` claim —
  part as host of the chip's SDIO slave (S3/P4 SLCHOST
  register model + SdioHostTransfer routing). Last gated
  claim kind.
- Depth: SDIO multi-function/CIS from the part, CMD53
  suspend/resume, high-speed timing (~2–4 h); spi_slave_hd
  half-duplex (~3–5 h); TWAI arbitration/error generation
  (~4–8 h); CAN FD (~6–10 h); CSI D-PHY/ECC-CRC/ISP
  (~4–8 h); USB P4 full-speed port (~3–5 h); LCD_CAM LCD
  side (~4–8 h).
- P4 GPSPI3 (~2–4 h); S3 firmware-level proof once an
  Xtensa toolchain is available (~1–2 h).

## SDIO slave controller (patch 0022)

The `sdio-host` claim routes on the ESP32-S3; it is gated on
the ESP32-P4. Premise correction, verified against IDF v5.5.5:
neither chip has a stock SDIO slave driver — `SOC_SDIO_SLAVE_SUPPORTED`
is set only for esp32/esp32c5/esp32c6/esp32c61, with no
`hal/esp32s3` or `hal/esp32p4` `sdio_slave_ll.h`, and
`esp_driver_sdio` builds `sdio_slave.c` only under that config.
The P4 has no SDIO slave hardware at all (SDMMC host only,
0x50083000; no HINF/SLC/SLCHOST in its reg_base list), so no P4
live proof is possible and none is claimed. The S3 does carry
the blocks (HINF 0x6000B000, SLCHOST 0x60015000, SLC
0x60018000; reg_base.h:19,26,29; SLC0 source 11,
interrupts.h:30), so the model mounts there, labelled as the
shared HINF/SLC/SLCHOST layout rather than an S3-verified one.

- Patch `0022-sdio-slave-controller.patch` (10 files,
  +968/−711): the C6's SDIO slave model moves to shared
  `esp-periph/src/sdio_slave.rs` (C6 keeps bus glue +
  re-export; its tests move with it), mounts on the S3
  (SLC delta 0x1000 with source 11, HINF/SLCHOST aliases),
  SLC DMA kicked on link-start writes into SRAM. `esp-soc`
  gains `SdioHostTransfer` + `SocBus::sdio_slave_transfer` /
  `sdio_slave_interrupt` (default None = no controller, the
  P4). The S3 hook identifies the card first when unselected
  (CMD5 OCR, CMD3, CMD7; re-identifies after I/O reset), then
  CMD52 (R5 low byte; error flags not carried — labelled
  stub), or CMD53 chunked 512 B byte-mode / 511 blocks, FIFO
  chunks at `FIFO_END - remaining`, register chunks advancing
  when incrementing.
- Bridge: gate table routes sdio-host on S3, gates P4 with the
  reason named at board load. `SdioHostTransfer` poll messages
  queue by stamped start and run in order in
  `service_sdio_host` between chunks (fast chunks while the
  claim is present); every command is answered
  `SdioHostResult` — unclaimed, gated-chip, EN-low (due
  commands) and chip-reset (whole queue) answer
  `responded=false`, per proto. DAT1 goes to the claimant as
  `SdioInterrupt`: the level as the claim is accepted, then
  every change, re-told after reset. Proto unchanged: the
  messages already existed exactly as needed.
- esp-part SDK: `sdio_host()` claim, `sdio_host_transfer(t,
  at_ns)`, `Device::on_sdio_host_result` /
  `on_sdio_interrupt`. parts-host: `Router::sdio_host_claim()`
  (exclusivity + `part_on_message` requirement already
  enforced; second claimant refused, tested). New example
  part `sdio_host` (169,593 B wasm) + `examples/boards/sdio-host`:
  CCCR read, IOE1, IOR1 retry until IOREADY1, IENM+IEN1,
  CONF_W0 scratch write/read, 32 B CMD53 FIFO packet, DAT1
  wait, INT_RAW..PKT_LEN read, echo packet read, INT_CLR.
- `test_apps/sdio_slave`: direct-register S3 firmware echo
  (the `sdio_slave_hal` sequence), labelled unbuilt — no
  Xtensa toolchain on the VM and no stock driver for the S3;
  host syntax-checked only (64-bit pointer-cast warnings are
  the host check, not the 32-bit target).
- Recount: **33 wasm parts** (part_inventory: 33 distinct),
  31 fully routed on both chips; the two partials are exact:
  CSI gated on S3 (ov5647, routes on its P4 board) and
  sdio-host gated on P4 (sdio_host, routes on its S3 board) —
  both are chips without that hardware. Every claim kind now
  routes on at least one chip; `TimeClaim` remains refused by
  both hosts for parts (proto/PART_ABI, by design).

### Proof (bus + part side; no S3 firmware run possible here)

esp32s3 bus test `the_sdio_slave_answers_an_external_host`
runs the firmware register sequence (IOREADY1, FUNC1_INT_ENA,
SLC enables, receive descriptor) and the host side through
`SocBus::sdio_slave_transfer`: CCCR 0x32, IOE/IOR/IEN, CONF_W0
0x5a read-back, CMD53 FIFO packet `hello sdio slave` into the
descriptor (TX_SUC_EOF, owner cleared, SLC0 source 11
asserted), echo link + LEN_CONF + INTVEC_TOHOST raising DAT1,
INT_RAW NEW_PACKET|1 with PKT_LEN 16, echo bytes equal,
INT_CLR releasing DAT1. channel_proof drives the real
sdio_host.wasm through the same sequence part-side:

```
SDIO host sdio_host (part side): 13 commands, DAT1 echo ok, state {"cccr": "50", "commands": "13", "dat1": "true", "echo": "hello from the sdio_host part!!!", "echo_ok": "true", "int_raw": "8388609", "pkt_len": "32", "ready": "2", "retries": "0", "scratch": "90", "stage": "Done"}
channel_proof: all channels PASS
```

No bridge live run: the only firmware for this end is S3
Xtensa, which this VM cannot build; the bridge service is
covered by its gate-table test and the two proofs above
meeting at the `SocBus` hook. Labelled, not overstated.

### Tests (SDIO slave)

- esp-periph 173/173, esp32c6 68/68, esp32s3 174/174,
  esp32p4 71/71, esp-soc 625 pass (7 NAT sandbox failures,
  known); clippy `-D warnings` clean
  esp-periph/esp-soc/esp32c6/esp32s3/esp32p4.
- Bridge 38/38 + 3 ignored (gate table: sdio-host routes S3,
  gated P4; one pre-existing shim.rs clippy warning, labelled);
  esp-parts-host 9/9; sdio_host part 2/2, wasm built;
  channel_proof all PASS incl. SDIO host part side;
  part_inventory 33 distinct parts. `cargo fmt --check` diffs
  in bridge/parts-host/esp-part are pre-existing tree state;
  the new part is fmt-clean.
- Patch 0022 verified applying byte-for-byte onto the
  pre-change tree (10 files cmp-identical, 1 deletion).
  Pristine 09d6678 + 0001–0022 not re-verified from a fresh
  clone (execution-risk approval needed), same caveat shape
  as 0011/0013–0021.

### Remainder after patch 0022, priced (AI hours)

- No gated claim kinds remain. Depth: SDIO slave SLC1/second
  link, CMD53 suspend/resume, R5 error flags in
  `SdioHostResult` (proto extension), multi-function slave
  (~2–4 h); SDIO function multi-function/CIS from the part,
  high-speed timing (~2–4 h); spi_slave_hd half-duplex
  (~3–5 h); TWAI arbitration/error generation (~4–8 h);
  CAN FD (~6–10 h); CSI D-PHY/ECC-CRC/ISP (~4–8 h); USB P4
  full-speed port (~3–5 h); LCD_CAM LCD side (~4–8 h).
- P4 GPSPI3 (~2–4 h); S3 firmware-level proof (incl. the
  sdio_slave test app live through the bridge) once an Xtensa
  toolchain is available (~1–2 h).
