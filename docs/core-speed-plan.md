# Core-speed plan — scoping

Status: **plan only, for Kiel's review. No implementation started.**
Written 2026-12-13, against fork main `04d6bea` (PR #12 merge).

Goal: get the emulated guest from roughly half real-time to real-time
(60 fps panel refresh at guest speed) without giving up the native GUI,
the virtual parts, or correctness. Kiel's direction (Dec 9): clean-room
core from public material only, closed Espressif core untouched,
aggressively optimized — low-level assembly where it measurably helps —
every gain measured against a baseline.

## 0. The one-paragraph version

The GUI is no longer the bottleneck; the closed prebuilt core is. Two
routes exist. **Track A: adopt/build on esp32sim** — an MIT-licensed
Rust emulator that already has a mature ESP32-S3 model (block cache +
AArch64 JIT, ~30× real-time on hello_world by its README) and a draft
ESP32-P4 model; our work becomes an x86_64 JIT backend, a P4 model
hardening pass, and a bridge speaking our cosim/control protocol so the
GUI and parts are reused unchanged. **Track B: write our own clean-room
core** — full control, month-scale, highest correctness risk. The
recommendation is a short Phase 0 spike that runs our actual firmware
on esp32sim and re-baselines every machine, then a decision with real
numbers. Nothing in this plan starts Track B by default.

One correction to earlier framing: **the ESP32-P4 is RISC-V**
(2× RV32IMAFC), not Xtensa. Only the ESP32-S3 is Xtensa (2× LX7). Any
core work is therefore two ISAs, which materially changes the estimate
and strengthens the case for not starting from zero. Source:
`docs/guides/FEATURES.md` support matrix in this repo.

## 1. Baseline — what we actually know

### Verified fresh (Dec 13, 2026 live run, fork main `427cee2`)

| Machine | Firmware | Result |
|---|---|---|
| Muse VM (Xvfb + lavapipe) | `open-solar-esp32-muse-opt.bin`, Slint DSI 1280×800 RGB565, board `dsi-touch` | **3.74 fps** over 65.2 s; HUD core-speed ~46% at 30 s, ~51% at 45 s; independent probe (standalone emulator, `part clock` delta): 9.71 emulated s / 20.00 wall s = **48.6% of real-time** |

The HUD number is trustworthy now: the H1 fix (PR #7) removed the
8–20× inflation, and the independent probe agrees with the HUD.
Presents accounting is exact after PR #11 (244+0=244 baseline,
314+0=314 with one Reset).

### Stale — do not compare against these

| Machine | Firmware | Old number | Why stale |
|---|---|---|---|
| fedora-dell (i7-6700HQ) | Slint DSI | ~3.9 fps | Pre-HUD-fix, Dec 9 build |
| fedora-dell | AGC DSI | ~0.93–1.0 fps | Same; AGC only pushes frames on change, so fps is not core speed |
| fedora-hp | Slint / AGC | ~26 / ~58 fps | Dec 8–9 spike conditions, different firmware builds, pre-fix HUD |

FPS alone is a bad core-speed metric for AGC (static screen, frames on
change). The metric of record is **emulated seconds per wall second**
from `part clock`, with fps and presents accounting as secondary.

### Phase 0 re-baseline protocol (before any core work)

1. Same firmware binaries everywhere, hashes recorded: muse-opt (P4
   Slint), AGC touch DSI (P4), CrowPanel (S3 RGB).
2. Machines: Muse VM, fedora-dell, fedora-hp, Fedora desktop.
3. Each: 60 s timed run, `part clock` delta vs wall, fps,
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
| ESP32-P4 | 2× RISC-V RV32IMAFC + LP core | Single-precision FPU, PIE AI/DSP extensions, PMP/PMA + PMS permission enforcement (`docs/guides/FEATURES.md`) |
| ESP32-S3 | 2× Xtensa LX7 | Windowed registers, zero-overhead loops, MAC16, FPU, `ee.*` SIMD instructions |

Both dual-core: the second core, inter-core interrupts, and shared
memory coherence behaviour are in scope from the start, not a later
phase. FreeRTOS SMP scheduling will find any shortcut.

### Memory system

- Mask ROM + second-stage bootloader + app boot chain, exactly as
  firmware expects (the closed core runs all three; ROM ELFs are
  Espressif's, Apache-2.0 via esp-rom-elfs — see §4).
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
Wi-Fi (S3; P4 only via ESP-Hosted co-processor), MQTT over the network
stack, NVS. Scope questions, not assumed: BLE, USB-OTG/Serial-JTAG,
SDMMC, camera CSI/DVP, JPEG/PPA/H.264, crypto accelerators beyond
what boot/secure-boot needs, LP/ULP cores, sleep modes.

The closed core's full matrix is in `docs/guides/FEATURES.md` — that
is the ceiling, not the target. The target is our firmware, then
ESP-IDF examples in widening rings (§6).

### Interfaces that must not change

- **Parts ABI**: wasm parts (`examples/parts/`, incl. `dsi_panel`,
  `rgb_panel`, `panel_common`, `gt911`) register claims and exchange
  protobuf messages per `proto/esp_cosim.proto` (1,939 lines) and
  `proto/PART_ABI.md`; Rust side is `esp-part/src/lib.rs`. A new core
  must host the same parts with the same claim/message semantics, or
  the parts investment is stranded.
- **cosim-tcp**: GUI claims DSI vc 0 and receives `DsiEvent` /
  `DpiFormat` / `DpiRows` frames (`tools/esp-emu-gui/src/cosim.rs`).
  Note the known gap: the closed core emits no `LcdEvent` for RGB, so
  CrowPanel pixels never flow today (Phase 3 gate). A core we control
  can emit `LcdEvent` — that alone unblocks RGB.
- **control-tcp**: line-based commands — touch input to parts,
  `reset`, `part clock` for the HUD (`tools/esp-emu-gui/src/control.rs`).
- **CLI surface**: GUI spawns `esp-emu --chip … --firmware …
  --cosim-tcp … --control-tcp … --net user [--cosim-board …]`
  (`tools/esp-emu-gui/src/emu.rs`). A replacement binary that honours
  this contract slots in with zero GUI changes.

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
| Mask ROM ELFs (esp-rom-elfs) | Apache-2.0 | Downloaded, not vendored | Yes |
| ESP-IDF | Apache-2.0 | Yes, with notice | Yes |

Verified Dec 13, 2026: esp32sim is MIT, public, actively developed
(2,585 commits, created 2026-08-25), S3 marked mature, P4 (both
revisions) draft, C3/C6 draft, classic ESP32 early, S31 draft. Its
README states it was written from IDF register headers, the Xtensa
core configuration in IDF, the RISC-V spec, TRMs and observed firmware
behaviour, QEMU consulted only for semantics — the same clean-room
posture as §3. Source: https://github.com/mikroverk/esp32sim

Keeping the fork clean: Track A code we write is ours (fork licence);
esp32sim-derived code keeps MIT notices; no GPL code enters the tree;
ROM ELFs are fetched at build/run time, never committed.

## 5. Phases

Estimates are ranges with stated uncertainty, for one developer-agent
pair working in focused sessions. They are not promises; Phase 0
exists to replace the widest ranges with measured ones.

### Phase 0 — Baseline + esp32sim spike + protocol freeze
*Estimate: 1–2 weeks.*

- Re-baseline per §1 protocol on all four machines.
- Build esp32sim from source; run our three firmware binaries on it
  (P4 muse, P4 AGC, S3 CrowPanel). Record: boots or not, where it
  stops, fps / emulated-seconds-per-wall-second on x86_64 (block
  interpreter — its JIT is AArch64-only), display/touch state.
- Freeze the cosim/control/parts contract as a written spec extracted
  from `proto/` + GUI code, so either track implements against paper,
  not against the closed core's behaviour.
- **Exit:** baseline table filled; esp32sim spike report with exact
  numbers; decision D1 taken with evidence.

### Phase 1 — Interpreter core behind the GUI contract
*Estimate: Track A 2–4 weeks; Track B 6–10 weeks.*

- Track A: bridge esp32sim to cosim-tcp/control-tcp/parts hosting;
  GUI runs unchanged against it; RGB `LcdEvent` emitted.
- Track B: own RV32IMAFC + LX7 interpreters, memory system, boot
  chain, minimal peripheral set from §2.
- **Exit:** muse firmware boots to the panel in our GUI on the new
  core; touch works; accounting identity exact; speed ≥ closed core
  on the VM baseline (Track B may exit slower and still pass — the
  gate is correctness, speed is Phase 2+).

### Phase 2 — Block cache, TLB, idle skipping
*Estimate: 2–5 weeks (Track A: mostly P4-model hardening, since S3
already has a block cache).*

- Pre-decoded basic blocks with invalidation on flash/PSRAM writes,
  software TLB for the memory windows, `waiti`/idle fast-forward to
  next timer deadline.
- **Exit:** ≥2× Phase 1 emulated-seconds-per-wall-second on muse
  firmware, differential tests (§6) green.

### Phase 3 — Display fast path
*Estimate: 1–3 weeks.*

- Zero-copy framebuffer path: DSI/RGB scanout reads guest PSRAM
  directly, dirty-row tracking, no per-row protobuf copies where the
  GUI is in-process; cosim wire format kept for external clients.
- Assembly/SIMD where measured: RGB565→RGBA conversion and row
  differencing are the candidates (AVX2); not before profiling.
- **Exit:** display path <10% of host CPU at 60 fps guest refresh;
  frame identity vs Phase 1 output.

### Phase 4 — x86_64 JIT
*Estimate: 4–12 weeks. This is the real-time step and the widest
range; research estimate for a JIT alone was 1–3 months.*

- Hot-block detection, x86_64 codegen for RV32IMAFC first (P4 is the
  primary panel), then LX7 (windowed registers make this the hard
  one). Interpreter remains the oracle; JIT falls back per-instruction
  for FPU/PIE/`ee.*`/special registers, as esp32sim's AArch64 JIT does.
- Hand-written assembly: JIT codegen templates and the interpreter
  dispatch loop are where it can pay; everywhere else, profile first.
  Assembly that cannot show a measured gain does not land.
- **Exit:** muse firmware at ≥100% real-time sustained on fedora-dell
  (the slowest target machine), JIT-vs-interpreter differential
  corpus green, no correctness regressions.

### Phase 5 — Parallel guest cores
*Estimate: 2–6 weeks, only if Phase 4 misses real-time on Dell.*

- Guest cores on separate host threads with a defined coherence/
  interrupt model. Highest correctness risk per line in the plan;
  skipped entirely if single-thread JIT reaches real-time.
- **Exit:** real-time on Dell with SMP differential tests green, or
  the phase is formally dropped with numbers.

Total: Track A roughly **2–4 months** to real-time; Track B roughly
**4–8 months**. Uncertainty is dominated by Phase 4 and by how much
of the P4 peripheral set our firmware turns out to exercise.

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
- **Interpreter-vs-JIT differential**: every JIT phase keeps the
  interpreter as reference; same corpus, exact state comparison.
- **Corpus, widening rings**: (1) our three firmware binaries;
  (2) ESP-IDF hello_world / blink / LVGL examples for P4 and S3;
  (3) IDF peripheral examples for each modelled block; (4) boot-chain
  edge cases (corrupt image, OTA slot switch, NVS erase).
- **Timing**: guest clock vs wall at matched points; timer interrupt
  latency distribution; watchdog behaviour; frame timestamps.
- **Regression gate per phase**: corpus green + baseline table
  re-measured + accounting identity exact. No phase merges on speed
  alone.

## 7. Alternatives, honestly

| Option | Cost | Ceiling | Verdict |
|---|---|---|---|
| Accept closed core | Zero | ~49% real-time (VM), RGB pixels never flow | Fine for UI iteration, not for timing-sensitive work |
| **Track A: build on esp32sim** | Phase 0 spike, then bridge + x86_64 JIT | Real-time plausible; S3 already there on AArch64 | **Recommended**, pending spike |
| Track B: own clean-room core | 4–8 months | Full control, parts-native | Only if spike shows esp32sim can't host our parts/protocol or P4 model is too shallow |
| QEMU-based (Espressif fork) | Low to start | TCG speed, but GPL-2.0, no P4, Wi-Fi/BLE unsupported, no parts model | Rejected: licence + missing P4 |
| Ask Espressif | One email | RGB emitter maybe; core speed no | Separate track, already drafted; do it regardless, it doesn't block this |

Why Track A is the pick: the expensive parts (LX7 semantics, windowed
registers, boot chain, peripheral long tail) already exist under MIT
with a stated clean-room provenance matching ours, and the missing
piece — an x86_64 JIT — is exactly the piece we planned to write
anyway. The risk is dependency on a young project (created Aug 2026);
mitigation is that MIT lets us fork and carry it ourselves if upstream
stalls, which is still cheaper than Track B.

## 8. Risks

1. **Correctness long tail** — peripherals firmware touches in ways
   the TRM doesn't spell out. Mitigation: corpus rings, oracle diffs.
2. **P4 model depth (Track A)** — esp32sim marks P4 draft; DSI/PPA/
   Ethernet depth unknown until the spike. This is the spike's main
   question.
3. **Xtensa JIT complexity** — windowed registers + zero-overhead
   loops. Mitigation: RV32 JIT first; LX7 interpreter + block cache
   may already suffice for CrowPanel.
4. **Licence contamination** — one copied QEMU snippet GPLs the tree.
   Mitigation: §3 rules, provenance log, review gate.
5. **Maintenance** — a core is a product, not a feature. Track A
   shares that burden with upstream; Track B owns it alone.
6. **Estimate blowout in Phase 4** — JITs expand. Mitigation: phase
   gates; real-time on Dell is the exit, not a date.

## 9. Decision points for Kiel

- **D1 (after Phase 0 spike): Track A or Track B?**
  Recommendation: A, unless the spike fails on parts hosting or P4
  depth.
- **D2: Chip order — P4 first or S3 first?**
  Recommendation: P4 (muse/AGC are the primary panels; RV32 JIT is
  the easier first JIT). S3 rides the existing esp32sim model.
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
  is a maintenance tax. Kiel's call, and nothing goes upstream
  without his explicit go-ahead, per standing rule.

## 10. Exact first step if approved

Phase 0, day one: build esp32sim from source on the VM, fetch the
mask ROMs, and run `open-solar-esp32-muse-opt.bin` on its P4 model
headless for 60 s, recording boot progress, console output, and
emulated-seconds-per-wall-second. Same for the CrowPanel S3 binary.
That single result — boots or not, speed or not — decides whether
Track A is real before any larger commitment.

## Sources

- This repo: `docs/guides/FEATURES.md`, `proto/esp_cosim.proto`,
  `proto/PART_ABI.md`, `esp-part/src/lib.rs`,
  `tools/esp-emu-gui/src/{cosim,control,emu}.rs`,
  `examples/boards/{dsi-touch,crowpanel}/board.json`
- Native GUI plan §8 (`esp-emu-native-gui-plan.md`, workspace copy):
  original 60 fps analysis and 1–3 month JIT estimate
- Dec 13, 2026 live verification (VM): 3.74 fps, HUD 46–51%,
  independent probe 48.6%
- esp32sim: https://github.com/mikroverk/esp32sim (MIT; chip status,
  speed claims, provenance statement — verified Dec 13, 2026)
- Espressif QEMU: https://docs.espressif.com/projects/esp-idf/en/latest/esp32s3/api-guides/tools/qemu.html
  (supported chips; GPL-2.0 fork)
