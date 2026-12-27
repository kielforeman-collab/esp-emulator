# JIT/Cpu::run body: CSR-write chaining (patch 0035)

Fork-only. PR #65 (patch 0034) merged by Kiel, verified live
(`merged: true`, head `b35df21`) before starting.

## Why

Patch 0034 chained `jalr`/`jal`/branch/fall-through exits between
compiled regions, but a CSR write still returned to dispatch: it can
change what the interrupt test before the next instruction decides.
The 0034 dispatch counters put CSR writes at ~6M `END` exits per
10 wall seconds on both firmwares (the `mintthresh` lock/unlock
pair), each paying a full dispatch round-trip to look up the
already-compiled fall-through block.

## What

Patch 0035 (2 files, `riscv-rv32/src/jit.rs` +
`riscv-rv32/src/block.rs`, x86-64 only; AArch64/wasm keep returning
to dispatch): a block ending in a CSR write (`csrrw`/`csrrwi`, or
`csrrs`/`csrrc`/`csrrsi`/`csrrci` with a nonzero source — exactly
the writes that end a block) gets a new `Succ::Csr(next)`. It is
not a region target (an internal transition would skip the test);
instead the x86-64 exit probes the chain table for the fall-through
block, but first re-runs the dispatch loop's interrupt test in
generated code, `block::irq_acts` exactly:

- no presented line, or `mstatus.MIE` clear: pass;
- presented line with MIE set on a non-CLIC core: acts;
- on a CLIC core: acts only with the line's level strictly above
  `max(mil, mintthresh)`.

The presented line is snapshotted into `Ctx` (`irq`/`irq_present`)
at call entry — the SoC moves `irq` only between runs, so the
snapshot is exact for the whole call, and `Option<u32>`'s layout is
never poked from generated code. `waiting` needs no test: dispatch
enters compiled code only awake and no CSR write sleeps. An acting
interrupt fails the probe and returns to dispatch, which takes it
before the next instruction exactly as the interpreter does; a
passing test chains under the same budget/version/`max_vidx`/
boundary rules as 0034. This covers native CSR writes
(`mintthresh` included) and helper-path ones (`mstatus` setting
MIE) alike: a helper that returns non-`END` (trap/stop/defer/leave)
never reaches the probe.

## Verification

- New `csr_write_chains_until_interrupt_acts`: the `mintthresh`
  lock loop compiled vs interpreted bit-identical (registers, pc,
  insn/retired/cycle counts, `mintthresh`, `mil`, `mepc`, `mcause`,
  `mstatus`) at budgets 1–1000 with a level-5 line held off by
  threshold 255; then lowering the threshold to 0 under that line
  takes the interrupt at the fall-through pc (the following `addi`
  does not run, `mepc` = fall-through, `mil` = 5); then inside the
  handler (`mil` = 5) the same loop chains again instead of
  re-taking it. A mutation check (probe's `ja` flipped to `jb`)
  fails this test, as it should.
- New `csr_write_enabling_mie_takes_interrupt`: the non-CLIC branch
  through a helper-path `csrw mstatus` — MIE clear chains compiled,
  setting MIE under a presented line takes the interrupt before the
  next instruction, bit-identical to the interpreter.
- riscv-rv32 all suites pass (release, HP: lib 28/28 incl. the two
  new tests, blocks_differential 8/8, jit_defer/jit_atomics/
  jit_csr_fpu 5/5 each, semantics 46/46) and esp32p4 lib 75/75.
  Clippy riscv-rv32 clean (VM).
- Patch applies on the 0034 stack tip and reproduces the working
  tree byte-for-byte.

## HP measure

Alternating old (0034) / new (0035) bridge, board mode
(dsi-touch), unpaced, HP load ~1–2; AGC guest seconds at wall 10 s
from firmware timestamps, muse from the bridge summary at wall
20 s:

- AGC touch: old 266.049 / 272.229 s (26.60x / 27.22x), new
  278.409 / 278.409 s (27.84x) — **~+3.4%** on the pair means.
- muse: old 78.189 / 77.133 s (3.91x / 3.86x), new 80.661 /
  79.006 s (4.03x / 3.95x) — **~+2.8%** on the pair means.

HP source synced to 0035 (hash-verified) and bridge rebuilt there
as `esp-emu-bridge-0035`; installed `~/.local/bin` bridge not
replaced, nothing left running.

Next lever: the JIT body itself (native instruction selection /
register residency), then `mret` exits if they show in counters.

Not verified: GUI window on a real display, paced-mode ratio,
CrowPanel (Xtensa untouched), macOS/AArch64 (the probe is
x86-64-only by construction; other backends unchanged).
