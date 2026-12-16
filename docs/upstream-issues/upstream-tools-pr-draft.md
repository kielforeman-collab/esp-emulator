# Upstream PR draft — DO NOT OPEN without Kiel's separate approval

Target: espressif/esp-emulator, base `main`
Source branch (in kielforeman-collab/esp-emulator):
`upstream/tools-dsi-live` @ 8c8feb40a73c267c35e62c0f9fe8dc0743cb2722
Base: upstream `main` @ 6279ab4 (v1.5.0) via PR #99 head `8f63e8c`
  (stacked on PR #99 — must merge AFTER #99, the tools only make sense
  once the DSI panel + GT911 parts exist)
Diff vs #99 head: 2 files, +811 / -0, 1 commit

## Proposed title

Tools follow-up: one-command DSI live viewer + browser demo setup

## Proposed body

Follow-up to #99, self-contained: no SDK or core changes, no proto
change, no transcript change. Two tools that make the DSI panel and
GT911 touch parts from #99 usable without hand-rolled plumbing.

### What it adds

- `tools/dsi-live.py` (752 lines, zero-dependency, stdlib only):
  one-command native live viewer for a virtual MIPI-DSI display.
  Launcher mode spawns esp-emu for a firmware .bin with the DSI board
  JSON and serves a live page; attach modes poll an already-running
  emulator over `--cosim-tcp` or `--control-tcp` and stream frames at
  high FPS. Pointer capture forwards touch to the GT911 part
  (`--touch-part`), and the viewer keeps working when the firmware
  changes size mid-run.
- `tools/setup-dsi-web.sh` (59 lines): one-command browser demo setup.
  Builds `dsi_panel.wasm` (+ `gt911.wasm` when the touch worker is
  used) and copies them with `dsi-demo.html` into an unpacked
  `esp-emu-<version>-wasm.tar.gz` `www/` folder, beside the shipped
  browser runtime. Then `python3 serve.py 8080` and open
  `dsi-demo.html` — drop a firmware .bin on the page, or put one
  beside it first to auto-run.

### Evidence

- `cargo test --release` on this branch (re-run Dec 8, 2026):
  esp-part 28 passed, dsi_panel 12 passed (incl. the release-only
  full-frame render_into perf check), gt911 8 passed, zero failures.
- Smoke checks: `dsi-live.py --help` OK, `dsi-live.py` compiles OK,
  `setup-dsi-web.sh` syntax OK.
- Verified end-to-end against a real ESP32-P4 firmware (OpenSolarPi
  Muse monitor, 1280x800 RGB565 full-frame DPI stream): the panel
  streams at 60 FPS and the live viewer shows it — 23 RGBA frames in
  12 s over control-tcp, 27 RGB565 frames in launcher mode — and a
  tap reaches the firmware as a GT911 report.
- Browser demo, server-side: `setup-dsi-web.sh` built/copied
  `dsi_panel.wasm` (184,850 bytes) and `gt911.wasm` (99,744 bytes)
  plus `dsi-demo.html` with no missing-runtime notes, and every
  referenced file fetched 200 with byte counts matching disk.

### Commits

1. Tools follow-up: one-command DSI live viewer + browser demo setup
   (8c8feb4)

## Still open / not verified

- Live browser render not yet verified: the page serves correctly,
  but nobody has watched the Slint UI actually update in a real
  browser yet (drop the bin in and confirm it renders live).
- Touch pins sourced from Waveshare docs (SDA GPIO7 / SCL GPIO8,
  0x5D default, 0x14 alternate); exact board SKU and 0x5D-vs-0x14
  strapping unverified against real hardware, and touch stays
  disabled in the shipped firmware until confirmed.

## What still needs Kiel before opening

- His separate approval to open a PR against espressif/esp-emulator
  (and whether to open it stacked on #99 now, or wait until #99
  merges).
- Signing the CLA on #99 — that is the only check blocking #99, and
  only he can sign it.
- Nothing else: branch is pushed, tests pass, diff is minimal and
  upstream-shaped (no fork plan file, no fork-only paths).
