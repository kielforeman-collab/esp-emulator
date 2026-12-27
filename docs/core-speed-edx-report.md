# JIT body: third cached register, edx (patch 0038)

Fork-only. PR #68 (patch 0037) verified merged by Kiel before
starting, fork main `5fa10d7`. HP GUI was inactive when measured;
installed `~/.local/bin` untouched, nothing left running there.

## Why

Patch 0036's RegCache tracked eax/ecx within a block: a native
register-register op loaded rs1 into eax and rs2 into ecx, so the
next instruction could reuse the result (eax) or rs2 (ecx) — but
loading the next rs2 into ecx evicted the previous one, and any
register live across an rr op was reloaded from `Cpu::x`. edx was
free in the native path except where mulh/mulhu/div (dividend high
word) and the bit-manip mask ops use it as scratch.

## What

Patch 0038 (1 file, `riscv-rv32/src/jit.rs`, +46/-26, x86-64 only):

- `RegCache` gains `edx`; `ld_eax`/`ld_ecx`/`ld_edx` each reuse any
  of the three host registers (skip or register move);
  `wrote_eax` invalidates ecx/edx entries naming the written
  register.
- Non-shift rr ops take rs2 in edx: add/sub/and/or/xor, slt/sltu,
  mul, mulh/mulhu (`imul edx`/`mul edx`, edx invalidated after),
  sh1/2/3add, andn/orn (invalidate edx, not ecx), xnor, and the
  max/min family (`cmov` from edx). ecx's register survives them.
- Shifts/rol/ror/bext and div/rem keep rs2 in ecx (shift count /
  divisor); div/rem and bclr/binv/bset invalidate edx, which they
  clobber. Single-operand ops, CSR reads and orc.b preserve edx.
- Store value and branch compare also source edx when it holds
  their register; load/store base reaches ecx from edx by move.
- Exactness unchanged: guest registers live in `Cpu::x`, every
  write stores through, cache is emission-local, starts empty per
  block, cleared at helpers/loads/stores/exits as before.
  AArch64/wasm unchanged.

Rejected variant, measured: choose edx only when ecx held a
different register (old ecx path otherwise) — flat on both
firmwares on HP, so the simple always-edx form shipped.

## Verification

- riscv-rv32 all suites: lib 28/28, blocks_differential 8/8
  (vs interpreter oracle), jit_atomics 5/5, jit_csr_fpu 5/5,
  jit_defer 5/5, jit_fast_mem 2/2, semantics 46/46, softfloat 8/8.
- esp32p4 lib 76/76; clippy riscv-rv32 lib clean.
- Patch applies on the 0037 stack tip byte-identical (it is the
  diff of that tree); HP source synced hash-verified
  (`68020dec...` jit.rs) and bridge rebuilt there
  (`esp-emu-bridge-0038`).

## HP measure

Alternating A/B, board mode (dsi-touch), unpaced, guest@10wall,
load ~1.2-1.8:

- muse: old 43.678/43.106 s (4.34x mean) -> new 44.789/44.817 s
  (4.48x), ~+3.3%. An earlier pair set at load ~2 agreed
  (38.25 -> 39.56 s mean, ~+3.4%).
- AGC: old 308.067/310.128 s -> new 309.183/310.433 s, flat
  (~31x). An earlier set at higher load read ~-1%; within noise.

Frames and instructions per guest second unchanged.

## Not verified

GUI real display, paced ratio, CrowPanel, macOS/AArch64.

## Next lever

Flush `devices()` walk on the MMIO path, or a fourth cached
register (r8d is taken by store value/helper args; r9d/r10/r11 are
probe scratch — r9d is free outside helper calls).
