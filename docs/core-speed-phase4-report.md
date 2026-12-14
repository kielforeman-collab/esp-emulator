# Phase 4 — x86_64 JIT report (2026-12-13)

Exit: muse firmware at ≥100% real-time sustained on fedora-dell,
JIT-vs-interpreter differential corpus green, no correctness
regressions. **Met: Dell muse 1.525× (20 guest-s), 1.549× and
1.578× (30 guest-s repeats).**

## Backend

Patch `0005-rv32-x86_64-jit.patch` (1 file, `riscv-rv32/src/jit.rs`,
+535/−6 against the pinned tree with 0001–0004 applied; verified
applying on pristine `09d6678` + 0001–0004 and reproducing the
working tree byte-for-byte, 9 files +797/−50 both sides).

The x86-64 module mirrors the AArch64 module's structure and region
semantics exactly (same front end: regions, budget, code-version and
IRQ rules, `h_exec`/`h_load`/`h_store` helpers, counters, `note_pc`
via helpers). Direct byte emitter, no new dependencies. SysV:
(cpu, bus, helpers, ctx, budget) in rdi/rsi/rdx/rcx/r8d, result
(status << 32) | used in rax; rbx/r12–r15 hold cpu/bus/helpers/ctx/
used across helper calls, budget/versions/status in stack slots.
Linux x86_64 only (`AVAILABLE` false elsewhere, as before); the
interpreter remains the `--no-jit` / `RV32_JIT=0` oracle. QEMU was
not consulted for code; encodings are from the x86-64 ISA.

Coverage, exact: the shared front end's 64 native ops (RV32I ALU/
control, M except `mulhsu`, Zba/Zbb/Zbs except `cpop`/`orc.b`),
5 loads + 3 stores via helpers, everything else via `h_exec` —
plus three x86_64-only native ops the other backends fall back on
(`mulhsu`, `cpop` via POPCNT, `orc.b`), and a native no-write CSR
read path (below). FPU, PIE, atomics, CSR writes and system
instructions still fall back per-instruction, matching the plan.

## The CSR finding

First backend alone: VM muse 20 guest-s 0.506× → 0.851× (1.68×),
projecting Dell ≈0.86× — short of exit. Profiling (temporary
rdtsc/atomic counters in the helpers, removed after) showed why:
of 315M `h_exec` calls in 20 guest-seconds, 296M were `csrrs` —
`ets_delay_us` polling the PCCR_U cycle counter (0x802), each poll
a full interpreter round trip. `h_exec` was 77% of helper cycles;
`h_load`/`h_store` together 23%.

Fix, in the backend: no-write CSR reads (`csrrs`/`csrrsi` with
rs1 = x0) for exactly the numbers `Cpu::read_csr` answers
unconditionally from fields — mstatus, misa, mie, mtvec, mscratch,
mepc, mtval, mhartid, mip/vendor/arch/imp ids (zero), and the
mcycle/minstret counters with their MPCCR/PCCR_U aliases, computed
with the pending instruction counts included exactly as the
interpreter's counting presents them (insn/cycle include the
current instruction, retired does not). Conditional shadows
(CYCLE/INSTRET), FP CSRs and loop CSRs stay with `h_exec`, whose
trap rules they carry. CSR writes stay with `h_exec`.

## Measurements (same binary, `RV32_JIT` on/off, board none,
## merged image, rev300 ROM, flash/PSRAM 32 MiB)

| run | interpreter | JIT | gain |
|---|---|---|---|
| VM muse 20 guest-s | 0.478× (41.81 s) | 1.305× (15.32 s) | 2.73× |
| VM AGC 20 guest-s | 8.235× | 12.723× | 1.54× |
| Dell muse 20 guest-s | 0.597× (33.51 s) | 1.525× (13.11 s) | 2.55× |
| Dell muse 30 guest-s | — | 1.549×, 1.578× | — |
| Dell AGC 20 guest-s | 9.085× | 13.819× | 1.52× |

AGC ratios are idle-skip dominated (cores mostly sleep); muse is
the binding workload. Dell is the i7-6700HQ laptop, measure tree
in `~/workspace/phase4-jit-measure` there, removed after (see PR).
19,287 regions compiled for muse, 16.9 MB code.

Live GUI (VM, lavapipe): bridge guest/wall 0.828× at 10 s wall,
0.922× at 20 s, 1,099 DSI frames in 20 s — against 0.24× at
Phase 1a and 0.39× at Phase 3. The GUI still segfaults at
`--secs` expiry under lavapipe/Xvfb (pre-existing, frames stream,
no SUMMARY/screenshot); identity remains Phase 1a-proven and
real-GPU re-verification is Kiel's.

## Inline load/store fast-path gate

Plan trigger: `h_load`/`h_store` >30% of CPU on muse after the
first backend passes differential tests. Dell profile (temporary
counters, 20 guest-s, at 100M loads): exec 33.2M calls / 2.92B
cycles, load 100M / 5.14B, store 72.2M / 4.11B. Load+store are
76% of *helper* cycles, but the instrumentation itself (rdtsc +
two atomics per helper call, 205M calls) inflated wall from
13.11 s to 18.38 s; correcting for that, true helper time is
roughly a fifth of wall, under the 30% trigger — and exit is met
with 1.53× margin without it. **Gate not triggered; inline
DRAM/PSRAM fast path not built.** It remains the named lever
(window check + version bump + reservation break + note_pc, all
bus-specific) if a future workload misses real-time; priced at
the plan's 1–2 weeks inside Phase 4, unspent.

## Correctness

- `blocks_differential`: 8/8, including random programs; at
  `RV_BLOCK_SEEDS=2000`: 16,000 programs, 4.8M run calls compared,
  1.23M regions compiled, 18.9M + 218.0M (loops) instructions,
  bit-identical state/RAM/accesses vs the interpreter. The CSR
  and `orc.b` additions were caught by this corpus once each
  during development (an `orc.b` expansion bug; the corpus is
  the oracle, as designed).
- esp32p4 lib 47/47, esp32s3 lib 172/172, bridge 23/23.
- Clippy `-D warnings` clean: riscv-rv32 + esp32p4 (all targets).
- esp-soc suite unchanged by this patch (no esp-soc files); its
  7 NAT sandbox failures remain environmental, as in Phase 3.

## Remainder

Phase 4 RV32 exit is met; nothing priced remains inside it.
LX7 x86_64 (+3–6 weeks) is not needed for the P4 exit and S3
already runs past real-time interpreted; Phase 5 parallel cores
is formally unnecessary at 1.53× single-threaded Dell muse.
Open elsewhere: Phase 1b parts host, Phase 1c EMAC, D5.
