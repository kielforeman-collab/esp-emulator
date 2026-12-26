# Scheduling loop: fold virtual-quanta round closing (patch 0031)

Fork-only. PR #61 merged by Kiel; fork main `0ce7e96` verified live
before starting.

## Profile (HP i5-8250U, post-0030 bridge, board mode, unpaced)

eu-stack sampling, 60 main-thread samples each:

- muse: JIT leaf 38/60 (63%), `Cpu::run` leaf 15/60 (25%),
  `run_unmodeled` leaf 2/60, `after_round` leaf 2/60. Guest/wall
  3.59x.
- AGC touch: JIT 12/60, `memcpy` 11/60, `Cpu::run` 11/60,
  `decode` 9/60, `defer_instruction`/`exec::step` 8/60. Guest/wall
  ~13x board mode. Both cores busy, so AGC mostly takes the EX177
  round-batch path, which already folds.

The scheduling loop's own leaf is small, but its per-round work is
spread across the close path: the virtual-quanta (EX133) path ran
the sole busy core for up to `vq_max` quanta and then closed every
completed quantum individually — `vq_close_round` per 64 cycles,
each paying `after_round` (bus tick, script-event check, web/rt
checks, observe) plus peer idle-advance. The EX177 batch path
already closes its rounds in one fold (`after_round(done * q)`);
the virtual-quanta path was the oversight. At muse's rate that is
hundreds of millions of after-round calls per run.

## What

Patch 0031 (1 file, +26/-10, `esp-soc/src/machine.rs`):
`vq_close_rounds` closes all completed quanta in one fold — peer
cores idle-advance the whole span, `n`/`run_steps` advance once,
one `after_round(cycles)` (chunked at 1M cycles so an env-raised
`vq_max` cannot overflow `bus.tick`'s u32), then the same
sw-reset / max-cycles checks and the same console-drain cadence
(drain if the fold crossed a 64Ki scheduling boundary or lands in
the old drain window).

Exactness is the existing contract, unchanged: `vq_quanta` bounds
a virtual run by the bus's next device deadline, script events,
peer wakeups, page-push interval and limits, and virtual quanta
only arm with no observers and no real-time pacing (`vq_quanta`
returns 1 under `rt`). So no intermediate round boundary inside
the fold had work due: `bus.tick` only accumulates until its
deadline, and the folded call flushes the same cycles at the same
boundary — the same argument EX177's fold already relies on. No
quantum, deadline, device model or cadence changed. Larger
`ESP32SIM_VQ`/`ESP32SIM_BB` values were also measured and rejected:
muse flat, AGC collapses (13.9x -> 4.7x at BB=1024 — the guest
spin-waits on device state that only moves at the fold).

## Verification

- esp-soc: 708 pass, 7 NAT UDP failures (environmental,
  pre-existing in the VM sandbox, same as 0029/0030).
- esp32p4 75/75 + harts/revision; riscv-rv32 all suites pass
  (blocks_differential 8/8, jit_defer 4/4, jit_atomics 5/5,
  jit_csr_fpu 5/5). Clippy esp-soc clean.
- Patch applies on the 0030 stack tip and reproduces the working
  tree byte-for-byte.

## HP measure

Alternating old (0030, installed) / new (0031) bridge, board mode
(dsi-touch), unpaced:

- muse guest seconds at wall 20 s: old 71.867 / 71.889 (3.593x),
  new 76.694 / 76.667 (3.833x) — **+6.7%**, both pairs.
- AGC touch: old 267.411 vs new 259.411 guest@20wall, then
  reversed-order new 127.361 vs old 125.756 guest@10wall — flat
  within noise, as expected (batch path already folded).

Frames per guest second unchanged (~59.8 fps both). HP source
synced to 0031 and bridge rebuilt there; installed
`~/.local/bin` bridge not replaced, nothing left running.

Not verified: GUI window on a real display, paced-mode ratio,
CrowPanel (Xtensa untouched), macOS/AArch64.
