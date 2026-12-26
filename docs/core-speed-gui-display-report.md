# GUI display pipeline — profile and fix (2026-12-25)

Fork only; nothing upstream. Measured on the HP laptop
(i5-8250U, Fedora 45, Wayland) after PR #52 (RV32 JIT inline
fast memory). Firmware muse
`open-solar-esp32-muse-main-d57fe63.bin` (P4, dsi-touch board,
1280x800) and AGC touch. GUI isolated config, 1600x1000
window, `--secs 35`, ratio from bridge 10 s log lines.
HP load varied through the evening (Chrome etc.), so ratios
are same-evening pairs, not comparable to the quieter
1.57x headless / 1.11x GUI numbers in the fastmem report.

## Profile: where GUI-mode time went

Muse's screen is static after boot: bridge DSI frames
~1780/35 s but the changed-rows encoder correctly sent only
69 rows events / 4.3 MB, GUI frames received 3. Decode/
convert/encode were not the cost. The GUI itself was:

- Chrome (egui) passes: 2094-2392 per 35 s = **59.2/s**,
  each pass re-uploading the whole 1280x800 guest texture
  (`pixels` `render_with` does a full `write_texture`,
  4 MiB) and re-rendering/presenting the full surface,
  guest unchanged. GUI main thread sampled mostly in
  swapchain acquire (vsync wait); GUI CPU 10.6-14.2% of
  one core.
- Redraw spin: **45k-239k `on_redraw` calls per 35 s** for
  ~2.1k actual passes. Root cause: console dirty flag was
  only consumed inside `console_ui`, which never runs with
  the console drawer closed (default), so after the first
  console line AboutToWait requested a redraw every loop
  iteration; `on_redraw` dropped it as throttled (16 ms
  chrome-only cap) and the cycle repeated. AboutToWait
  also requested redraws for repaint-deadline/console
  wakeups without checking the throttle on_redraw enforces.

## Fix

- `chrome.rs`: refresh/consume the console cache on every
  chrome pass, drawer open or not (`refresh_console_cache`).
- `app.rs`: AboutToWait chrome-only wakeups respect the
  pass throttle and wake at throttle expiry via WaitUntil
  instead of spinning; input/guest-frame wakeups exempt.
- Chrome-only pass cap 16 ms -> 50 ms (20/s max; HUD/
  sparkline/blink only — guest and input passes exempt).
- Periodic 250 ms chrome refresh so HUD core-speed/fps and
  4/s sparkline sampling stay live on a static guest
  (without it: 14 passes/35 s, HUD frozen; an intermediate
  build that woke for the period without treating it as
  dirty in on_redraw spun at 4.4M redraws — caught in
  measurement, fixed, not shipped).

## Results (HP, muse GUI)

Before (same evening): unpaced 0.98-1.00x at 30 s
(1.15x in the first, quieter run), chrome 59.2/s,
redraws 45k-239k/35 s, GUI CPU 10.6-14.2%.

After: unpaced **1.132x, 1.133x** at 30 s; paced
0.986x/0.996x at 20/30 s (holds ~1.0x); chrome passes
**4.2-5.3/s**, redraws **147-189/35 s**, GUI CPU
**1.0-1.2%**. Identity exact every run
(presents 3 + coalesced 0 = received 3).

AGC touch unpaced after: 3.345x at 30 s, frames
108 presented + 0 coalesced = 108 received, input
67 acked / 0 errors, GUI CPU 1.7%.

## Verification

- GUI tests 86 passed / 1 ignored (new throttle-interval
  test), `cargo fmt` clean on HP, release build clean
  (3 pre-existing warnings).
- Not verified: Kiel live visual/HUD check, animated
  full-change guest at 60 fps (guest-frame passes still
  upload whole texture per present — next display lever
  if a firmware animates full-screen), CrowPanel RGB path.

## Next, in profile order

1. Block-cache conflict churn (1.163M builds).
2. `h_exec` remainder: native Csrrw + FPU.
3. Tick/after_round batching.
4. Guest-frame texture upload (dirty-band upload or
   direct texture render) if animated firmware needs it.
