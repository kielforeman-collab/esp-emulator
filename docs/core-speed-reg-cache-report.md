# JIT body: eax/ecx register cache (patch 0036)

Fork-only. PR #66 (patch 0035) merged by Kiel, verified live
(`merged: true`, head `a5a091e`, main `5a9c092`) before starting.

## Profile

HP, post-0035, board mode (dsi-touch) unpaced, eu-stack sampling:
muse main thread 53/60 busy samples at generated-code addresses,
4/60 in `Cpu::run`. Temporary counters (removed after): AGC
`h_exec` ~2M calls per 10 wall seconds (Csrrs/Csrrw/Csrrwi/Csrrc
~1.67M, Mret 165k, Wfi 99k, FcvtWS 34k); muse every helper op under
500k per 15 wall seconds. Load/store slow paths are mostly MMIO
(0x5008/0x5009/0x500c/0x500e) plus version-page-edge plain stores
(~1/64 of stores, at 256-byte boundaries).

Two candidate slices were measured and rejected first: inlining
version-page-edge plain stores (bumping the neighbouring page as
the bus `bump` does) cost AGC ~-3.5% for muse ~+1.3% — the extra
bump work on every store, or the duplicated store body, ate the
helper savings.

## What

Patch 0036 (1 file, `riscv-rv32/src/jit.rs`, x86-64 only;
AArch64/wasm unchanged): emission tracks which guest register
eax/ecx currently hold within a block (`RegCache`). A load of a
register already there is skipped, or becomes a register move:

- native instruction operands (the accumulator/pointer chain: the
  previous instruction's `rd` is the next one's `rs1`);
- load/store base register, and a store's value register;
- the block-ending branch compare;
- a load's result (hit and helper both leave it in eax) feeding the
  next instruction, and a no-write CSR read's result.

Guest registers still live in `Cpu::x`: every write stores through
exactly as before, so helpers, exits, chain probes and block
transitions see exact state. The cache is emission-local, starts
empty at every block entry (including chain landings), and is
cleared wherever generated code or a helper clobbers eax/ecx or
writes a guest register behind it: Andn/Orn/OrcB's ecx, CSR-write /
FPU / atomic instructions, `h_exec` instructions, and stores
(ecx becomes the address). `x0` is never cached.

## Verification

- riscv-rv32 all suites pass (release: lib 28/28,
  blocks_differential 8/8 against the interpreter oracle,
  jit_atomics/jit_csr_fpu/jit_defer 5/5 each, jit_fast_mem 2/2,
  semantics 46/46, softfloat 8/8) and esp32p4 lib 75/75.
- Clippy riscv-rv32 lib clean.
- Patch applies on the 0035 stack tip and reproduces the working
  tree byte-for-byte.

## HP measure

Alternating old (0035) / new (0036) bridge, board mode
(dsi-touch), unpaced, HP load ~2-4; AGC guest seconds at wall 10 s
from firmware timestamps, muse from the bridge summary at wall
20 s:

- muse: old 78.222 / 78.172 s (3.91x), new 82.050 / 83.144 s
  (4.10x / 4.16x) — **~+5.6%** on the pair means.
- AGC touch: old 274.289 / 273.259 s, new 274.289 / 272.229 s —
  flat within noise (its hot loop is helper/MMIO-bound).

HP source synced to 0036 (hash-verified) and bridge rebuilt there
as `esp-emu-bridge-0036`; installed `~/.local/bin` bridge not
replaced, nothing left running.

Next lever: MMIO load/store helper path (IO_MUX/systimer reads),
then a third cached register (edx) for non-shift rr ops.

Not verified: GUI window on a real display, paced-mode ratio,
CrowPanel (Xtensa untouched), macOS/AArch64 (the cache is in the
x86-64 emitter only; other backends unchanged).
