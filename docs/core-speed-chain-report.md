# JIT/Cpu::run body: region chaining (patch 0034)

Fork-only. PR #64 (patch 0033) merged by Kiel, verified live
(`merged: true`) before starting.

## Profile (HP i5-8250U, post-0033 bridge, board mode, unpaced)

eu-stack sampling, busy main-thread stacks only: muse JIT leaf
48/60, `Cpu::run` leaf 12/60 (20%); AGC JIT 30/60, `Cpu::run`
10/60, the rest scheduling/devices/scanout. Temporary dispatch
counters (removed after measuring) put numbers on it: muse made
62M compiled-region calls in 10 wall seconds, averaging 65
instructions per call, 98% ending `END` (region exhausted, not
trap/stop/defer); AGC 44M calls, 30 instructions each. Bucketing
`END` exits by their last instruction: muse `jalr` 32.7M (65%),
CSR write 6.1M, `jal` 6.0M, branch 5.2M; AGC `jalr` 15.0M (52%),
CSR 6.3M, `jal` 6.2M, branch 2.3M. Every one of those returned
to the dispatch loop to look up a block that was already
compiled. Larger cross-page regions (24 → 96 blocks, page
restriction dropped) were measured first and were flat on AGC:
the exits are dynamic targets (`jalr` returns above all), not
region size.

## What

Patch 0034 (2 files, `riscv-rv32/src/jit.rs` +
`riscv-rv32/src/block.rs`, x86-64 only; AArch64/wasm keep
returning to dispatch): a per-core direct-mapped chain table
(32,768 slots × 32 bytes) maps a block pc to its compiled code
at the block's internal label — the frame the caller already set
up, not the dispatch prologue. A region leaving to a pc outside
itself (`jalr`, or a `jal`/branch/fall-through target not in the
region) probes the table in generated code: pc match, whole
block fits the remaining budget, entry code versions current,
and every version index the target region reads published by
this bus (`max_vidx < pv_len`, the bus-switch guard). A hit jumps
straight there in the same call, same frame, counters and budget
accounting (`r15` used, `[rsp+REM]` left); any miss returns to
dispatch exactly as before. Only exits that cannot have changed
the interrupt test chain: a CSR write, `mret`, `wfi` or trap
still returns (new `Succ::Jalr` separates `jalr` from those), as
do STOP/TRAP/DEFER/LEAVE from helpers. Boundary pcs are never
inserted (a bloom change flushes, clearing the table), and the
table is cleared whenever compiled code is forgotten, so a hit
is exactly the block dispatch would have entered. Entries are
inserted on compile and re-inserted on a region-hash hit, so a
collision eviction heals.

## Verification

- riscv-rv32 all suites pass, incl. blocks_differential 8/8
  (random programs, self-modifying code, boundaries, budget
  cuts, interrupts between runs vs the interpreter oracle) and
  a new `jalr_return_chains_between_regions` test: cross-page
  call/return loop bit-identical to the interpreter at budgets
  1–1000, return and callee pcs present in the chain table.
- esp32p4 lib tests pass; esp-soc lib 715/715 on the HP
  (708 pass / 7 NAT UDP environmental in the VM sandbox, as 0029–0033).
- Clippy riscv-rv32: only the pre-existing `jit_fast_mem.rs`
  cast warning.
- Patch applies on the 0033 stack tip and reproduces the
  working tree byte-for-byte.

## HP measure

Alternating old (0033) / new (0034) bridge, board mode
(dsi-touch), unpaced; AGC guest seconds at wall 10 s from
firmware timestamps, muse from the bridge summary at wall 20 s:

- AGC touch: old 268.109 / 268.109 s (26.81x), new 290.769 /
  291.799 s (29.08x / 29.18x) — **~+8.7%**.
- muse: old 76.061 / 77.067 s (3.80x / 3.85x), new 84.400 /
  84.489 s (4.22x) — **~+10.3%**.

HP source synced to 0034 and bridge rebuilt there; installed
`~/.local/bin` bridge not replaced, nothing left running.

Next lever: the CSR-write exits that still return to dispatch
(~6M per 10 s on both firmwares, the `mintthresh` lock/unlock
pair) — chaining those needs an interrupt-present test in the
probe; then the JIT body itself.

Not verified: GUI window on a real display, paced-mode ratio,
CrowPanel (Xtensa untouched), macOS/AArch64 (chain probe is
x86-64-only by construction; other backends unchanged).
