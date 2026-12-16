# Upstream PR draft — DO NOT OPEN without Kiel's separate approval

Target: espressif/esp-emulator, base `main`
Source branch (in kielforeman-collab/esp-emulator):
`upstream/dsi-panel-gt911` @ 8f63e8cf64d8b4096fdd0af4f21502b133658114
Base: upstream `main` @ 6279ab4 (v1.5.0, verified identical Dec 8, 2026)
Diff vs upstream/main: 13 files, +3021 / -17, 2 commits

## Proposed title

Add DSI support and zero-copy render_into to esp-part, with example DSI
panel and GT911 touch parts

## Proposed body

The DSI claim is already in the published ABI, so this is a small,
part-side-only ask: no proto change, no core change, no transcript change.

### What it adds

- `esp-part`: DSI re-exports (`dsi_event`, `DsiClaim`, `DsiCommand`,
  `DsiEvent`, `DpiFormat`, `DpiRows`, `DpiPixelFormat`), a `dsi()` helper,
  `Device::on_dsi_event`, `Payload::DsiEvent` dispatch, and zero-copy
  `Device::render_into`.
- `examples/parts/dsi_panel`: a virtual MIPI-DSI display part — native
  framebuffer, per-row dirty bitset, DCS sleep/display state, LUT
  `render_into` (one-call 1280x800 redraw), `on_input("redraw")`.
  Defaults to on/lit (pure-DPI firmware sends no DCS init), size from
  `DpiFormat`, configurable W/H/VC/FORMAT.
- `examples/parts/gt911`: a GT911 capacitive touch controller on I2C
  (0x5D default, 0x14 alternate), status 0x814E / point 0x814F, INT
  optional (polling boards omit it), `tap`/`down`/`move`/`up` inputs.
- `examples/boards/dsi`: zero-config board wiring both parts (display
  plus touch on SDA GPIO7 / SCL GPIO8, the Waveshare ESP32-P4 shared
  internal I2C bus), with a browser demo page and README recipes.
- `docs/guides/PARTS.md`: both parts in the table and wiring sections.

### Evidence

- Probed first with the existing `dsi-view` TCP consumer (Phase 0):
  the prebuilt core routes `DsiEvent` to parts.
- `cargo test --release`: esp-part 28 passed, dsi_panel 12 passed
  (incl. the release-only full-frame render_into perf check), gt911 8
  passed, zero failures.
- Verified end-to-end against a real ESP32-P4 firmware (OpenSolarPi
  Muse monitor, 1280x800 RGB565 full-frame DPI stream): the panel
  streams at 60 FPS, `part display render` returns the full frame in
  one call, and a tap (`part touch input tap:640,400`) reaches the
  firmware as a GT911 report — the firmware logs the press/release and
  dispatches it to the UI. I2C traffic confirmed on the wire via
  `--cosim-log` (status reads `[0x81, 0x4E]`, point reads `[0x81, 0x4F]`
  at 0x5D).
- The fork's live-viewer tooling (`tools/dsi-live.py`,
  `tools/setup-dsi-web.sh`) is deliberately NOT in this PR — it is
  self-contained and can follow as a separate PR if wanted.

### Commits

1. Add DSI support and zero-copy render_into to esp-part, with example
   DSI panel and GT911 touch parts (06a0529)
2. Wire GT911 touch on the DSI board (SDA GPIO7/SCL GPIO8, polled)
   (8f63e8c)

## What still needs Kiel before opening

- His separate approval to open a PR against espressif/esp-emulator
  (the fork PR #3 merge is separate — this branch is based on upstream
  main + Phase 1/2, and stays valid whether or not #3 is merged first).
- Nothing else: branch is pushed, tests pass, wasm rebuilds, diff is
  minimal and upstream-shaped (no tools/, no fork plan file).
