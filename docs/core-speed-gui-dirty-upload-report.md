# GUI dirty-region texture upload (2026-12-26)

## Problem

The `pixels` crate's `render_with` unconditionally
`write_texture`s the whole guest frame (4 MiB at 1280x800) on
every present, chrome-only passes included. PR #53 cut how
often that happened; the upload itself was still whole-frame.

## Change

`tools/esp-emu-gui/src/surface.rs`: own wgpu surface +
guest texture, replacing the `pixels` dependency (wgpu 29 +
pollster directly, same versions egui-wgpu 0.35 shares).

- `update_frame` diffs the new guest frame row by row
  against the CPU frame, copies only changed row bands
  (gaps <= 4 rows merged), queues them; present uploads
  only queued bands via `write_texture` with a y origin.
  A chrome-only present uploads nothing.
- Scaling semantics unchanged: PixelPerfect = integer
  scale, centred, letterbox, nearest; Fill = aspect fit,
  linear. Rect math reuses `input::guest_rect`, the same
  function pointer mapping inverts.
- SUMMARY gains `guest texture upload: N bytes in M bands`.
- First live build had the texture upside down (UV v
  flipped in the shader; Kiel spotted it on the HP).
  Fixed: top of window samples v=0 (top row).

## Measured (HP i5-8250U, Wayland, release)

- AGC touch, 35 s, taps at 8/14 s, paced 1.000x:
  identity 36+0=36 exact, input 72 acked/0 errors,
  upload 16,128,000 B in 73 bands = **437.5 KiB/present**
  vs 4096 KiB whole-frame (9.4x less), GUI CPU 1.2%.
- Muse, 30 s, static screen: identity 3+0=3 exact,
  125 chrome passes uploaded 0 extra bytes (old path:
  ~512 MiB), GUI CPU 1.0%. Guest 0.859x cumulative at
  30 s under HP load (bridge-bound, not GUI).
- Microbench (`bench_dirty`, ignored test, release):
  10%-rows animated: diff 0.349 ms + band copy 0.015 ms,
  upload 400 KiB vs 4096 KiB; whole-frame copy alone
  0.258 ms. 100% change: diff 0.007 ms (first row
  differs, but every row still compared), copy 0.263 ms,
  upload 4000 KiB. The diff is not free — the win is
  upload bytes and chrome-only presents, not CPU copy.
- Tests: GUI 91 passed / 2 ignored (5 new dirty-band
  tests + bench). Relaunched live on HP after the UV
  fix: AGC 1.000x, 594 DSI frames/10 s.

## Not verified

- Kiel's visual confirmation of orientation after relaunch
  (no window screenshot route on Wayland here; guest
  framebuffer screenshot does not exercise the renderer).
- CrowPanel RGB path on the new surface.
- Linear/Fill scaling visual check; resize/geometry-change
  live (unit + code path only).
