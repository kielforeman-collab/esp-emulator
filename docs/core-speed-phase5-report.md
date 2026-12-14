# Phase 5 — Parallel guest cores report (2026-12-14)

Directed by Kiel Dec 14 after merging PR #20 (Phase 4 JIT): "Can you go
to phase five?" The plan (`docs/core-speed-plan.md`) scopes Phase 5 as
conditional — "only if Phase 4 misses real-time on Dell" — with exit
"real-time on Dell with SMP differential tests green, or the phase is
formally dropped with numbers." Phase 4 cleared Dell at 1.525× single-
threaded, so this phase does the measurement that exit requires, builds
the instrumentation to repeat it on any workload, and records the
parallel design ready to implement if a workload ever justifies it.

**Verdict: formally dropped with numbers.** On the firmware that binds
(muse/Slint), core 1 retires 0.7% of instructions and both cores are
busy in 0.7% of scheduling rounds. The parallel ceiling there is
≈1.007× before barrier/lock overhead — building thread-per-core would
make muse slower, not faster, and would cost determinism. The next
directed work (LX7 JIT, then GUI) buys real speed; this does not.

## Directed queue (Kiel, Dec 14)

1. Phase 5 parallel guest cores (this report).
2. LX7 x86_64 JIT for the ESP32-S3 Xtensa cores — "Now we should still
   do it though." Hyper-optimize everything; the interpreter stays only
   as the correctness oracle. (The plan priced LX7 as a gated extra
   because S3 is already past real-time interpreted; Kiel directed it
   regardless.)
3. GUI work (`tools/esp-emu-gui` needs a lot of work; known residuals:
   first-click synthetic, presents startup gap, Settings scaling/rebind
   partly unverified, live GUI checks owed).

One thing at a time; nothing above started in parallel.

## Instrumentation (patch 0006)

`0006-smp-stats.patch` (6 files): the measurement this phase needed,
kept as a permanent opt-in tool (`--smp-stats` / `ESP32SIM_SMP_STATS=1`,
off by default, one predictable branch per guest access when off,
goldens unchanged).

- `Core::retired_count` (emu-core trait, RV32 override): architecturally
  retired instructions, excluding the idle-skip accounting that inflates
  `insn_count` — the per-core busy-work split.
- `Machine::smp_rounds`: scheduling rounds by busy-core count at round
  entry [rounds, both-or-more busy, exactly one busy, all-idle cycles
  skipped] — how often parallel cores could overlap at all.
- P4 bus access counters per core [plain reads/writes, peripheral
  reads/writes] — what a split-bus design would have to serialise.
- CLI `--smp-stats` prints all three at end of run.

## Measurements (VM, 20 guest-seconds, merged image, rev300 ROM,
## flash/PSRAM 32 MiB, JIT on — same setup as Phase 4)

| workload | core0 retired | core1 retired | both-busy rounds | all-idle skipped |
|---|---|---|---|---|
| muse (Slint) | 2,644,697,093 (99.3%) | 19,726,590 (0.7%) | 309,098 / 41,485,532 (0.7%) | 4.56 G cycles |
| AGC | 115,325,214 (85.9%) | 18,996,988 (14.1%) | 297,943 / 2,053,205 (14.5%) | 7.08 G cycles |

Access mix (guest loads/stores through the bus):

| workload | core0 plain / peripheral | core1 plain / peripheral |
|---|---|---|
| muse | 243.0M / 1.38M (99.4% plain) | 0.79M / 47K (94.4% plain) |
| AGC | 42.8M / 0.93M (97.9% plain) | 0.54M / 37K (93.6% plain) |

Reading: muse is a single-core workload with a mostly-idle second core
(4.56 of 7.2 G guest cycles both cores sleep and are skipped for free).
Serial wall ∝ W₀+W₁ busy work; parallel wall ∝ max(W₀,W₁) + overhead.
Muse ceiling = (99.3+0.7)/99.3 ≈ **1.007×**, and any barrier, lock, or
cache-coherence cost eats that several times over. AGC's ceiling is
≈1.16×, but AGC already runs 13.8× real-time on Dell — parallelising it
buys nothing anyone can see. This matches esp32sim's own prior finding
on S3 workloads (core 1 = 7–8% of executed instructions, ceiling ~1.1×,
thread-per-core rejected for determinism; `docs/speed-plan.md` in that
tree). The counterexample there (pocket-tank, both cores busy, ceiling
~1.8×) is the shape of workload that would reopen this phase; neither
of our P4 firmwares has it.

## Design on record (if a both-busy workload appears)

Assessed against the current tree; not built, deliberately.

- **Split bus + quantum barrier, opt-in only.** Plain memory (L2MEM,
  TCM, LP RAM, PSRAM) as shared atomic words — 94–99% of accesses by
  count, lock-free. Everything else (peripherals, tick state, console,
  board) behind one mutex; peripheral accesses are 0.6–6% by count but
  carry the side effects (exact-time flush, synchronous DMA/board
  transfers, IRQ re-derivation) that must stay serialised. A whole-bus
  mutex per access would serialise the common case for zero benefit.
- **Barrier quantum** ~4K–32K instructions (64 is far too small to
  amortise a barrier), bounded by the bus tick deadline so device
  alarms/vsync land within one quantum of the serial model. Coordinator
  does today's round tail: tick, IRQ presentation, core-1 release,
  console drain, stop conditions. Within a quantum, interleaving is
  nondeterministic — explicitly not bit-identical, goldens untouched.
- **What breaks and must change:** `cur_core` and `misc.cur_pc` become
  per-core facade fields; AMO (today load+store) and LR/SC must become
  single atomic RMWs or FreeRTOS spinlocks corrupt; code versions become
  atomics with release/acquire ordering and the block cache's
  version-check-free self-loop must recheck (peer SMC); `irq_dirty`
  becomes atomic with per-core IRQ slots, IPI latency up to one quantum;
  device time advances only at the barrier (registers read barrier-start
  time mid-quantum); reset and core-1 release become barrier events;
  DSI/DMA pumps run coordinator-side reading shared memory (no `&mut`
  aliasing); observers/stubs/scripts/web/RT pacing refused in parallel
  mode. JIT stays off in a v1 (raw version pointer + non-atomic version
  loads in generated code need their own treatment); blocks only.
- **Differential tests** would assert outcomes, not instruction totals:
  `hello-p4-smp` console equality over repeated runs, AMO/LR-SC shared
  counter exactness, producer/consumer queue, IPI ping-pong, peer SMC,
  WFI wake by IPI, reset from core 1; serial goldens bit-identical with
  the flag off.
- **Reopen trigger:** `--smp-stats` on a target workload showing
  sustained both-busy rounds ≳30% (ceiling ≳1.4×) on a workload that is
  not already past real-time. Until then the instrumentation is the
  deliverable and the design above is the priced, ready-to-build plan.

## Correctness

- esp32p4 lib 47/47, riscv-rv32 lib 18/18, clippy `-D warnings` clean
  (esp32p4/esp-soc/emu-core/riscv-rv32, all targets).
- Serial path unchanged: counters are opt-in; muse/AGC runs above are
  the same images and setup as Phase 4 (muse 20 guest-s in 16.3 s wall
  on the VM with stats on, vs 15.32 s Phase 4 without — VM noise and
  the counter branch; AGC 1.5 s).
- Patch verified applying on pristine `09d6678` + 0001–0005 and
  reproducing the working tree byte-for-byte (see PR).

## Remainder

Phase 5 exit met by the plan's second branch: formally dropped with
numbers. Next in Kiel's directed queue: LX7 x86_64 JIT (S3 Xtensa),
then GUI work. Open elsewhere unchanged: Phase 1b parts host, Phase 1c
EMAC, D5 upstreaming decision.
