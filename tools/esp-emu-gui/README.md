# esp-emu-gui — native Rust GUI for esp-emu (Phase 1)

A `winit` + `pixels` window showing the emulated MIPI-DSI display,
fed over the emulator's `--cosim-tcp` interface. The GUI spawns the
prebuilt `esp-emu` binary as a child process; it does not touch the
emulator core.

## Status

- **Phase 0 (done):** gate passes — DSI frames flow to a Rust cosim-tcp
  client; GT911 input strings nailed down; a `pixels` window opens
  under Wayland on fedora-dell. See `PHASE0.md`.
- **Phase 1 (this crate):** window + DSI frame display, recalibrated
  exit — the GUI must present frames as fast as the core delivers
  them, matching the Phase 0 spike's measured rate on the same machine
  and bin (fedora-dell: Slint ~3.9 fps, AGC ~1.0 fps). It does not
  chase the ~26 / ~58 fps figures from the research report — those
  were fedora-hp, a different machine.

## Build

```sh
cargo build --release
```

Host-only crate; needs a Rust toolchain and a Vulkan-capable GPU
(Mesa Intel works on fedora-dell). No Xtensa target needed.

## Run

```sh
./target/release/esp-emu-gui --firmware ~/workspace/open-solar-esp32-muse-opt.bin
```

The GUI spawns `esp-emu --chip esp32p4 --firmware <bin>
--cosim-tcp 127.0.0.1:5597 --net user`, claims DSI virtual channel
0, and presents frames as they arrive. It *is* the panel: do not
start the emulator with a `--cosim-board` that also claims vc 0
(one consumer per virtual channel).

Options:

| Flag | Default | Meaning |
|---|---|---|
| `--firmware <bin>` | (required) | Firmware `.bin` to run |
| `--esp-emu <path>` | `esp-emu` | Emulator binary |
| `--chip <name>` | `esp32p4` | Chip for `--chip` |
| `--cosim-tcp <addr>` | `127.0.0.1:5597` | cosim-tcp listen address |
| `--secs <n>` | 0 (run until Q/close) | Auto-quit after n seconds |
| `--screenshot <png>` | — | PNG of the last frame, written at exit |
| `--log <file>` | `esp-emu-gui-emu.log` | Emulator stdout/stderr |

Keys: `S` screenshot now, `Q` quit. The window title shows live
fps. On exit the GUI prints a summary: frames received vs frames
presented (they must be equal — the recalibrated Phase 1 exit),
rows events, and DSI payload bytes.

## Layout

- `src/main.rs` — CLI, child spawn, event loop, present-on-new-frame,
  fps title, screenshot, summary.
- `src/cosim.rs` — cosim-tcp client: hand-rolled protobuf decode
  (proven in the Phase 0 spike), `DpiFormat`/`DpiRows` → RGBA
  framebuffer, publishes completed frames.
- `src/frame.rs` — `Frame` + `SharedFrame`: `Arc` swap + generation
  counter handoff between the IO thread and the GUI thread. No lock
  is held while presenting.

## Known limits (Phase 1 scope)

- DSI only. The RGB/CrowPanel view is Phase 3 and gated on the
  missing `LcdEvent` emitter in the closed core.
- No touch input yet — that is Phase 2 (`down:X,Y` / `move:X,Y` /
  `up` / `tap:X,Y` over control-tcp, per PHASE0.md §4).
- No egui chrome yet — that is Phase 4. The fps HUD is the window
  title for now.
