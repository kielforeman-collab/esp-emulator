# Phase 4 — fix round (2026-12-09)

Branch `native-gui-phase4-fixes`, commit `12d1090` (2 files,
+184/−21, parent `c52e215`). **Not pushed, no PR, no merge.**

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
