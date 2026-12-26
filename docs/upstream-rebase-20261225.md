# Upstream rebase 2026-12-25

Fork only. Nothing posted upstream.

## What changed upstream

esp32sim main moved `09d6678` → `60e94fc`: 204 commits, incl.
PR #502 Xtensa x86-64 JIT (mateuszsikora), #532 Xtensa FP/PIE
interpreter fixes, #511 run-stop-on-event (`StopRequest` /
`RunUntil::Requested`), #521 classic fast-mem, #529/#516 I2C
clock stretch, #508 UART RX timeout, #503 block-cache victim,
#526 C3/C6 idle skip, #531 S3 I2S sleep, #540 GPIO open-drain,
#507 BT hook, plus display/device additions. Zero-drift ended.

## Rebase result

- 21 of 24 patches rebased as commits; 8 trivial union
  conflicts (devices/mod.rs GT911 export, P4 bus tick-budget
  line, esp-soc lib.rs re-export lines x4 — collapsed to one
  superset line each time, board.rs x2, S3 bus SDIO line).
  No semantic conflicts outside Xtensa.
- 0008/0009/0011 (our competing Xtensa backend) dropped as
  patches and reworked as a delta on upstream's backend,
  same numbers, new names:
  - `0008-xtensa-jit-delta-calls-loops-safety` (+951/−44):
    Call/Callx/Entry/Rotw/Movsp/Loop/Jx/Ret, L32e/S32e/S32nb,
    Clamps/Nsa/Rsr(62)/boolean/Ritlb/Rdtlb/Pitlb/Pdtlb;
    W^X cache, EMPTY-TLB bus-switch, catch_unwind guard in
    shared host.rs; emu-core encoder +29 lines.
  - `0009-xtensa-fpu-jit` (+436/−1): FPU 50/50 native,
    post-#532 semantics (MADDN.S computes, RECIP0/RSQRT0
    seeds, LSIP/SSIP/LSXP/SSXP post-increment).
  - `0011-xtensa-pie-mac16-jit` (+1242/−1): PIE 202/220
    (#532 added mv.qr; 18 Unimpl interpreter), MAC16 op2 0–9.
- Coverage now: 216/242 decoder ops native-named (upstream
  127), fallback set = old delta's minus Pitlb/Pdtlb (now
  native, +2 beyond old). S32c1i still interpreter (never
  native). Old lazy-cache behaviour not ported (upstream
  HOT=32/block cache retained). MAX_BLOCK_CODE 24→32 KiB.
  Old Entry/Rotw loop back-edge bug fixed in port.
- `XTENSA_JIT=0` restored in 0008 (upstream dropped it;
  GUI toggle depends on it).
- Bridge: one break, `RunUntil::Requested` (#511) treated as
  Reached in the time-budget branch (grants debited, loop
  re-runs). No other bridge/parts changes needed.

## Verification

- Pristine `60e94fc` + 0001–0024 applies clean, byte-identical
  to tested tree (diff 0 lines).
- esp32p4/esp32s3/esp-periph/emu-core tests pass on final
  tree; xtensa jit_diff 12/12 (PIE 4180 cases/1005 native,
  MAC16 1352/484, FPU edges + post-inc aliasing, bus-switch,
  helper-panic). Bridge 59 passed/3 ignored, parts-host 18/18.
- Pre-existing on new base, not our regression: 3 upstream
  `jit_differential` tests overflow in the test itself
  (verified on clean tree without delta).
- Not verified: macOS x86-64 W^X runtime, AArch64/macOS
  compile, feature-absent CPU paths, live firmware/GUI run,
  Dell ratios. Release-mode tests not run.
