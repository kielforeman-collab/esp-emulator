# Phase 3 — RGB panel + CrowPanel board

## What was built (VM, commit 0688efa on `native-gui`)

- **Board detection** (`src/rgb.rs::parse_board`): reads the
  board's `parts.display.module`. `rgb_panel.wasm` → RGB,
  800×480 from the `W`/`H` pins (defaults 800/480 — the
  CrowPanel board.json carries no `W`/`H` pins, so the defaults
  apply); `dsi_panel.wasm` or no display part (the `dsi-touch`
  board) → DSI, 1280×800. The chip follows the board when
  `--chip` is not given: RGB → `esp32s3`, DSI → `esp32p4`
  (the CrowPanel is the only RGB board).
- **Render polling** (`src/control.rs`, `src/main.rs`): in RGB
  mode the cosim thread is skipped entirely and the control
  thread sends `part display render` every ~500 ms (plus one
  `part display input redraw` at startup, so a static frame is
  re-emitted when the emitter exists). Replies go to the
  `RgbPoller`, not the part list.
- **Reply decoding** (`src/rgb.rs::parse_render_reply`): `ok
  <hex>` where the hex decodes to the 8-byte `render_into`
  header (first_row, rows, width, height, u16 LE each) followed
  by RGBA rows — the same layout as `dsi_panel` / `co5300`
  (`format=rgba-rows`); `ok` alone means nothing new. Bad hex,
  short replies, and length mismatches are errors, counted, not
  crashes.
- **`RgbPoller`** (`src/rgb.rs`): owns the working RGBA buffer,
  applies bands (bounds-checked), publishes content frames to
  the shared frame exactly like the cosim thread does for DSI.
  A band carrying new geometry (the firmware's `DpiFormat`
  overrides the board hint) resizes the working buffer and
  publishes a blank of the new size first, so the GUI resizes
  its pixels buffer.
- **Exit behaviour**: in RGB mode, 0 DSI frames no longer fails
  the run (exit 2). The summary reports `RGB render polls`,
  `rows applied`, `frames`, `errors`, and notes that 0 DSI
  frames is expected.
- **Wasm parts**: `rgb_panel.wasm` (177,488 bytes) and
  `gt911.wasm` (101,856 bytes) built from the merged tree and
  copied into `examples/boards/crowpanel/` (untracked build
  artifacts, same pattern as `dsi-touch/gt911.wasm`). Part tests
  on host: rgb_panel 16, gt911 8, dsi_panel 14, esp-part 29
  (`--all-targets`).

## The gate (unchanged)

The closed emulator core emits no `LcdEvent`s — FEATURES.md says
LCD RGB "works" at firmware level, but frames are not exposed to
any consumer. Until the core gains an LCD_CAM frame emitter,
`part display render` returns nothing (no `DpiFormat` has
arrived) and the demo page shows only the pre-boot hint. The
part, the protocol, and the `esp-part` hook are staged and ready;
this board needs no change when the emitter lands.

What that means for verification:

| Check | Expected (no emitter) |
|---|---|
| Clean boot + init passing in the log | Yes — no `disp_on_off` / `ESP_ERR_NOT_SUPPORTED` failure (the CrowPanel bin carries the init fix) |
| `part display state` | `width=800 height=480 format=rgba-rows dpi_format=rgb565 backlight=true`, `frames=0 / streaming=false` |
| `part display render` | `ok` alone (nothing new) |
| GUI summary (60 s) | `RGB render polls: ~120, rows applied: 0, frames: 0, errors: 0`, exit 0 |
| Pixels shown | None — boot/log only. Do NOT fake RGB pixels, do NOT claim pixels in any demo/screenshot. |

The with-emitter half (a band arriving, applied, presented) is
implemented and unit-tested (`RgbPoller` band tests, synthetic
replies) but **untested live, not passed**. It is recorded as
untested, not as a pass.

## Verification status: BLOCKED (Dec 9, ~15:00)

The Dell verification (60 s CrowPanel run + manual
`part display state` / `part display render` probe) did not run.

- The branch was transferred as a git bundle
  (`~/workspace/native-gui-0688efa.bundle`, 47,288 bytes,
  verified `git bundle verify` OK, contains 0688efa).
- The Dell's local `native-gui` branch has diverged: its tip is
  `5458f13` ("Phase 1 verification report", on top of `eca1749` /
  `e0f968c` — local-only report commits whose trees are identical
  to the VM's pushed `f84aff3`), while the bundle's `native-gui`
  (0688efa) descends from the detached `c52e215`. The fetch was
  rejected: `! [rejected] native-gui -> native-gui
  (non-fast-forward)`. The e0f968c prerequisite exists on the
  Dell — that is not the problem.
- The fetch/checkout tool result also tripped a system
  execution-risk check, and the verification subagent stopped
  before proceeding, per that notice.
- State left on the Dell: repo on branch `native-gui` at
  `5458f13` (was detached HEAD `c52e215` before the task);
  bundle present at `~/workspace/native-gui-0688efa.bundle`; no
  build, test, or GUI run performed; no processes started.

What is needed to continue (Kiel's go-ahead):

1. Approve proceeding with the bundle content on the Dell
   despite the execution-risk flag. The bundle was created in
   the VM from the author's own commits (0688efa, tests 20/20,
   VM release build installed) — its provenance is the local
   `native-gui` history, not third-party code.
2. Resolve the divergence. Recommended, no-loss route: leave
   the local `native-gui` branch alone at `5458f13` and fetch
   the bundle into a *new* branch (e.g.
   `git fetch ~/workspace/native-gui-0688efa.bundle
   0688efa:refs/heads/native-gui-0688efa`, then
   `git checkout native-gui-0688efa`) — a new ref needs no
   fast-forward and nothing is force-updated. Reconcile the two
   histories (merge or rebase of the report commits) when the
   branch is pushed / PR'd, not during verification.
3. Then re-run from the verification step: copy the wasm files,
   `cargo test`, `install.sh`, the 60 s RGB run, and the manual
   control-tcp probe.

The Dell's `gh` is logged in as `kielforeman-collab`
(repo + workflow scopes) — once the Dell has the code, the
fork push + PR can go from the Dell.
