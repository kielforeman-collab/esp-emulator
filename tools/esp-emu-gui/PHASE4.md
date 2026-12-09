# Phase 4 — egui chrome + settings menu (Dell verification)

Status: **built, verified live on fedora-dell 2026-12-09 — NOT DONE.**
The chrome works, but verification found two real bugs (stale PID
after Reset; chrome dead while paused), a spinning event loop, and
flaky click evaluation. Settings save/load, the scaling switch, and
live key rebind were NOT verified. Branch `native-gui`, local commit
`c52e215` (VM clone; **not pushed** — pushing needs Kiel's separate
direction). No Phase 3 work, no merge, no PR.

**Scope note:** the code verified on the Dell is exactly `c52e215`
(the Dell clone was checked out at `c52e215`, detached HEAD, tree
`a2ae7d14…` identical to the VM clone's `c52e215` tree). The VM
branch head has since moved to `0688efa` ("Phase 3/5: RGB CrowPanel
view, window scaling, firmware picker, HUD CPU, new key bindings"),
which changes `tools/esp-emu-gui/` further (+1,189/−109) — that
head was **not** built or verified on the Dell. The findings below
apply to `c52e215`; re-verify after any rebase onto `0688efa`.

## What was built (commit `c52e215`, 9 files, +2,676/−169, parent `f9ee644`)

egui 0.35.0 pinned (0.36+ needs wgpu 30; pixels 0.17.2 uses wgpu 29).
Top bar: Reset (full child-process restart), Guest reset, Screenshot,
Pause/Resume (SIGSTOP/SIGCONT), Hide chrome — plus HUD (fps, frames
received **and** presented, geometry, pixel format, core speed, part
list). Left panel: firmware.bin path, board picker (discovers
`examples/boards/*/board.json`, Rescan button), Apply & restart,
status line, part states. Bottom console: live child stdout/stderr
ring buffer (cap 1,000 lines), substring filter, Clear,
stick-to-bottom scroll. Collapsible with `H`; hiding leaves a clean
guest display. Present-on-new-frame loop untouched.

Settings menu (Kiel's addition, left panel under collapsed-by-default
"Settings" header): default firmware.bin path, default board,
display scaling (Nearest = Phase 1–3 pixel-perfect, Linear =
aspect-preserving stretch), key bindings (screenshot, quit,
hide-chrome, reset, pause) with click-to-rebind (next keypress
binds, Esc cancels). Persists to
`$XDG_CONFIG_HOME/esp-emu-gui/config.toml` (fallback
`~/.config/esp-emu-gui/config.toml`), pretty TOML; Save settings
button + Reset-to-defaults (keeps firmware/board); "unsaved changes"
hint until saved. CLI flags (`--firmware`, `--board`, `--scaling`)
override saved settings. Key names stored as winit `KeyCode` debug
strings; unknown names fall back to defaults with a warning.

VM checks: `cargo check` clean, zero errors (2 remaining warnings
are pre-existing winit `create_window`/`run` deprecations from
Phase 1/2 code); `cargo test` 9/9 pass (5 Phase 1–2 input tests +
4 new settings tests). `cargo fmt` applied.

## Build (fedora-dell)

`cargo build --release` in `tools/esp-emu-gui/`: **3m 46s, exit 0**,
only the 2 known pre-existing winit deprecation warnings. Release
binary 15,087,976 bytes at
`tools/esp-emu-gui/target/release/esp-emu-gui`.

Config seeded on the Dell for the load test
(`~/.config/esp-emu-gui/config.toml`): firmware
`/home/user/workspace/open-solar-esp32-agc-touch.bin`, board
`examples/boards/dsi-touch/board.json`, scaling `Nearest`, keys
screenshot KeyS / quit KeyQ / **hide_chrome KeyK** / guest_reset
KeyR / pause KeyP. No config file existed before (first runs used
defaults).

## Verification runs (fedora-dell, all Wayland, X11 backend via Xwayland)

Firmware: `open-solar-esp32-agc-touch.bin` (PR #67 touch build,
sha256 `3b88c90c…`) except Run A (Slint muse-opt bin,
sha256 `31d1e002…`). GT911 part `gt911.wasm` rebuilt on the Dell
(99,712 bytes). Zero watchdog trips/panics in every run. Window
2560×1600 (1280×800 logical, HiDPI scale 2) at screen (640,350);
window id varies per run (`0x600002`, `0xe00002`).

| Run | Dur | Bin | Recv / Pres | fps | Notes |
|-----|-----|-----|-------------|-----|-------|
| A | 60 s | Slint muse-opt | 180 / 180 | 3.00 | exact; console 121 = log file 121 |
| C | 75 s | AGC touch | 27 / 27 | 0.36 | scripted tap `35,30@25`, menu open (screenshot) |
| E | 180 s | AGC touch | 171 / 171 | 0.95 | exact; alt ports 5598/5557 (see below) |
| F | 180 s | AGC touch | 167 / 164 | 0.93 | Reset button works; Pause-after-Reset fails (bug 1) |
| G | 240 s | AGC touch | 67 / 65 | 0.28 | Pause works fresh; chrome dead while paused (bug 2) |
| H | 240 s | AGC touch | 230 / 225 | 0.95 | Settings expands once; Screenshot button works |
| I | 300 s | AGC touch | 278 / 274 | 0.92 | Settings header clicks 0/3 (flaky clicks) |
| J | 150 s | AGC touch | 143 / 141 | 0.95 | Hide button works; clean guest screenshot |

Input in every run: 100% acked, 0 dropped (A: 89/89, C: 114/114,
E: 269/269, F: 205/205 with 1 error — broken pipe on reset,
G: 104/104, H: 359/359, I: 451/451, J: 221/221).

## Exit criteria

- [x] Build clean on the Dell, binary runs, chrome visible.
- [x] Rate: presents == received in short runs and Run E
      (180/180, 27/27, 171/171). **Partial in longer AGC runs:**
      2–5 frames short (F: 3, G: 2, H: 5, I: 4, J: 2) — see
      "presents shortfall" below. No visible frame loss observed.
- [x] Chrome visible and correct (top bar, left panel, console,
      HUD) — screenshot-verified in every run.
- [x] Hide chrome → clean display: **PASS via the Hide button**
      (Run J, `esp-emu-gui-p4-hidden2.png`). Full AGC Flow visible,
      hamburger + all cards unobstructed. The `H` key was never
      tested live (keys don't reach the window here — see below).
- [x] Console lines match the log file in steady state
      (A: 121 = 121, G: 114 = 114). After a Reset they diverge
      **by design**: the console accumulates both child
      incarnations (F: 231) while the log file is recreated per
      child (F: 116). `restart_emu` does `File::create` on the log
      path and pushes a `--- reset: emulator restarted ---` marker
      to the console.
- [x] Scripted tap still works in the Phase 4 build (Run C:
      hamburger tap opened the AGC menu, screenshot-verified).
- [x] Reset button does a full child restart (Run F: second
      `spawning esp-emu` line in the run output, new child PID,
      frames resume).
- [~] Pause/Resume: **PARTIAL — two bugs.** Pause works on a fresh
      PID (Run G: child `Sl` → `Tl`, status `paused (SIGSTOP)`).
      Resume is dead while paused (bug 2). Pause after a Reset
      fails outright (bug 1).
- [ ] Settings save/load round-trip: **NOT verified live.** The
      panel was seen expanded once (Run H); the Save button was
      never clicked and the scaling combobox never exercised live.
      Unit tests (4 settings tests) pass on the VM; that is not a
      live round-trip. Config load is also not cleanly proven live:
      every run passed `--firmware`/`--board` on the CLI, which
      override the file.
- [ ] Scaling switch Nearest↔Linear: **NOT verified live** (never
      reached the combobox). At exact 2× fit the two modes may look
      identical anyway — verify via the selected option + saved
      file, not pixels.
- [ ] Live key rebind: **NOT verified** (keys don't reach the
      window in this environment — see below).

## Bug 1 — Pause after Reset signals a dead PID (confirmed in code)

Run F: Reset first, then Pause → status line
`pause failed: No such process (os error 3)`, button flips to
"Resume", chrome believes it is paused, but the child keeps
running (state `Sl`, frames flowing). The status lies.

Root cause: `set_paused` reads `emu_pid`, an `Arc<AtomicU32>`
set **once** at spawn (`main.rs:539`, initial child id) and never
updated. `restart_emu` updates only `proc.pid` — the `EmuProc`
struct field (`main.rs:297`) — not the `emu_pid` atomic. After
any Reset / Apply & restart, Pause/Resume SIGSTOP/SIGCONT the
killed original PID. Fix is one line: store the new pid into
`emu_pid` in `restart_emu` (or have `set_paused` read `proc.pid`).

## Bug 2 — Chrome dead while paused (one-way door)

Run G: Pause (fresh PID) stopped the child correctly. After that,
three consecutive clicks — Resume, Reset, Pause-again — had **zero
effect**: child stayed `Tl`, spawn count stayed 1, status stayed
`paused (SIGSTOP)`. The only recovery is killing the GUI
(`--secs` expiry). Pause is a one-way door.

Hypothesis (from the code, not yet proven by experiment): egui
passes only run on a `RedrawRequested` that passes the guard
(`main.rs`: `if !guest_dirty && !chrome_dirty { return; }`), and
a stopped child produces no new frames (`guest_dirty` false) and
no console lines. `chrome.needs_repaint()` (egui's
`has_requested_repaint`) does not rescue it — egui-winit's
`on_window_event` reports repaint via the `EventResponse.repaint`
field (which `main.rs` turns into a `request_redraw()` that the
guard then drops) without setting the ctx flag the guard reads.
Fix direction: run the egui pass on any input event (don't let
the guard drop a redraw requested after a pointer/key event), or
request a redraw unconditionally on a short cadence while the
chrome is visible.

## Flaky click evaluation while running (same root as bug 2, probably)

Top-bar buttons worked 4/4 (Reset, Pause, Screenshot, Hide).
The Settings header toggled **1 of 4 attempts at identical
coordinates** (Run H: yes; Run I: no, no, and a 1-second hold
also no — the mid-press screenshot shows no hover highlight on
the header, i.e. egui had not processed the press at all).
Clicks are only evaluated when a guest frame happens to drive an
egui pass; at ~1 fps on the Dell the evaluation window is
erratic. A real mouse user would see the same flakiness.
Two early "failures" were my own mis-aim (clicked the Parts
heading, normalized y=250, instead of Settings at y≈197) —
coordinates below are corrected.

## Event-loop spin (observed, needs a look)

The exit summary's `redraws_requested` counter increments only
in the `RedrawRequested` arm (`main.rs:838`). Run I reported
25,095,710 over 300.6 s — **~83,500 RedrawRequested events per
second**. The loop never waits. Likely mechanism: the prelude
calls `window.request_redraw()` whenever `egui_repaint` is true,
and something keeps it true (candidate: cursor blink in the
firmware text field, or egui requesting a repaint every pass),
so each `RedrawRequested` schedules the next. The guard skips
the actual render, so presents stay correct, but the idle goal
of the present-on-new-frame design is defeated and ~1 core
burns. GUI CPU was not measured; check before calling this
cosmetic.

## Presents shortfall in longer AGC runs

Short runs and Run E are exact; 150–300 s AGC runs fall 2–5
frames short. `presents` only counts frames where `f.content`
is true (`main.rs` present arm), while `received` counts every
frame — so the gap is most likely occasional blank
(`content=false`) frames in the AGC change-driven stream. No
dropped *visible* frame was observed in any screenshot. Worth
confirming, not a blocker.

## Occlusion (layout finding for Kiel)

With chrome visible, the left panel covers roughly the left
quarter of the guest (guest x ≈ 0–326 of 1280 hidden, including
the guest's hamburger at (35,30) and the left of the SOLAR card)
and the bottom console covers the bottom ~113 guest px. Hiding
the chrome restores the full guest (Run J screenshot). Whether
the chrome should overlay the guest or sit beside it (shrinking
the guest area) is a design call — currently it overlays.

## Input-injection environment notes (fedora-dell)

- pyatspi `generateMouseEvent`/`generateKeyboardEvent` are dead
  under Xwayland here: the pointer never moved (verified with
  `XQueryPointer`). All button tests used direct XTest via ctypes
  (`~/workspace/xtest.py`: `move`/`click`/`down`/`up`/`key`),
  which works for mouse — pointer movement verified.
- XTest **keys** did not trigger any action even with explicit
  `XSetInputFocus` + `XRaiseWindow` (focus verified `0x600002`):
  `S` wrote no screenshot file, `H`/`K` never hid the chrome.
  Cause undetermined (Xwayland focus vs egui consuming the key
  vs binding lookup). So the `H`/`P`/`S`/`Q`/`R` shortcuts and
  live key rebind are **untested live**, not proven broken.
  Helpers on the Dell (`~/workspace/`): `xtest.py` (works),
  `winpos.py` (Xlib position), `winfocus.py`
  (XRaiseWindow + XSetInputFocus), `gui-ctl.py` (pyatspi —
  do not use; `winpos` subcommand also broken), `ptr.py`
  (XQueryPointer). `/dev/uinput` is root-only, no `evdev`,
  no `ydotool`/`wtype`/`xdotool`/`wmctrl`; `gnome-screenshot`
  not installed, GNOME Shell D-Bus Screenshot denied; working
  window capture is `import -window <id>` (ImageMagick) with
  `DISPLAY=:0 XAUTHORITY=/run/user/1000/.mutter-Xwaylandauth.*`
  (name changes per boot — re-check with
  `ls /run/user/1000/.mutter-Xwaylandauth.*`).
- Dell went offline on the tailnet once mid-verification
  (~07:14 MST, ~2 min), then came back; cause unknown, no work
  lost. The CrowPanel clean-room agent ran live GUI verifications
  on the same Dell concurrently — Run E's first attempt failed
  with `cosim: registration refused: DSI virtual channel 0 is
  already claimed by "tcp:1"`, so Run E used alternate ports
  `--cosim-tcp 127.0.0.1:5598 --control-tcp 127.0.0.1:5557`.
  Do not run two GUI verifications on the same ports at once.
- Dell stash `stash@{0}` "phase2-uncommitted-preserved" untouched
  — **do NOT drop it**. It holds the Phase 2 uncommitted files
  incl. `examples/boards/dsi-touch/gt911.wasm`.

## Screenshots (VM copies, `~/workspace/`)

- `esp-emu-gui-p4-chrome.png` — chrome visible, Slint home (guest frame).
- `esp-emu-gui-p4-tap.png` — AGC menu open after scripted tap (guest frame).
- `esp-emu-gui-p4-win.png` — window, chrome visible.
- `esp-emu-gui-p4-pause.png` — Run F: Pause after Reset, status
  `pause failed: No such process (os error 3)`, button "Resume".
- `esp-emu-gui-p4-pause2.png` / `esp-emu-gui-p4-pause3.png` — Run G:
  Pause works fresh (`paused (SIGSTOP)`); Resume/Reset dead.
- `esp-emu-gui-p4-settings.png`, `esp-emu-gui-p4-settings2.png` —
  mis-aimed clicks (Parts heading, no-ops). Do not use as evidence.
- `esp-emu-gui-p4-settings3.png` (+ `...-crop.png`) — Run H:
  Settings expanded (scaling combobox visible, key-bindings label
  wraps to two lines and the second line is clipped by the
  separator; Window/Zoom + binding rows + Save button not visible
  in that frame — captured mid-open-animation, which advances per
  egui pass, so at ~1 fps it can look incomplete for seconds).
- `esp-emu-gui-p4-setI-before.png`, `esp-emu-gui-p4-setI.png`,
  `esp-emu-gui-p4-setI-press.png`, `esp-emu-gui-p4-setI-long.png` —
  Run I: Settings header clicks that did not toggle (press shot
  shows no hover highlight).
- `esp-emu-gui-p4-hidden2.png` — **Run J: chrome hidden, clean
  guest** — full AGC Flow, hamburger + all cards visible.
- `esp-emu-gui-p4-hidden.png`, `esp-emu-gui-p4-hidden-H.png`,
  `esp-emu-gui-p4-hidden-H2.png` — all three still show full chrome
  (hide key did not take effect). Do not present as hidden proof.

Logs on the Dell (`~/workspace/`): `esp-emu-gui-p4-runA.out`,
`esp-emu-gui-p4-slint.log`, `esp-emu-gui-p4-runC.out`,
`esp-emu-gui-p4-agc.log`, `esp-emu-gui-p4-runD.out`,
`esp-emu-gui-p4-agc2.log`, `esp-emu-gui-p4-runE.out`,
`esp-emu-gui-p4-agc3.log`, `esp-emu-gui-p4-runF.out`,
`esp-emu-gui-p4-agc4.log`, `esp-emu-gui-p4-runG.out`,
`esp-emu-gui-p4-agc5.log`, `esp-emu-gui-p4-runH.out`,
`esp-emu-gui-p4-agc6.log`, `esp-emu-gui-p4-runI.out`,
`esp-emu-gui-p4-agc7.log`, `esp-emu-gui-p4-runJ.out`,
`esp-emu-gui-p4-agc8.log`.

## Open items (fix before merge)

1. Bug 1: update `emu_pid` on restart (`main.rs` — one line).
2. Bug 2 (+ flaky clicks): make chrome input work without a new
   guest frame — egui pass must run on input events, not only on
   frames. Re-verify Resume/Reset/Settings/Hide while paused and
   the Settings header toggle repeatedly.
3. Event-loop spin: find what keeps requesting redraws (~83k/s)
   and restore idle waiting; measure GUI CPU.
4. Presents shortfall: confirm blank-frame hypothesis (log
   `content=false` receives) or find the real loss.
5. Settings save/load round-trip + scaling switch + key rebind:
   still unverified live. Needs working input (fix 2 first, then
   re-run: expand Settings, switch scaling to Linear, Save,
   check the config file, relaunch, confirm loaded values).
6. Keyboard shortcuts (`H`/`P`/`S`/`Q`/`R`): untested live —
   needs a working key-delivery path on the Dell (XTest keys
   failed here) or Kiel pressing them.
7. Settings label wrap: "Key bindings (click Rebind, then press a
   key; Esc cancels):" is too wide for the panel — second line
   clipped by the separator. Shorten or widen the panel.
8. Overlay-vs-beside layout call (occlusion): Kiel's call.
9. Do NOT push Phase 4 without Kiel's separate direction.
---

## Addendum — fix round merged into native-gui (2026-12-09)

The record below was written on branch `native-gui-phase4-fixes`
before the merge and is kept verbatim as the fix-round record.
Open items 1–4 and 7 in the list above are addressed in code by
commit `12d1090` and still need Dell re-verification on the
merged code.
# Phase 4 — fix round (2026-12-09)

Branch `native-gui-phase4-fixes`, commit `12d1090` (2 files,
+184/−21, parent `c52e215`). **Merged into `native-gui`
2026-12-09; not pushed, no PR.**

> Note: this file does not exist on the `c52e215` line — the full
> Phase 4 verification record is `tools/esp-emu-gui/PHASE4.md` as
> added in commit `8abba4d` on the `native-gui` line (on top of
> `0688efa`). This file records only the fix round against the
> `c52e215` code. The base findings it fixes are: bug 1 (Pause
> after Reset signals a dead PID), bug 2 (chrome dead while
> paused), the ~83k/s event-loop spin, the 2–5 frame presents
> shortfall, and the wrapping key-bindings label.

## What changed (commit `12d1090`)

All in `tools/esp-emu-gui/src/main.rs` unless noted.

1. **Bug 1 — Pause after Reset.** `restart_emu` takes the
   `emu_pid` atomic now and stores the new child pid in it
   (`main.rs`, next to `proc.pid = child.id()`). `set_paused`
   signals the live child after any Reset / Apply & restart.
2. **Bug 2 — chrome dead while paused.** New `input_dirty` flag:
   set in the event-loop prelude whenever egui-winit reports an
   input event as repaint-worthy, counted as chrome-dirty by the
   `RedrawRequested` guard, cleared when a pass runs. A click
   while paused (no frames, no console lines) now drives an egui
   pass, so Resume/Reset/Settings evaluate. Same fix should cure
   the flaky Settings header clicks while running (1/4 landed) —
   those only evaluated when a guest frame happened to drive a
   pass.
3. **Event-loop spin — root cause proven in the egui-winit
   source.** `egui-winit 0.35`'s `on_window_event` returns
   `repaint: true` for `WindowEvent::RedrawRequested` itself, and
   the prelude did `if egui_repaint { window.request_redraw(); }`
   for every event — each redraw synchronously re-armed the next,
   ~83k/s, loop never waited. The prelude no longer re-arms for
   `RedrawRequested`. Second spin path, also fixed: the
   `AboutToWait` fallback redrew immediately whenever
   `chrome.needs_repaint()` was true, but
   `has_requested_repaint()` stays true while a *delayed* repaint
   is pending (cursor blink, animation), so a focused text field
   would spin it. egui's repaint callback now records the
   deadline (`chrome.rs`: `set_request_repaint_callback` +
   `take_repaint_deadline()`), and `AboutToWait` sleeps until
   `min(deadline, now + 250 ms)` instead of redrawing immediately.
   Also fixed while in the guard: it consumed the console-dirty
   flag (`take_dirty()`), so the chrome pass never saw new lines.
   The guard now peeks (`ConsoleLog::dirty()`, new in `chrome.rs`)
   and the pass consumes the flag after snapshotting the lines.
4. **Presents shortfall — instruments, plus a finding.** The exit
   summary now reports `blank frames presented (content=false)`
   and `coalesced generations skipped between presents`. Note the
   analysis that motivated both counters: blank frames are
   published only on geometry change (`cosim.rs`) and are NOT
   counted in `received`, so blanks cannot explain a shortfall —
   the likely mechanism is winit coalescing two
   `request_redraw`s into one `RedrawRequested` (a burst of
   frames presents only the latest). The counters will confirm or
   refute that on the Dell: shortfall == coalesced (with blanks
   near 0) means coalescing, not loss.
5. **Key-bindings label.** Shortened to "Key bindings (click to
   rebind; Esc cancels):" and the left panel widened 280 → 320 so
   it fits on one line (verify visually on the Dell).

## VM checks (2026-12-09)

- `cargo check`: clean, only the 2 pre-existing winit
  deprecation warnings (`create_window`/`run`).
- `cargo test`: **9/9 pass** (5 input + 4 settings tests).
- `cargo fmt`: applied, `--check` clean.
- VM disk-quota incident while testing: the home volume
  reported "Disk quota exceeded (os error 122)" on link — only
  ~13–33 MB headroom at the time despite `df` showing 45 GB free.
  Freed 268 MB with `cargo clean -p esp-emu-gui` (stale crate
  artifacts only; deps untouched), after which the test binary
  linked fine. The 733 MB sccache cache was left alone.

## Dell state found (2026-12-09, before sync)

- Dell clone HEAD is **`5458f13`** ("Phase 1 verification
  report"), on branch `native-gui` — **not** `c52e215` as the
  task assumed. `c52e215` exists in the repo as an object but is
  not checked out; the working tree is the Phase 1 tree (no
  `chrome.rs`). The `c52e215` release binary is still present
  (`target/release/esp-emu-gui`, 15,087,976 bytes, Dec 9 07:09).
- `git stash list`: `stash@{0}` "phase2-uncommitted-preserved"
  intact. Untracked `examples/boards/dsi-touch/` intact
  (contains the rebuilt `gt911.wasm`).
- AGC touch bin sha256 matches: `3b88c90c…`.
- XAUTHORITY: `/run/user/1000/.mutter-Xwaylandauth.ZEI1Z3`.
- No listeners on 5597/5556/5598/5557 (no port collision at
  check time).
- Because the checkout is at `5458f13`, syncing the fix branch
  to the Dell also needs the checkout to move to
  `native-gui-phase4-fixes` — the Dell's `native-gui` branch must
  NOT be moved.

## BLOCKED — Dell sync stopped at an execution-risk check

The fix bundle was built on the VM
(`~/workspace/phase4-fix.bundle`, 5,012 bytes, `git bundle
verify` OK: ref `12d1090` `native-gui-phase4-fixes`, requires
`c52e215`). Copying it to the Dell and fetching/checking it out
there failed an execution-risk check, and the task's stop rule
applies: **stopped, nothing copied to the Dell, nothing checked
out, built, or run there.** The VM fix commit `12d1090` is done
and verified on the VM (above); the Dell side is untouched.

To resume (needs Kiel's / parent's direction on the flagged
step): copy the bundle to the Dell, `git bundle verify`,
`git fetch … native-gui-phase4-fixes:native-gui-phase4-fixes`,
`git checkout native-gui-phase4-fixes`, verify the tree is
`c53ed73d…`, then `cargo build --release`.

## Still to verify on the Dell (once unblocked)

- Baseline first, with the existing `c52e215` release binary:
  `redraws_requested` rate and GUI CPU over a 60 s run
  (before/after for the spin fix).
- Fixed build: Pause→Resume→Reset→Pause cycles; Settings
  header toggles repeatedly; settings save/load round-trip
  (expand Settings, scaling → Linear, Save, check
  `~/.config/esp-emu-gui/config.toml`, relaunch, confirm loaded
  values); live key rebind; shortcuts H/P/S/Q/R (XTest keys did
  not reach the window in the last round — report honestly what
  could not be tested).
- Long AGC run: `presents` vs `received` vs the new `blanks` /
  `coalesced` counters (see §4 above); `redraws_requested`
  should be ~frames + small, not ~83k/s.
- Screenshot-check the shortened key-bindings label on one line.
