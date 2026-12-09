# Phase 1 — Window + DSI frame display: DONE (2026-12-09)

**Exit criterion (recalibrated Dec 9, Kiel's pick): the GUI presents
frames as fast as the core delivers them — MET.** Over 60 s runs on
fedora-dell, frames presented == frames received for both bins, at
the Phase 0 spike's measured rate. The GUI is not the bottleneck;
the core is the ceiling, as expected.

## 1. What was built

`tools/esp-emu-gui/` — a binary Rust crate (host-only, no Xtensa
target needed), branch `native-gui`, commit `eca1749` on fedora-dell
(VM clone holds the identical tree; see §6):

- `src/main.rs` — CLI, `esp-emu` child spawn (stdout/stderr to a log
  file), `winit` 0.30 + `pixels` 0.17 window, present-on-new-frame
  only, fps in the window title, `S` screenshot (PNG), `Q` quit,
  `--secs N` auto-quit, exit summary.
- `src/cosim.rs` — cosim-tcp client: the Phase 0 spike's proven
  hand-rolled protobuf decode, `DpiFormat`/`DpiRows` → RGBA8
  framebuffer (RGB565 and BGR888), publishes completed frames. The
  GUI *is* the panel: claims DSI vc 0, no `--cosim-board`.
- `src/frame.rs` — `Frame` + `SharedFrame`: `Arc` swap + generation
  counter handoff between the IO thread and the GUI thread. No lock
  is held while presenting.
- `Cargo.toml` / `Cargo.lock` — `pixels 0.17`, `winit 0.30`,
  `png 0.18`; release profile `lto = "fat"`, `codegen-units = 1`.
- `README.md` — build/run/options/layout/limits.

Release binary: `target/release/esp-emu-gui`, 8.4 MB. Built with
`cargo build --release --offline` on fedora-dell (all deps cached
there). Build warnings: 6, all benign (`EventLoop::run` deprecated
in favour of `run_app` — kept, it is what the Phase 0 spike proved
— plus dead-code style notes).

## 2. Verification (fedora-dell, i7-6700HQ, Wayland session 2)

| Run | Frames received | Frames presented | Rate | presents == received |
|---|---|---|---|---|
| Muse Slint opt bin, 60 s | 228 | 228 | 3.79 fps | **yes** |
| AGC direct-draw bin, 60 s | 55 | 55 | 0.91 fps | **yes** |
| AGC bin, 30 s (repeat) | 30 | 30 | 0.99 fps | **yes** |
| AGC bin, 20 s (repeat) | 20 | 20 | 0.99 fps | **yes** |

- **Rate match:** Slint 3.79 fps vs the Phase 0 spike's 3.88 fps on
  the same machine and bin — within run-to-run noise (spike runs
  were 233/60 s; GUI runs 227–229/60 s). AGC 0.91–0.99 fps vs the
  spike's 0.97 fps — same. The GUI adds no loss: every frame the
  core delivers is presented exactly once.
- **Pixel check:** GUI screenshot vs the reference
  `~/workspace/muse-emu-frame-opt-hp.png` — 2,196 of 1,024,000
  pixels differ (0.214%), **all confined to one strip, x 415–741,
  y 168–177** — the live clock readout advancing between captures.
  No decode error: the framebuffer content is pixel-identical
  modulo live data.
- **Idle CPU (no spin-loop burn):** during a ~1 fps AGC run the GUI
  process used 14 CPU ticks in 10 s = **~1.4% of one core**
  (`ps` instantaneous 3.6%). The loop sleeps on
  `ControlFlow::WaitUntil` (250 ms cadence) and presents only on
  new frames; presents == received proves there are no spurious
  presents on a still screen.
- **No tearing (as far as observable here):** each present is a
  complete frame (presents are 1:1 with completed guest frames);
  no partial-frame present is possible in this design. Tearing on
  the physical screen was not directly watched — Kiel's visual
  check is the confirming one.
- **Clean runs:** zero watchdog trips, zero panics in the emulator
  logs; GUI exits cleanly, kills the child, writes the screenshot.

## 3. Bugs found and fixed during Phase 1

1. **`presents` counter read 0 while actually presenting.** The
   event-loop closure is `move`; a plain `u64` counter is *copied*
   into it, so increments inside never reached the summary printed
   after `run` returns. The first build reported "0 presented"
   while the framebuffer content (screenshot compare) proved frames
   were flowing. Fixed by making the counter an `Arc<AtomicU64>`
   (same treatment already applied to the other counters). The
   screenshot comparison is what caught the misdiagnosis — the
   presents were real, the counter was not.
2. **Blank frames inflated `presents` by 2.** The initial blank
   frame and the `DpiFormat` geometry-change blank are rendered but
   are not guest frames. Fixed with a `Frame::content` flag: only
   content frames count toward `presents`. After the fix the
   numbers are exact (228 == 228, 55 == 55).
3. **winit 0.30 API:** `Window::set_inner_size` is gone — it is
   `request_inner_size` now.

Also added while debugging: a 250 ms `AboutToWait` fallback that
requests a redraw if the generation moved (in case a proxy wake is
ever lost), and `user_events` / `redraws_requested` counters in the
summary. In the runs above the proxy path worked (229–230 user
events for 228–229 frames), so the fallback never had to fire.

## 4. AGC-slower-than-Slint anomaly — confirmed, still unexplained

On fedora-dell the GUI reproduces the Phase 0 finding exactly:
AGC ~0.91 fps vs Slint ~3.79 fps, while on fedora-hp AGC was faster
(58 vs 26 fps). The GUI is exonerated as a cause — both bins run
through the identical present path, and both present 1:1. Leading
hypothesis stands (PHASE0.md §3): AGC's demo ticker only pushes
frames when the screen changes (mostly static screen), while Slint
repaints continuously — or the AGC frame number advances
differently. Not a Phase 1 blocker; recorded as an open question in
the plan (§9).

## 5. What was NOT verified

- Touch input — that is Phase 2. No input code exists yet.
- Tearing watched live on the physical screen — not observable
  from here; design makes partial presents impossible, and Kiel's
  visual check is the confirming one.
- RGB / CrowPanel view — Phase 3, gated on the missing `LcdEvent`
  emitter in the closed core.
- The desktop (100.94.29.18) build — Phase 1 was built and verified
  on fedora-dell only. Phase 5 covers the desktop.

## 6. Tree / commit notes

- fedora-dell `~/workspace/esp-emulator`, branch `native-gui`,
  commit `eca1749` ("native-gui: Phase 1 — winit + pixels DSI
  window (recalibrated exit)"). Local only — nothing pushed, no PR.
- VM `~/workspace/esp-emulator`, branch `native-gui`, holds the
  identical tree (same message; hashes differ — the two clones were
  committed independently, no bundle was moved).
- Bins used (sha256 verified on fedora-dell):
  `open-solar-esp32-muse-opt.bin` `31d1e002…444f5`,
  `open-solar-esp32-agc.bin` `ed61608e…038c`.
- Logs on fedora-dell `~/workspace/`: `esp-emu-gui-slint-run.log`,
  `esp-emu-gui-agc-run.log`, `esp-emu-gui-frame-slint.png`,
  `esp-emu-gui-frame-agc.png`, matching `*-emu.log` files.
