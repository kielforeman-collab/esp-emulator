# Memcpy remainder: host ping-pong scanout buffers (patch 0033)

Fork-only. PR #63 (patch 0032) merged by Kiel, verified live
(`merged: true`) before starting.

## Profile (HP i5-8250U, post-0032 bridge, board mode, unpaced)

eu-stack sampling, AGC touch, busy main-thread stacks only
(idle syscall threads excluded): 41 busy samples,
`__memcpy_avx_unaligned_erms` 14 (34%), `Cpu::run` leaf 8.
Every memcpy stack's caller was `Arc::make_mut`
(`clone_from_ref`) inside `SocBus::scanout_whole`. Muse: no
memcpy leaf (static screen; unchanged frames never clone).

Root cause: patch 0030's dirty-page cache holds up to two host
buffers, keyed by guest source address — enough for a guest
double buffer, but AGC scans out a single framebuffer. The
bridge holds the previous delivery (frame tap latest + cosim
encoder diff frame), so the one matching cache entry is always
shared; a dirty rescan cloned the whole ~2 MiB frame via
`Arc::make_mut`, then copied the few dirty 256-byte pages into
the clone. The dirty-page win was being paid back as a
whole-frame memcpy every vsync.

## What

Patch 0033 (1 file, `esp32p4/src/bus.rs`): the scanout cache
keeps up to four host buffers and picks, in order, a matching
entry whose page versions are all current (unchanged frame:
same allocation delivered, zero copy, held or not), else a
matching entry nobody holds (strong and weak counts zero) to
dirty-copy into, else a fresh whole copy as a new entry
(oldest evicted at four). Holders drop the previous frame as
the next arrives, so in the bridge flow two buffers alternate
and no clone happens; a board that hoards deliveries still
gets exact frames, just whole copies once all four are held.
Held frames are never mutated; page-version exactness,
remap-forces-full-copy, fault-delivers-nothing and frame
counts are unchanged from 0030.

## Verification

- Dirty-page scanout test extended: after the board drops older
  deliveries, a dirty rescan reuses the first host allocation
  (asserted by address), previous delivery unmutated, dirty and
  clean pages exact, frame count exact.
- esp32p4 lib 75/75.
- esp-soc lib 708 pass / 7 NAT UDP environmental failures
  (pre-existing in the VM sandbox, same as 0029-0032).
- Clippy esp32p4: one pre-existing `unnecessary_lazy_evaluations`
  warning outside this change.
- Patch applies on the 0032 stack tip and reproduces the
  working tree byte-for-byte.

## HP measure

Alternating old (0032) / new (0033) bridge, board mode
(dsi-touch), unpaced, guest time from firmware log timestamps
(AGC) and the bridge summary line (muse); HP load varied
(1.6-2.4):

- AGC touch guest seconds at wall 10 s: old 173.349 / 158.929
  (17.33x / 15.89x), new 240.299 / 244.419 (24.03x / 24.44x) —
  **~+46%** on the pair means.
- muse: ~3.2x both (3.280/3.164 old, 3.274/3.051 new at the
  10 s summary), flat within load noise, as expected.
- Re-profiled AGC on the new bridge: memcpy leaf 0 of the busy
  samples; `Cpu::run`/JIT body is now the top leaf.

HP source synced to 0033 and bridge rebuilt there; installed
`~/.local/bin` bridge not replaced, nothing left running.

Next lever: JIT/`Cpu::run` body itself; remaining scanout cost
is the dirty-page copies and the bridge encoder row diff.

Not verified: GUI window on a real display, paced-mode ratio,
CrowPanel (Xtensa untouched), macOS/AArch64.
