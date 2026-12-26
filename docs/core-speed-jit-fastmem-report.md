# RV32 JIT inline fast memory — profile and fix (2026-12-25)

Patch `0025-rv32-jit-inline-fast-mem.patch`. Fork only; nothing upstream.
Measured on the HP laptop (i5-8250U, Fedora 45) after PR #51 (pacing via
bridge speed limit). Firmware: `open-solar-esp32-muse-main-d57fe63.bin`
(muse, P4, dsi-touch board) and `open-solar-esp32-agc.bin` (AGC).
Method unless stated: bridge headless, `--unpaced` or `--speed-limit 1`,
ratio from the bridge's own 10 s log lines (`guest / wall`), alternating
old/new binaries for the headline comparison. No `perf` on the HP
(`perf_event_paranoid=2`, no perf binary); profiling was eu-stack sampling
plus temporary exact counters in the JIT helpers (removed after).

## Profile: where muse time went

Sampling (206 main-thread stacks, muse unpaced steady state), leaf frame:
`block::run` 34.0%, `Machine::run_unmodeled` 18.0%, `memcpy` 6.8%,
`SocBus::write32` 5.3%, `h_load` 5.3%, `SocBus::read32` 5.3%, `h_store`
4.9%, `SocBus::write16` 3.9%, `h_exec` 3.4%. Any-frame: `after_round`
8.3%, `SocBus::tick` 7.8%, `SocBus::devices` 7.3%, `dsi_frame_owned`
3.4%, block build/decode/JIT-compile ~3–7%.

Exact counters at 175M `h_load` calls (~38 guest-seconds, retired
4.64B on the busy core, JIT-done 4.475B instructions vs 192.6M
interpreted-block, 132.9M JIT entries averaging 33.7 instructions):

- `h_load` 175.0M — lw 152.1M, lbu 14.9M, lhu 4.5M, lh 3.3M, lb 0.2M;
  by region L2MEM 146.5M (84%), PSRAM 20.5M (12%), flash 6.7M,
  peripheral 0.53M, ROM 0.68M.
- `h_store` 211.3M — sw 112.6M, sh 93.8M (RGB565 framebuffer), sb 4.9M;
  PSRAM 110.5M (52%), L2MEM 99.8M (47%), peripheral 0.93M.
- `h_exec` 22.1M — Csrrw 8.46M, FPU/other (op ≥ 120 bucket) 11.03M,
  LrW 0.84M, ScW 0.84M, AmoAddW 0.77M, Mret 10.3k, Wfi 7.8k.
  CSR total 8.56M (39% of `h_exec`).
- Block builds 1.163M, regions compiled 48,945 — direct-mapped block
  cache conflict churn is real but secondary.

Loads/stores were 386M of 408M helper calls (95%), and 377M of them
plain L2MEM/PSRAM. That was the top bottleneck: every one paid a helper
call (`catch_unwind` guard, `note_pc`, bus resolve, `block_break` test)
for a plain memory access. Display diff/encode is already dirty-row
(`DsiEncoder`) and measured 3.4% any-frame in the bridge; the GUI-side
display pipeline is the next GUI-mode limiter (below), not the core.

## Fix

x86-64 RV32 JIT loads/stores probe the bus fast-memory TLB inline
(same `TlbEntry` contract and `tlb_index` slot the Xtensa backend uses).
A hit is the access itself: sign/zero extension, and for stores the
writable check, version-page edge rule (edge/crossing stores take the
helper, as Xtensa), code-version bump, and clearing the other hart's
reservation via a new `Bus::fast_store_watch` word. A miss calls the
existing helper, which traps exactly and then lets the bus publish the
mapping (`Bus::note_plain_access`). The P4 bus publishes whole fixed
regions (L2MEM/TCM/LP RAM writable, ROM/LP ROM read-only), one 64 KiB
MMU page of PSRAM (writable) or flash (read-only) clipped to backing,
and the uncached alias under its own addresses; MMU writes,
`resize_psram` and `invalidate_code` (hence reset/flash-size changes)
clear the table. No fast memory (other buses, SMP-stats mode, the
recording wrapper) probes an all-empty table and always takes the
helper, so bus-switch exactness is unchanged. AArch64/wasm backends
keep the helper path. Peripheral accesses are never published, so tick
flushing, `block_break`, fault records and `note_pc` semantics are the
helper's exactly; plain accesses had none of those side effects to skip
(`cur_pc` is only read on peripheral paths, which still `note_pc` first,
and at region exit).

## Results (HP, bridge headless)

Muse unpaced, alternating old/new, 30 s cumulative / 20–30 s steady:

| run | cumulative | steady |
|---|---|---|
| before | 1.419×, 1.443× | 1.501×, 1.472× |
| after | 1.556×, 1.575× | 1.616×, 1.652× |

≈ +9.4% cumulative, +10.0% steady. Muse paced (`--speed-limit 1`):
1.000× / 0.995× / 1.000× at 10/20/30 s (before: 1.000 / 0.983 / 1.000)
— the 20 s dip is gone. AGC unpaced: 12.660×/12.886× at 10/20 s
before, 16.783×/16.911× after (+31%).

GUI (installed GUI, isolated config, pacing off, 35 s): before
1.002× cumulative / 1.051× steady, after 1.071× / 1.110×. The GUI
display pipeline (cosim encode + GUI decode/upload/render on the same
4 cores) caps GUI-mode ratio well below the headless core ratio; that
is the next GUI bottleneck, separate from this patch. Note these GUI
numbers are below the 1.28× unpaced reported earlier the same evening
(different window/config/load); the before/after pair here is
same-method.

## Verification

- New differential `riscv-rv32/tests/jit_fast_mem.rs` (2 tests): inline
  loads/stores vs interpreter across widths, misaligned and
  version-page-edge accesses, ROM load + trapping ROM store, watch-word
  reservation break, self-modifying store invalidating the compiled
  region; architectural state, memory and code versions bit-identical.
- P4 unit test: TLB fill (L2/PSRAM/flash/alias), MMU-remap and
  `invalidate_code` clearing, watch encoding, SMP-stats refusal.
- Suites on HP: riscv-rv32 all (lib 24, blocks_differential 8,
  jit_fast_mem 2, semantics 46, …), esp32p4 lib 74/74, emu-core 4/4,
  esp32c6 lib 74/74 + integration, bridge 59 passed/3 ignored.
- Pristine esp32sim `60e94fc` + patches 0001–0025 applies clean; the
  five touched files are byte-identical to the tested HP tree.
- Not verified: clippy (not installed on the HP toolchain), AArch64/
  wasm backends (helper path unchanged, not compiled here), CrowPanel
  (S3/Xtensa, untouched by this patch), Kiel's live GUI check with the
  new bridge installed.

## Next, in profile order

1. GUI display pipeline (GUI-mode cap ~1.07–1.11× vs 1.57× headless).
2. Block-cache conflict churn (1.163M builds; 2-way set-associative
   entries or a larger table).
3. `h_exec` remainder: native Csrrw for mstatus/mie-class CSRs
   (8.46M calls) and FPU native ops (11.03M bucket).
4. `run_unmodeled`/`after_round`/`tick` scheduling share (~8% each
   any-frame; quantum/deadline batching).
