# RV32 JIT native CSR writes + F remainder (patch 0027)

Fork-only slice after PR #55 (block cache). Nothing upstream.

## Profile (HP i5-8250U, muse, board none, 30 guest s)

`h_exec` instrumentation at 15M calls: Csrrw 5,856,980 of which
`mintthresh` (0x347, the CLIC lock/unlock pair) 5,827,429; FPU dominated
by Flw 2,132,217, Fsw 1,546,265, FsgnjS 1,186,301, then FmvWX, FaddS,
FltS, FleS, FmulS, FsubS, FmvXW, FeqS and the conversions. FMA, FdivS
and FsqrtS were below the 1,000 print threshold in that window; FclassS
12,582.

## What patch 0027 does (x86-64 backend only)

- CSR writes native for plain-field CSRs (mie, mtvec, mscratch, mepc
  masked `!1`, mtval), `mintthresh` (masked `0xff`, guarded on
  `clic_std`, else helper for the unmodelled-CSR rules) and the FP CSRs
  fflags/frm/fcsr (guarded on F present and FS not Off, FS-dirty on
  write, set/clear with a zero source reads without writing). All six
  CSR forms. mstatus/mcause/counters/ext_ill/pie/hwlp state stay on the
  helper. A block ending in a CSR write now leaves the region
  (`Succ::Gone`) so the interrupt test re-runs, as it did when the
  helper executed it.
- F instructions native: Flw/Fsw through the inline TLB probe (Fsw
  with the store path's writable/edge/reservation/version rules and
  stale check on both native and fallback paths), Fsgnj/Fsgnjn/Fsgnjx,
  FmvXW/FmvWX, Fmin/Fmax/Feq/Flt/Fle as integer logic with exact NV
  rules and NaN selection, and Fadd/Fsub/Fmul/Fdiv/Fsqrt plus
  FcvtSW/FcvtSWu/FcvtWS/FcvtWuS through SSE in RNE only (static, or
  DYN with frm = RNE checked at run time; FcvtWS/FcvtWuS need SSE4.1
  `roundss`). Arithmetic guards: zero-or-normal operands, and a normal
  result (or exact zero) with no MXCSR flag but PE, which accrues NX.
  Everything else — NaN/inf/subnormal operands, overflow, underflow,
  div-by-zero, invalid, non-RNE — is guarded into `h_exec` before any
  state commits, so softfloat decides flags, canonical NaN and
  subnormals exactly. FMA and FclassS stay on the helper.
- MXCSR is saved, set to RNE + all masked + FTZ/DAZ, and restored per
  arithmetic instruction; raised flags are read back. FTZ is load
  bearing: muse's divides land subnormal constantly and a subnormal
  SSE result costs a denormal assist (measured on the HP: 48 ns vs
  0.9 ns per divide). Flushed to zero with UE raised, the result guard
  sends it to the helper uncommitted, so the exact subnormal still
  comes from softfloat; a true exact zero raises no flag and keeps
  its sign.
- AArch64 and wasm backends keep the helper path for all of this.

## Differential exactness

New `riscv-rv32/tests/jit_csr_fpu.rs` (in the patch): JIT vs
interpreter, full architectural state + RAM + code versions + watch +
trap compared, run in whole blocks so regions actually compile.

- CSR writes: all six forms, rd=0, rs1=0, rd == rs1, on rev3
  (clic_std), P4 (no clic_std) and plain cores.
- FP CSRs with FS on, FS Off (trap + EXT_ILL) and no-F.
- F ops over a 21x21 edge-value matrix (±0, ±1, 1.5, 2, ±inf, qNaN,
  sNaN, payload NaN, min/max subnormal, min normal, max finite,
  ±2^31, 2^32, -0.5, 2^-20, 0.1, 123.456), plus non-RNE frm and
  FS-Off runs.
- Flw/Fsw probe hit, watch break, ROM store trap, FS-Off trap, and
  Fsw self-modifying code invalidating the region.

This caught three real bugs during development, all fixed: mepc/
mintthresh arms masked but never stored; FP CSR merge stored ecx
instead of the merged edx; and `movd xmm1, ecx` was encoded as
`movd xmm1, eax`, so arithmetic computed a-op-a. The last one is why
the harness now runs whole blocks — with a 3-instruction budget the
FPU program's block never compiled and the differential was comparing
the interpreter with itself. The a-op-a bug also explains the first
HP measurements (muse 10 guest s: 47 s vs 7.0 s old) before the fix.

## HP measurement (alternating A/B, board none, flash/PSRAM 32 MiB)

- muse 30 guest s: old 24.60 / 19.38 s wall, new 21.58 / 18.09 s
  (pairwise -12% / -7%; HP load varied during the runs).
- AGC touch 30 guest s: old 1.724 / 1.751 s, new 1.679 / 1.700 s
  (about -3%).
- Steady muse ratio is therefore roughly 1.65-1.75x real time
  headless unpaced on the HP, up from 1.63x after patch 0026.

## Verification

- riscv-rv32: new jit_csr_fpu 5/5 (VM and HP), blocks_differential
  8/8 (50-seed run; full 400-seed run passed before the movd fix,
  which only touches the new F arithmetic path), lib 25/25.
- esp32p4 lib 74/74.
- Clippy riscv-rv32 all-targets: only the pre-existing patch-0025
  cast lint in jit_fast_mem.rs.
- Patch applies on the 0026 stack tip and the two touched files are
  byte-identical to the tested tree; the 0026 patch in the fork was
  verified byte-identical to its stack commit, so 0001-0027 on
  pristine upstream `60e94fc` is the tested tree.
- Not verified: AArch64/wasm compile of the touched file (changes are
  x64-module-local plus the shared `Succ::Gone` successor rule, which
  the AArch64/wasm emitters already handle), GUI-mode ratio, CrowPanel
  (Xtensa, untouched), macOS.

## Next levers from the same profile

Atomics (LrW 579,934 / ScW 579,741 / AmoAddW 528,706 per 15M h_exec)
and tick/after_round are the remaining hot items; FMA/FclassS are
cold in muse.
