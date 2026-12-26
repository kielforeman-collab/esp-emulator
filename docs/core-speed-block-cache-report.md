# RV32 block-cache churn (patch 0026)

Profiled 2026-12-26 on the HP (i5-8250U), esp32sim CLI, board none,
30 guest seconds, muse `open-solar-esp32-muse-main-d57fe63.bin` and
AGC touch firmware. Miss reasons from temporary counters (removed
before the patch); wall times are alternating A/B runs, HP load
varied, so treat sub-2% deltas as indicative.

## Root cause

The RV32 decoded-block cache was direct-mapped: 65,536 entries
indexed by `(pc >> 1) & 65535`, a 128 KiB aliasing period. Muse
executes 91,062 distinct block pcs in 30 guest seconds — more than
the table holds.

| muse core0, 30 guest s | before | after |
|---|---|---|
| blocks built | 952,449 | 91,982 |
| empty misses | 50,871 | 90,503 |
| collision misses | 901,578 (95%) | ~1,471 |
| version misses | 0 | 0 |
| distinct pcs | 91,062 | 91,062 |
| JIT regions compiled | 60,810 | 12,272 |
| wall (2 runs) | 19.96 / 20.00 s | 19.66 / 19.62 s |

AGC: builds 24,797 -> 19,981 (distinct 19,967, collisions
7,128 -> 0); wall 1.70/1.71 s -> 1.78/1.79 s.

## Fix

- 64k sets x 4 ways (262,144 entries), multiplicative hash of the
  halfword pc, empty-way-first then round-robin eviction. Lookup
  returns the entry index so the JIT slot follows the way.
- Arena cap decoupled from table size: 2M instructions (was
  `ENTRIES * MAX_LEN`, which would have quadrupled).
- JIT HOT 32 -> 256: with blocks surviving, 32 compiled 76k regions
  and compile time ate the gain (assoc at HOT 32 was slower than
  baseline despite 10x fewer builds). At 256 muse compiles 12,272
  regions and wins ~1.7%; AGC pays ~5% from a 17x headroom.
  `RV32_JIT_HOT` still overrides.

Variants measured and rejected: 262k direct-mapped hashed (builds
229,554, wall no better), 64k x 2 ways, 32k x 4, larger direct
tables without hash (415k builds at 262k, 512 KiB aliasing).

## Verification

- riscv-rv32 all suites pass (incl. blocks_differential, new
  `same_set_pcs_coexist`); esp32p4 lib 74/74 (hardware-loop test
  pins HOT=32 explicitly).
- Pristine upstream `60e94fc` + patches 0001-0026 applies clean;
  the 4 touched files byte-identical to the tested tree.
- Not verified: clippy on the touched crate is blocked by a
  pre-existing `jit_fast_mem.rs` cast lint from 0025; AArch64/wasm
  compile; GUI-mode ratio on HP.
