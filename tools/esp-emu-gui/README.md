# esp-emu-gui — native Rust GUI for esp-emu (Phase 2)

A `winit` + `pixels` window showing the emulated MIPI-DSI display,
fed over the emulator's `--cosim-tcp` interface, with GT911 touch
input over `--control-tcp`. The GUI spawns the prebuilt `esp-emu`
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
- **Phase 2 (this crate):** touch + input — mouse press/move/release
  and `WindowEvent::Touch` forward to the GT911 part over
  control-tcp; `R` reset, `S` screenshot, `Q` quit; `--tap` /
  `--drag` scripted inputs for verification. See `PHASE2.md`.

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
| `--firmware <bin>` | (required) | Firmware `.bin` to run |
| `--esp-emu <path>` | `esp-emu` | Emulator binary |
| `--chip <name>` | `esp32p4` | Chip for `--chip` |
| `--cosim-tcp <addr>` | `127.0.0.1:5597` | cosim-tcp listen address |
| `--control-tcp <addr>` | `127.0.0.1:5556` | control-tcp listen address |
| `--board <json>` | `examples/boards/dsi-touch/board.json` | Board file (GT911 only); `""` disables touch |
| `--touch-part <name>` | `touch` | Board part name for the GT911 |
| `--tap "X,Y@SECS"` | — | Scripted tap at guest coords, SECONDS after start (repeatable) |
| `--drag "X1,Y1,X2,Y2@SECS"` | — | Scripted drag: down, 3 moves, up (repeatable) |
| `--secs <n>` | 0 (run until Q/close) | Auto-quit after n seconds |
| `--screenshot <png>` | — | PNG of the last frame, written at exit |
| `--log <file>` | `esp-emu-gui-emu.log` | Emulator stdout/stderr |

Keys: `R` reset (guest reset over control-tcp), `S` screenshot now,
`Q` quit. The window title shows live fps. On exit the GUI prints a
summary: frames received vs frames presented (they must be equal —
the recalibrated Phase 1 exit), rows events, DSI payload bytes, and
input sent/acked/errors/dropped.

Touch needs a touch-enabled firmware: the AGC build with PR #67
(`open-solar-esp32-agc-touch.bin`). The pre-touch AGC and Muse opt
bins log `touch: disabled` and will not respond to taps. The GUI
fails loudly if the `--board` file is missing, so a tap can never
silently go nowhere.

## Layout

- `src/main.rs` — CLI, child spawn, event loop, present-on-new-frame,
  fps title, input handlers (mouse/touch → guest coords), scripted
  taps/drags, screenshot, summary.
- `src/cosim.rs` — cosim-tcp client: hand-rolled protobuf decode
  (proven in the Phase 0 spike), `DpiFormat`/`DpiRows` → RGBA
  framebuffer, publishes completed frames.
- `src/control.rs` — control-tcp client: `GuiInput` → `part touch
  input …` / `reset` command lines, on its own thread, with
  sent/acked/error counters.
- `src/input.rs` — pure pointer→guest mapping + `--tap` / `--drag`
  parsing, unit-tested on host.
- `src/frame.rs` — `Frame` + `SharedFrame`: `Arc` swap + generation
  counter handoff between the IO thread and the GUI thread. No lock
  is held while presenting.

## Known limits (Phase 2 scope)

- DSI only. The RGB/CrowPanel view is Phase 3 and gated on the
  missing `LcdEvent` emitter in the closed core.
- `R` sends a guest `reset` over control-tcp (the emulator process
  survives); a full child-process restart is Phase 4's Reset button.
- No egui chrome yet — that is Phase 4. The fps HUD is the window
  title for now.
