# Core-speed plan — scoping

Status: **plan only, for Kiel's review. No implementation started.**
Written 2026-12-13, against fork main `04d6bea` (PR #12 merge).

Goal: get the emulated guest from roughly half real-time to **≥100%
real-time** (`emulated_s / wall_s >= 1.0`) — and determine what it takes
to reach smooth 60 fps display refresh — without giving up the native
GUI, the virtual parts, or correctness. Kiel's direction (Dec 9):
clean-room core from public material only, closed Espressif core
untouched, aggressively optimized — low-level assembly where it
measurably helps — every gain measured against a baseline.

## 0. The one-paragraph version

The GUI is no longer the bottleneck; the closed prebuilt core is. Two
routes exist. **Track A: adopt/build on esp32sim** — an MIT-licensed
Rust emulator that already has a mature ESP32-S3 model (block cache +
AArch64 JIT, ~30× real-time on hello_world by its README; plus an S3
RGB LCD board `Touch-LCD-4B`), a draft ESP32-P4 model (rev < 3 and
rev ≥ 3, `Touch-LCD-3.5`), an **existing RV32 block cache + partial-JIT
seam** (currently targeting AArch64 and WebAssembly), and user-mode NAT
(behind its Wi-Fi AP model — not muse's Ethernet path, see §2/Phase 0);
our work becomes adding an x86_64 backend to its existing JIT seam,
implementing the P4 display/touch models esp32sim does not have yet
(MIPI-DSI DPI, GDMA/PSRAM scanout, P4 GT911 — verified absent Dec 13,
see Phase 1a), and a bridge speaking our cosim/control protocol so the
GUI and parts are reused unchanged. **Track B: write our
own clean-room core** — full control, month-scale, highest correctness
risk. The recommendation is a short Phase 0 spike that runs our actual
firmware on esp32sim and re-baselines every machine, then a decision
with real numbers. Nothing in this plan starts Track B by default.

One correction to earlier framing: **the ESP32-P4 is RISC-V**
(2× RV32IMAFC), not Xtensa. Only the ESP32-S3 is Xtensa (2× LX7). Any
core work is therefore two ISAs, which materially changes the estimate
and strengthens the case for not starting from zero. Source:
`docs/guides/FEATURES.md` support matrix in this repo.

## 1. Baseline — what we actually know

### Verified fresh (Dec 13, 2026 live run, fork main `427cee2`)

| Machine | Firmware | Result |
|---|---|---|
| Muse VM (Xvfb + lavapipe) | `open-solar-esp32-muse-opt.bin`, Slint DSI 1280×800 RGB565, board `dsi-touch` | **3.74 wall fps** over 65.2 s; HUD core-speed ~46% at 30 s, ~51% at 45 s; independent probe (standalone emulator, `part clock` delta): 9.71 emulated s / 20.00 wall s = **48.6% of real-time** |

The HUD number is trustworthy now: the H1 fix (PR #7) removed the
8–20× inflation, and the independent probe agrees with the HUD.
Presents accounting is exact after PR #11 (244+0=244 baseline,
314+0=314 with one Reset).

**Important math distinction (real-time ≠ 60 wall fps):** combining
the two runs above, `3.74 wall fps / 0.486 = ~7.7 frames per emulated
second`. That ~7.7 is a **derived estimate, not a measurement**: the
3.74 fps comes from the 65.2 s GUI run and the 0.486 ratio from a
separate 20 s standalone probe, and the division assumes frame
production scales linearly with emulated time at steady state (boot is
inside one run's window differently than the other's). Phase 0
measures guest fps directly in a single run on the closed core. Reaching
real-time from the closed core's VM baseline is a `1 / 0.486 =`
**2.06×** gain; the actual multiplier Phases 2+4 must deliver on the
*new* core is `1.0 / phase1_dell_ratio` (measured on the target machine
after Phase 1a, since `esp32sim`'s x86_64 block interpreter may start
either slower or faster than the closed core). At **100% real-time**
(`1.0×`), a binary that only renders 7.7 frames per guest second still
delivers **~7.7 wall fps**, not 60 wall fps — reaching 60 wall fps would
require either firmware/rendering optimization (partial redraws / PPA)
or running unthrottled fast-forward (~7.8× real-time), unless the closed
core's DPI/clock model is artificially depressing guest fps. Phase 0
must measure `frames / emulated_s` explicitly, in one run, so we do not
confuse hardware-accurate 1.0× speed with 60 wall fps.

### Stale — do not compare against these

| Machine | Firmware | Old number | Why stale |
|---|---|---|---|
| fedora-dell (i7-6700HQ) | Slint DSI | ~3.9 fps | Pre-HUD-fix, Dec 9 build |
| fedora-dell | AGC DSI | ~0.93–1.0 fps | Same; AGC only pushes frames on change, so fps is not core speed |
| fedora-hp | Slint / AGC | ~26 / ~58 fps | Dec 8–9 spike conditions, different firmware builds, pre-fix HUD |

FPS alone is a bad core-speed metric for AGC (static screen, frames on
change). The metric of record is **emulated seconds per wall second**
from `part clock`, with **frames per emulated second** (guest fps), wall
fps, and presents accounting as secondary metrics.

### Phase 0 re-baseline protocol (before any core work)

1. Same firmware binaries everywhere, hashes recorded: muse-opt (P4
   Slint), AGC touch DSI (P4), CrowPanel (S3 RGB).
2. Machines: Muse VM, fedora-dell, fedora-hp, Fedora desktop.
3. Each: 60 s timed run, `part clock` delta vs wall (`emulated_s /
   wall_s`), wall fps, **guest fps (`frames / emulated_s`)**,
   presents+coalesced vs received, GUI CPU %, host CPU model.
4. Record in a table in this file (appendix), replacing the stale rows.
5. Repeat the identical protocol at every phase exit. A phase that
   cannot show its gain in this table did not gain anything.

## 2. What a replacement core must implement

Grounded in this repo and in the OpenSolarPi firmware variants
(`esp32-p4/muse`, `esp32-p4/agc`, `esp32-s3/crowpanel`, shared
`common/` with DSI, touch, Modbus, MQTT, gateway code).

### CPUs

| Chip | CPU | Notes |
|---|---|---|
| ESP32-P4 | 2× RISC-V RV32IMAFC (LP core out of scope for v1) | Single-precision FPU, PIE AI/DSP extensions, CLIC interrupt controller, PMP/PMA + PMS permission enforcement (`docs/guides/FEATURES.md` marks P4 LP core `⏳`) |
| ESP32-S3 | 2× Xtensa LX7 | Windowed registers, zero-overhead loops, MAC16, FPU, `ee.*` SIMD instructions |

Both dual-core: the second core, inter-core interrupts, and shared
memory coherence behaviour are in scope from the start, not a later
phase. FreeRTOS SMP scheduling will find any shortcut.

### Memory system

- Mask ROM + second-stage bootloader + app boot chain, exactly as
  firmware expects (the closed core runs all three; ROM ELFs are
  Espressif's, via esp-rom-elfs — licence see §4). Note: our Dec 8 boot
  log (`esp-emulator-virtual-display-plan.md`) recorded muse refusing a
  rev-0 ROM (`"image built for silicon v3.1..v3.99 but the loaded ROM
  serves v0.0..v1.99"`); Phase 0 verifies current muse source and boot
  against `esp32sim`'s rev ≥ 3 ROM/eFuse model.
- Flash: SPI flash model, partition table, NVS, OTA slots, flash
  encryption scope question (decision point D4).
- PSRAM: P4 in-package, S3 quad/octal; cache behaviour and the
  memory-mapped windows firmware depends on (framebuffers live there).
- Cache/MMU: instruction/data cache semantics firmware can observe
  (cache-disable regions, writeback behaviour around DMA and DSI).
- eFuse, strapping pins, reset reasons.

### Peripherals our firmware actually touches

Must-work for OpenSolarPi panels: MIPI-DSI (P4) with DPI frame output,
RGB LCD_CAM (S3 CrowPanel), GT911 touch over I2C, UART console +
RS485/Modbus UART, timers/watchdogs, interrupt controllers, GPIO/
IO_MUX, GDMA, SPI flash, PSRAM controller, Ethernet MAC (P4 muse),
Wi-Fi (S3; P4 only via ESP-Hosted co-processor), user-mode NAT
networking, NVS. Networking caveat for Track A: esp32sim's NAT
(`esp-soc/src/nat.rs`, `--net nat`) sits behind its Wi-Fi AP model and
errors unless `--wifi` is also given; it does nothing for muse's P4
Ethernet MAC path, and esp32sim's P4 EMAC is currently a register-block
name/reset bit only. Muse networking on Track A therefore needs an
EMAC model (gated in Phase 1a), not a flag. Scope questions, not assumed: BLE,
USB-OTG/Serial-JTAG, SDMMC, camera CSI/DVP, JPEG/PPA/H.264, crypto
accelerators beyond what boot/secure-boot needs, LP/ULP cores, sleep
modes.

The closed core's full matrix is in `docs/guides/FEATURES.md` — that
is the ceiling, not the target. The target is our firmware, then
ESP-IDF examples in widening rings (§6).

### Interfaces that must not change

- **Parts ABI**: wasm parts (`examples/parts/`, incl. `dsi_panel`,
  `rgb_panel`, `panel_common`, `gt911`) register claims and exchange
  protobuf messages per `proto/esp_cosim.proto` (1,939 lines) and
  `proto/PART_ABI.md`; Rust side is `esp-part/src/lib.rs`. A new core
  must host the same parts with the same claim/message semantics, or
  the parts investment is stranded. (Staged in Phase 1a/1b so full
  `PART_ABI` hosting does not gate early GUI bring-up.)
- **cosim-tcp**: in DSI mode, the GUI claims DSI vc 0 and receives
  `DsiEvent` / `DpiFormat` / `DpiRows` frames
  (`tools/esp-emu-gui/src/cosim.rs`). **RGB mode caveat:** in RGB mode
  (`crowpanel/board.json`), `esp-emu-gui` currently **skips
  `--cosim-tcp` completely** and polls `part display render` over
  `--control-tcp` every ~500 ms (`tools/esp-emu-gui/PHASE3.md`).
  Emitting `LcdEvent` over `--cosim-tcp` alone will therefore *not*
  drive an unchanged GUI in RGB mode — Phase 1a must answer `part
  display render` / `part display input redraw` over `--control-tcp`
  (or Phase 1b hosts `rgb_panel.wasm`). The reply format is exact
  (`tools/esp-emu-gui/src/rgb.rs:144` `parse_render_reply`): `ok
  <hex>`, where the hex decodes to an 8-byte header (`first_row`,
  `rows`, `width`, `height`, u16 LE each) followed by RGBA rows;
  `ok` alone (or a header with `rows=0`) means nothing new. A bridge
  that sends the header+RGBA without the hex wrapper is rejected by
  the GUI on every frame. Note also that the GUI's 500 ms
  RGB poll caps CrowPanel at **2 fps**; smooth >2 fps RGB later would
  need a small GUI update to consume `LcdEvent` over `--cosim-tcp`.
- **control-tcp**: line-based commands (`tools/esp-emu-gui/src/control.rs`)
  — touch input (`part touch input …`), `reset`, `part clock` (HUD;
  replies `ok <emulated_ms>`), `part list` (replies `ok` plus
  whitespace-separated part names; `ok` alone = no parts), `part
  <name> state` (chrome parts panel; replies `ok NAME=VALUE…`, `ok`
  alone = no state, or `err`), plus in RGB mode `part display render`
  (`ok <hex>` dirty band or `ok` alone, above) and `part display
  input redraw` (forces the full static frame on the next render
  poll). The bridge must match these reply formats byte-for-byte;
  they are the contract, not an implementation detail.
- **CLI surface**: GUI spawns `esp-emu --chip … --firmware …
  --cosim-tcp … --control-tcp … --net user [--cosim-board …]`
  (`tools/esp-emu-gui/src/emu.rs`). A replacement binary that honours
  this contract slots in with zero GUI changes — with one qualification
  in (a) below. For Track A the CLI shim is **not** a bare flag rename;
  four concrete details:
  (a) **image format and flash size** — `esp-emu --firmware`
  (`docs/guides/CLI.md:10`) already passes a **merged whole-flash
  image** (`idf.py merge-bin`), the same format `esp32sim
  --flash-image` expects (no app-splitting needed). But our images are
  **longer** than esp32sim's default flash, not shorter: muse-opt and
  AGC are 32 MB images (muse-opt is 33,554,432 bytes) against a 16 MB
  P4 default (`cli/src/lib.rs`: `o.flash_mb.unwrap_or(16)`), and the
  CrowPanel S3 image is 4 MB against a 2 MB S3 default (unless the
  mosaico board is selected). `--flash-image` writes the whole image
  (`m.write_flash(0, &d).unwrap()`), so an undersized `--flash-mb`
  panics. The shim must pass `--flash-mb` at least the image size
  (32 for muse/AGC, 4 for CrowPanel; derive from image length, never
  below the board's real flash). Intel HEX is the qualification:
  `esp-emu --firmware` accepts it, esp32sim reads raw bytes and its
  `check_flash_image` refuses HEX — so the shim **converts HEX to raw**
  before handing over (small, testable), and only then does the
  zero-GUI-changes claim hold for HEX inputs; if conversion is dropped,
  HEX boards are explicitly unsupported and the claim narrows to raw
  merged images. (b) **networking** — `--net nat` errors without
  `--wifi` and serves the Wi-Fi AP path, not muse's EMAC (above);
  (c) **PSRAM** — esp32sim's P4 PSRAM defaults to **0 MB**
  (`cli/src/lib.rs:41`) while muse framebuffers live in PSRAM, so the
  shim must pass `--psram-mb` matching the board; (d) **ROM dir** —
  the shim auto-locates `ESP32SIM_ROM_DIR`. No `--chip` mapping is
  needed: esp32sim accepts the `esp32p4`/`esp32s3` aliases directly.

## 3. Clean-room rules

1. Public material only: chip technical reference manuals, ESP-IDF
   register headers, the Xtensa ISA documentation / core configuration
   shipped with ESP-IDF, the RISC-V specification.
2. The closed Espressif core binary is never disassembled, decompiled,
   or reverse-engineered. It may be run as a black box (§6 oracle).
3. QEMU: consulted to confirm instruction semantics only; **no code
   copied** (see licence analysis). Same rule esp32sim states for
   itself.
4. Every source consulted is logged in the phase report, so the
   provenance of each subsystem is auditable later.

## 4. Licence analysis

| Source | Licence | Can copy? | Can study? |
|---|---|---|---|
| esp32sim (mikroverk) | MIT | Yes, with notice | Yes |
| QEMU (incl. Espressif fork) | GPL-2.0 | No — copying would GPL the result | Yes, semantics only, no code or structure lifted |
| Xtensa ISA docs / IDF core config | Espressif docs/headers (Apache-2.0 for IDF) | Register definitions yes | Yes |
| RISC-V spec | Open (CC-BY) | Yes | Yes |
| Mask ROM ELFs (esp-rom-elfs) | Apache-2.0 (asserted, not yet cited — Phase 0 verifies from the esp-rom-elfs repo before relying on it) | Downloaded, not vendored | Yes |
| ESP-IDF | Apache-2.0 | Yes, with notice | Yes |

Verified Dec 13, 2026: esp32sim is MIT (LICENSE file + API), public,
actively developed (created 2026-08-25), S3 marked mature
(including `Touch-LCD-4B` RGB board), P4 (rev < 3 and rev ≥ 3) draft,
C3/C6 draft, classic ESP32 early, S31 draft; both `xtensa-lx7` and
`riscv-rv32` already have block caches and AArch64 (plus WASM for RV32)
partial JITs. Its README states it was written from IDF register
headers, the Xtensa core configuration in IDF, the RISC-V spec, TRMs
and observed firmware behaviour, QEMU consulted only for semantics —
the same clean-room posture as §3. That provenance is esp32sim's own
README statement; we have not audited it, and Track A inherits that
trust assumption explicitly. Source:
https://github.com/mikroverk/esp32sim

Keeping the fork clean: Track A code we write is ours (fork licence);
esp32sim-derived code keeps MIT notices; no GPL code enters the tree;
ROM ELFs are fetched at build/run time, never committed.

## 5. Phases

Estimates are ranges with stated uncertainty, for one developer-agent
pair working in focused sessions. They are not promises; Phase 0
exists to replace the widest ranges with measured ones.

### Phase 0 — Baseline + esp32sim spike + protocol freeze
*Estimate: 1–2 weeks.*

- Re-baseline per §1 protocol on all four machines against the **closed
  core**, explicitly recording both `emulated_s / wall_s` and
  **`frames / emulated_s`** (guest fps) in one run.
- Build esp32sim from source; run our three merged flash images
  (P4 muse, P4 AGC, S3 CrowPanel) via `--flash-image` with
  `--log-periph`. **Spike setup requirements, so the spike measures the
  core and not the shim:** pass `--flash-mb` at least each image's
  size — 32 for muse-opt/AGC (32 MB images vs esp32sim's 16 MB P4
  default; undersized flash panics in `write_flash`), 4 for CrowPanel
  (4 MB image vs 2 MB S3 default) — and verify `--flash-image` accepts
  our merged `esp-emu` flash `.bin`s directly at that size; pass
  `--psram-mb` matching each board (P4 default is 0 MB
  and muse framebuffers live in PSRAM); do not expect `--net nat` to
  serve muse — it requires `--wifi` and sits behind the Wi-Fi AP, so
  muse EMAC networking is out of the spike's scope and recorded as a
  gap, not a failure. Note: because MIPI-DSI DPI is absent in esp32sim
  today, muse cannot produce DSI frames (`frames / emulated_s`) on
  esp32sim during the spike — record where boot stops/continues on
  missing DSI/EMAC registers (`--log-periph`), and capture
  `emulated_s / wall_s` plus a **`perf record` hotspot profile** on
  x86_64 (its RV32 and LX7 JITs currently target AArch64 + WASM, so
  x86_64 runs the block interpreter) using muse and/or a P4 compute
  workload, so Phase 4 targets measured bottlenecks. Two prep items
  are explicit Phase 0 work, not day-one improvisation: (i) `--stub`
  past DSI init needs a symbol name (symbols loaded from an ELF) or a
  `0x` address plus a return value — identify the muse DSI-init
  function/address/value from the muse ELF before the spike run; if it
  cannot be identified in prep, muse halting at DSI init is an
  acceptable spike outcome provided the halt point (PC, last
  `--log-periph` registers) is recorded and the hotspot profile comes
  from the compute workload instead. (ii) `test_apps/coremark` is
  espressif/esp-emulator's test app, not something in esp32sim's tree
  — fetching/building it for P4 is a prep step; esp32sim's own P4 demo
  is the no-build fallback.
- **Explicit Track A peripheral/ROM checklist.** Source inspection on
  Dec 13 already answered the depth question for the P4 display path —
  the spike's job is to size the implementation, not discover it:
  1. P4 silicon **rev ≥ 3.1** mask ROM + eFuse boot compatibility —
     verify current muse source against the Dec 8 boot error and test
     boot against esp32sim's rev ≥ 3 ROMs.
  2. P4 **MIPI-DSI DPI**: **absent** in esp32sim — "DSI" appears only
     as a register-block name string in `esp32p4/src/periph.rs`; its one
     P4 board is an ST7796 on GPSPI2 (`esp32p4/src/board.rs`). Spike
     sizes the DSI DPI + GDMA/PSRAM scanout implementation Phase 1a
     must include.
  3. P4 **GT911 touch**: exists only on esp32sim's S3 side
     (`esp32s3/src/i2c.rs`), not P4. Spike sizes a P4 GT911 model.
  4. P4 internal **Ethernet MAC (EMAC)**: name/reset bit only
     (esp32sim's P4 demo uses Wi-Fi over ESP-Hosted SDIO, muse uses
     EMAC). Spike determines whether muse reaches the panel without
     EMAC, and sizes an EMAC model if networking is in scope.
  5. S3 **`LCD_CAM` RGB** scanout: identify exactly where pixels live
     in esp32sim's S3 model — the `waveshare-lcd4b` board model
     (ST7701S over the LCD_CAM RGB bus) exposes display frames through
     its `BoardModel` trait — and whether a CrowPanel-geometry board
     model exists or the Phase 1a bridge must tap LCD_CAM scanout
     directly and diff against the last sent frame to form the dirty
     band. This sizes the RGB half of the bridge.
  6. `riscv-rv32` JIT seam structure (how clean an x86_64 backend drop-in is).
- Freeze the cosim/control/parts contract as a written spec extracted
  from `proto/` + GUI code, so either track implements against paper,
  not against the closed core's behaviour.
- **Exit:** baseline table filled (guest fps measured directly on the
  closed core, not derived); esp32sim spike report with exact numbers,
  peripheral gap list **with implementation estimates for the missing
  P4 DSI/GT911/EMAC models**, and `perf` profile; decision D1 taken
  with evidence. The Phase 1a estimate below already prices the likely
  answer (DSI/GT911 missing); the spike confirms or revises it.

### Phase 1 — Interpreter core behind the GUI contract
*Estimate: Track A 5–8 weeks (1a) + 3–6 weeks (1b); Track B 6–10 weeks.
(1a was 1–2 weeks before the Dec 13 re-audit found the P4 display/touch
models missing in esp32sim; the bridge is 2–3 weeks once the RGB
control-tcp surface below is priced honestly, the models are the rest.)*

- **Track A, Phase 1a (GUI bring-up incl. missing P4 models — 5–8
  weeks):** three pieces. (i) Bridge esp32sim to `--cosim-tcp` (DSI
  `DsiEvent` + RGB `LcdEvent`) and `--control-tcp` with the exact §2
  reply formats (`part clock` → `ok <emulated_ms>`, `reset`, `part
  list` → `ok` + names, `part <name> state` → `ok NAME=VALUE…`,
  `part touch input …`, plus in RGB mode `part display render` →
  `ok <hex>` wrapping the 8-byte header + RGBA dirty band, `ok` alone
  when nothing is new, and `part display input redraw` forcing a full
  frame on the next poll), so an unchanged `esp-emu-gui` shows
  CrowPanel pixels right away — noting the GUI's 500 ms RGB poll caps
  CrowPanel at 2 fps until GUI later consumes `LcdEvent` over
  `--cosim-tcp`. RGB pixels come from esp32sim's S3 LCD_CAM scanout as
  captured by its board model (`waveshare-lcd4b` `BoardModel` display
  frames; if no CrowPanel-geometry board model exists, the bridge taps
  LCD_CAM scanout directly — Phase 0 checklist item 5 decides), and
  the bridge diffs each frame against the last sent frame to produce
  the dirty band (`first_row`/`rows`) the GUI expects. Plus the CLI
  shim with its §2 details (`--flash-image` + `--flash-mb` sizing,
  HEX→raw conversion, `--psram-mb`, ROM dir, networking honesty) —
  **2–3 weeks** (grown from 1–2 at re-audit: the RGB surface — hex
  band encoding, dirty-band diffing, pixel tap, list/state/clock
  formats — was previously unpriced). (ii) **Implement P4 MIPI-DSI DPI + GDMA/PSRAM
  scanout in esp32sim** — there is no DSI model to bridge from today —
  2–4 weeks. (iii) **P4 GT911 touch model** wired to control-tcp touch
  input — 0.5–1 week. (Reusing our `gt911.wasm` part instead would need
  a `wasmi` host implementing gt911's `PART_ABI` subset —
  configure/register/buffer/poll/input/message out of the 996-line
  `proto/PART_ABI.md` — which is not obviously cheaper than a native
  model; decide at 1a start.) **EMAC is explicitly gated:** if the
  Phase 0 spike shows muse needs EMAC to reach the panel, or D1 puts
  muse networking in scope, an EMAC model is a further 2–5 weeks
  (Phase 1c) and the totals below grow accordingly; 1a's exit does not
  claim muse networking. S3/CrowPanel RGB may demo earlier via the
  existing `Touch-LCD-4B` model, but P4 is the exit gate.
- **Track A, Phase 1b (full parts host — 3–6 weeks):** embed a
  `wasmi`-based `PART_ABI` host (`--cosim-board`, full claim router for
  I2C/GPIO/SPI/UART/DSI/LCD) so `examples/parts/*.wasm` run unchanged.
  `wasmi` is preferred over `wasmtime` for fast builds and small
  binary, and is plenty fast for I2C/GPIO parts — but the parts set
  also includes `dsi_panel`/`rgb_panel` doing per-row conversion at
  1280×800 under an interpreter, so panel-part throughput must be
  benchmarked at 1b start, with `wasmtime` or a native fast path for
  panel parts as the fallback. The full claim router is the long pole;
  2–4 weeks was optimistic.
- **Track B:** own RV32IMAFC + LX7 interpreters, memory system, boot
  chain, minimal peripheral set from §2, plus `wasmi` parts host.
- **Exit (1a):** muse firmware boots to the panel in our GUI on the
  new core — which requires the new DSI DPI/GDMA scanout, not just the
  bridge; touch works via the P4 GT911 model; accounting identity
  exact; `emulated_s / wall_s` measured on VM and Dell to set the
  actual speedup target (`1.0 / phase1_dell_ratio`) for Phases 2+4.
  Correctness — not beating the closed core pre-JIT — is the Phase 1a
  gate for both tracks, since Track A has no x86_64 JIT yet. But the
  recorded `phase1_dell_ratio` is not just bookkeeping: it feeds the
  Phase 2 speed floor and the Phase 4 estimate gate below, because the
  multiplier the JIT must deliver is `1.0 / (phase1_dell_ratio ×
  Phase 2 gain)` — if the interpreter lands at 0.25× on the Dell, the
  JIT owes 4× before Phase 2 gains, not the 2.06× the closed-core
  baseline suggests.
  **Exit (1b):** `examples/parts/*.wasm` run unchanged, panel parts
  included, at measured throughput.

### Phase 2 — Block cache, TLB, idle skipping
*Estimate: Track A 1–2 weeks (P4 peripheral hardening + idle-skip
verification + optional RV32 fast-RAM TLB — esp32sim already has block
caches on both S3 and RV32 and `waiting`/`wfi` handling; no software
TLB was found in `riscv-rv32/src` at re-audit); Track B 2–5 weeks.*

- Track B builds: pre-decoded basic blocks with invalidation on
  flash/PSRAM writes, software TLB for the memory windows, and
  **`wfi` (RV32) / `waiti` (Xtensa)** idle fast-forward to next timer
  deadline. Track A verifies esp32sim's existing block cache and
  `waiting`/`wfi` handling against muse's idle behaviour, hardens P4
  peripherals. The optional fast RAM/PSRAM software TLB / window
  lookup for `riscv-rv32` is **explicitly unestimated optional work,
  outside the 1–2 week Phase 2 estimate and the totals**: it triggers
  only if Phase 0/1a `perf record` shows bus/memory dispatch >30% of
  CPU, it is scoped and estimated at that gate before starting
  (expect +1–2 weeks if taken), and its reuse by Phase 4's x86_64 JIT
  is a design requirement to prove at that point, not an asserted
  freebie.
- **Exit:** Track B ≥2× Phase 1 emulated-seconds-per-wall-second on
  muse firmware. Track A: P4 peripherals green, zero idle spin (`wfi`
  verified), **and ≥1.25× the Phase 1 Dell ratio**
  (`phase2_dell_ratio ≥ 1.25 × phase1_dell_ratio`), leaving ~1.65×
  for the JIT if Phase 1 lands near the closed core's 0.486. The
  branch is priced explicitly: the Phase 4 multiplier owed is
  `1.0 / phase2_dell_ratio` — e.g. interpreter at 0.25× with the
  1.25× floor met leaves 0.3125×, so the JIT owes 3.2×, not 2.06×.
  If the 1.25× floor is missed, or `phase2_dell_ratio` implies a JIT
  multiplier materially above ~2×, Phase 4's 3–7 week estimate is
  re-priced (and D1 revisited) at the Phase 2 gate before Phase 4
  starts — the totals below do not silently absorb that branch.
  Differential tests (§6) green either way.

### Phase 3 — Display fast path
*Estimate: 1–3 weeks.*

- **Keep the emulator out-of-process** to preserve §2's zero-GUI-change
  contract (including `SIGSTOP`/`SIGCONT` Pause and child kill+respawn
  Full Reset). Context, honestly scoped: `esp-emu-gui` measured ~1.4%
  of one core at 0.94–3.79 fps (`tools/esp-emu-gui/PHASE5.md:81`) —
  that says nothing about the 60 fps regime, where a 1280×800 RGB565
  frame is 2.048 MB, i.e. ~123 MB/s through protobuf encoding plus
  GUI-side RGBA conversion. Phase 3 measures that regime directly.
- Emulator-side zero-copy PSRAM scanout + dirty-row tracking + SIMD
  (AVX2) **row differencing** where measured, skipping unchanged rows
  before protobuf encoding. Note: over `--cosim-tcp`, the emulator
  sends raw `RGB565_LE` bytes (`DpiRows.pixels`), so RGB565→RGBA
  conversion lives in `esp-emu-gui/src/cosim.rs` (or the `.wasm` panel
  parts / Phase 1a RGB `part display render` bridge), not the DSI
  emulator emitter.
- Only if loopback `--cosim-tcp` itself profiles >10% of host CPU in
  the synthetic 60 fps benchmark below, add an optional
  `memfd`/shared-memory frame transport that keeps process isolation
  intact (retaining cosim wire format for external clients).
- **Exit (testable even if guest fps is ~7.7):** (a) with muse
  firmware at its highest sustained guest refresh, display path <10%
  of host CPU; **and** (b) a synthetic frame-injection benchmark at
  60 fps × 1280×800 RGB565 (~123 MB/s) showing transport + conversion
  cost measured separately from guest speed, with the <10% target
  applied to that benchmark. A "60 fps guest refresh" exit would be
  untestable with firmware that renders ~7.7 frames per emulated
  second. Frame identity vs Phase 1 output either way.

### Phase 4 — x86_64 JIT
*Estimate: Track A 3–7 weeks for RV32 x86_64 (plugging into esp32sim's
existing `riscv-rv32` partial-JIT seam), + 3–6 weeks if LX7 x86_64 is
also needed; Track B 4–12 weeks from scratch. (Track A widened from
2–6 at re-audit: the seam is real but not a pure drop-in, see below.)*

- x86_64 backend for RV32IMAFC first (P4 is the primary panel), then
  LX7 only if S3 block interpreter misses target on Dell (windowed
  registers make LX7 harder). Interpreter remains the oracle (`--no-jit`
  bit-exact); JIT compiles ALU and branches and falls back
  per-instruction for FPU/PIE/`ee.*`/CSRs, matching esp32sim's
  existing AArch64 JIT design. Verified in source Dec 13:
  `riscv-rv32/src/jit.rs` (1,025 lines) has AArch64 + WASM backends,
  x86-64 builds front-end only, `--no-jit` oracle and `exec_insn`
  fallback exist as claimed, and the AArch64 module is only ~390
  lines. Region semantics (budget, code-version, IRQ rules in the
  `jit.rs` header) are more intricate than "drop-in backend" suggests;
  budget the first week for understanding them before writing the
  emitter.
- **Critical Slint memory-path optimization (`h_load`/`h_store`):**
  in `riscv-rv32/src/jit.rs` today, every guest load/store calls a Rust
  `h_load`/`h_store` helper rather than an inline fast path. Because
  1280×800 RGB565 Slint rendering is heavily load/store-bound on
  SRAM/PSRAM pixel loops, per-access C-ABI helper calls can cap JIT
  speedup well below real-time. The gate must be measurable: Phase 0
  cannot profile `h_load`/`h_store` (x86_64 runs the block
  interpreter, which has no such helpers), so the trigger is
  profiling **after the first x86_64 backend passes differential
  tests** — if `h_load`/`h_store` then exceed 30% of CPU on muse
  firmware (an AArch64 run of esp32sim's existing RV32 JIT, if a
  machine is available, is supporting evidence, not the gate), add
  **inline fast-path DRAM/PSRAM loads & stores** (base+size window
  check or small software TLB, falling back to `h_load`/`h_store`
  only for MMIO/uncached addresses) as a first-class Phase 4
  milestone, estimated **1–2 weeks inside the 3–7 week Phase 4
  range**; if profiling shows it cannot fit that range, Phase 4 is
  re-priced at that gate. LX7 is not exempt: windowed-register
  loads/stores interact with window overflow/underflow exceptions and
  the stack spill area, so an LX7 inline fast path must preserve
  exception semantics on every access that can fault — budget +1 week
  inside the +3–6 week LX7 line if the same >30% trigger fires there,
  and do not assume the RV32 design transfers unchanged.
- **Backend choice (decide from Phase 0 `perf` profile):**
  - *Direct x86_64 machine-code emitter / `dynasmrt`* mirroring
    esp32sim's AArch64 partial JIT: microsecond block compile times,
    minimal deps, clean upstream PR to esp32sim. **(Recommended default.)**
  - *Cranelift*: cross-block register allocation and optimization for
    free, but heavier dependency/compile cost and harder to upstream.
- Hand-written assembly: JIT codegen templates and the hot dispatch
  trampoline are where it can pay; everywhere else, profile first.
  Assembly that cannot show a measured gain does not land.
- **Exit:** muse firmware at ≥100% real-time sustained on fedora-dell
  (the slowest target machine), JIT-vs-interpreter differential
  corpus green, no correctness regressions.

### Phase 5 — Parallel guest cores
*Estimate: 2–6 weeks, only if Phase 4 misses real-time on Dell.*

- Guest cores on separate host threads with a defined coherence/
  interrupt model. Highest correctness risk per line in the plan, breaks
  simple determinism, and risks host spinlock/atomic contention; on
  x86_64 (even an i7-6700HQ), a solid single-threaded x86_64 JIT
  multiplexing both guest cores should comfortably exceed 100%
  real-time, so skip entirely if Phase 4 clears Dell.
- **Exit:** real-time on Dell with SMP differential tests green, or
  the phase is formally dropped with numbers.

Totals (sequential sum of phase estimates; **no overlap assumed** —
one developer-agent pair, phases gated in order; Phase 5 excluded as
conditional, LX7 JIT and Phase 1c EMAC excluded as gated extras):

- **Track A to real-time on P4** (Phases 0+1a+2+3+4):
  1–2 + 5–8 + 1–2 + 1–3 + 3–7 = **11–22 weeks ≈ 2.5–5.1 months**.
  GUI bring-up (0+1a) lands at weeks 6–10. (1a pieces: bridge 2–3 +
  DSI scanout 2–4 + GT911 0.5–1 = 4.5–8, rounded to 5–8.)
- **Track A complete incl. full parts host** (+1b 3–6):
  **14–28 weeks ≈ 3.2–6.4 months**. Add 2–5 weeks if EMAC (1c) is in
  scope, 3–6 if LX7 x86_64 JIT is needed, 1–2 if the optional Phase 2
  TLB triggers. The unknown-multiplier branch (Phase 2 gate) is not in
  these totals; it re-prices Phase 4 if it fires.
- **Track B** (Phases 0+1+2+3+4): 1–2 + 6–10 + 2–5 + 1–3 + 4–12 =
  **14–32 weeks ≈ 3.2–7.4 months**.

(An earlier draft claimed Track A 1.5–3 months; that did not survive
adding up its own phases, and 1a has since been re-scoped for the
missing P4 models.) Uncertainty is dominated by P4 peripheral depth
(DSI/EMAC) and Phase 4 JIT tuning. Track A remains the shorter path,
but by less than first claimed — which is exactly what the Phase 0
spike is for.

## 6. Correctness plan

- **Oracle differential testing**: run the same firmware on the closed
  core and the new core; compare black-box observables only — console
  output, DSI frames (pixel identity at matched emulated times),
  touch responses, `part clock` progression, network behaviour. This
  is consistent with §3: the closed core is run, never inspected; we
  compare what it *does*, which is also what real hardware would show.
  Boundary: no probing designed to extract internals (no timing
  side-channels, no crafted inputs whose only purpose is revealing
  implementation structure).
- **Real-hardware oracle**: as OpenSolarPi ESP32-P4 and S3 hardware
  arrives, cross-check via esp32sim's `hw/compare.py` JTAG/console
  harness — the cleanest possible reference, independent of any
  third-party emulator.
- **Interpreter-vs-JIT differential**: every JIT phase keeps the
  interpreter as reference (`--no-jit`); same corpus, exact state
  comparison.
- **Corpus, widening rings**: (1) our three firmware binaries;
  (2) ESP-IDF hello_world / blink / LVGL examples for P4 and S3;
  (3) IDF peripheral examples for each modelled block; (4) boot-chain
  edge cases (corrupt image, OTA slot switch, NVS erase).
- **Timing**: guest clock vs wall at matched points; timer interrupt
  latency distribution; watchdog behaviour; frame timestamps. Note
  esp32sim's S3 side has `approximate_cache.rs` /
  `approximate_timing.rs` — an approximation posture for cache/timing
  behaviour. Track A inherits it; the corpus must include cases that
  would catch approximation drift (DMA/DSI cache-coherency, timer
  latency), and any place approximation is load-bearing gets listed
  in the phase report rather than discovered by firmware.
- **Regression gate per phase**: corpus green + baseline table
  re-measured + accounting identity exact. No phase merges on speed
  alone.

## 7. Alternatives, honestly

| Option | Cost | Ceiling | Verdict |
|---|---|---|---|
| Accept closed core | Zero | ~49% real-time (VM), RGB pixels never flow | Fine for UI iteration, not for timing-sensitive work |
| **Track A: build on esp32sim** | Phase 0 spike, then staged bridge + missing P4 models (DSI/GT911, EMAC gated) + x86_64 JIT backend; 11–22 wks to P4 real-time | Real-time plausible; S3 + RV32 already have block cache & AArch64/WASM JIT | **Recommended**, pending spike |
| Track B: own clean-room core | 14–32 weeks (≈3.2–7.4 months) | Full control, parts-native | Only if spike shows esp32sim can't host our parts/protocol or P4 model is too shallow |
| QEMU-based (Espressif fork) | Low to start | TCG speed, but GPL-2.0, no P4, Wi-Fi/BLE unsupported, no parts model | Rejected: licence + missing P4 |
| Ask Espressif | One email | RGB emitter maybe; core speed no | Separate track, already drafted; do it regardless, it doesn't block this |

Why Track A is the pick: the expensive parts (LX7 + RV32 semantics,
windowed registers, boot chain, block cache, existing AArch64/WASM JIT
seam, S3 RGB LCD, peripheral long tail) already exist under MIT with a
stated clean-room provenance matching ours. The missing pieces are
known and bounded: an x86_64 JIT backend into an existing partial-JIT
abstraction, plus the P4 DSI DPI/GDMA scanout, P4 GT911, and possibly
EMAC models esp32sim does not have yet (Phase 1a/1c). Its user-mode
NAT (`esp-soc/src/nat.rs`) does not serve muse's EMAC path and is not
counted as an asset for P4.
The risk is dependency on a young project (created Aug 2026); mitigation
is that MIT lets us fork and carry it ourselves if upstream stalls,
which is still far cheaper than Track B.

## 8. Risks

1. **Correctness long tail** — peripherals firmware touches in ways
   the TRM doesn't spell out. Mitigation: corpus rings, oracle diffs,
   real-hardware cross-checks.
2. **P4 model depth (Track A)** — esp32sim marks P4 draft, and source
   inspection Dec 13 confirmed MIPI-DSI DPI, P4 GT911, and EMAC are
   absent (name strings/reset bits only), not merely shallow. Phase 1a
   prices building DSI/GT911; EMAC is gated (1c). PPA depth remains
   unknown until the spike.
3. **Xtensa JIT complexity** — windowed registers + zero-overhead
   loops. Mitigation: RV32 x86_64 JIT first; LX7 interpreter + block
   cache may already suffice for CrowPanel.
4. **Licence contamination** — one copied QEMU snippet GPLs the tree.
   Mitigation: §3 rules, provenance log, review gate.
5. **Maintenance** — a core is a product, not a feature. Track A
   shares that burden with upstream; Track B owns it alone.
6. **Estimate blowout in Phase 4** — JITs expand. Mitigation: plug into
   esp32sim's partial-JIT seam (fallback to `exec_insn` for rare ops),
   phase gates, real-time on Dell is the exit.
7. **Guest FPS vs real-time ceiling** — if `muse-opt` truly only
   renders ~7.7 frames per emulated second (derived estimate, §1;
   Phase 0 measures it directly) on a real 1.0× P4, hitting
   100% real-time yields ~7.7 wall fps, not 60 wall fps. Mitigation:
   measure `frames / emulated_s` in Phase 0; decide whether the target
   is hardware-accurate 1.0×, unthrottled fast-forward, or firmware
   rendering/PPA optimization.

## 9. Decision points for Kiel

- **D1 (after Phase 0 spike): Track A or Track B?**
  Recommendation: A, unless the spike shows the missing P4 models
  (DSI/GT911/EMAC, now known absent and priced in Phase 1a/1c) cost
  materially more than estimated, or parts hosting fails.
- **D2: Chip order — P4 first or S3 first?**
  Recommendation: P4 (muse/AGC are the primary panels; RV32 x86_64 JIT
  is the easier first backend). S3 rides the existing esp32sim model.
- **D3: Real-time target machine — Dell or HP/desktop?**
  Recommendation: Dell. If it's real-time on the i7-6700HQ, it's
  real-time everywhere we own.
- **D4: Scope fences — flash encryption, secure boot, BLE, USB,
  camera, sleep modes in or out?**
  Recommendation: out for v1, listed as explicit non-goals; revisit
  only when firmware needs them.
- **D5: Upstreaming — contribute the x86_64 JIT/bridge to esp32sim,
  or carry a fork?**
  Recommendation: contribute; a carried fork of a fast-moving project
  is a maintenance tax. esp32sim's CLA/contribution terms are
  unverified — check them before D5 is taken, since they decide what
  contributing actually commits us to. Kiel's call, and nothing goes
  upstream without his explicit go-ahead, per standing rule.

## 10. Exact first step if approved

Phase 0, day one: (1) re-baseline `open-solar-esp32-muse-opt.bin` on the
**closed core** in a single 60 s run measuring both `emulated_s / wall_s`
and `frames / emulated_s` directly; (2) build esp32sim from source on
the VM, fetch the mask ROMs (including P4 rev ≥ 3), and pass our merged
flash image (`open-solar-esp32-muse-opt.bin`, 32 MB) directly via
`--flash-image --flash-mb 32` (esp32sim's P4 flash defaults to 16 MB
and an undersized flash panics — our images are longer than the
default, not shorter)
on the P4 model headless for 60 s with `--log-periph`, `--psram-mb`
matching the board (default 0 MB would boot wrong for reasons unrelated
to the spike question), and `perf record`. Do not pass `--net nat`
expecting muse networking: it requires `--wifi` and serves the Wi-Fi AP
path, not EMAC. Record boot progress, where boot stops/continues on the
known-absent DSI DPI / P4 GT911 / EMAC registers, `emulated_s / wall_s`,
and top CPU hotspots (using the `--stub` symbol/address identified in
Phase 0 prep if muse halts at DSI init — or recording the halt point if
no stub was identified — plus a P4 compute workload: `test_apps/coremark`
fetched/built from espressif/esp-emulator in prep, or esp32sim's own P4
demo). Same for the CrowPanel S3 merged flash binary (`--flash-mb 4`
for its 4 MB image against the 2 MB S3 default, its board's
`--psram-mb`, and `Touch-LCD-4B` RGB check). That single result —
closed-core guest fps, boots or not, missing blocks, real-time ratio,
and hotspot profile — decides whether Track A is real before any larger
commitment.

## Sources

- This repo: `docs/guides/FEATURES.md`, `proto/esp_cosim.proto`,
  `proto/PART_ABI.md`, `esp-part/src/lib.rs`,
  `tools/esp-emu-gui/src/{cosim,control,emu,rgb}.rs`,
  `examples/boards/{dsi-touch,crowpanel}/board.json`
- Native GUI plan §8 (`esp-emu-native-gui-plan.md`, workspace copy):
  original 60 fps analysis and 1–3 month JIT estimate
- Dec 13, 2026 live verification (VM): 3.74 fps, HUD 46–51%,
  independent probe 48.6%
- esp32sim: https://github.com/mikroverk/esp32sim (MIT; chip status,
  speed claims, provenance statement — verified Dec 13, 2026)
- Espressif QEMU: https://docs.espressif.com/projects/esp-idf/en/latest/esp32s3/api-guides/tools/qemu.html
  (supported chips; GPL-2.0 fork)
