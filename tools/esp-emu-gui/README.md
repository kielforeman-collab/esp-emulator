# esp-emu-gui — native Rust GUI for esp-emu (Phase 4)

A `winit` + `pixels` window showing the emulated MIPI-DSI display,
fed over the emulator's `--cosim-tcp` interface, with GT911 touch
input over `--control-tcp` and an egui chrome (console, buttons,
HUD, firmware/board pickers, settings) around the display. The GUI
spawns the prebuilt `esp-emu` binary as a child process; it does not
touch the emulator core.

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
- **Phase 4 (this crate):** egui chrome — live console pane (child
  stdout/stderr, filterable), Reset (full child restart) /
  Guest reset / Screenshot / Pause-Resume (SIGSTOP/SIGCONT)
  buttons, firmware + board pickers, fps/core-speed HUD + part
  list, settings panel (defaults, display scaling, key bindings)
  saved to a config file, collapsible with one key. See `PHASE4.md`.

## Build

```sh
cargo build --release
```

Host-only crate; needs a Rust toolchain and a Vulkan-capable GPU
(Mesa Intel works on fedora-dell). No Xtensa target needed.

## Run

```sh
./target/release/esp-emu-gui --firmware ~/workspace/open-solar-esp32-agc-touch.bin
```

The GUI spawns `esp-emu --chip esp32p4 --firmware <bin>
--cosim-tcp 127.0.0.1:5597 --control-tcp 127.0.0.1:5556 --net user
--cosim-board examples/boards/dsi-touch/board.json`, claims DSI
virtual channel 0, and presents frames as they arrive. It *is* the
panel: do not start the emulator with a `--cosim-board` that also
claims vc 0 (one consumer per virtual channel). The board it passes
loads only the GT911 touch part, which claims I2C only.

Options:

| Flag | Default | Meaning |
|---|---|---|
| `--firmware <bin>` | saved setting, else required | Firmware `.bin` to run |
| `--esp-emu <path>` | `esp-emu` | Emulator binary |
| `--chip <name>` | `esp32p4` | Chip for `--chip` |
| `--cosim-tcp <addr>` | `127.0.0.1:5597` | cosim-tcp listen address |
| `--control-tcp <addr>` | `127.0.0.1:5556` | control-tcp listen address |
| `--board <json>` | saved setting, else `examples/boards/dsi-touch/board.json` | Board file (GT911 only); `""` disables touch |
| `--touch-part <name>` | `touch` | Board part name for the GT911 |
| `--scaling <nearest\|linear>` | saved setting, else `nearest` | Display scaling (nearest = pixel-perfect, linear = fill) |
| `--tap "X,Y@SECS"` | — | Scripted tap at guest coords, SECONDS after start (repeatable) |
| `--drag "X1,Y1,X2,Y2@SECS"` | — | Scripted drag: down, 3 moves, up (repeatable) |
| `--secs <n>` | 0 (run until Q/close) | Auto-quit after n seconds |
| `--screenshot <png>` | — | PNG of the last frame, written at exit |
| `--log <file>` | `esp-emu-gui-emu.log` | Emulator stdout/stderr |

Keys (defaults — rebindable in Settings): `R` guest reset (control-tcp
`reset`, emulator survives), `S` screenshot now, `Q` quit, `H` hide/show
chrome, `P` pause/resume (SIGSTOP/SIGCONT on the emulator child). The
Reset *button* does a full child-process restart (kill + respawn with
the current firmware/board). The window title shows live fps. On exit
the GUI prints a summary: frames received vs frames presented (they
must be equal — the recalibrated Phase 1 exit), rows events, DSI
payload bytes, input sent/acked/errors/dropped, queries answered,
restarts, console lines.

## Settings

Saved to `$XDG_CONFIG_HOME/esp-emu-gui/config.toml`
(`~/.config/esp-emu-gui/config.toml` fallback) when "Save settings"
is pressed in the chrome's Settings section (left panel, collapsed
by default). It holds the default firmware `.bin`, default board,
display scaling, and key bindings. CLI flags (`--firmware`,
`--board`, `--scaling`) override saved values when given. A missing
or unparsable file means defaults, never a failed launch.

Display scaling: `Nearest (pixel-perfect)` is the default — the
Phases 1–3 behaviour, nearest-neighbour sampler, integer scale,
letterbox border, crisp firmware text. `Linear (fill)` uses the
linear sampler and stretches (aspect preserved) to fill the window.
pixels ties the texture filter to the scaling mode, so the two
choices are a package, not independent knobs.

Key bindings: click Rebind next to an action, then press a key
(Esc cancels). Changes apply live — no restart needed — but are
only persisted when "Save settings" is pressed.

Touch needs a touch-enabled firmware: the AGC build with PR #67
(`open-solar-esp32-agc-touch.bin`). The pre-touch AGC and Muse opt
bins log `touch: disabled` and will not respond to taps. The GUI
fails loudly if the `--board` file is missing, so a tap can never
silently go nowhere.

## Layout

- `src/main.rs` — CLI, settings load/override, child spawn with
  piped stdout/stderr (tee readers → log file + console), event
  loop, present-on-new-frame, fps title, input handlers
  (mouse/touch → guest coords), scripted taps/drags, screenshot,
  reset/pause, summary.
- `src/cosim.rs` — cosim-tcp client: hand-rolled protobuf decode
  (proven in the Phase 0 spike), `DpiFormat`/`DpiRows` → RGBA
  framebuffer, publishes completed frames. Wrapped in a reconnect
  loop so a Reset (child respawn) re-registers with the new process.
- `src/control.rs` — control-tcp client: `GuiInput` → `part touch
  input …` / `reset` command lines, on its own thread, with
  sent/acked/error counters; plus `ControlQuery` (`part list` /
  `part NAME state` / `part clock`, ~2 s poll) feeding the chrome's
  part list and core-speed HUD. Reconnects without a cap, so it
  survives a Reset.
- `src/chrome.rs` — egui chrome: top bar (buttons + HUD), left
  panel (session pickers, Settings section, part states), bottom
  console pane (live, filterable). Renders in a second pass on the
  same surface via `Pixels::render_with`, sharing pixels' wgpu 29
  device (egui 0.35 is the line whose egui-wgpu uses wgpu 0.29).
- `src/settings.rs` — persistent settings: XDG config path,
  TOML load/save, display scaling, key bindings
  (parse/format/rebind), unit-tested on host.
- `src/input.rs` — pure pointer→guest mapping + `--tap` / `--drag`
  parsing, unit-tested on host.
- `src/frame.rs` — `Frame` + `SharedFrame`: `Arc` swap + generation
  counter handoff between the IO thread and the GUI thread. No lock
  is held while presenting.

## Known limits (Phase 4 scope)

- DSI only. The RGB/CrowPanel view is Phase 3 and gated on the
  missing `LcdEvent` emitter in the closed core.
- The firmware picker is a text field (type/paste a path) — no
  native file dialog yet; the board picker is a combo box of
  discovered `examples/boards/*/board.json` files.
- Pointer→guest mapping assumes the texture fills the window;
  with a letterbox border (resized window, either scaling mode)
  taps near the edges map slightly off. The window opens at
  exactly 1280×800, so this only bites after a manual resize.
- After a Reset the log file restarts while the console keeps
  history behind a `--- reset ---` marker; console == log file
  holds on a run without a reset.
