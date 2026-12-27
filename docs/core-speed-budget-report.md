# Budget-refresh deadline walk: incremental rebudget on write (patch 0040)

Fork-only. PR #70 (patch 0039) verified merged by Kiel before
starting, fork main `64d0b1a`. HP GUI inactive; installed
`~/.local/bin` untouched, nothing left running there.

## Profile

HP, post-0039, board mode (dsi-touch) unpaced. Temporary counters
(removed after), AGC at 2,097,152 budget refreshes (223.6 guest s):

- Refresh callers: 1,165,134 from the register-write path (56%),
  885,680 from `flush_ticks` (42%), the rest host/board paths.
  Every write-path refresh had the standing deadline still in the
  future (`budget_until > cycles`), and 93% had more than 64k
  cycles of budget remaining — the write was re-deriving a budget
  that was nowhere near expiring, purely because it might have
  armed something earlier.
- Each refresh walked the whole device table
  (`cycles_until_deadline`): 5.27 `has_deadline` devices asked per
  refresh, 2.95 returning a deadline. Winners: SYSTIMER 39%,
  I2C0 27%, DSI 13%, DW-GDMA 11%, nothing armed 9% (boot). TIMG
  never won. Cadence was active at only 0.64% of refreshes, and
  the side schedules (UART pacing, timed SD, board) never fell
  due sooner than the standing deadline at a write (1 UART case
  in 1.16M).
- The written block was the device the standing budget was
  derived from in only 9% of write refreshes.
- eu-stack (60 main-thread samples, AGC): `flush_ticks`/`devices`
  inclusive in 5/60; the refresh walk inlines into its callers.
- Muse refreshes far less per wall second (~7.6k/guest s at
  ~4.3x, vs AGC ~9.4k/guest s at ~29x), so the walk costs it
  roughly 6x less wall time.

Root cause: `periph_write` called `refresh_tick_budget` after
nearly every register write, rescanning every device's deadline,
although only the written device can have armed an earlier one.
The standing `budget_until` already bounds every other device's
absolute deadline and every side schedule, and delivering owed
time does not move an absolute deadline earlier — the invariant
`flush_ticks` and the deadline-neutral-block shortcut already
rebudget on.

## What

Patch 0040 (2 files, +121/-6):

- `esp-periph/src/mmio.rs`: `Dispatch::deadline_of(block)` —
  one block's contribution to the deadline minimum, on the same
  terms as the walk (same `has_deadline` gate, `(t-1) * divider`
  conversion, optional devices only while configured, first
  table entry for a block wins as in dispatch). Generated for
  every chip; only the P4 bus uses it so far.
- `esp32p4/src/bus.rs`: `rebudget_after_write` replaces the
  write-path refresh. It keeps the standing `budget_until`,
  pulls it in to the written device's deadline if that is
  earlier, refuses (full refresh) when the deadline has been
  reached, when a bus side effect ran during the write (SPI/PSRAM
  command, SDMMC, GP-SPI transfer, board events — those reach
  devices other than the one written), when a side schedule
  falls due sooner, or when the block written is a clock/reset
  controller (HP_SYS_CLKRST, the LP system blocks) whose
  registers move other devices' clocks or reset them. A cadence
  device activating under a budget over its 256-cycle cap pulls
  the budget to 256; the cadence scan is skipped when no device
  time was flushed before the write and the block written cannot
  activate a cadence device (a budget over 256 then proves
  cadence was inactive at derivation and nothing since could
  have activated it).
- The result is exactly the refresh budget, except that a write
  disarming the device the budget was derived from does not
  extend it: the flush at the old deadline refreshes then, as
  the existing `rebudget` shortcut already behaved. Device
  deadlines, interrupt presentation, and tick delivery are
  unchanged; frames per guest second identical on both
  firmwares (AGC 59.93, muse 59.76-59.78, old and new).

Rejected: caching the next deadline / per-device absolute
deadline cache. It would also cover the flush-path refreshes
(42%), but a fired device's cached absolute deadline is in the
past and periodic rearm makes the cache's invalidation set the
whole tick path; the write path is the larger, provably-safe
half. Early exit in the walk at `best <= 1` was also measured
against the counters and rejected: the <=1 winner is usually
I2C0 or SYSTIMER, late in table order, so it saves little tail.
A first version without the cadence-scan skip measured muse
~1-2% slower on HP (the scan, not the walk, dominated the
remaining cost); with the skip it is faster (below).

## Verification

- esp32p4 lib 77/77 (one new test:
  `write_rebudgets_from_the_written_device_alone` — deadline-
  neutral write leaves `budget_until` standing, arming the
  systimer pulls the budget to exactly its `deadline_of`, which
  the full walk agrees with, disarming does not extend, ticking
  to the old deadline flushes and refreshes past it),
  esp-periph lib 208/208, esp32s3 lib 198/198, esp-soc 708 pass /
  7 NAT UDP environmental. Workspace `--all-targets` checks
  clean (the macro change reaches every chip's table).
- Clippy esp-periph + esp32p4: only the pre-existing esp32p4
  `then_some` suggestion, untouched by this patch.
- Patch is the diff of the 0039 stack tip tree, so it applies
  on that tip byte-identical (verified in a clean clone, both
  files hash-identical). HP source synced hash-verified
  (`e9cc6b5d...` mmio.rs, `d4d641f8...` bus.rs) and bridge
  rebuilt there (`esp-emu-bridge-0040`).
- Counters on the new code (AGC): refreshes drop from
  ~9,380/guest s to ~4,420/guest s; 1.68M write rebudgets taken
  vs 6.5k refused in the same span; nonzero flushes per guest
  second unchanged (~8,500 both).

## HP measure

Alternating ABBA, board mode unpaced, guest@10wall. The HP was
in use during measurement (load ~1.4-2.6, Chrome), so single
runs swing several percent; means over the rounds below.

- Muse: ten runs each across five ABBA rounds (one CPU-pinned),
  means 39.15 -> 39.73 guest s (~+1.5%, ~4.0x). The quietest
  round (load ~1.4): old 43.461/42.422, new 43.672/43.894
  (~+2.0%).
- AGC: ten runs each, means 270.51 -> 274.40 guest s (~+1.4%,
  ~27x under load; ~31x in the quietest round, old
  310.122/309.100, new 308.883/312.294, ~+0.3%).

Per-run swing under load is several percent, larger than the
effect; the aggregate and the quiet round agree on a small win
on both firmwares, and the refresh counters above show the walk
itself is gone from the write path.

## Not verified

GUI real display, paced ratio, CrowPanel, macOS/AArch64. The
S3 bus still refreshes by walking (its write path has the same
shape; unmeasured, left for a later slice).

## Next lever

Flush-path refresh (42% of refreshes, at deadline expiry), or
the fourth cached register (r9d) in the RV32 JIT.
