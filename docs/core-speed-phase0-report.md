# Core-speed Phase 0 — esp32sim spike report

Date: Dec 13, 2026. Plan: `docs/core-speed-plan.md` (PR #13, head
`e15ff01`). This report is the VM-executable part of Phase 0. Dell/HP/
desktop re-baseline remains (protocol at the end). Kiel explicitly
approved building and running esp32sim after being told the clone had
failed an execution-risk check and that building/running executes
third-party code on the VM.

All numbers below are measured on the Muse VM (AMD EPYC 9D25 host,
4 vCPU visible) unless labelled a claim. Method for esp32sim runs:
release build, headless, `--timeout 60s` wall clock, ratio =
emulated seconds reported by esp32sim at stop / 60.0 s wall.

## Build

- esp32sim `09d6678441d15be65fe33c1a1f292c8996dc0d6a` (Dec 13, merge of
  its PR #494), cloned to `~/workspace/esp32sim` (111 MB source,
  430 MB with build output).
- `cargo build --release`: **7m16s** wall, success, one unused-
  dependency warning. Binary `esp32sim` 32,064,464 bytes (plus
  per-chip variants, same size class).
- ROM ELFs fetched with esp32sim's pinned `tools/fetch-rom-elfs.sh`:
  esp-rom-elfs release 20260528, SHA-256 verified by the script,
  7 ELFs, 3.8 MB total, including `esp32p4_rev300_rom.elf`
  (244,808 B) and `esp32s3_rev0_rom.elf` (949,552 B).

## Firmware runs (60 s wall each, `--log-periph`)

Firmware hashes (merged whole-flash images):

| Image | Bytes | SHA-256 |
|---|---|---|
| open-solar-esp32-muse-opt.bin | 33,554,432 | `31d1e002…b444f5` |
| open-solar-esp32-agc-touch.bin | 33,554,432 | `3b88c90c…2d9625` |
| open-solar-esp32-crowpanel.bin | 4,194,304 | `266d8606…ebac50` |

### Muse (P4) — boots to DSI init, stalls there. Ratio 0.113

Command shape: `--chip esp32p4 --board none --flash-image … --boot rom
--flash-mb 32 --psram-mb 32 --log-periph --timeout 60s`.

- ROM auto-selected `esp32p4_rev300_rom.elf` (rev ≥3 detected from the
  image), ROM banner `esp32p4-eco5-20250430`, second-stage bootloader,
  app loaded, PSRAM pool 32,768K added, `main_task: Calling app_main()`
  at guest t=378 ms.
- Then DSI register writes (`DSI+0xa4/0x04/0xa0/0x804/0xb4/0xb8`, read
  `DSI+0xb0`) and no further console output: firmware waits on the
  DSI PHY/model that esp32sim does not implement. This is the known
  absent block, confirmed by execution, not just source reading.
- Stop: emulated **6.769 s in 60.0 s wall = 0.113× real-time**;
  core0 2,436,759,552 + core1 2,416,033,664 insns = 80.9 Minsn/s
  combined. The ratio is stall-dominated (poll/interrupt loop after
  guest t≈0.4 s), **not** a clean compute ratio — do not compare it
  directly with the closed core's 0.486.
- No muse ELF in the workspace, so `--stub` past DSI init could not be
  identified; halt-at-DSI-init fallback applies, as the plan allows.

### AGC touch (P4) — same stall. Ratio 0.114

Same flags. Boots identically; firmware log confirms from the image
itself: `Min chip rev: v3.1`, `Chip rev: v3.1` — the plan's
rev ≥3.1 requirement is now sourced, and esp32sim's rev≥3 model boots
it. `agc: OpenSolarPi ESP32 AGC variant starting` at guest t=299 ms,
then the same DSI stall. Emulated **6.827 s / 60.0 s = 0.114×**,
81.7 Minsn/s combined.

### CrowPanel (S3) — full boot, runs past real-time. Ratio 1.213

`--chip esp32s3 --board none --flash-image … --boot rom --flash-mb 4
--psram-mb 8 --log-periph --timeout 60s` (`--flash-mb 4` passed
explicitly; esp32sim's S3 default flash is 8 MB, so the plan's 2 MB
figure is stale and 4 is harmless).

- Full boot: ROM, bootloader (ESP-IDF v5.5.5), 8 MB PSRAM found and
  tested OK, app up, `crowpanel: modbus probe found slaves [] …
  staying on demo` at guest t=1,164 ms, then steady demo operation.
- Stop: emulated **72.780 s in 60.0 s wall = 1.213× real-time** on the
  x86_64 block interpreter (no JIT: `jit: 0 compiled`). 35.0 Minsn/s
  combined (core0 2,084,738,483 insns, core1 15,013,564).
- **`lcd: 2236 RGB frames`** emitted by esp32sim's LCD_CAM model with
  `--board none`: guest fps = 2236 / 72.780 = **30.7 frames per
  emulated second**, measured in the same run. RGB pixels exist on
  this path today, unlike the closed core.
- Caveats: board `none`, so no CrowPanel-geometry panel/touch; demo
  mode (no Modbus slaves); Wi-Fi not exercised.

## Compute workload / profile

- No prebuilt CoreMark/demo binaries in esp32sim's tree (examples are
  IDF projects; no ESP-IDF toolchain on this VM), and
  `test_apps/coremark` needs a build. Not run; the firmware ratios
  above are the compute evidence. CrowPanel's 1.213× is a real
  firmware workload past real-time on the interpreter; the P4 numbers
  are stall-dominated and say little about RV32 compute speed until
  DSI exists or a stub is identified.
- `perf` is not installed on the VM. esp32sim's own `--profile`
  (20 s muse run) shows the stall directly: top PC `0x4ff23234`
  41.23% of 320,323,456 sampled insns, `ets_delay_us` ≈5.7% across
  three PCs. Profiling overhead is large (that run reached only
  0.474 emulated s), so it is hotspot evidence only, not a ratio.

## Closed-core re-baseline (VM, same firmware)

Live GUI harness (Xvfb + lavapipe), muse-opt, DSI 1280×800:

- 65.2 s run: **248 frames received, 3.80 fps wall**, presents 247 +
  coalesced 0 (one shutdown-flush frame, the known accounting edge),
  GUI CPU 16.8% of one core.
- Same-run HUD at wall ≈40 s: 3.72 fps, recv 151, **core ~46%**.
  Guest fps from that single run: 3.72 / 0.46 ≈ **8.1 frames per
  emulated second** (HUD percent is rounded; treat as ±0.5). This
  replaces the derived 7.7 with a same-run measurement, still not a
  direct `part clock` delta: the control server is single-client and
  a second connection's `part clock` probe times out while the GUI
  holds it. Direct clock-delta measurement needs a GUI log line or a
  standalone-core run; listed as remaining work.
- Consistent with Dec 13: 3.74 fps, ~48.6% probe. Closed core on VM:
  **≈3.8 fps wall, ≈0.46–0.49× real-time, guest ≈8 fps**.

## Depth sizing (source + execution)

- P4 MIPI-DSI DPI/GDMA scanout: absent (register-block name only);
  execution confirms firmware stalls in DSI init. Phase 1a must build
  it. Estimate unchanged from plan: 2–4 weeks.
- P4 GT911: absent (S3 only). 0.5–1 week, unchanged.
- P4 EMAC: name/reset only; muse reaches app_main without it (network
  bring-up failure is non-fatal in firmware). Gated Phase 1c, 2–5
  weeks, unchanged.
- S3 LCD_CAM: works, frames counted above; pixels live in the
  waveshare-lcd4b board model, no CrowPanel-geometry board — bridge
  taps LCD_CAM/`lcd_frame` directly. Checklist item 5 answered.
- Licence: esp32sim MIT in-tree; no CLA found in CONTRIBUTING/README
  (plain PRs under MIT — D5 terms effectively answered, upstream
  still needs Kiel's explicit go). esp-rom-elfs Apache-2.0, pinned
  release + SHA-256 in their fetch script. Provenance is esp32sim's
  own README statement, unaudited by us.

## D1 evidence so far

Track A is real for S3 today: our CrowPanel firmware boots unmodified
and runs **past real-time (1.213×)** on the x86_64 interpreter with
RGB frames flowing. For P4, boot chain, PSRAM, rev≥3 ROM and app_main
all work; the single hard blocker is the missing DSI model (then
GT911), exactly the work Phase 1a prices. Nothing found that breaks
the plan's Track A recommendation; the P4 compute ratio remains
unmeasured until DSI or a stub unblocks the stall.

## Remaining Phase 0 items

1. Dell/HP/desktop re-baseline per plan §1 protocol: same three
   binaries (hashes above), 60 s timed runs, `part clock` delta vs
   wall, wall fps, guest fps, presents+coalesced vs received, GUI
   CPU %, host CPU model. Needs Kiel's machines; not run from here.
2. Direct guest-fps clock delta on VM (GUI clock log line or
   standalone core + cosim claim).
3. CoreMark or equivalent compute ratio for RV32 (needs IDF toolchain
   or a prebuilt image; or identify the DSI stub from a muse ELF if
   Kiel can point to one).
4. `perf record` hotspot profile on a machine with perf (Dell/desktop).
5. Protocol freeze: `docs/protocol-freeze.md` in this PR.
