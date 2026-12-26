# Tick / after_round batching on the P4 (patch 0029)

Fork-only. PR #57 (patch 0028) merged by Kiel; fork main `06c3423`
verified live before starting.

## Profile (HP i5-8250U, headless board-none, unpaced, eu-stack sampling)

- muse (85 main-thread samples): `block::run` leaf 62%, the scheduling
  loop itself (`run_unmodeled`) leaf 21%, `after_round` inclusive 7%
  (`Bus::tick`/`devices` 4.7%). Guest/wall 1.68x.
- AGC touch (97 samples): `after_round`/`devices` inclusive 40%, leaf
  mostly `memcpy` (DSI scanout copy inside `devices`), `block::run` 36%,
  scheduling loop 6%. Guest/wall ~11.6x.

Root cause: upstream already has the batching machinery — virtual quanta
(EX133, sole busy core runs many quanta, rounds closed in a fold) and
round batching (EX177, both cores busy, K rounds closed in one fold) —
but native defaults were `vq_max = bb_max = 1` (wasm-only), and the P4
bus did not implement deferral (`can_defer` false), so neither could arm.
Every 64-cycle round paid the full loop: core-state refresh, idle
snapshot, SMP stats, per-core dispatch, `after_round` -> `bus.tick`.

## What

Patch 0029 (8 files, +322/-5):

- `exec::defer_instruction`: while the bus arms deferral, stop in front
  of an instruction whose access may reach a device register — loads/
  stores/flw/fsw by effective address, lr/sc/amo by base, Zcmp stack ops
  by sp, PIE forms by scanning all registers (as the Xtensa executor
  scans ARs). Plain memory never stops.
- Interpreter blocks and the non-block run loop check it before counting;
  the refused instruction is uncounted and pc names it.
- JIT helpers (`h_load`/`h_store`/`h_exec`) return a new `DEFER` status;
  x64/a64/wasm load/store exits keep pc on the instruction (not next),
  and `block::run` uncounts it from used/insn/cycle (retirement was never
  counted), mirroring the Xtensa dispatch. Inline TLB hits are plain
  memory by construction and never defer.
- P4 bus: `defer_mmio`/`mmio_deferred`, `defer_access` with a ±128
  margin around the register windows (crossing accesses, PIE quads,
  Zcmp frames), as the S3 bus does. `can_defer` is x86-64 Linux only
  until the a64/wasm DEFER exits are verified on those backends.
- Native `vq_max`/`bb_max` defaults 1024/128 (env overrides unchanged).
  Only a `can_defer` bus ever arms either mechanism, so S3/C3/C6/S31
  native runs are unaffected.

Exactness is the machinery's own contract, unchanged: batches are
bounded by `next_deadline` (the tick budget derived from device
deadlines), script events, peer wakeups and limits; rounds close in one
fold (`bus.tick` flushes the same cycles at the same boundary); a
refused device access folds the completed rounds and finishes its round
disarmed, so registers are reached at exact device time and interrupts
land at their deadline. No device model, deadline or cadence changed.

## Verification

- New `jit_defer` differential 4/4, compiled and interpreted: armed
  dispatch stops before the MMIO load (used/pc/counters exact, MMIO
  untouched, compiled-block assertion on x86-64), batched execution
  (arm/run/finish-refused-disarmed) bit-identical to a straight run over
  7000 instructions incl. MMIO load/store/amoadd and full RAM, `flw`
  h_exec refusal, refused-first-instruction uses zero budget.
- riscv-rv32 all suites pass (blocks_differential 8/8, jit_atomics 5/5,
  jit_csr_fpu 5/5, jit_fast_mem 2/2, result_only 2/2, semantics 46/46,
  lib 25/25), esp32p4 lib 74/74 + harts 4/4 + revision 2/2.
  esp-soc lib: 708 pass, 7 NAT UDP failures (environmental, pre-existing
  in this VM sandbox).
- Clippy on touched crates: only pre-existing lints (0025 cast, esp32p4
  closure).
- Patch applies on the 0028 stack tip and reproduces the working tree
  byte-for-byte.

## HP measure

Alternating old (0028) / new (0029) bridge builds, headless board-none,
unpaced, HP load ~1:

- muse guest seconds at wall 20 s: old 33.628 / 33.867 (1.68x),
  new 66.906 / 66.156 (3.32x) — **~2x**.
- AGC touch guest seconds at wall 10 s: old 115.217 / 117.822 (11.6x),
  new 152.533 / 151.511 (15.2x) — **+30%**.

DSI frames and instructions per guest second are unchanged in both
(muse ~59.7 fps, AGC ~59.9 fps), so guest behaviour per guest second is
the same; it is reached in half / three-quarter the wall time. HP source
synced to 0029 and bridge rebuilt there; nothing left running.

Not verified: a64/wasm DEFER exits executed (emitted, gated off by
`can_defer`), macOS, GUI-mode ratio, CrowPanel (Xtensa untouched),
paced-mode ratio (batching arms only when real-time pacing is off; the
bridge paces by its own speed limit, so GUI mode should benefit, but
that is unmeasured).
