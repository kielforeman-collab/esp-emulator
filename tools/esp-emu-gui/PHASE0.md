# Phase 0 — Gate + spike: DONE (2026-12-09)

Gate question: does the closed core deliver `DsiEvent`s to a cosim-tcp
consumer? **Yes — gate passes.** Frames flow to a Rust client with no
core changes. What failed is an expectation, not the gate: the frame
rates on fedora-dell are far below the numbers in the plan (§2), which
were fedora-hp measurements misattributed to fedora-dell. See §3.

## 1. Spike (throwaway, not in this repo)

`esp-emu-gui-spike`: std-only Rust, hand-rolled protobuf varint decode
mirroring `tools/cosim_tcp/wire.py`. Registers as consumer `"spike"`
with `DsiClaim` vc 0, reads `DpiFormat`/`DpiRows`, applies rows to a
framebuffer, prints frames + fps. No `--cosim-board`: the spike IS the
panel (a board part claiming vc 0 would fight it — one consumer per
virtual channel). Command used:

```
esp-emu --chip esp32p4 --firmware <bin> --cosim-tcp 127.0.0.1:5597 --net user
./esp-emu-gui-spike --cosim-tcp 127.0.0.1:5597 --secs 60
```

## 2. Results

All rates are distinct `DpiRows.frame` values per second — the same
counting `dsi_panel.apply_rows` and `dsi-live.py`'s viewer use.

| Run | Frames / 60 s | Rate | Rows events | DSI bytes |
|---|---|---|---|---|
| VM, Muse Slint opt bin | 239 | 3.98 fps | 270 | 8,145,075 |
| fedora-dell, Muse Slint opt bin | 233 | 3.88 fps | 264 | 7,991,379 |
| fedora-dell, AGC bin | 29 / 30 s | 0.97 fps | 101 | 3,777,532 |

- Format in every run: `stream on: 1280x800 fmt=1` (RGB565, 2 bpp).
- fedora-dell Slint cross-checked with an independent Python consumer
  (`tools/cosim_tcp/wire.py`): 3.93 fps over 30 s — the Rust spike
  counts correctly.
- AGC run reproduced twice on an idle machine (load ~1.4): 29 frames,
  101 rows events, 3,777,532 bytes both times — byte-identical, so the
  number is a property of the firmware + host, not contention.

Emulator logs confirm clean runs: `display: DSI panel up (1280x800,
76 MHz pixel clock)`, consumer `"spike"` attached/detached, no
watchdog trips, no panics. (The `disp_on_off unsupported (262)` line
is the known firmware-handled case, not a failure.)

## 3. Rate correction — read this before Phase 1

The plan's §2 table lists "~25.8 fps" for the Muse Slint bin on
fedora-dell and "~58 fps" for the AGC bin. Those were measured on
**fedora-hp**, a different, faster machine — not on fedora-dell
(i7-6700HQ). On fedora-dell the measured rates are **Slint ~3.9 fps**
and **AGC ~1.0 fps**.

Consequences:

- Phase 1's exit criterion ("~26 fps on fedora-dell") will not be
  met on this machine. The GUI cannot fix it — the core is the
  ceiling (§8 of the plan). Recalibrate Phase 1's exit to "matches
  the spike's measured rate on the same machine and bin" instead of
  an absolute fps number, or move Phase 1 verification to the faster
  machine.
- Open question: AGC is *slower* than Slint on fedora-dell (0.97 vs
  3.88 fps) but was *faster* on fedora-hp (58 vs 26 fps). Unexplained.
  Possibilities: AGC's demo ticker / frame pacing only pushes frames
  when the screen changes (mostly static screen), while Slint repaints
  continuously; or the AGC frame number advances differently. Does not
  block the gate, but Phase 1 should not assume AGC is the fast path
  on this machine — measure it there.

## 4. GT911 input KIND strings (nailed down)

From `examples/parts/gt911/src/lib.rs::on_input`, confirmed against
the browser demo's forwarding code (`dsi-demo.html`) and
`tools/dsi-live.py`:

- `down:X,Y` — finger down (clamped to panel size)
- `move:X,Y` — move, only while a finger is down
- `up` — lift
- `tap:X,Y` — down and up again (short press)

Over control-tcp: `part touch input down:X,Y` etc. (`dsi-live.py`
line ~354). Phase 2 uses these verbatim.

## 5. Wayland window (fedora-dell)

`pixels-spike`: `pixels` 0.17.2 / `winit` 0.30 / `wgpu` 29.0.4.
Mesa Intel Vulkan ICD present (`intel_icd.x86_64.json`,
`libvulkan.so.1`). Window opened in Kiel's active Wayland session
(session 2, type `wayland`, `WAYLAND_DISPLAY=wayland-0`) and presented
**298 frames in 5 s**, exit 0. Two winit-0.30 API notes for Phase 1:
`WindowBuilder` is gone — use `Window::default_attributes()` +
`event_loop.create_window(attrs)`; share the window via `Arc<Window>`
because `pixels` borrows it while the event-loop closure needs it.

## 6. What Phase 1 starts from

- Spike source (throwaway, outside the repo):
  `~/workspace/esp-emu-gui-spike/` (VM) — copy on fedora-dell at
  `~/workspace/esp-emu-gui-spike`.
- Bins used: `~/workspace/open-solar-esp32-muse-opt.bin`
  (sha256 `31d1e002…444f5`), `~/workspace/open-solar-esp32-agc.bin`
  (sha256 `ed61608e…`).
- Logs: `~/workspace/esp-emu-gui-spike/vm-spike.log`,
  `~/workspace/esp-emu-gui-spike-hp.log` (fedora-dell, Slint),
  plus the matching `*-emu.log` emulator logs.
- This branch's base: fork main `e0f968c0`. No code committed here
  yet — Phase 1 creates `tools/esp-emu-gui/` per the plan.
