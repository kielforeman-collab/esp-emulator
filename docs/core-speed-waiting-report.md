# AGC decode/defer: charge a waiting core's budget at once (patch 0032)

Fork-only. PR #62 (patch 0031) merged by Kiel; fork main `bc94705`
verified live before starting.

## Profile (HP i5-8250U, post-0031 bridge, board mode, unpaced)

eu-stack sampling, 85 main-thread samples, AGC touch:

- `memcpy` leaf 19/85 (22%), `decode_for` 15/85 (18%), `Cpu::run` leaf
  14/85 (16%), `defer_instruction` 9/85 (11%), `step_outcome` 7/85 (8%).
  Guest/wall ~11-13x depending on HP load.

The decode/defer/step leaves looked like three costs; counters
(temporary, HP-only build, steady state per 200k `block::run`
dispatches) showed they are one:

- waiting single-steps 9,391,954 of 9,393k step-path entries
  (irq-acts 2,255; lookup-none 0)
- JIT entries 1,449,620, JIT instructions 43.0M (~29.7/entry),
  JIT DEFER exits 23,579 (1.6% of entries), STOP exits 82,589
- lookup hits 1,525,670; block builds ~18; version misses 0;
  interpreted instructions 303,661; interpreted defer returns 72

So decode was not block-cache thrash (builds ~0, no version misses)
and defer exits were rare. Root cause: a core that sleeps (WFI) early
in a batched round — AGC's second core, most rounds — single-stepped
the rest of its 64-cycle budget, and every waiting step paid
fetch_ahead + `decode_for` + `defer_instruction` in the dispatch, then
`step_outcome` again, to charge one cycle and stay asleep. The
scheduler idle-advances a core that is idle at round entry, but not
one that falls asleep mid-round; the round batch then ends at that
round's end, so the waste repeats every round.

## What

Patch 0032 (3 files, +77/-0, `riscv-rv32/src/block.rs`,
`riscv-rv32/src/core.rs`, test in `riscv-rv32/tests/jit_defer.rs`):
in both dispatch loops, a waiting core with no interrupt presented
charges the rest of its budget at once (`insn_count`/`cycle_count`
advance by the remainder, pc and retired count unmoved).

Exactness is `step_outcome`'s own waiting path: with `irq` unset it
charges one cycle and stays asleep, pc unmoved, and nothing inside a
run can present an interrupt (the SoC sets `irq` between runs), move
`block_break`, or change the boundary bloom. The stops are preserved
exactly: one defer check first, so an armed batch still stops
uncounted in front of a device access at the sleeping pc; a pending
block-break or a boundary pc still takes the single step below. No
quantum, deadline, device model or cadence changed. A `RV32_JIT_HOT`
sweep (1/16/64/256) was measured first and rejected: noisy under HP
load and non-monotonic, and the counters showed compilation was not
the cost.

## Verification

- New `jit_defer` test `waiting_core_charges_budget_at_once` (suite
  now 5/5): bulk charge bit-identical to a 1000-step oracle (pc,
  registers, counts, MMIO untouched), armed defer stop uncounted,
  boundary pc exactly one step — in both the block and non-block
  dispatch loops.
- riscv-rv32 all suites pass (lib 25/25, blocks_differential 8/8,
  jit_atomics 5/5, jit_csr_fpu 5/5, jit_fast_mem 2/2,
  objdump_diff 9/9 + 2 ignored, result_only 2/2, semantics 46/46,
  softfloat 8/8).
- esp32p4 75/75 + harts 4/4 + revision 2/2.
- esp-soc lib: 708 pass, 7 NAT UDP failures (environmental,
  pre-existing in the VM sandbox, same as 0029-0031).
- Clippy riscv-rv32: only the pre-existing jit_fast_mem cast warning.
- Patch applies on the 0031 stack tip and reproduces the working
  tree byte-for-byte.

## HP measure

Alternating old (0031) / new (0032) bridge, board mode (dsi-touch),
unpaced:

- AGC touch guest seconds at wall 10 s: old 126.783 / 128.611
  (12.68x / 12.86x), new 190.933 / 178.250 (19.09x / 17.82x) —
  **~+45%** on the pair means.
- muse guest seconds at wall 20 s: old 76.050 / 77.139
  (3.80x / 3.86x), new 77.083 / 77.067 (3.85x / 3.85x) — flat, as
  expected (muse's peer is idle-advanced by the fold; its busy core
  rarely sleeps mid-budget).

Frames per guest second unchanged (AGC ~59.9 fps both, muse ~59.8).
HP source synced to 0032 and bridge rebuilt there; installed
`~/.local/bin` bridge not replaced, nothing left running.

Next lever: memcpy/scanout is now the top AGC leaf (~22% pre-0032,
larger share after), then the JIT/`Cpu::run` body itself; the
remaining decode/defer cost is the ordinary interpreted tail.

Not verified: GUI window on a real display, paced-mode ratio,
CrowPanel (Xtensa untouched), macOS/AArch64.
