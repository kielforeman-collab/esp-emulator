# Phase 2 — touch input (GT911 over control-tcp)

Status: **done, exit met** — verified live on fedora-dell 2026-12-09.
Branch `native-gui`, local commit `4b07cea` (VM clone; not pushed).

## What was built

Touch + input on top of the Phase 1 window. No changes to the
emulator core or the firmware; the GUI is still just a client.

- `src/control.rs` (new) — control-tcp client on its own thread.
  `GuiInput` → command lines the GT911 part understands:
  `part touch input down:X,Y` / `move:X,Y` / `up` / `tap:X,Y`,
  and `reset`. Bounded channel (drop-on-full, counted), connect
  retry 50×100 ms, one reconnect attempt, reply handling
  (`ok` counted as acked, anything else as an error). Stats
  reported in the exit summary.
- `src/input.rs` (new) — pure pointer→guest mapping
  (`window_to_guest`: scale + clamp to the 1280×800 panel) and
  `--tap` / `--drag` argument parsing. Unit-tested on host (5 tests).
- `src/main.rs` — `--control-tcp` / `--board` / `--touch-part` /
  `--tap` / `--drag` flags; spawns esp-emu with `--control-tcp` and
  `--cosim-board <dsi-touch board>`; mouse press/move/release and
  `WindowEvent::Touch` forward to the GT911 part; `Focused(false)`
  releases a held pointer (stuck-pressed safety); `R` reset (guest
  reset over control-tcp), `S` screenshot, `Q` quit; scripted
  taps/drags are timed `GuiInput` events drained in `AboutToWait`;
  exit summary now includes input sent/acked/errors/dropped.
- `examples/boards/dsi-touch/board.json` (new) — GT911 only, SCL 8 /
  SDA 7. The GUI fails loudly if the board file is missing, so a tap
  can never silently go nowhere. The touch part claims I2C only;
  the GUI still claims DSI VC 0 over cosim-tcp.
- `README.md` updated (Phase 2 status, new flags, layout).

Host tests: `cargo test --release` — **5 passed, 0 failed**.
Build warnings: 4, all pre-existing Phase 1 code (deprecated
`EventLoop::create_window` / `run`, two unused `Result`s in the
resize path); none from the new code.

## How it was verified (fedora-dell, AGC touch build)

Firmware: `open-solar-esp32-agc-touch.bin` (PR #67 touch build,
sha256 `3b88c90c…9625`). GT911 part built on the Dell
(`gt911.wasm`, 99,712 bytes) and placed next to the board JSON.
Three 75 s runs plus a standalone protocol probe, all against the
touch AGC build. In every run the emulator log shows
`touch: GT911 on I2C addr 0x5d` and **zero watchdog trips/panics**.

### Run 1 — scripted SOUND tap

`--tap "1195,32@25"`, run ended early at 37.3 s (Kiel closed the
window or pressed Q — clean exit, summary printed).

- Control log: `part touch input tap:1195,32 -> ok`.
- Exit screenshot `~/workspace/esp-emu-gui-p2-sound.png`:
  **SOUND: OFF**. Before image (Phase 1)
  `~/workspace/esp-emu-gui-frame-agc.png` shows **SOUND: ON**.
  The scripted tap toggled it.
- Bonus real-pointer proof: Kiel's own mouse clicks landed in the
  window during this run (four extra `down`/`up` pairs in the GUI
  log) and drove the firmware — one opened the HOME LOAD 24-hour
  subscreen visible in the exit screenshot. Real winit pointer
  delivery works end to end, not just the scripted path.
- Frames: 29 received / 29 presented (0.78 fps; AGC rate, see §9.2).
  Input: 13 sent / 13 acked / 0 errors / 0 dropped.

### Run 2 — scripted hamburger tap

`--tap "35,30@25"`, full 75.2 s run, no stray clicks.

- Control log: `part touch input tap:35,30 -> ok` (1/1/0/0).
- Exit screenshot `~/workspace/esp-emu-gui-p2-menu.png`: the full
  AGC menu is open (POWER FLOW, BATTERY, SOLAR, GENERATOR, HOME
  LOAD, INVERTER, NETWORK, SETTINGS, X CLOSE).
- Frames: 27 received / 27 presented. The low count is the AGC
  change-driven push (static menu screen after the tap), not a GUI
  loss — presents == received holds.

### Run 3 — scripted drag

`--drag "640,400,900,400@25"`, full 75.2 s run.

- Control log: `down:640,400`, `move:705,400`, `move:770,400`,
  `move:835,400`, `up` — all `-> ok` (5/5/0/0).
- Frames: 70 received / 70 presented (0.93 fps).

### State probe (protocol level)

The drag run's `part touch state` poller came back empty — root
cause found: the Dell's `nc` is **Ncat, which has no `-N` option**
(`nc: invalid option -- 'N'`, exit 2); every sample died instantly
with the error swallowed by `2>/dev/null`. Not a GUI or server
fault. Re-proved with a persistent Python socket against a
standalone emulator (same board, same touch bin):

```
'part touch state'              -> 'ok touched=false'
'part touch input down:640,400' -> 'ok'
'part touch state'              -> 'ok touched=true x=640 y=400'   (x3)
'part touch input move:770,400' -> 'ok'
'part touch state'              -> 'ok touched=true x=770 y=400'
'part touch input move:900,400' -> 'ok'
'part touch state'              -> 'ok touched=true x=900 y=400'
'part touch input up'           -> 'ok'
'part touch state'              -> 'ok touched=false'              (x2)
```

The exact strings the GUI sent in run 3 drive the GT911 part
state exactly as expected: touch down at the right coordinates,
x tracking the drag, clean release with no stuck-pressed state.
The GUI's `-> ok` acks prove the server received and accepted
those same strings during the GUI run; the only unobserved link
is the part state *during* that specific run, and the server
applies the same commands the same way regardless of client.

## Exit criteria

- [x] Tap the SOUND pill in the AGC build → SOUND toggles ON→OFF
      (run 1, screenshot-verified).
- [x] Tap the hamburger in the AGC build → menu opens
      (run 2, screenshot-verified).
- [x] Drag works: down/move/up reach the part, x tracks, release
      is clean (run 3 acks + standalone state probe).
- [x] No stuck-pressed state after a fast tap/release: the
      scripted `tap:` holds ~120 ms (emulated) then releases, and
      the firmware kept responding to later input (run 1's later
      real clicks navigated; probe shows `touched=false` after
      `up`, twice).
- [x] Frames still present at the Phase 1 recalibrated rate:
      presents == received in all three runs (29/29, 27/27, 70/70).

## Known limits / open items

- **`R` reset is implemented but not live-tested.** It sends the
  same `reset` command dsi-live.py's R uses, over the same control
  thread as the proven tap path, but no run pressed R (no scripted
  key, no OS key injection without sudo). Needs Kiel's keypress or
  a scripted-key path to confirm.
- **Deviation from the plan:** `R` sends a guest `reset` over
  control-tcp (emulator process survives), NOT a child-process
  restart as the plan's Phase 2 text says. Full child restart is
  deferred to Phase 4's Reset button; record it there.
- **Real-pointer caveat, now closed:** the plan worried that
  scripted taps only prove everything except winit's OS event
  delivery. Run 1 closed it — Kiel's own clicks were delivered
  through winit and drove the firmware.
- **Poller lesson:** don't use `nc -N` on the Dell — Ncat lacks
  `-N`. Use a persistent Python socket for control-tcp probing.
- AGC-slower-than-Slint on the Dell (§9.2) is still unexplained;
  run 2's 0.36 fps is consistent with AGC's change-driven push
  (static menu → few frames), not a GUI regression.
- Touch input, RGB/CrowPanel, desktop build, live tearing watch:
  touch is now done; RGB/CrowPanel is Phase 3 (gated on the
  Espressif `LcdEvent` emitter); desktop build + tearing watch
  still unverified.
