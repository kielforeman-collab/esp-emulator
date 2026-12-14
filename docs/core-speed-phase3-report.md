# Phase 3 — Display fast path report

Plan: `docs/core-speed-plan.md` Phase 3. Exit: (a) display path
<10% of host CPU at muse's highest sustained guest refresh, and
(b) synthetic 60 fps × 1280×800 RGB565 (~123 MB/s) benchmark with
transport + conversion measured separately, <10% target applied.
Frame identity vs Phase 1 output either way. memfd/shared-memory
transport only if loopback cosim-tcp profiles >10% in (b).

All CPU figures are % of one core unless stated. Benchmarks are
ignored tests, reproducible:

```
cd tools/esp-emu-bridge && cargo test --release bench_display -- --ignored --nocapture --test-threads=1
cd tools/esp-emu-gui    && cargo test --release bench_display -- --ignored --nocapture --test-threads=1
```

## Baseline (VM, before this phase, 1280×800)

| Stage | ms/frame | % core @60 fps |
|---|---|---|
| Bridge control-tap RGB565→RGBA (eager, every DSI frame) | 2.538 | 15.2 |
| Bridge DsiEvent encode, full-change | 0.496 | 3.0 |
| Bridge encode, unchanged (row diff only) | 0.342 | 2.1 |
| GUI decode+convert+assemble, full-change | 1.781 | 10.7 |
| GUI RGB565→RGBA alone | 1.522 | 9.1 |

The tap conversion alone broke the exit, and in DSI mode nobody
polls it — the GUI reads pixels over cosim-tcp. Copies per frame:
DMA read → accum extend → drain collect → board `to_vec` → queue →
encoder `to_vec` + per-message `ld`/`wrap` copies → GUI `decode`
copied every chunk twice more.

## Changes

- **esp32sim patch 0004** (`patches/esp32sim/`): owned scanout —
  the DW-GDMA buffer becomes the frame allocation (`split_off`
  chunking, surplus kept), `BoardModel::dsi_frame_owned` moves it
  to the board. Guest PSRAM → bridge queue is one copy (the DMA
  read itself).
- **Bridge**: scanout bytes are `Arc<[u8]>` shared between cosim
  queue and control-tcp tap; tap conversion is lazy (only on a
  render poll). Encoder appends framed messages into one buffer
  (pixels copied once, into the socket buffer), RGB565 wire frame
  is the scanout Arc, writer does one write per drain. Rows bands
  64 KiB → 256 KiB (freeze doc sets no cap; GUI unchanged).
- **GUI**: borrowed protobuf decode on the rows path (no chunk
  copies), reused read buffer, RGB565→RGBA with runtime AVX2
  dispatch (iterator form auto-vectorizes only with AVX2 in
  target: 0.16 vs 1.77 ms/frame measured standalone).
- Protocol freeze unchanged on the wire: same messages, same
  fields; only band size grew, which the freeze never capped.

## After (synthetic 60 fps × 1280×800, full-change)

VM (EPYC, 4 vCPU):

| Stage | ms/frame | % core @60 |
|---|---|---|
| Bridge encode full-change | 0.109 | 0.7 |
| Bridge encode unchanged | 0.359 | 2.2 |
| Bridge tap push (shared, lazy) | 0.097 | 0.6 |
| GUI decode+convert+assemble | 0.517 | 3.1 |
| Loopback TCP process CPU (inject+encode+socket+read-discard) | — | 5.2 |

Upper-bound sum (TCP process + GUI, double-counting the reader):
**8.3% of one core — exit (b) met on VM.** Loopback transport is
inside that 5.2%, so the memfd gate does not trigger.

Dell (i7-6700HQ, fedora-dell):

| Stage | ms/frame | % core @60 |
|---|---|---|
| Bridge encode full-change | 0.165 | 1.0 |
| Bridge encode unchanged | 0.264 | 1.6 |
| GUI decode+convert+assemble | 0.681 | 4.1 |
| Loopback TCP process CPU | — | 7.8 |

Upper-bound sum 11.9% of one core (1.5% of the 8-thread host);
the true end-to-end figure is lower (reader-discard is counted in
the TCP process and again inside the GUI number) but was not
measured as a single process on the Dell, so exit (b) on Dell is
**not claimed** from these numbers alone. The remaining Dell cost
is kernel socket copies at 123 MB/s and RGB565→RGBA (0.41 ms);
memfd would remove the former and is the named next lever if
Kiel wants the Dell one-core figure under 10% with margin.

## Muse sustained refresh — exit (a)

Live GUI run (VM, Xvfb+lavapipe, muse-opt): 930 DSI scanout
frames in 15.6 guest-seconds = ~59.5 scanout/guest-second at
0.39× wall. Per-scanout display cost is the row diff (unchanged
encode 0.359 ms VM) plus DMA copy; content frames add GUI
decode/convert only for changed rows. At 59.5 guest fps that is
~2.1% of one core for diffing plus well under 1% for content —
**exit (a) met with wide margin.** GUI process CPU in the run
(~16.5%) is dominated by lavapipe presentation, not the display
path; bridge ~95% is the interpreter (Phase 4's problem).

Caveat: GUI still segfaults at `--secs` expiry under
lavapipe/Xvfb (pre-existing, frames stream fine), so no
SUMMARY/identity line or exit screenshot this run; identity
remains Phase 1a-proven, real-GPU re-verify is Kiel's.

## Tests

Bridge 23/23 (+3 ignored benches), GUI 71/71 (+1 ignored bench),
esp32p4 47/47 (1 new scanout-owned test), esp32s3 172/172,
clippy `-D warnings` clean (bridge, esp32p4, esp-soc); GUI
clippy has 11 pre-existing errors (deprecated winit calls etc.),
none in the Phase 3 code. Patch 0004 verified applying on
pristine `09d6678` + 0001 + 0002 + 0003 and reproducing the tree
byte-for-byte. Dell bench tree cleaned up after measurement.
