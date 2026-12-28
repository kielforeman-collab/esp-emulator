# esp32sim patches — Phase 1a DSI + GT911, Phase 2 tick deferral, Phase 3 scanout, Phase 4 JIT, Phase 5 SMP stats, S3 Xtensa JIT, Phase 1b board channels, Phase 1c EMAC, systimer tick delivery, UART2-4, TWAI controller, MIPI CSI host, USB host async queue, P4 LCD_CAM DVP receiver, GP-SPI slave, SDIO function attach, SDIO slave controller, RV32 JIT inline fast memory

Local patch set against [esp32sim](https://github.com/mikroverk/esp32sim)
(MIT), carried here because decision D5 in `docs/core-speed-plan.md`
(contribute upstream vs carry a fork) is still undecided. Nothing in
this directory has been sent upstream; applying the patches locally is
the only supported use until that decision is made.

## Pinned base

```
git clone https://github.com/mikroverk/esp32sim ../esp32sim
git -C ../esp32sim checkout 60e94fc398c7
git -C ../esp32sim apply "$PWD"/patches/esp32sim/*.patch
```

Rebased 2026-12-25 onto upstream main `60e94fc` (204 upstream
commits since the previous pin `09d6678`, including PR #502's
Xtensa x86-64 JIT backend, #532 FP/PIE interpreter fixes, #511
run-stop-on-event, #521 classic fast-mem, #529 I2C stretch).
Patches 0008/0009/0011 are no longer a competing Xtensa backend:
they are our delta (calls/loops/misc, FPU, PIE/MAC16, W^X,
null-TLB, panic guard) reworked onto upstream's merged backend
(`host.rs` + `emu-core` encoder, HOT=32 retained). See
`docs/upstream-rebase-20261225.md`. Pristine `60e94fc` + patches
0001–0026 applies clean and is byte-identical to the tested tree
(0025 added 2026-12-25, 0026 added 2026-12-26; see their bullets).

The bridge (`tools/esp-emu-bridge`) builds against that checkout via
path dependencies, so the patch state is always visible as a diff in
the esp32sim tree, never silently fetched. Bump the pinned revision
deliberately, re-apply, and re-run the firmware checks below.

## Patches

- `0001-esp32p4-mipi-dsi-dw-gdma.patch` (7 files, +559/−2; amended Dec 15 audit medium 16: ESP-IDF v5.5.5 header+version citations for the DSI/DW-GDMA bases, bridge window and interrupt sources): ESP32-P4
  MIPI-DSI host + bridge register model (`esp32p4/src/dsi.rs`, new),
  DW-GDMA linked-list transfers into the bridge pixel window with
  frame assembly from guest PSRAM (`esp32p4/src/bus.rs` pump),
  interrupt sources 24/86/88 and `device_set!` entries
  (`esp32p4/src/periph.rs`), and the board hooks the bridge consumes
  (`BoardModel::dsi_frame` with an RGB565-conversion default,
  `SocBus::dsi_commands`).
- `0002-gt911-p4-i2c0.patch` (5 files, +135/−29; amended Dec 15 audit medium 16: GT911 datasheet citation header, ESP-IDF v5.5.5 citations for the P4 I2C0 base/interrupt): GT911 model moved
  from `esp32s3::i2c` into shared `esp-soc/src/devices/gt911.rs`
  (config write/readback + checksum added, 4 unit tests; S3 path
  re-exported), and an ESP32-P4 I2C0 controller (0x500C4000, IRQ
  source 44) mirroring I2C1 — board bus 1 attaches to I2C0, bus 0
  stays I2C1. Muse/AGC firmware probes GT911 on I2C0 (SDA GPIO7 /
  SCL GPIO8, 0x5D with 0x14 fallback).

- `0003-esp32p4-tick-deferral.patch` (2 files): Phase 2 core-speed
  work (`docs/core-speed-plan.md`). The P4 bus batched no device
  time: every 64-cycle scheduling round ran the full peripheral
  tick plus interrupt re-derivation, and sleeping cores could skip
  only 64 cycles (`IDLE_CHUNK`). Phase profiling (VM, muse/AGC
  headless) put `after_round` at ~340 ns/round — 43% of wall time
  on muse, 73% on AGC, whose cores mostly sleep. The patch mirrors
  the S3 bus: device time accumulates until the earliest device
  deadline (timers, DSI vsync, DW-GDMA completion, queued UART
  input, timed SD, board deadline; 256-cycle cap while a
  deadline-less device is active, 32768 otherwise), a register
  access flushes it first so registers show exact time, `tick`
  reports interrupt movement only when lines may have moved, and
  `idle_skip_limit` lets sleeping cores skip to that deadline
  (`IDLE_CHUNK` 64 → 512). No guest-visible semantics change:
  interrupts land at their deadline, register reads are exact.

- `0004-dsi-scanout-owned.patch` (3 files, +74/−15): Phase 3
  display fast path (`docs/core-speed-phase3-report.md`). Owned
  scanout: the DW-GDMA buffer becomes the frame allocation
  (`split_off` chunking, surplus kept for the next frame),
  `BoardModel::dsi_frame_owned` moves it to the board with no
  copy; default forwards to `dsi_frame`. One new unit test.

- `0005-rv32-x86_64-jit.patch` (2 files, +948/−78; amended Dec 15 audit: region entry gated on current bus page-version length, WASM helpers built per call for the current bus type, bus-switch regression tests; mediums 12/13/14/19: code pages flip W^X with mprotect, never RWX, `cpop` native only with host popcnt else the interpreter helper, helper panics caught and re-raised in Rust frames instead of aborting across generated code, 4 new unit tests): Phase 4 x86_64
  JIT (`docs/core-speed-phase4-report.md`). An x86-64 Linux backend
  for the `riscv-rv32` region JIT, mirroring the AArch64 module's
  structure and semantics (same front end, helpers and counters;
  direct byte emitter, no new dependencies), plus native `mulhsu`/
  `cpop`/`orc.b` and a native no-write CSR read path for the
  field/counter CSRs `Cpu::read_csr` answers unconditionally —
  `ets_delay_us` polls PCCR_U, which was 296M of 315M `h_exec`
  calls in 20 muse guest-seconds. Dell muse 0.597× → 1.525×
  (20 guest-s), exit ≥100% met; inline load/store fast path not
  triggered (helper share under the plan's 30% gate).

- `0006-smp-stats.patch` (6 files, +46/−2): Phase 5 parallel-core
  measurement (`docs/core-speed-phase5-report.md`). Opt-in
  `--smp-stats` / `ESP32SIM_SMP_STATS=1`: per-core retired
  instructions (`Core::retired_count`, excluding idle-skip accounting),
  scheduling rounds by busy-core count (`Machine::smp_rounds`), and P4
  bus plain-vs-peripheral access counters per core. Muse core 1
  retires 0.7% of instructions with both cores busy in 0.7% of rounds
  — parallel ceiling ≈1.007×, so Phase 5 is formally dropped with
  numbers per the plan's exit; the split-bus + quantum-barrier design
  is recorded in the report with its reopen trigger. Drop candidate
  before upstream (Dec 15 audit medium 19): measurement-only, the
  conclusion belongs in the experiment record, not in a patch series
  an upstream reviewer must carry.

- `0007-neon-audit-fixes.patch` (4 files, +323/−74): Neon audit
  H3/H6/M2/M3 (`docs/core-speed-audit-report.md`). Diffed against
  pristine + 0001–0006 and verified applying there byte-for-byte
  (restacked after 0006 landed; the only overlap was the `SocBus`
  constructor line in `esp32p4/src/bus.rs`). Single-source
  VSYNC (tick cadence), accum clear on DPI disable/geometry change, bounded payload FIFO,
  GT911 touch snapshot per status read, DW-GDMA LLI chaining with
  cycle/size guards, no-zero-fill scanout append + 2-buffer pool
  (`dsi_frame_owned` returns `Option<Vec<u8>>` for recycle), and
  tick-budget flush + quiet idle cap 32768 → 4194304 cycles.

- `0008-xtensa-jit-delta-calls-loops-safety.patch` (5 files,
  +951/−44): our Xtensa JIT delta part 1, reworked onto upstream's
  merged PR #502 x86-64 backend (2026-12-25 rebase; replaces the
  old competing-backend 0008). Native additions upstream lacks:
  Call0/4/8/12 + Callx, Entry, Rotw, Movsp, Loop/Loopnez/Loopgtz,
  Jx, Ret/RetN, L32e/S32e/S32nb, Clamps, Nsa, field-backed Rsr
  (62 SR numbers), boolean ops, Ritlb/Rdtlb/Pitlb/Pdtlb. Safety in
  shared `host.rs` (AArch64 gets panic guard/null-TLB too): W^X
  code cache (mprotect flips, never RWX), all-EMPTY TLB on
  bus-switch instead of null, `catch_unwind` helper panic guard.
  Encoder extended in `emu-core/src/jit_x64.rs` (+29 lines).
  `XTENSA_JIT=0` honoured again (GUI toggle; upstream only
  reads `XTENSA_JIT_HOT`).
  New `xtensa-lx7/tests/jit_diff.rs` differential.

- `0009-xtensa-fpu-jit.patch` (2 files, +436/−1): FPU all 50 ops
  native on the upstream backend, matching post-#532 interpreter
  semantics exactly: MADDN.S computes (FMA), RECIP0/RSQRT0 emit
  `fp_seed`, LSIP/SSIP/LSXP/SSXP post-increment (aliasing-safe).
  SSE/FMA, `roundss` SSE4.1-gated with helper fallback, CP0-off
  and TLB misses restart in the interpreter.

- `0010-board-channels-i2s-camera-p4-uart-spi.patch` (8 files, +281/−5; amended Dec 15 audit medium 16: full ESP-IDF v5.5.5 header+version at each UART/GPSPI2/I2S1 signal citation, no "as above"): the
  board-channel hooks Phase 1b slice 3 routes WASM parts through.
  `esp-soc`: `I2sPortState` (per-port running/format/pads decoded from
  the GPIO matrix) plus `SocBus::i2s_ports`/`i2s_capture`/
  `i2s_tx_take`/`camera_capturing` defaults. `esp-periph` I2S: opt-in
  raw TX capture (whole DMA frames, 256 KiB ring, off by default so
  the audio path is untouched) and TX/RX format readout. ESP32-S3:
  I2S0/I2S1 state (SD signals 25/30, IDF v5.5.5 gpio_sig_map.h),
  capture in the DMA pump, `camera_capturing` from LCD_CAM. ESP32-P4:
  UART pad routing (signals 10+3·port, native U0 pads GPIO37/38,
  baud from the divider at the 20 MHz default source clock) with TX
  callback + RX delivery, GPSPI2 pin decode (CK/Q/D/CS signals
  53/54/55/62–67, software CS from GPIO output state) feeding
  `spi_transfer_pins`, and I2S1 state (SD signal 34) + raw TX capture
  from the DMA stream. Not modelled: P4 I2S0, P4 I2S1 receiver pump,
  P4 camera receiver, P4 ADC — the bridge gates those claims at board
  load with the reason logged. Diffed against pristine + 0001–0009
  and verified applying there byte-for-byte (2026-12-14); esp-periph
  149/149 and esp32p4 50/50 lib tests on that stack.

- `0011-xtensa-pie-mac16-jit.patch` (2 files, +1242/−1): PIE
  202/220 table encodings native (18 Unimpl stay interpreter;
  #532 added `mv.qr`, covered) and MAC16 op2 0–9 native incl.
  LDINC/LDDEC and mula+load memory forms. SSSE3+SSE4.1 gated,
  else helper. Differential: PIE 4180 cases (1005 verified
  native), MAC16 1352 cases (484 verified native).

- `0012-esp32p4-emac.patch` (5 files, +588/-2): Phase 1c Ethernet
  (`docs/core-speed-phase1c-report.md`). ESP32-P4 EMAC model
  (`esp32p4/src/emac.rs`, new; 0x50098000 + DMA alias at +0x1000,
  interrupt source 92): GMAC register readback, MDIO to a stub
  LAN87xx-shaped PHY (addr 1, link up 100M full-duplex, autoneg
  complete; other addresses float 0xFFFF), DMA status W1C with
  NIS/AIS summaries, TX/RX descriptor rings (chained/ring,
  multi-descriptor frames, RDES0 length incl. FCS) pumped by the
  bus into esp32sim's existing virtual network (DHCP/ARP/ICMP/DNS
  10.0.2.0/24 + optional NAT). `SocBus::attach_ethernet`; the
  network survives a guest reset. Stubbed: RMII signalling/MDC
  clock/autoneg timing (no cable), PTP timestamps (readback only),
  flow control, VLAN, checksum-offload status, hash filtering.
  Diffed against pristine + 0001-0011 (fetched from main; the local
  0007 copy was stale) and verified applying there byte-for-byte
  (2026-12-14); esp32p4 56/56 lib tests on that stack.

- `0013-esp32p4-tick-irq-dirty.patch` (2 files, +30/-3): device
  tick interrupt delivery (`docs/core-speed-systimer-tick-report.md`).
  `Peripherals::tick` dropped `Dispatch::tick`'s source-changed flag
  and `SocBus::devices` never marked the interrupt lines dirty, so a
  systimer period elapsing while both cores slept in
  `wait_for_intr` was never presented: the FreeRTOS tick fired once
  (while the guest was still writing registers) and `vTaskDelay`
  slept forever in fresh IDF builds. The flag now propagates, as
  the S3 and C6 buses already did. Regression test programs the
  tick as IDF does (target 0 periodic on unit 1, 16000 counts) and
  asserts every period marks the lines dirty with no register
  writes; esp32p4 57/57 lib tests, clippy `-D warnings` clean.
  Live: IDF `ethernet/basic` (esp_eth + LAN87xx) now completes PHY
  reset, link up, DHCP lease 10.0.2.15 (2026-12-14).

- `0014-esp32p4-uart2-4.patch` (2 files, +26/-7): mount HP UART2-4
  (`docs/core-speed-agc-uart-stall-report.md`). Only UART0/1 were
  modelled, so UART2 (0x500CC000) fell through to generic register
  RAM: `uart_hal_init` sets REG_UPDATE (0x98 bit 0) and spins until
  hardware clears it, and the stored bit never cleared — the fresh
  AGC build hung in its second Modbus UART init, before Ethernet
  bring-up. UART2/3/4 now use the shared model at
  0x500CC000/0x500CD000/0x500CE000 with interrupt sources 33/34/35
  (IDF v5.5.5 reg_base.h / interrupts.h), FIFO/INT_ENA handling and
  board routes cover all five ports. Regression test asserts
  REG_UPDATE self-clears on UART2-4; esp32p4 58/58 lib tests.
  Live: fresh AGC passes both Modbus UART inits, reaches Ethernet
  bring-up (fails on its placeholder RMII pins, firmware-side),
  modbus scan completes, DSI streaming at 4.8x through the bridge
  (2026-12-14).

- `0015-twai-controller.patch` (8 files, +924/−3): classic-CAN
  TWAI controller model (`esp-periph/src/twai.rs`, new;
  SJA1000-style PeliCAN register file — MOD/CMR/SR/IR/IER/
  BTR0/BTR1/ALC/ECC/EWL/RXERR/TXERR/RMC/RBSA/CDR, ACR/AMR
  acceptance filter single + dual, TX/RX buffer window;
  offsets/bits from IDF v5.5.5 twai_reg.h/twai_ll.h),
  board hooks in esp-soc (`TwaiPortState`,
  `SocBus::twai_ports/twai_tx_take/twai_receive/
  twai_receive_error/twai_set_bus_ack`, defaulted), mounts
  S3 0x6002B000 IRQ 37 signal 116 (APB 80 MHz source) and
  P4 TWAI0/1/2 0x500D7000/8000/9000 IRQ 40/41/42 signals
  80/83/86 (XTAL 40 MHz). Wire-time TX completion, ACK-error
  retry/TEC/bus-off/128x11-bit recovery, 64-frame RX FIFO
  behind the acceptance filter, listen-only counter freeze,
  self-test/abort. Not modelled, labelled in the header:
  arbitration between simultaneous transmitters, bit
  stuffing/CRC/form error generation, sample points,
  SR.RS, CAN FD; P4 standby/timestamp/idle registers are
  register RAM. Zero idle cost (no clock domain/deadline
  while idle). Tests: esp-periph 156/156 (7 new), esp32p4
  59/59, esp32s3 173/173 (1 new bus-level test each);
  clippy `-D warnings` clean on the four crates. Live
  2026-12-14: P4 `test_apps/twai_obd2` firmware (IDF
  v5.5.5, stock esp_driver_twai, 500 kbit/s) against the
  real obd2.wasm part through the bridge — 3 reads
  `from=7e8 rpm=850`, `tec=0 rec=0`, done, then control
  `set:rpm=3000` and `RPM: 3000` (4 TX / 4 RX frames);
  S3 proof is the bus-level test (no Xtensa toolchain on
  the VM). Verified applying byte-for-byte onto the
  pre-change tree; pristine + 0001–0015 not re-verified
  from a fresh clone (a new clone tripped the
  execution-risk check and was abandoned untouched), same
  caveat as 0011/0013/0014.

- `0016-esp32p4-mipi-csi-host.patch` (7 files, +336/−4; amended Dec 15 audit medium 16: ESP-IDF v5.5.5 version in the csi.rs header, bridge-window and CSI interrupt citations): P4
  MIPI-CSI host + bridge model (`esp32p4/src/csi.rs`, new;
  host 0x5009F000, bridge +0x800, IRQ sources CSI_BRIDGE 85 /
  CSI_HOST 87; offsets/bits from IDF v5.5.5
  mipi_csi_{host,bridge}_struct.h and the mipi_csi_*_ll.h
  headers). PHY power/reset state with stop-state readback,
  active lanes (n_lanes = lanes−1), bridge enable/geometry/
  byte-endian, bridge int raw/clr/ena (dma_cfg_has_updated
  raised per delivered frame; host fatal groups never raise).
  Board hooks in esp-soc (`BoardModel::csi_frame`,
  `SocBus::csi_capturing`, defaulted); the DW-GDMA pump
  completes a shadow-register transfer sourced at the bridge
  window (0x50104000) only with a sensor frame in hand
  (1 ms retry cadence while none), writing it verbatim
  (16-bit byte-swap when programmed) to the guest buffer.
  Not modelled, labelled in the header: D-PHY signalling/
  ULPS/deskew, CSI-2 packet framing (ECC/CRC neither
  generated nor checked), virtual channels, scrambling, ISP
  colour management, line flow control (frames move whole).
  Tests: esp32p4 63/63 (4 new: HAL bring-up capturing on two
  lanes, bridge interrupt, byte-swap/lanes, bus-level shadow
  transfer waits for and lands a frame); clippy `-D warnings`
  clean esp32p4 + esp-soc. Live 2026-12-14: P4
  `test_apps/camera_part` firmware (IDF v5.5.5, stock
  esp_driver_cam CSI, 320x240 RAW8 two lanes; CSI-only
  variant — DVP phases dropped, one DVP config field removed
  for IDF v5.5.5) against the real ov5647.wasm part through
  the bridge on examples/boards/camera-p4: `OV5647:
  id=5647`, 3 frames `size=76800 bars ok`, `CAMERA_PART
  PASSED` (DVP claim on that board still gated on P4).
  Verified applying byte-for-byte onto the pre-change tree;
  pristine + 0001–0016 not re-verified from a fresh clone
  (execution-risk approval needed), same caveat as
  0011/0013/0014/0015.

- `0017-usb-host-async-queue.patch` (4 files, +849/−45; amended Dec 15 audit mediums 16/17: USB 2.0 specification sections cited in the queue header, fork vocabulary — part/proto/bridge — renamed to consumer/caller in patch code and comments; the public queue API is unchanged): the
  async transfer queue a part drives as the USB host
  (proto UsbHostClaim; the chip is the device). The cable
  (`esp-periph/src/usb_otg/link.rs`) now carries one tagged
  transfer per endpoint at once (`submit_tagged`, completions
  queued with tag + bytes-sent, `cancel_tag`, partial data on
  Cancelled/Disconnected), wire-serialized, frame-budgeted as
  before; the synchronous script host keeps its one-at-a-time
  `submit`. New `esp-soc/src/usb_host/queue.rs`: port state
  machine (VBUS, 100 ms debounce, bus reset, attach/detach
  events), per-endpoint FIFO with different endpoints side by
  side, 64 waiting, timeouts from submission, every transfer
  answered exactly once (Ok/Stall/Timeout/NoDevice/Overflow/
  Refused), endpoint packet sizes snooped from the descriptors
  the part reads, data-toggle resets on its
  SET_CONFIGURATION/CLEAR_FEATURE(ENDPOINT_HALT). Only port 0
  exists in the model (S3 full-speed, P4 high-speed DWC2; the
  P4 full-speed controller is unmodelled). Not modelled:
  suspend/resume/remote-wakeup from the part, isochronous
  timing (served like bulk), hubs. Tests: esp-periph 156/156,
  esp32p4 63/63, esp32s3 173/173, queue 2 new (fake full-speed
  device: enumeration + bulk both ways; timeout + detach
  answering every transfer); clippy `-D warnings` clean
  esp-periph + esp-soc. Live 2026-12-14: IDF v5.5.5
  `tusb_serial_device` (TinyUSB CDC-ACM echo) on P4 through
  the bridge with the new usb_host.wasm part on
  examples/boards/usb-host: attached High, enumerated
  303a:4001 config 1 (intr 0x81/8, bulk 0x02/0x82 512),
  bulk ping 28 B echoed, part stage Done. Verified applying
  byte-for-byte onto the pre-change tree; pristine +
  0001–0017 not re-verified from a fresh clone
  (execution-risk approval needed), same caveat as
  0011/0013/0014/0015/0016.

- `0018-esp32p4-adc-i2s0-rx.patch` (9 files, +416/−56; context refreshed Dec 15 for the medium-16 citation wording in 0010, no behaviour change; amended Dec 15 audit: P4 ADC coefficient Apache-2.0 attribution in README, LICENSE-ADC and sar_adc.rs): P4
  ADC + I2S receive. New `esp32p4/src/adc.rs` models LP_ADC
  (0x50127000), the RTC SAR controller stock `adc_oneshot`
  drives: meas/atten/reader registers for both units, ADC1
  ch0–7 = GPIO16–23, ADC2 ch0–5 = GPIO49–54 (pad bitmap and
  attenuation field shifted by 2), conversion on START with
  DONE + LP_ADC IRQ (source 9), data-invert bits, undriven
  pads read 0. Calibration is IDF v5.5.5 curve-fitting
  version-1 coefficients with the default zero-eFuse point
  (digi 2300/2300/2350/2350 at 600/800/1200/2300 mV), so a
  driven 1650 mV reads back 1650 mV through the firmware's
  own calibration. The HP digital ADC (continuous/DMA,
  0x500DE000) stays register RAM, unmodelled. I2S0 joins
  I2S1 (both ports TX+RX): HP_SYS_CLKRST PERI_CLK_CTRL11–17
  decoded for both directions of both ports, RX samples
  scatter through the AHB-GDMA IN chain with EOF interrupts,
  and the v2 receiver no longer refuses the default PCM
  config while PCM_BYPASS is set (IDF leaves it that way).
  I2S2 is unmodelled. Tests: esp-periph 158/158, esp32p4
  66/66, esp32s3 173/173; clippy `-D warnings` clean
  esp-periph + esp32p4. Live 2026-12-14: IDF v5.5.5
  `adc_oneshot` on P4 with potentiometer.wasm (wiper
  GPIO20): raw=1685 mv=1650, knob `more` -> raw=2023
  mv=1980 exact; `i2s_echo` (I2S0, 16 kHz 32-bit stereo)
  with inmp441/max98357a parts: tone=440 Hz peak=-12 dBFS
  silent=0 ms. Verified applying byte-for-byte onto the
  pre-change tree; pristine + 0001–0018 not re-verified
  from a fresh clone (execution-risk approval needed), same
  caveat as 0011/0013/0014/0015/0016/0017.

- `0019-esp32p4-lcd-cam-dvp.patch` (5 files, +384/−2; amended Dec 15 audit medium 16: ESP-IDF v5.5.5 version in the lcd_cam.rs header, base/clock/interrupt citations): P4
  LCD_CAM DVP camera receiver. New `esp32p4/src/lcd_cam.rs`
  models the camera side of LCD_CAM (0x500DC000, IRQ source
  36): CAM_CTRL/CAM_CTRL1 with self-clearing CAM_UPDATE,
  CAM_RESET and CAM_AFIFO_RESET, LC_DMA interrupt
  raw/enable/status/clear, and frame delivery mirroring the
  S3's `dma_cam_step` — sensor VSYNC precedes capture,
  CAM_VSYNC_INT at each frame boundary, the frame scatters
  through the AXI-GDMA IN chain bound to trigger 0
  (SOC_GDMA_TRIG_PERIPH_CAM0 on SOC_GDMA_BUS_AXI), GDMA EOF
  at the next VSYNC when CAM_VS_EOF_EN is set (cam_hal.c
  always sets it) or after CAM_REC_DATA_BYTELEN + 1 bytes,
  CAM_BIT_ORDER byte reversal. Capture gates on the module
  clock (HP_SYS_CLKRST PERI_CLK_CTRL119 REG_CAM_CLK_EN).
  `SocBus::camera_capturing`/`camera_frames` now answer on
  P4, so the bridge routes the dvp claim there — the last
  P4-specific gate. Not modelled: the LCD side (register
  RAM), RGB/YUV converter, 16-bit data width and VH/DE
  mode (frames dropped and counted, as on S3), pin
  signalling/inversion, VSYNC filter, line interrupts,
  XCLK generation. Tests: esp32p4 71/71 (5 new); clippy
  `-D warnings` clean esp32p4. Verified applying
  byte-for-byte onto the pre-change tree; pristine +
  0001–0019 not re-verified from a fresh clone
  (execution-risk approval needed), same caveat as
  0011/0013/0014/0015/0016/0017/0018.

- `0020-spi-slave.patch` (9 files, +282/−4): GP-SPI
  full-duplex slave mode in the shared model
  (`esp-periph/src/gpspi.rs`): SPI_SLAVE.SLAVE_MODE (0xe0 bit
  26) with USER.DOUTDIN, CMD.USR arms one transaction, an
  external master clocks it in pieces (hold-CS continues),
  MISO from W0..W15 or the gathered DMA TX chain, MOSI lands
  in W0..W15 or scatters through DMA RX, SLV_DATA_BITLEN
  (0xe4) and TRANS_DONE at CS rise, soft-reset disarms,
  32,767-byte cap. `SocBus::spi_slave_ports/clock/finish`
  expose it: S3 SPI2/SPI3 (CS input signals 110/71, GDMA
  triggers 0/1), P4 GPSPI2 (CS signal 62, AXI-GDMA trigger
  1). The bridge routes the spi-master claim on both chips
  (part is master, chip is slave). Not modelled:
  half-duplex slave (spi_slave_hd selects nothing), SPI
  mode/bit-order checking, quad/octal slave, segment
  transactions. Tests: esp-periph 162/162 (4 new),
  esp32p4 71/71, esp32s3 173/173; clippy `-D warnings`
  clean esp-periph/esp-soc/esp32p4/esp32s3. Verified
  applying byte-for-byte onto the pre-change tree;
  pristine + 0001–0020 not re-verified from a fresh clone
  (execution-risk approval needed), same caveat as
  0011/0013/0014/0015/0016/0017/0018/0019.

- `0021-sdio-function-attach.patch` (3 files, +71/−0; amended Dec 15 audit mediums 16/19: ESP-Hosted pin source cited as board wiring, board SDIO attach + DAT1 test):
  `BoardModel::sdio_devices` hands the board's SDIO functions
  to the SD/MMC host at attach time, fresh after every reset
  as `i2c_devices` are. The P4 wires them at the ESP-Hosted
  slot-1 pins (CLK 18, CMD 19, D0-D3 14-17, replacing any
  card there); the S3 routes them to the slot whose clock the
  firmware puts on a pad, as its card socket does. DAT1 is
  sampled with the device tick on both chips, not only after
  a command, so a function asserting between commands raises
  the slot's RINTSTS SDIO bit (and the P4 D1 pad level). The
  bridge routes the sdio claim on both chips: it answers
  identification and function 0 (CCCR/FBR/CIS) itself and
  forwards CMD52/CMD53 to function 1 to the part. Tests:
  esp32p4 71/71, esp32s3 173/173, esp-soc 625 pass (7 NAT
  sandbox failures, known); clippy `-D warnings` clean
  esp-soc/esp32p4/esp32s3. Verified applying byte-for-byte
  onto the pre-change tree; pristine + 0001–0021 not
  re-verified from a fresh clone (execution-risk approval
  needed), same caveat as 0011/0013-0020.

- `0022-sdio-slave-controller.patch` (10 files, +968/−711):
  the SDIO slave (HINF/SLC/SLCHOST) model moves from
  `esp32c6/src/sdio.rs` to shared `esp-periph/src/sdio_slave.rs`
  (the C6 keeps its bus glue and re-exports it) and mounts on
  the ESP32-S3 at HINF 0x6000B000 / SLCHOST 0x60015000 / SLC
  0x60018000 (IDF v5.5.5 reg_base.h:19,26,29) with SLC0 on
  interrupt source 11 (interrupts.h:30). `esp-soc` gains
  `SdioHostTransfer` and the `SocBus::sdio_slave_transfer` /
  `sdio_slave_interrupt` hooks (default: no controller — the
  ESP32-P4 has no SDIO slave, SDMMC host only); the S3 runs
  identification (CMD5/CMD3/CMD7) when the card is not
  selected, then CMD52, or CMD53 chunked to what a command
  carries (512 B byte-mode, 511 blocks), FIFO chunks addressed
  at `FIFO_END - remaining`. IDF's `sdio_slave` driver does
  not support the S3 (no `SOC_SDIO_SLAVE_SUPPORTED`, no
  `sdio_slave_ll.h`), so the register layout is the shared
  model's, labelled in the code. Tests: esp-periph 173/173,
  esp32c6 68/68, esp32s3 174/174 (new bus test drives the
  slave from both ends: firmware register sequence, CMD52
  CCCR/CONF_W, CMD53 FIFO packet in, DAT1, echo out, INT_CLR),
  esp32p4 71/71, esp-soc 625 pass (7 NAT sandbox failures,
  known); clippy `-D warnings` clean
  esp-periph/esp-soc/esp32c6/esp32s3/esp32p4. Verified
  applying byte-for-byte onto the pre-change tree (10 files
  cmp-identical, 1 deletion); pristine + 0001–0022 not
  re-verified from a fresh clone (execution-risk approval
  needed), same caveat as 0011/0013-0021.

- `0023-bus-fast-mem-safety-contract.patch` (1 file, +158/-5):
  documents the safety contract of the safe `Bus` trait's raw
  fast-memory pointers (`fast_mem`/`fast_cache`/`page_versions`)
  in `emu-core/src/bus.rs` — validity window and bus-switch
  obligations, aliasing, wrapping version semantics, wrapper
  forward-or-refuse, TlbEntry/FastMem/FastCache extents — and
  adds debug asserts at the `TlbEntry::with_span` choke point
  (inverted live entry, flags, alignment, null base, version
  index wrap) plus saturating span arithmetic. No API change;
  sound-by-construction redesign deferred to upstream
  discussion. Applies to pristine alone (no earlier patch
  touches the file), so it is order-independent. Tests:
  emu-core 5/5 (3 new), xtensa-lx7 jit_diff/jit_memory 4/4+4/4,
  esp32s3 cache 15/15, clippy/doc `-D warnings` clean.

## What is modelled, what is not

Modelled (register semantics from ESP-IDF headers, cited in the code):
PHY status lock/lane-stop bits once powered (the Phase 0 stall point,
DSI+0xb0), generic command interface as a sink (packets recorded,
reads answered with zeros), DPI geometry/format capture, bridge
vsync/underrun interrupt bits, DW-GDMA channel enable/LLP/interrupt
registers and paced block completion (BLOCK_TFR_DONE | DMA_TFR_DONE,
channel self-disable, as the IDF DPI driver's ISR expects).

GT911: product ID, config block, status/point registers modelled;
status always reads buffer-ready (polling drivers need no INT line),
short taps latch until read. Not modelled: INT line, gesture/
proximity modes, panel replies beyond the register file. I2C0's
HP_SYS_CLKRST clock fields are not decoded; bus timing uses the
shared model's default clock.

Not modelled, logged or error-completed rather than faked: D-PHY lane
signalling/ULPS/escape, panel command semantics and replies,
tearing/vsync phase (frame period derives from programmed totals at
an assumed 80 MHz pixel clock — pacing only), DW-GDMA destinations
other than the bridge window (destination decode error event).

## Verification (2026-12-13, VM)

- esp32sim: `cargo test -p esp32p4 --lib` 45/45 (4 new DSI/DW-GDMA
  unit tests); clippy `-D warnings` clean for esp32p4 + esp-soc.
  esp-soc lib tests: 618 passed, 7 NAT tests fail in this sandbox
  with `PermissionDenied` on socket creation (environmental,
  unrelated to this patch).
- Headless muse (1280×800 RGB565): past DSI init, 292 DW-GDMA
  completions in 5.0 guest-seconds (~58 guest fps scanout), ratio
  0.079× on the throttled VM. AGC: 294 frames / 5.0 guest-seconds,
  0.116×. See the PR body for the live GUI run.
- GT911 (2026-12-13, VM): esp-soc gt911 unit tests 4/4; esp32p4
  45/45, esp32s3 172/172, clippy `-D warnings` clean
  (esp-soc/esp32p4/esp32s3). AGC firmware logs `touch: GT911 on
  I2C addr 0x5d`; live GUI tap navigated to the INVERTER screen,
  identity 25+0=25, input 101/101. Muse firmware build has touch
  disabled; GUI identity 94+0=94, input 87/87.

- `0024-board-socbus-hook-contract.patch` (2 files, +94/-4):
  documents the fork-added BoardModel/SocBus hook contract
  (audit medium 18: defaulting, appended vtable order,
  opt-in caching, state-hook cadence, drain bounds, inject
  semantics, tuple field order, `dsi_frame_owned` buffer
  recycling) and validates guest geometry in the default
  `dsi_frame` conversion before it sizes an allocation
  (audit medium 20). No signature change; renaming the
  remaining tuple returns is deferred to the upstream
  issue-first API discussion. Test: esp-soc
  `dsi_frame_default_refuses_implausible_geometry`; verified
  applying byte-for-byte onto the 0001–0023 stack tree.

- `0025-rv32-jit-inline-fast-mem.patch` (5 files, +461/−16):
  RV32 JIT inline TLB-probe loads/stores
  (`docs/core-speed-jit-fastmem-report.md`). Profiling muse on the HP
  (eu-stack sampling + exact helper counters) put loads/stores at
  386M of 408M JIT helper calls, 377M of them plain L2MEM/PSRAM.
  The x86-64 backend now probes the bus fast-memory TLB inline
  (the Xtensa `TlbEntry` contract): a hit is the plain access itself
  with version bump and other-hart reservation break
  (`Bus::fast_store_watch`); a miss takes the existing helper, which
  traps exactly and publishes the mapping (`Bus::note_plain_access`).
  The P4 bus publishes fixed regions whole, one 64 KiB PSRAM/flash
  MMU page clipped to backing, and the uncached alias; MMU writes,
  resize and `invalidate_code` clear the table; SMP-stats mode and
  buses without fast memory probe an all-empty table and keep the
  helper path. HP bridge headless: muse unpaced 1.431× → 1.566×
  cumulative 30 s (steady 1.486× → 1.634×), paced holds 1.000×,
  AGC unpaced 12.886× → 16.911× at 20 s. New differential
  `riscv-rv32/tests/jit_fast_mem.rs`; esp32p4 74/74, riscv-rv32 all,
  bridge 59/3 ignored. Clippy and AArch64/wasm not verified (HP
  toolchain / unchanged helper path).

## Verification (2026-12-15, audit mediums 12/13/14/16/17/19)

- Fresh clone of pristine `09d6678` + amended 0001–0024 applies
  cleanly and is byte-identical to the tested tree (`diff -qr`,
  excluding `.git`/`target`). This supersedes the per-patch
  "not re-verified from a fresh clone" caveats above for the
  series as a whole.
- Tests on that stack: riscv-rv32 lib 24/24, xtensa-lx7 lib
  30/30, jit_diff 8/8, jit_divide 4/4, jit_memory 4/4,
  jit_retw 4/4, esp32p4 lib 72/72, esp-soc usb_host 21/21,
  esp-periph usb 21/21. Clippy `-D warnings` clean for
  riscv-rv32/xtensa-lx7/esp32p4/esp-soc/esp-periph
  (`--all-targets`) and for the wasm target
  (`esp32sim-wasm --features jit-tests`, release).
- Residuals, stated plainly: the upstream AArch64 backends still
  map code RWX on Linux (macOS gets W^X from the JIT
  entitlement) — aligning them is an upstream follow-up, noted
  in both x86-64 backends; the Xtensa AArch64 helpers do not
  have the panic guard yet (the RV32 helpers are shared, so
  that guard covers its AArch64 backend in code, unexecuted
  here); `panic = "abort"` builds are unchanged by design.

## Verification (2026-12-25, upstream rebase)

- Pristine `60e94fc` + 0001–0024 applies clean, byte-identical
  to the tested tree. Conflicts during rebase: 8 trivial unions
  (devices/mod.rs, P4 bus tick, esp-soc lib.rs re-exports x4,
  board.rs x2, S3 bus) plus the Xtensa backend replacement.
- Bridge: one break fixed (`RunUntil::Requested`, upstream #511);
  bridge tests 59 passed/3 ignored, parts-host 18/18 against the
  rebased stack. Xtensa jit_diff 12/12. Three upstream
  `jit_differential` tests fail pre-existing on the new base
  (overflow in the test itself, verified without our delta).
- Residuals: macOS x86-64 W^X compile-only, not runtime-verified;
  feature-absent (SSSE3/SSE4.1/FMA) paths gated, not run on such
  hardware; AArch64/macOS targets not compiled here.

## Verification (2026-12-25, RV32 JIT inline fast memory)

- Pristine `60e94fc` + 0001–0026 applies clean on the HP; the five
  files 0025 touches are byte-identical to the tested tree.
- Tests: riscv-rv32 all suites (incl. blocks_differential and the new
  jit_fast_mem differential), esp32p4 lib 74/74, emu-core 4/4,
  esp32c6 lib 74/74, bridge 59 passed/3 ignored.
- Residuals: clippy not installed on the HP toolchain; AArch64/wasm
  RV32 backends keep the helper path and were not compiled here;
  GUI-mode ratio is display-pipeline-bound (see the report).
- `0026-rv32-block-cache-assoc.patch` (4 files, +66/-25): RV32 block
  cache becomes 64k sets x 4 ways, multiplicative hash of halfword pc,
  round-robin eviction; arena cap decoupled (2M insns); JIT HOT
  32 -> 256. Profile (HP, muse 30 guest s): distinct blocks 91,062 in
  the old 64k direct-mapped table (128 KiB aliasing period) built
  952,449 blocks, 901,578 (95%) collisions, 0 version misses. After:
  91,982 built, ~1.5k collisions, compiled regions 60,810 -> 12,272
  (HOT), muse wall 19.96/20.00 s -> 19.66/19.62 s; AGC builds
  24,797 -> 19,981, wall 1.70/1.71 s -> 1.78/1.79 s (HOT cost,
  AGC headroom is large). See
  `docs/core-speed-block-cache-report.md`.
- `0027-rv32-jit-csr-fpu.patch` (2 files, +717/-8): RV32 x86-64 JIT
  native CSR writes (mie/mtvec/mscratch/mepc/mtval, mintthresh guarded
  on clic_std, fflags/frm/fcsr guarded on F + FS) and the F remainder
  (flw/fsw via the inline TLB probe, sgnj/moves/min/max/compares as
  integer logic, add/sub/mul/div/sqrt and conversions via SSE in RNE
  with exactness guards into h_exec; FTZ on so subnormal results
  flush and take the helper instead of a denormal assist). Profile
  (HP, muse): mintthresh csrrw 5.83M of 15M h_exec calls, flw/fsw/
  fsgnj the top F ops. HP alternating A/B, muse 30 guest s wall
  24.60/19.38 s -> 21.58/18.09 s; AGC 30 guest s 1.724/1.751 s ->
  1.679/1.700 s. New jit_csr_fpu differential (21x21 edge matrix,
  whole-block runs) exact vs interpreter. See
  `docs/core-speed-csr-fpu-report.md`.
- `0028-rv32-jit-atomics.patch` (7 files, +438/-16): RV32 x86-64 JIT
  native lr.w/sc.w and all nine amo*.w with exact reservation
  semantics (bus word consumed either way, failing sc stores nothing
  and does not trap, amo breaks the other hart's watch and leaves own
  reservations alone; unaligned/ROM/version-edge take h_exec).
  Bus::fast_reservation publishes the P4 own-hart slot (null elsewhere,
  helper path kept); Cpu::reservation becomes an encoded u64;
  interpreter atomic success notes plain access so atomic-only pages
  publish TLB mappings. New jit_atomics differential 5/5 exact vs
  interpreter; riscv-rv32 all suites, esp32p4 74/74, emu-core 6/1.
  HP alternating A/B headless board-none: muse guest@30wall old
  46.678/45.600 s, new 46.244/45.656 s; AGC guest@10wall old
  101.006/99.117 s, new 98.789/101.033 s — flat within noise after
  0027; next lever is tick/after_round. See
  `docs/core-speed-atomics-report.md`.
- `0029-p4-tick-batching.patch` (8 files, +322/-5): tick/after_round
  batching on the P4. Upstream's virtual-quanta (EX133) and round-batching
  (EX177) machinery was native-off (vq/bb defaults 1) and the P4 bus could
  not defer, so every 64-cycle round paid the full scheduling loop and
  after_round. The RV32 executor now stops in front of a device-register
  access while deferral is armed — interpreter blocks, the non-block run
  loop, and the JIT helpers (new DEFER status, instruction uncounted, pc
  naming it; inline TLB hits are plain memory and never stop) — the P4 bus
  arms deferral with a ±128 margin around its register windows, and the
  native vq/bb defaults become 1024/128 (only a can_defer bus ever arms;
  P4 can_defer is x86-64 Linux only until the a64/wasm DEFER exits are
  verified there). Device timing/interrupt semantics are the machinery's
  own: batches are bounded by next_deadline, rounds close in one fold,
  and a refused access finishes its round disarmed at exact device time.
  New jit_defer differential 4/4 (armed stop uncounted/MMIO untouched,
  batched == straight bit-identical compiled and interpreted, flw h_exec
  refusal, refused-first uses zero). HP alternating A/B headless
  board-none unpaced: muse guest@20wall old 33.628/33.867 s, new
  66.906/66.156 s (1.68x -> 3.32x); AGC guest@10wall old
  115.217/117.822 s, new 152.533/151.511 s (11.6x -> 15.2x). Frames and
  insns per guest second unchanged. See
  `docs/core-speed-tick-batching-report.md`.
- `0030-p4-dsi-dirty-scanout.patch` (3 files, +248/-40): dirty-page
  DSI scanout. Post-0029 profile: memcpy leaf 42% of emulator-thread
  samples on AGC, 22% on muse — the whole ~2 MiB frame copied out of
  guest PSRAM every vsync, then copied again by the bridge
  (`Arc::from(Vec)`). The bus now caches the last two whole frames
  with their source spans and 256-byte page-version snapshots
  (`code_ver`, bumped by every guest/DMA/JIT-inline store); a repeat
  scanout copies only pages whose version moved, coalesced into runs,
  and an unchanged frame is delivered as the same shared allocation.
  A remap changes a span and forces a full copy. Frames are
  `Arc<[u8]>` end to end via a new appended
  `BoardModel::dsi_frame_shared` hook (copy-on-write in the bus, so a
  held frame is never mutated); the bridge queues the allocation
  directly. Partial/multi-block frames keep the assembling path.
  New dirty-page scanout test (identical allocation when unchanged,
  exact dirty page, held frame immutable); esp32p4 75/75. HP
  alternating A/B headless board-none unpaced: AGC guest@10wall old
  151.394/153.878 s, new 160.772/170.300 s (15.1-15.4x -> 16.1-17.0x);
  muse guest@20wall old 66.917/66.900 s, new 72.628/72.078 s
  (3.34x -> 3.60-3.63x). Board mode AGC unpaced 9.21x -> 12.29x;
  muse paced 1.000x both, identical frames/insns. See
  `docs/core-speed-dsi-scanout-report.md`.
- `0031-vq-close-fold.patch` (1 file, +26/-10): scheduling-loop fold.
  Post-0030 profile (HP, board mode unpaced, eu-stack): muse JIT leaf
  63%, `Cpu::run` 25%, scheduling leaf ~3% — but the virtual-quanta
  path closed every completed quantum individually, paying the full
  after-round path (bus tick, script/web/rt checks) per 64 cycles,
  while the EX177 round batch already folds its rounds into one
  `after_round`. `vq_quanta` bounds a virtual run so no device flush,
  script event, page push or limit falls due inside it, and virtual
  quanta run without observers or real-time pacing, so the
  intermediate boundaries had no work; completed quanta now close in
  one fold (peer idle-advance, counters and console-drain cadence
  preserved, chunked at 1M cycles for an env-raised `vq_max`).
  esp-soc 708 pass / 7 NAT UDP environmental. HP alternating A/B
  board mode unpaced: muse guest@20wall old 71.867/71.889 s, new
  76.694/76.667 s (3.593x -> 3.833x, +6.7%); AGC flat within noise
  (both cores busy there, so it takes the already-folded batch path).
  See `docs/core-speed-scheduling-report.md`.
- `0032-rv32-waiting-bulk-charge.patch` (3 files, +77/-0): waiting-core
  bulk charge. Post-0031 profile (HP, AGC board mode unpaced, eu-stack
  85 main-thread samples): memcpy 22%, `decode_for` 18%, `Cpu::run` 16%,
  `defer_instruction` 11%, `step_outcome` 8% — and counters showed the
  decode/defer/step leaves were one thing: a core that sleeps (WFI) early
  in a batched round single-stepped the rest of its budget, fetch +
  decode + defer-checking the sleeping pc every cycle (9.39M waiting
  steps per 200k dispatches, vs 43M JIT instructions; block builds ~18,
  version misses 0, JIT DEFER exits 1.6% of entries — decode was not
  cache thrash). A waiting core with no interrupt presented only counts
  in `step_outcome` (pc unmoved, nothing inside a run can present an
  interrupt), so `block::run` and the non-block loop now charge the rest
  of the budget at once, keeping the one defer check (armed batch still
  stops uncounted in front of a device access) and the block-break /
  boundary single-step stops. New `jit_defer` test: bulk bit-identical
  to the step oracle, armed stop and boundary step preserved, both
  dispatch loops. esp-soc 708 pass / 7 NAT UDP environmental. HP
  alternating A/B board mode unpaced: AGC guest@10wall old
  126.783/128.611 s, new 190.933/178.250 s (12.68-12.86x -> 17.82-19.09x,
  ~+45%); muse guest@20wall flat (3.80/3.86x old, 3.85/3.85x new).
  Frames per guest second unchanged (~59.9). See
  `docs/core-speed-waiting-report.md`.
- `0033-p4-scanout-ping-pong.patch` (1 file, +38/-3): host ping-pong
  scanout buffers. Post-0032 profile (HP, AGC board mode unpaced,
  eu-stack): `__memcpy_avx_unaligned_erms` 14 of 41 busy main-thread
  samples, every one under `Arc::make_mut` (`clone_from_ref`) in
  `scanout_whole` — AGC scans out a single guest framebuffer, the
  bridge still holds the previous delivery (frame tap + encoder
  diff), so updating the one cached host buffer cloned the whole
  ~2 MiB frame before copying the few dirty pages. The cache now
  keeps up to four host buffers per source and updates one nobody
  holds (holders drop the previous frame as the next arrives, so
  two alternate); an unchanged frame still reuses its allocation
  even while held, and a held frame is never mutated. Dirty-page
  test extended: ping-pong allocation reuse asserted by address,
  previous delivery exact. esp32p4 75/75; esp-soc 708 pass / 7 NAT
  UDP environmental; clippy esp32p4 only a pre-existing warning.
  HP alternating A/B board mode unpaced: AGC guest@10wall old
  173.349/158.929 s, new 240.299/244.419 s (~16.6x -> ~24.2x,
  ~+46%); muse flat within load noise (~3.2x both, static screen,
  no dirty clone to remove); memcpy leaf 14/41 busy samples -> 0.
  See `docs/core-speed-memcpy-report.md`.
- `0034-rv32-jit-region-chaining.patch` (2 files, +193/-29): x86-64 region
  chaining. Post-0033 profile (HP, board mode unpaced, eu-stack): muse JIT
  leaf 48/60 busy main-thread samples, `Cpu::run` leaf 12/60; temporary
  dispatch counters showed 62M compiled-region calls in 10 wall seconds
  muse (65 instructions each, 98% `END`) and 44M AGC (30 each), with `jalr`
  the last instruction of 65% / 52% of `END` exits — every return, call and
  cross-page branch went back to the dispatch loop to look up an
  already-compiled block. Larger cross-page regions (96 blocks) measured
  flat first. A per-core direct-mapped chain table (32,768 x 32 B) now maps
  a block pc to its compiled code at the internal label; a region leaving
  to an outside pc probes it in generated code (pc, whole-block budget,
  entry versions, `max_vidx` published by this bus) and jumps there in the
  same call/frame, or returns to dispatch exactly as before. Only exits
  that cannot have changed the interrupt test chain (`jalr`/`jal`/branch/
  fall-through; CSR writes, `mret`, `wfi`, traps and helper
  STOP/TRAP/DEFER/LEAVE still return); boundary pcs are never inserted and
  the table clears with the compiled code. AArch64/wasm unchanged.
  blocks_differential 8/8 plus a new cross-page call/return chain test,
  bit-identical to the interpreter. HP alternating A/B board mode unpaced:
  AGC guest@10wall old 268.109/268.109 s, new 290.769/291.799 s
  (26.81x -> ~29.1x, ~+8.7%); muse guest@20wall old 76.061/77.067 s, new
  84.400/84.489 s (3.80-3.85x -> 4.22x, ~+10.3%). See
  `docs/core-speed-chain-report.md`.
- `0035-rv32-jit-csr-chain.patch` (2 files, +189/-16): CSR-write
  chaining. Patch 0034 left CSR writes returning to dispatch (~6M
  `END` exits per 10 wall seconds on both firmwares, the
  `mintthresh` lock/unlock pair) because a write can change the
  interrupt test. A block ending in a CSR write now probes the chain
  table for its fall-through block after re-running that test in
  generated code (`block::irq_acts` exactly: presented line,
  `mstatus.MIE`, CLIC level strictly above `max(mil, mintthresh)`;
  the presented line is snapshotted in `Ctx`, as the SoC moves `irq`
  only between runs). Lowering `mintthresh` under a presented line,
  or setting MIE on a non-CLIC core, still returns to dispatch and
  takes the interrupt before the next instruction. `mret`/`wfi`/
  traps and helper STOP/TRAP/DEFER/LEAVE still return; AArch64/wasm
  unchanged. Two new differential tests (CLIC threshold lock/unlock
  incl. in-handler re-chain, non-CLIC MIE enable through a
  helper-path write) bit-identical to the interpreter; a flipped
  probe comparison fails them. HP alternating A/B board mode
  unpaced: AGC guest@10wall old 266.049/272.229 s, new
  278.409/278.409 s (~+3.4%); muse guest@20wall old 78.189/77.133 s,
  new 80.661/79.006 s (~+2.8%). See
  `docs/core-speed-csr-chain-report.md`.
- `0036-rv32-jit-reg-cache.patch` (1 file, +95/-54): eax/ecx register
  cache in the x86-64 RV32 JIT. Profile post-0035 (HP, board mode
  unpaced): main thread ~53/60 eu-stack samples in generated code,
  `h_exec` helpers small (AGC ~2M calls/10 wall s, mostly CSR/Mret/Wfi);
  every native instruction reloaded its operands from `Cpu::x` through
  eax/ecx and stored its result back, even when the previous
  instruction had just produced that register. Emission now tracks
  which guest register eax/ecx hold within a block and skips the load
  (or emits a register move): native operands, load/store base, store
  value, branch compare, and a load's result feeding the next
  instruction. Guest registers still live in `Cpu::x` — every write
  stores through, so helpers, exits and transitions see exact state;
  the cache is emission-local and cleared wherever generated code or
  a helper clobbers eax/ecx (Andn/Orn/OrcB's ecx, CSR/FPU/atomic,
  exec, stores). AArch64/wasm unchanged. riscv-rv32 all suites pass
  (blocks_differential 8/8 vs the interpreter oracle), esp32p4 lib
  75/75. HP alternating A/B board mode unpaced: muse guest@20wall
  old 78.222/78.172 s, new 82.050/83.144 s (3.91x -> 4.13x, ~+5.6%);
  AGC guest@10wall old 274.289/273.259 s, new 274.289/272.229 s
  (flat). See `docs/core-speed-reg-cache-report.md`.
- `0037-p4-mmio-lean-path.patch` (2 files, +115/-14): lean MMIO
  load/store path on the P4 bus. Profile post-0036 (HP, board mode
  unpaced, temporary counters removed after): AGC ~8M peripheral
  accesses per 15 wall s (~533k/s), muse ~2M per 20 s; top blocks
  SYSTIMER, ASSIST_DEBUG, I2C0, TIMG, SHA (muse), IO_MUX, HP_SYS.
  Phase timing (rdtsc accumulators): the exact-time flush was the
  largest slice, then the per-write tick-budget rescan of every
  device deadline, then dispatch. Changes, all exact: the budget's
  absolute deadline is remembered, so a write to a block that cannot
  move a deadline or the cadence (ASSIST_DEBUG, CACHE, SHA, INTMTX,
  IO_MUX, HP_SYS) and an early flush re-derive the budget from it
  instead of rescanning (never flushing past a deadline; at the cap
  at most the elapsed cycles early, when nothing is due); the hot
  blocks dispatch straight to their device when no logging/observer
  wants the access (none has a pre-access hook or write effect);
  UART FIFO/port decode is arithmetic on the block number instead of
  three table scans; `note_plain_access` no longer tries to fill the
  fast-memory TLB for a peripheral address. New unit test for the
  rebudget exactness/fallback; esp32p4 lib 76/76, esp-soc 708 pass /
  7 NAT environmental. HP alternating A/B board mode unpaced, load
  ~1.6-1.9: AGC guest@20wall old 586.522/571.744 s, new
  589.256/582.128 s (~+1.1% on pair means); muse within load noise.
  See `docs/core-speed-mmio-report.md`.
- `0038-rv32-jit-edx-reg-cache.patch` (1 file, +46/-26): third
  cached register (edx) in the RV32 x86-64 JIT's emission-local
  RegCache. Non-shift register-register ops (add/sub/and/or/xor,
  slt/sltu, mul/mulh/mulhu, sh*add, andn/orn/xnor, max/min family)
  take rs2 in edx instead of ecx, so ecx keeps the guest register it
  already holds across them: result (eax), previous operand (ecx)
  and current operand (edx) stay live in host registers, and a
  following shift, branch compare, load/store base or store value
  reuses whichever holds its register instead of reloading from
  `Cpu::x`. Shifts and div/rem keep rs2 in ecx (count/divisor);
  mulh/mulhu/div and the bit-manip mask ops invalidate edx, which
  they clobber; andn/orn now invalidate edx instead of ecx.
  Guest registers still live in `Cpu::x`, every write stores
  through, cache cleared wherever a helper or generated code
  clobbers a cached register. AArch64/wasm unchanged. A variant
  that chose edx only when ecx held a different register measured
  flat on both firmwares and was rejected. riscv-rv32 all suites
  pass (lib 28/28, blocks_differential 8/8 vs the interpreter
  oracle, jit_atomics/csr_fpu/defer 5/5 each, jit_fast_mem 2/2,
  semantics 46/46), esp32p4 lib 76/76, clippy riscv-rv32 clean.
  HP alternating A/B board mode unpaced, guest@10wall: muse old
  43.678/43.106 s, new 44.789/44.817 s (4.34x -> 4.48x, ~+3.3%);
  AGC old 308.067/310.128 s, new 309.183/310.433 s (flat). See
  `docs/core-speed-edx-report.md`.
- `0039-device-tick-single-pass.patch` (2 files, +40/-10): the
  flush `devices()` walk. `Dispatch::tick` (the `device_set!`
  macro) walked the whole device table once per clock domain that
  gained ticks, asking every device for its clock each time: on
  the P4, 115 clock checks per flush (AGC counters) of which ~6
  devices were clocked. It now makes one pass over the table,
  each device ticking with exactly the ticks its domain gained
  (table order instead of domain order; no device's tick reads
  another's state, so delivered time and the interrupt-change
  report are unchanged). The P4 bus also caches
  `board.uses_gpio_edges()` at `attach_board_devices` (as the S3
  bus and `uart_pins` already did) instead of a virtual call on
  every flush and cadence check. esp32p4 lib 76/76, esp-periph
  lib 208/208, esp32s3 lib 198/198, esp-soc 708 pass / 7 NAT
  environmental, clippy only the pre-existing esp32p4 warning.
  HP alternating A/B board mode unpaced, guest@10wall: AGC old
  280.250/292.617 s, new 293.161/297.128 s (~+3.0% on means);
  muse flat within load noise (four pairs, means 41.94 -> 41.81
  guest s). See `docs/core-speed-flush-report.md`.
- `0040-incremental-budget-refresh.patch` (2 files, +121/-6): the
  budget-refresh deadline walk. `periph_write` refreshed the tick
  budget after nearly every register write, rescanning every
  device's deadline (AGC counters: 56% of 2.10M refreshes came
  from the write path, all with the standing deadline still in
  the future, 5.27 `has_deadline` devices asked per refresh).
  Only the written device can have armed an earlier deadline, so
  the P4 bus now rebudgets incrementally: it keeps the standing
  `budget_until`, pulls it in to the written device's deadline
  (new `Dispatch::deadline_of(block)` in the `device_set!` macro,
  same terms as the walk), and refuses to a full refresh when
  the deadline has been reached, a bus side effect ran (SPI/PSRAM
  command, SDMMC, GP-SPI, board events), a side schedule falls
  due sooner, or a clock/reset controller was written. A cadence
  activation under a long budget pulls it to the 256 cap; the
  cadence scan is skipped when nothing was flushed and the block
  cannot activate a cadence device. The result is exactly the
  refresh budget except that disarming the budget's device does
  not extend it (the flush at the old deadline refreshes, as the
  existing `rebudget` shortcut behaved). esp32p4 lib 77/77 (one
  new test), esp-periph lib 208/208, esp32s3 lib 198/198, esp-soc
  708 pass / 7 NAT environmental, clippy only the pre-existing
  esp32p4 warning. HP alternating ABBA board mode unpaced,
  guest@10wall, load ~1.4-2.6: muse means 39.15 -> 39.73 guest s
  (~+1.5%, ten runs each), AGC means 270.51 -> 274.40 (~+1.4%);
  frames per guest second unchanged. See
  `docs/core-speed-budget-report.md`.
- `0041-lcd-rgb-scanout-phase.patch` (3 files, +287/-57): S3 LCD_CAM RGB
  scanout phase. `dma_lcd_step` consumed the frame linearly across the
  whole frame period and raised LCD_VSYNC in the same step as the final
  GDMA EOF, so with the IDF RGB driver in bounce-buffer mode
  (`bounce_buffer_size_px = 800x10`, 48 EOFs per 800x480 frame) the VSYNC
  handler could run first, count 47 EOFs, conclude the panel underran and
  restart transmission with the FIFO-preserve skip, slipping the byte
  phase of every following frame (odd slips byte-swap RGB565: the
  CrowPanel green/twitch/shift defect; Dec 27 current firmware measured
  0/24 frames aligned, 15/24 green). Scanout is now phase-accurate: the
  pixel clock walks blank front porch (sync + back porch, HB_FRONT /
  VB_FRONT), active area and front porch, only active pixels consume FIFO
  bytes, a descriptor raises DONE/EOF the moment its last byte enters the
  FIFO, VSYNC falls on the frame boundary and is held one step if a coarse
  step lands it with a GDMA EOF, and a dry FIFO pads the frame with zeros
  instead of silently shortening it. AFIFO_RESET is self-clearing and
  preserves the staged FIFO pixels, partial frame and phase, which the
  driver's restart node relies on (it skips the 17 preserve pixels);
  LCD start/reset resync scanout to the frame boundary. Three regression
  tests (bounce EOF precedes VSYNC with aligned frames, underrun padding,
  AFIFO-preserve restart) plus one updated fault expectation (scanout
  publishes the padded frame and VSYNC still falls). esp32s3 lib 201/201,
  esp-periph lib 208/208, bridge 60/60 (3 ignored). HP CrowPanel current
  firmware headless capture, same method as the Dec 27 A/B: 24/24 full
  frames at byte offset 0 (was 0/24), green-dominant 0.112% max (clean
  baseline, was 26.58% on green frames), byte-identical static frames,
  596 LCD frames in 19.425 s guest, bridge 1.000x.
- `0042-crowpanel-board-web.patch` (8 files, +121/-7): Elecrow CrowPanel
  7.0-inch HMI board model for the esp32sim core + its web UI, so the
  OpenSolarPi CrowPanel firmware runs in a browser tab on the patched core
  (with 0041's scanout phase). `esp32s3/src/board/crowpanel.rs` (new,
  mirroring `waveshare_lcd4b.rs`): 800x480 LCD_CAM RGB frame, GT911 touch
  on I2C0 (SDA 19 / SCL 20) at both INT-strap addresses 0x5D and 0x14
  sharing one touch state, `touch()` for the page's pointer events;
  `make_board("crowpanel")`, CLI help/unknown-board lists, wasm ABI doc.
  Web: board option + `MEMORY crowpanel: [4, 8]` in `web/emu.js`,
  `run.html` panel handler (title, caption, 800x480 canvas; frames and
  touch ride the existing worker/display plumbing), and the
  `web/wasm/fw/crowpanel.json` manifest (whole-flash load of a local
  `crowpanel-opensolarpi.bin` + mask ROM ELF — neither redistributed).
  `docs/boards.md` gains the board section. Three unit tests (geometry/
  frame, both GT911 addresses sharing touch, board names). Verified on
  the HP against the OpenSolarPi main `eeb5247` merged image (4,194,304 B,
  sha256 `b8e382ea…`): esp32s3 lib 204/204, CLI lib 66/66,
  `tools/wasm-build.sh` clean, `node tools/wasm-test.mjs crowpanel` ok
  (board crowpanel, 527.9 M insns, 613 binary frames in 20 guest s,
  35.7 Minsn/s), console `touch: GT911 on I2C addr 0x5d`, 24 captured
  frames at 0.25 guest-s intervals all at byte-roll offset 0 and
  99.997–100% byte-exact vs the native clean reference frame,
  green-dominant max 0.113%, static (0.0% changed). Loopback HTTP
  (`python3 -m http.server --bind 127.0.0.1 -d web 8790`) served
  run.html/wasm/manifest/firmware/ROM with 200s; server stopped after.
  Stage + build + serve with `tools/setup-crowpanel-esp32sim-web.sh`
  (loopback-only, no auth — LAN/tailnet exposure is a deliberate
  decision, not a default). Pristine `60e94fc` + 0001–0042 applies clean
  and is byte-identical to the tested tree for every touched file.
