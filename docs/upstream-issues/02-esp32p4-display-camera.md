# Draft issue 02 — NOT POSTED

**Proposed title:** Proposal: ESP32-P4 display and camera — MIPI-DSI host/bridge, DW-GDMA scanout, MIPI-CSI host, LCD_CAM DVP receiver

---

## Use case

I develop ESP-IDF firmware for an ESP32-P4 board with a 1280×800 MIPI-DSI
panel and GT911 touch, and a second P4 board with a camera. On current
main the P4 model has no DSI, CSI or LCD_CAM camera path at all — the
peripherals are name-only — so panel firmware stalls polling the DSI
bridge and camera firmware has nothing to capture from. I have working
models in my fork and would like to agree the shape before splitting
them into PRs, per CONTRIBUTING.

## What exists, and where it stops

- S3 RGB LCD output exists (waveshare-lcd4b board model); there is no
  P4 display path, no DSI host/bridge registers, and no DW-GDMA
  scanout.
- GT911 touch exists on the S3 side; the P4 model mounts only I2C1,
  while my panel firmware probes GT911 on I2C0 (SDA GPIO7 / SCL GPIO8,
  0x5D with 0x14 fallback) — so even with a display, touch is
  unreachable.
- No CSI host/bridge and no LCD_CAM camera receiver on P4; DVP capture
  exists only on S3.

## Proposed approach (implemented in my fork, happy to change it)

Register-level models, IDF v5.5.5 headers cited per register/interrupt
in code and PRs, unmodelled offsets falling through to `RegRam`:

1. **MIPI-DSI host + bridge** (`esp32p4/src/dsi.rs`): host/bridge
   register file, DW-GDMA linked-list scanout from guest PSRAM into a
   board-visible pixel window, frame assembly, changed-row bands
   delivered to the board (`BoardModel::dsi_frame`, plus an owned-buffer
   variant so scanout does not copy; default forwards). Interrupt
   sources 24/86/88 (IDF v5.5.5). Stubbed and labelled: D-PHY/ULPS/
   escape mode, panel command replies, tearing phase (80 MHz pixel
   clock assumed).
2. **GT911 shared + P4 I2C0**: GT911 model moved from `esp32s3::i2c`
   into shared `esp-soc` devices (config write/readback + checksum,
   snapshot latched on status read), P4 I2C0 controller at 0x500C4000,
   IRQ source 44 (IDF v5.5.5), mirroring I2C1. Stubbed: INT line,
   gesture/proximity, I2C0 clock decode.
3. **MIPI-CSI host + bridge** (`esp32p4/src/csi.rs`): host at
   0x5009F000, bridge +0x800, IRQ sources 85/87 (IDF v5.5.5), PHY
   power/reset stop-state, lanes, geometry/byte-endian, bridge
   interrupts; DW-GDMA pump completes only when the board supplies a
   sensor frame, verbatim or 16-bit byte-swapped. Stubbed: D-PHY/ULPS/
   deskew, CSI-2 packet ECC/CRC (neither generated nor checked),
   virtual channels, scrambling, ISP colour, line flow (frames whole).
4. **LCD_CAM DVP receiver** (`esp32p4/src/lcd_cam.rs`): camera block at
   0x500DC000, IRQ source 36 (IDF v5.5.5), self-clearing update/reset,
   LC_DMA interrupts, frame delivery via AXI-GDMA IN, VSYNC or
   byte-length EOF, bit-order reversal, module-clock gate. Stubbed:
   LCD side is register RAM, no RGB/YUV converter, 16-bit/VH-DE frames
   dropped and counted, no pin signalling/filter/line interrupt/XCLK.

The board-facing half of this (how frames reach a board and sensor
frames reach the chip) is the hook surface in my companion proposal;
this issue is about the chip models themselves.

## Evidence

- Panel firmware (IDF v5.5.5, unmodified): boots, DSI scanout ~58 guest
  fps sustained (292 DMA completions / 5.0 guest-s; ~59.5/guest-s over
  15.6 guest-s in a later run), GT911 found at 0x5D on I2C0, taps/drag
  navigate the UI. Frame identity accounting exact in my harness
  (received = presented, coalesced 0).
- Camera firmware (stock `esp_driver_cam`): OV5647 over CSI 320×240
  RAW8 two lanes, 3 frames of 76,800 B, colour bars verified; OV2640
  over DVP, 3 frames of 153,600 B, bars verified. (Sensor models are
  external board devices, not part of this proposal.)
- Unit tests per model in-file; esp32p4 suite 72/72 with the stack.
  Nothing here was compared with silicon — register values are
  IDF-header-derived and the stub lists above say what is not modelled.
  No "verified on silicon" claims carried over from other chips.
- Speed: display path measured at ~2.1% of one core diffing + <1%
  content at 60 fps × 1280×800 in my harness; the PRs would report the
  CONTRIBUTING median-`user`-time protocol on the hello demos and state
  goldens unchanged, since idle cost must be zero with no panel attached.

## Proposed PR split

One topic per PR, opened one at a time: DSI+scanout first (squashed with
its later fixes, not landed known-buggy), then GT911/I2C0, then CSI
(after DSI, shares the DW-GDMA pump), then DVP. Stacks registered where
they depend.

## Questions for maintainers

1. Is the board-delivery shape (changed-row bands + owned-buffer
   variant) acceptable, or should scanout deliver whole frames through
   the existing panel/ring mechanisms instead? This is the main design
   decision; the register models are comparatively mechanical.
2. DW-GDMA: model it as part of the DSI/CSI work as I have, or does a
   standalone DW-GDMA model want to land first as its own PR?
3. GT911 move to shared `esp-soc`: fine, or keep per-chip copies?

— Kiel Foreman
