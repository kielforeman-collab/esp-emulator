# esp32sim patches — Phase 1a DSI slice

Local patch set against [esp32sim](https://github.com/mikroverk/esp32sim)
(MIT), carried here because decision D5 in `docs/core-speed-plan.md`
(contribute upstream vs carry a fork) is still undecided. Nothing in
this directory has been sent upstream; applying the patches locally is
the only supported use until that decision is made.

## Pinned base

```
git clone https://github.com/mikroverk/esp32sim ../esp32sim
git -C ../esp32sim checkout 09d6678441d15be65fe33c1a1f292c8996dc0d6a
git -C ../esp32sim apply "$PWD"/patches/esp32sim/*.patch
```

The bridge (`tools/esp-emu-bridge`) builds against that checkout via
path dependencies, so the patch state is always visible as a diff in
the esp32sim tree, never silently fetched. Bump the pinned revision
deliberately, re-apply, and re-run the firmware checks below.

## Patches

- `0001-esp32p4-mipi-dsi-dw-gdma.patch` (7 files, +560/−2): ESP32-P4
  MIPI-DSI host + bridge register model (`esp32p4/src/dsi.rs`, new),
  DW-GDMA linked-list transfers into the bridge pixel window with
  frame assembly from guest PSRAM (`esp32p4/src/bus.rs` pump),
  interrupt sources 24/86/88 and `device_set!` entries
  (`esp32p4/src/periph.rs`), and the board hooks the bridge consumes
  (`BoardModel::dsi_frame` with an RGB565-conversion default,
  `SocBus::dsi_commands`).

## What is modelled, what is not

Modelled (register semantics from ESP-IDF headers, cited in the code):
PHY status lock/lane-stop bits once powered (the Phase 0 stall point,
DSI+0xb0), generic command interface as a sink (packets recorded,
reads answered with zeros), DPI geometry/format capture, bridge
vsync/underrun interrupt bits, DW-GDMA channel enable/LLP/interrupt
registers and paced block completion (BLOCK_TFR_DONE | DMA_TFR_DONE,
channel self-disable, as the IDF DPI driver's ISR expects).

Not modelled, logged or error-completed rather than faked: D-PHY lane
signalling/ULPS/escape, panel command semantics and replies,
tearing/vsync phase (frame period derives from programmed totals at
an assumed 80 MHz pixel clock — pacing only), DW-GDMA destinations
other than the bridge window (destination decode error event).

## Verification (2026-12-13, VM)

- esp32sim: `cargo test -p esp32p4 --lib` 45/45 (4 new DSI/DW-GDMA
  unit tests); clippy `-D warnings` clean for esp32p4 + esp-soc.
  esp-soc lib tests: 618 passed, 7 NAT tests fail in this sandbox
  with `PermissionDenied` on socket creation (environmental,
  unrelated to this patch).
- Headless muse (1280×800 RGB565): past DSI init, 292 DW-GDMA
  completions in 5.0 guest-seconds (~58 guest fps scanout), ratio
  0.079× on the throttled VM. AGC: 294 frames / 5.0 guest-seconds,
  0.116×. See the PR body for the live GUI run.
