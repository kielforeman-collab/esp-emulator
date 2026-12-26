# RV32 JIT native atomics (patch 0028)

Fork-only. PR #56 (patch 0027) merged by Kiel; fork main `c5826f5`
verified live before starting.

## What

The RV32 x86-64 JIT now compiles `lr.w`, `sc.w`, and all nine `amo*.w`
natively instead of routing them through `h_exec`. Profile basis (HP,
muse, pre-0027): LrW/ScW/AmoAddW were ~580k/580k/529k of 15M `h_exec`
calls.

Semantics mirror the interpreter exactly:

- Guards before any commit, else `h_exec`: word alignment (unaligned
  atomics are accepted by the interpreter on plain memory, so they take
  the helper), inline TLB probe hit, writable entry and no
  version-page edge for stores, and a published bus reservation word
  for lr/sc.
- `lr.w`: load, set the core reservation (exact address) and the bus
  reservation word (`(va & !3) | 2`).
- `sc.w`: consume the bus word either way; store only if the core
  reservation names this exact address and the bus word was held;
  clear the core reservation either way; a failing sc stores nothing,
  bumps no version, breaks no watch, and does not trap even on ROM.
- `amo*.w`: read-modify-write in registers (min/max/minu/maxu via
  `cmov`), break the other hart's watch, bump the code version, leave
  own reservations alone. No host atomic instruction: one dispatch
  runs at a time, so no other hart can interleave inside the RMW.
- Supporting changes: `Bus::fast_reservation` (default null; P4
  publishes its own-hart slot; buses with other reservation state,
  e.g. S31 exact-address `Option`s, return null and keep the helper);
  `Cpu::reservation` becomes an encoded `u64` (0 = none,
  `(1<<32)|addr` = held) because `Option<u32>` layout is unspecified
  for generated code; interpreter lr/sc-store/amo success now calls
  `note_plain_access` so atomic-only pages publish a TLB mapping for
  later inline probes. AArch64/wasm backends unchanged (helper path).

Three encoding bugs were caught by the differential during
development and fixed: a 64-bit-width store, `break_watch` clobbering
the amo result register, `cmov` REX bit clobbering the TLB entry
pointer, and the version-edge guard clobbering the probe offset
before the amo load (guard reordered before the probe).

## Verification

- New `jit_atomics` differential, 5/5 exact vs interpreter (trap, pc,
  x, reservation, counters, mcause/mtval/mepc, RAM, page versions,
  watch + bus reservation), with an assertion that blocks actually
  compiled on x86-64 Linux: lr/sc success, consumed double-sc,
  wrong-word sc, rd==rs1/rs2/x0 aliasing, watch kept on failing sc
  and broken by amoadd, all nine amo over edge pairs
  (0, ±5/3, MAX/1, MIN/-1, -1/1), unaligned lr/sc/amo helper path,
  ROM lr + held sc store trap, ROM sc-fail no-trap, amo ROM trap,
  unmapped lr trap with reservation kept, version-page-edge
  amo/lr/sc, and a 200-iteration lr/sc/amoadd loop.
- riscv-rv32 all suites pass (blocks_differential 8/8, jit_csr_fpu
  5/5, jit_fast_mem 2/2, result_only 2/2, semantics 46/46,
  softfloat 8/8, lib 25/25), esp32p4 lib 74/74 + harts 4/4 +
  revision 2/2, emu-core 6 passed/1 ignored.
- Clippy on touched crates: only the pre-existing 0025 cast lint and
  a pre-existing esp32p4 closure lint.
- Patch 0028 (7 files, +438/-16) applies on the 0027 stack tip and
  reproduces the working tree byte-for-byte; the stack ancestry
  includes upstream `60e94fc`.

## HP measure

Alternating old (0027) / new (0028) bridge builds, headless board
none, unpaced, HP load ~2:

- muse guest seconds at wall 30 s: old 46.678 / 45.600,
  new 46.244 / 45.656 — flat within noise (~1.52x).
- AGC guest seconds at wall 10 s: old 101.006 / 99.117,
  new 98.789 / 101.033 — flat within noise (~10x).

Honest read: after 0027 removed the dominant `h_exec` traffic,
atomics are too small a share to move these workloads measurably.
The slice still removes the helper round-trip for every atomic and
completes native coverage of the A-extension word forms; the next
lever is tick/`after_round`, not more op coverage.

Not verified: AArch64/wasm compile of the `Ctx`/`Bus` changes,
macOS, GUI-mode ratio, CrowPanel (Xtensa, unaffected).
