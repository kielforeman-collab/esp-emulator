# esp-emu-gui — native Rust GUI for esp-emu (Phases 3–5)

A `winit` + `pixels` window showing the emulated display — MIPI-DSI
(pushed over cosim-tcp) or parallel-RGB CrowPanel (polled over
control-tcp) — with GT911 touch input over `--control-tcp` and an
egui chrome (console, buttons, HUD, firmware/board pickers,
settings) around the display. The GUI spawns the prebuilt `esp-emu`
binary as a child process; it does not touch the emulator core.

## Status

- **Phase 0 (done):** gate passes — DSI frames flow to a Rust cosim-tcp
  client; GT911 input strings nailed down; a `pixels` window opens
  under Wayland on fedora-dell. See `PHASE0.md`.
- **Phase 1 (done):** window + DSI frame display, recalibrated
  exit — the GUI must present frames as fast as the core delivers
  them, matching the Phase 0 spike's measured rate on the same machine
  and bin (fedora-dell: Slint ~3.9 fps, AGC ~1.0 fps). It does not
  chase the ~26 / ~58 fps figures from the research report — those
  were fedora-hp, a different machine. See `PHASE1.md`.
- **Phase 2 (done):** touch + input — mouse press/move/release
  and `WindowEvent::Touch` forward to the GT911 part over
  control-tcp; `R` reset, `S` screenshot, `Q` quit; `--tap` /
  `--drag` scripted inputs for verification. See `PHASE2.md`.
- **Phase 3 (code done, verification pending):** RGB panel +
  CrowPanel board — board.json display detection (`rgb_panel.wasm`
  → ESP32-S3, 800×480), `part display render` polling over
  control-tcp (~500 ms), `render_into` band parsing, `RgbPoller`
  applying bands to the shared frame. The core emits no `LcdEvent`s
  yet, so the RGB view shows boot/log only and `frames=0` in the
  part state is the expected no-emitter result — see `PHASE3.md`.
  Dell live verification is blocked pending Kiel's go-ahead on the
  bundle transfer (branch divergence, see PHASE3.md).
- **Phase 4 (built, Dell verification pending):** egui chrome — live
  console pane (child stdout/stderr, filterable), Reset (full child
  restart) / Guest reset / Screenshot / Pause-Resume (SIGSTOP/SIGCONT)
  buttons, firmware + board pickers, fps/core-speed/GUI-CPU HUD +
  part list, settings panel (defaults, display scaling, window
  zoom, key bindings) saved to a config file, collapsible with one
  key. See `PHASE4.md`.
- **Phase 5 (VM done, Dell/desktop pending):** packaging —
  `install.sh` builds a machine-tuned release (`target-cpu=native`,
  `--generic` for a portable build) and installs to
  `~/.local/bin/esp-emu-gui`; one-command launch
  `esp-emu-gui --firmware <bin> --board <board.json>`. See
  `PHASE5.md`. Browser demo regression (server-side): all demo
  files serve 200 with byte counts matching disk; live-browser
  rendering still needs a browser-task check.

- **GUI B v2 slice 1 (Dec 14, 2026):** launcher home screen
  (board cards Muse/AGC/CrowPanel with measured speeds, resume +
  recents, firmware library table with chip/size/SHA-256/last
  run/measured speed/profile, drag-drop .bin with chip
  auto-detect from the ESP image header), running view with
  grouped toolbar, status bar (state dot, identity counters,
  geometry, core/GUI %), guest full-bleed with collapsible
  session/console/stats drawers (closed by default), error /
  paused (held-input count) / core-died (exit status, restart,
  export log) banners, live stats sparklines (fps, frame ms,
  core %), core controls (JIT on/off via `RV32_JIT`/`XTENSA_JIT`,
  pacing + speed limit via bridge `--unpaced`/`--speed-limit`),
  console search + level filter + export + GUI log-level,
  session restore (theme, drawers, core controls, recents,
  library metadata auto-saved on exit; firmware/board/scaling/
  keys keep explicit-save), dark/light theme. Launch with no
  `--firmware` to open the launcher; `--screen launcher` forces
  it with a session running behind. Home button returns to the
  launcher without stopping the core; Stop kills the core.

- **GUI B v2 slice 2 (Dec 14, 2026):** session profiles
  (builtins Desk demo / Touch test / Perf / Headless + user
  profiles saved from the live session, `--profile NAME`),
  command palette (Ctrl/Cmd-K, filter + arrows/Enter) and
  shortcuts overlay, touch visualization (active finger +
  tap flash + multi-touch indicators; extra fingers are
  indicators only — the GT911 model is single-point),
  capture modes (touch direct / mouse grab with relative
  motion / keyboard arrows+Space, Esc releases, bindings
  suspended while keyboard-captured), zoom fit/1:1/2:1 +
  pixel grid + nearest/linear scaling, peripherals panel
  (display, board/chip, GT911/touch, parts detail), input
  ack-latency stat (queue → control-tcp `ok`, held-pause
  time excluded; guest poll + present add on top), and a
  native open-file dialog (`rfd`, xdg-portal on Linux).
  Harness flags: `--capture`, `--zoom`, `--pixel-grid`,
  `--touch-viz/--no-touch-viz`, `--overlay palette|shortcuts`,
  `--hold-touch "X,Y@SECS"`.

## Install

```sh
tools/esp-emu-gui/install.sh            # machine-tuned release, installs to ~/.local/bin/esp-emu-gui
tools/esp-emu-gui/install.sh --generic  # portable build (no target-cpu=native)
tools/esp-emu-gui/install.sh --no-install  # build only
```

Host-only crate; needs a Rust toolchain and a Vulkan-capable GPU
(Mesa Intel works on fedora-dell). No Xtensa target needed for the
GUI itself (the wasm parts are built separately — see below).
Release builds take ~12 min on a 1.5-core VM (LTO fat,
codegen-units 1); the debug build is much faster for iteration.

## Run

```sh
esp-emu-gui --firmware ~/workspace/open-solar-esp32-muse-opt.bin --board examples/boards/dsi-touch/board.json
esp-emu-gui --firmware ~/workspace/open-solar-esp32-crowpanel.bin --board examples/boards/crowpanel/board.json
```

DSI mode: the GUI spawns `esp-emu --chip esp32p4 --firmware <bin>
--cosim-tcp 127.0.0.1:5597 --control-tcp 127.0.0.1:5556 --net user
--cosim-board examples/boards/dsi-touch/board.json`, claims DSI
virtual channel 0, and presents frames as they arrive. It *is* the
panel: do not start the emulator with a `--cosim-board` that also
claims vc 0 (one consumer per virtual channel). The board it passes
loads only the GT911 touch part, which claims I2C only.

RGB mode (CrowPanel board): the GUI spawns `esp-emu --chip esp32s3
…` (the chip follows the board when `--chip` is not given — the
CrowPanel is the only RGB board), skips the cosim thread, and polls
`part display render` over control-tcp every ~500 ms. Until
Espressif ships an RGB frame emitter the view shows boot/log only;
`part display state` reads `frames=0 / streaming=false` and the
exit summary reports `RGB render polls: ~120, rows applied: 0,
frames: 0` — that is the expected result, not a failure. Do not
run a second RGB panel part (or `dsi-view`) against the same host
at the same time as this board.

Options:

| Flag | Default | Meaning |
|---|---|---|
| `--firmware <bin>` | saved setting, else required | Firmware `.bin` to run |
| `--esp-emu <path>` | `esp-emu` | Emulator binary |
| `--chip <name>` | board-derived (`esp32p4`, `esp32s3` for RGB) | Chip for `--chip` |
| `--cosim-tcp <addr>` | `127.0.0.1:5597` | cosim-tcp listen address |
| `--control-tcp <addr>` | `127.0.0.1:5556` | control-tcp listen address |
| `--board <json>` | saved setting, else `examples/boards/dsi-touch/board.json` | Board file; `""` disables touch |
| `--touch-part <name>` | `touch` | Board part name for the GT911 |
| `--scaling <nearest\|linear>` | saved setting, else `nearest` | Display scaling (nearest = integer, crisp; linear = fit to window, smooth) |
| `--window-size <WxH>` | saved window size, else `1280x800` | Initial window size (physical px) |
| `--tap "X,Y@SECS"` | — | Scripted tap at guest coords, SECONDS after start (repeatable) |
| `--drag "X1,Y1,X2,Y2@SECS"` | — | Scripted drag: down, 3 moves, up (repeatable) |
| `--secs <n>` | 0 (run until Q/close) | Auto-quit after n seconds |
| `--screenshot <png>` | — | PNG of the last frame, written at exit |
| `--log <file>` | `esp-emu-gui-emu.log` | Emulator stdout/stderr |

Keys (defaults — rebindable in Settings): `R` guest reset (control-tcp
`reset`, emulator survives), `S` screenshot now, `Q` quit, `H` hide/show
chrome, `P` pause/resume (SIGSTOP/SIGCONT on the emulator child),
`F5` full reset (child restart, same as the Reset button), `F` fit
window to guest (guest size × zoom). The Reset *button* does a full
child-process restart (kill + respawn with the current
firmware/board). The window title shows live fps. On exit the GUI
prints a summary: frames received vs frames presented (they must be
equal — the recalibrated Phase 1 exit), rows events, DSI payload
bytes, input sent/acked/errors/dropped, queries answered, restarts,
console lines, GUI CPU % of one core, and (RGB mode) render polls /
rows applied / frames.

### Measured performance (fedora-dell, 60 s runs)

| Run | fps | presents == received | GUI CPU |
|---|---|---|---|
| Slint (Phase 1 baseline) | ~3.79 | yes | ~1.4% of one core |
| AGC (Phase 1 baseline) | ~0.91 | yes | — |

Be honest about the ceiling: the emulator core delivers ~3.9 fps
(Slint) / ~1.0 fps (AGC) on fedora-dell, and the GUI cannot exceed
the core's delivered rate. On fedora-hp (a faster machine) the same
bins measured ~25.8 fps (Slint) / ~58 fps (AGC) — the rate follows
the machine and the core, not the GUI. GUI-side work (present-on-new-frame only,
no spin loop, cached console lines, efficient texture upload) keeps
the GUI's own CPU near idle; it does not make the core faster.
Re-measure after the Phase 5 Dell verification — the table above
is the Phase 1 baseline, not a re-measure of this build.

## Settings

Saved to `$XDG_CONFIG_HOME/esp-emu-gui/config.toml`
(`~/.config/esp-emu-gui/config.toml` fallback) when "Save settings"
is pressed in the chrome's Settings section (left panel, collapsed
by default). It holds the default firmware `.bin`, default board,
display scaling, window zoom, and key bindings. CLI flags
(`--firmware`, `--board`, `--scaling`, `--window-size`) override
saved values when given. A missing or unparsable file means
defaults, never a failed launch. Config files saved before the new
actions/fields existed still parse (new keys and window fields get
their defaults).

The window size and zoom are saved on exit automatically — the
window comes back where it was — without waiting for "Save
settings". Everything else keeps explicit-save semantics, so a
half-edited field can never clobber the saved file.

Display scaling: `Nearest — integer scale, crisp text` is the
default — the Phases 1–3 behaviour, nearest-neighbour sampler,
integer scale, letterbox border, crisp firmware text. `Linear —
fit to window, smooth` uses the linear sampler and scales (aspect
preserved) to fit the window, including scaling down when the
window is smaller than the guest. pixels ties the texture filter
to the scaling mode, so the two choices are a package, not
independent knobs. There is no stretch-ignoring-aspect mode in
pixels 0.17; that would need a custom wgpu path, and stretching
would distort the firmware's text.

Pointer→guest mapping inverts pixels' actual scaling matrix
(letterbox-aware, per mode), so taps land on the right guest
pixel at any window size — including a resized window with
letterbox borders. (The Phase 4 build mapped taps as if the
texture always filled the window, which was wrong under
Nearest with a letterbox; fixed here, unit-tested both modes.)

Key bindings: click Rebind next to an action, then press a key
(Esc cancels). Changes apply live — no restart needed — but are
only persisted when "Save settings" is pressed.

The firmware picker offers discovered `*.bin` files in the current
directory (the fork root, where the firmware bins live) plus the
text field for any path; the board picker is a combo box of
discovered `examples/boards/*/board.json` files. "Rescan"
refreshes both lists.

Touch needs a touch-enabled firmware: the AGC build with PR #67
(`open-solar-esp32-agc-touch.bin`). The pre-touch AGC and Muse opt
bins log `touch: disabled` and will not respond to taps. The GUI
fails loudly if the `--board` file is missing, so a tap can never
silently go nowhere.

## Building the wasm parts

The board `.wasm` files are build artifacts, not committed — build
them per machine (the `wasm32-unknown-unknown` target is needed):

```sh
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/parts/rgb_panel/Cargo.toml
cp examples/parts/rgb_panel/target/wasm32-unknown-unknown/release/rgb_panel.wasm examples/boards/crowpanel/
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/parts/gt911/Cargo.toml
cp examples/parts/gt911/target/wasm32-unknown-unknown/release/gt911.wasm examples/boards/crowpanel/
# same pattern for dsi_panel.wasm -> examples/boards/dsi-touch/ (or dsi/)
```

Part tests run on the host target: `cargo test --manifest-path
examples/parts/rgb_panel/Cargo.toml` (16), `gt911` (8),
`dsi_panel` (14), `esp-part --all-targets` (29).

## Layout

- `src/main.rs` — CLI, settings load/override, board detection
  (DSI vs RGB, chip inference), child spawn with piped
  stdout/stderr (tee readers → log file + console), event loop,
  present-on-new-frame, fps title, input handlers (mouse/touch →
  guest coords, letterbox-aware), scripted taps/drags, screenshot,
  reset/pause, GUI-CPU sampling (`/proc/self/stat`), window-size
  exit save, summary.
- `src/cosim.rs` — cosim-tcp client: hand-rolled protobuf decode
  (proven in the Phase 0 spike), `DpiFormat`/`DpiRows` → RGBA
  framebuffer, publishes completed frames. Wrapped in a reconnect
  loop so a Reset (child respawn) re-registers with the new process.
  Skipped entirely in RGB mode.
- `src/control.rs` — control-tcp client: `GuiInput` → `part touch
  input …` / `reset` command lines, on its own thread, with
  sent/acked/error counters; plus `ControlQuery` (`part list` /
  `part NAME state` / `part clock`, ~2 s poll, and `part display
  render` / `part display input redraw` in RGB mode, ~500 ms)
  feeding the chrome's part list, core-speed HUD, and the RGB
  poller. Reconnects without a cap, so it survives a Reset.
- `src/rgb.rs` — RGB support: board.json parsing (display module,
  `W`/`H` pins, chip inference), `part display render` reply
  decoding (`ok <hex>` = 8-byte header + RGBA rows; `ok` alone =
  nothing new), `RgbPoller` applying bands to the shared frame
  (geometry changes resize the working buffer). Unit-tested.
- `src/chrome.rs` — egui chrome: top bar (buttons + HUD incl. GUI
  CPU), left panel (session pickers incl. firmware discovery,
  Settings section with window zoom + Fit button, part states),
  bottom console pane (live, filterable, cached lines refreshed
  only when dirty). Renders in a second pass on the same surface
  via `Pixels::render_with`, sharing pixels' wgpu 29 device (egui
  0.35 is the line whose egui-wgpu uses wgpu 0.29).
- `src/settings.rs` — persistent settings: XDG config path,
  TOML load/save, display scaling, window size/zoom, key bindings
  (parse/format/rebind), unit-tested on host.
- `src/input.rs` — pure pointer→guest mapping (letterbox-aware,
  per scaling mode) + `--tap` / `--drag` parsing, unit-tested on
  host.
- `src/frame.rs` — `Frame` + `SharedFrame`: `Arc` swap + generation
  counter handoff between the IO thread and the GUI thread. No lock
  is held while presenting.

## Known limits

- RGB view is gated on the missing `LcdEvent` emitter in the
  closed core: until Espressif ships it, `part display render`
  returns `ok` alone and the view shows boot/log only. The GUI
  code is complete and correct for both halves; the with-emitter
  half is untested, not passed. Do not fake RGB pixels or claim
  pixels in any demo/screenshot.
- The firmware picker lists `*.bin` files in the current directory
  only — run the GUI from the fork root, or type/paste a path.
- After a Reset the log file restarts while the console keeps
  history behind a `--- reset ---` marker; console == log file
  holds on a run without a reset.
- The Fedora desktop (100.94.29.18) and fedora-hp (100.82.191.35)
  were unreachable via the Tailscale tunnel on Dec 9 — the
  desktop release build/install is still owed; the Dell
  verification is blocked pending Kiel's go-ahead (see PHASE3.md).
