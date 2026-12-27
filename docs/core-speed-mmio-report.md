# MMIO helper path: lean P4 peripheral access (patch 0037)

Fork-only. PR #67 (patch 0036) merged by Kiel, fork main `5dc6811`
before starting. HP GUI was inactive when measured (checked live);
nothing on the HP was disturbed, installed `~/.local/bin` untouched.

## Profile

HP i5-8250U, post-0036 bridge, board mode (dsi-touch), unpaced.
Temporary counters (removed after, HP source restored to the final
0037 tree hash-checked):

- AGC: ~8M peripheral accesses per 15 wall s (~533k/s), half reads,
  half writes; only ~25% found device time pending to flush. Top
  registers: ASSIST_DEBUG 0x3ff06000 R/W pair, SYSTIMER unit value
  0x500e2004/0x500e2044/0x500e2040, I2C0, TIMG1, HP_SYS, IO_MUX.
- Muse: ~2M per 20 wall s; SYSTIMER, ASSIST_DEBUG, PSRAM_MSPI1,
  SHA block writes dominate.
- Phase timing inside `periph_read`/`periph_write` (rdtsc
  accumulators, AGC): exact-time flush largest, then the per-write
  `refresh_tick_budget` rescan of every device deadline, then
  dispatch/device read+write.

## What

Patch 0037 (2 files, `esp32p4/src/bus.rs`, `esp32p4/src/periph.rs`):

- `budget_until`: the absolute cycle the tick budget was derived to
  reach. A write to a block that cannot move a deadline or the
  cadence (ASSIST_DEBUG, CACHE, SHA, INTMTX, IO_MUX, HP_SYS — no
  clock, no deadline, no bus side effect) re-derives the budget from
  it instead of rescanning every device; an early `flush_ticks`
  does the same unless a side schedule (UART input pacing, timed
  SD, board deadline) now falls due sooner. Fallback to a full
  refresh once the deadline is reached or an uncapped cadence is
  active. The budget never flushes past a deadline; at the
  deferral cap it flushes at most the elapsed cycles early, when by
  construction no deadline or cadence event is due.
- Hot-block dispatch: SYSTIMER, ASSIST_DEBUG, IO_MUX, SHA, HP_SYS,
  TIMG0/1 go straight to their device when no logging or observer
  wants the access. None has a `pre_access` hook, a write effect,
  or a clock-configuration side effect, so the generic table walk
  only re-derived that. Logging/observer accesses take the generic
  path unchanged.
- UART FIFO/port decode is arithmetic on the block number
  (0x500ca..0x500ce) instead of three `UART_FIFOS` table scans per
  access.
- `note_plain_access` no longer tries to fill the fast-memory TLB
  for a peripheral address (it always missed).

Device semantics, exact-time flush before every register access,
defer behaviour and interrupt presentation at deadlines are
unchanged.

## Verification

- New unit test `deadline_neutral_write_rebudgets_exactly`:
  deadline unmoved, budget = deadline - cycles, at most the elapsed
  cycles earlier than a full refresh at the cap, fallback refresh
  past the deadline.
- esp32p4 lib 76/76; esp-soc 708 pass / 7 NAT UDP environmental
  (pre-existing in the VM).
- Clippy esp32p4 lib: only the pre-existing `then` closure warning.
- Patch applies on the 0036 stack tip and reproduces the working
  tree byte-for-byte.

## HP measure

Alternating old (0036) / new (0037) bridge, board mode
(dsi-touch), unpaced, guest seconds at wall 20 s, HP load ~1.6-1.9
(other work on the machine; muse pairs were swamped by it):

- AGC touch: old 586.522 / 571.744 s, new 589.256 / 582.128 s —
  **~+1.1%** on pair means (28.95x -> 29.28x).
- Muse: old 84.067 / 90.283 s, new 83.150 / 81.200 s — within
  load noise, no claim.

Frames and instruction counts per guest second unchanged. HP
source synced to 0037 and bridge rebuilt there as
`esp-emu-bridge-0037`; installed `~/.local/bin` not replaced,
nothing left running.

Next lever: third cached register (edx) for non-shift rr ops, or
the flush `devices()` walk itself.

Not verified: GUI window on a real display, paced-mode ratio,
CrowPanel (Xtensa untouched), macOS/AArch64 (bus code is portable
Rust, but only x86-64 Linux was built/run).
