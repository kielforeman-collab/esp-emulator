# rgb_panel — virtual parallel-RGB LCD panel

A `.wasm` part that holds a native-format framebuffer, tracks disjoint dirty
rows in a bitset, and writes RGBA bands zero-copy into the shared buffer via
`Device::render_into`. The framebuffer / dirty-bitset / conversion / band
core lives in [`panel_common`](../panel_common) (shared with `dsi_panel`);
this part adds only the LCD_CAM event source and the backlight / VSYNC pin
watching. Modelled on `dsi_panel` (same 8-byte band header,
same `rgba-rows` layout, same RGB565 LUT), but for an **LCD_CAM RGB stream**
instead of a MIPI-DSI DPI stream: it claims the LCD_CAM host
([`lcd()`](../../esp-part/src/lib.rs)) and is told the video stream as
`LcdEvent`s — a `DpiFormat`, then `DpiRows`. A full 800x480 redraw fits in
one `part_render` call against the 1.5 MiB + 8 B buffer
(`export_part!(RgbPanel, buffer = 1536008)`).

Built for the **Elecrow CrowPanel 7.0-inch HMI Basic** (module DIS08070H,
ESP32-S3-WROOM-1-N4R8, 800x480 RGB TFT, EK9716BD3 + EK73002ACGB, GT911
touch), so the CrowPanel Rust firmware can run in the emulator with a live
GUI in the browser demo.

## Board wiring (CrowPanel, Elecrow wiki)

Source: [Elecrow wiki — ESP32 Display 7.0" 800x480 HMI Display](https://elecrow.com/wiki/esp32-display-702727-intelligent-touch-screen-wi-fi26ble-800480-hmi-display.html),
crawled 2026-12-09. The LovyanGFX config on that page is the source of
every pin below.

| Signal | GPIO | Notes |
| --- | --- | --- |
| RGB data B0–B4 | 15, 7, 6, 5, 4 | 5-bit blue (16-bit bus) |
| RGB data G0–G5 | 9, 46, 3, 8, 16, 1 | 6-bit green |
| RGB data R0–R4 | 14, 21, 47, 48, 45 | 5-bit red |
| HSYNC | 39 | |
| VSYNC | 40 | watched by this part (rising edges counted) |
| PCLK | 0 | 15 MHz (`freq_write`) |
| DE (`henable`) | 41 | data enable |
| Backlight | 2 | watched by this part (low = black) |
| GT911 SDA / SCL | 19 / 20 | touch, see the `gt911` part |
| UART RX / TX | 44 / 43 | Modbus |
| `GPIO_D` | 38 | |
| I2S LRCLK / BCLK / SDIN | 18 / 42 / 17 | |
| SD SPI MOSI / MISO / CLK / CS | 11 / 13 / 12 / 10 | |

Timings from the same page: hsync polarity 0, front 40, pulse 48, back
40; vsync polarity 0, front 1, pulse 31, back 13; `pclk_active_neg` 1,
`de_idle_high` 0, `pclk_idle_high` 0; panel 800x480, offsets 0, 0.

## LCD_CAM register reference (ESP32-S3 TRM, Ch. 29)

Every register value and timing number in this part traces to one of the
documents below. The part itself consumes only the resulting `LcdEvent`
stream, so no register value is hardcoded in `src/lib.rs` — this section
is the trace for the firmware side (and for the core emitter, when it is
built).

**Documents:**
- ESP32-S3 Technical Reference Manual v1.8 — LCD_CAM is **Chapter 29**
  (pp. 1078+). Register summary §29.6, register descriptions §29.7,
  RGB TX configuration procedure §29.4.1, clocks §29.3.3, data format
  §29.3.5, RGB-to-YUV §29.3.6.2, interrupts §29.5.
- Fitipower EK9716B datasheet, rev 1.6, 2020/05/19 (52 pages, freely
  available) — §§1–7.
- ESP-IDF `lcd_cam_reg.h` (release/v5.3) + `reg_base.h` — bit-position
  cross-check against the TRM diagrams.

**Register map** (TRM §29.6; base `DR_REG_LCD_CAM_BASE = 0x60041000`,
IDF `reg_base.h`, TRM Table 4.3-3):

| Register | Offset | Fields this panel's stream depends on |
| --- | --- | --- |
| `LCD_CLOCK_REG` | 0x0000 | `CLK_SEL` bits 30:29, `CLKM_DIV_NUM` 16:9, `DIV_B` 22:17, `DIV_A` 28:23, `CLKCNT_N` 5:0 (never 0), `CLK_EQU_SYSCLK` 6, `CK_IDLE_EDGE` 7, `CK_OUT_EDGE` 8, `CLK_EN` 31. `fLCD_CLK = fS/(N+b/a)`; `fPCLK = fLCD_CLK/MO`, MO = 1 if `EQU_SYSCLK` else `CLKCNT_N+1` (§29.3.3). |
| `LCD_USER_REG` | 0x0014 | `DOUT_CYCLELEN` 12:0, `ALWAYS_OUT_EN` 13, `8BITS_ORDER` 19, **`LCD_UPDATE` bit 20**, `BIT_ORDER` 21, `BYTE_ORDER` 22, `2BYTE_EN` 23 (16-bit mode), `DOUT` 24, `DUMMY` 25, `CMD` 26, **`LCD_START` bit 27**, **`LCD_RESET` bit 28**, `DUMMY_CYCLELEN` 30:29, `CMD_2_CYCLE_EN` 31. |
| `LCD_MISC_REG` | 0x0018 | `AFIFO_THRESHOLD_NUM` 5:1, `VFK_CYCLELEN` 11:6, `VBK_CYCLELEN` 24:12, `NEXT_FRAME_EN` 25, `BK_EN` 26, `AFIFO_RESET` 27, `CD_DATA_SET` 28, `CD_DUMMY_SET` 29, `CD_CMD_SET` 30, `CD_IDLE_EDGE` 31. |
| `LCD_CTRL_REG` | 0x001C | `HB_FRONT` 10:0, `VA_HEIGHT` 20:11, `VT_HEIGHT` 30:21, **`RGB_MODE_EN` bit 31**. |
| `LCD_CTRL1_REG` | 0x0020 | `VB_FRONT` 7:0, `HA_WIDTH` 19:8, `HT_WIDTH` 31:20. |
| `LCD_CTRL2_REG` | 0x0024 | `VSYNC_WIDTH` 6:0, `VSYNC_IDLE_POL` 7, `DE_IDLE_POL` 8, `HS_BLANK_EN` 9, `HSYNC_WIDTH` 22:16, `HSYNC_IDLE_POL` 23, `HSYNC_POSITION` 31:24. |
| `LCD_RGB_YUV_REG` | 0x0010 | `CONV_BYPASS` bit 31 — TRM §29.3.6.2: **0 = bypass the converter, 1 = enable it** (counterintuitive name). RGB565 passthrough = 0. |
| `LCD_CMD_VAL_REG` | 0x0028 | Command value (i80 only; unused for RGB). |
| `LC_DMA_INT_ENA/RAW/ST/CLR` | 0x0064–0x0070 | Interrupts: `CAM_HS`, `CAM_VSYNC`, `LCD_TRANS_DONE`, `LCD_VSYNC` (§29.5). |

**RGB TX procedure** (TRM §29.4.1, 12 steps): configure the clock
(§29.3.3) → route pins via the GPIO matrix (Table 29.3-1: `LCD_PCLK`,
`LCD_H_SYNC`, `LCD_V_SYNC`, `LCD_H_ENABLE` outputs, `LCD_Data_out[N:0]`
8/16-bit) → configure interrupts (§29.5) → set `RGB_MODE_EN` → set the
frame-format registers → set `LCD_UPDATE` → reset LCD_Ctrl + Async Tx
FIFO (§29.3.4) → configure the GDMA outlink → wait for the slave to be
ready → set `LCD_START` → wait for interrupts → per-frame `LCD_UPDATE`
if `NEXT_FRAME_EN` is set → clear `LCD_START` when done.

**Parameter = register value + 1** (e.g. a VSYNC width of 1 is written
as 0). Reset bits are hardware self-clearing; the clock must be
configured before reset. GDMA limits: 8-bit bus PCLK < 80 MHz (60 with
conversion), 16-bit < 40 MHz (30 with conversion).

## EK9716BD3 (Fitipower datasheet, §§1–7)

- 1200-channel source driver with TCON; TTL 24-bit parallel RGB input
  (`DR/DG/DB[07:00]`, `CLKIN`, `HSD`, `VSD`, `DEN`, `RSTB`, `STBYB`);
  8-bit 256 gray scales with dithering; supports 800(RGB)x480;
  single/dual-gate; stripe; dot inversion.
- **No init sequence is needed:** operating parameters are set via pin
  control by default (`SCI_ON` R1[5] = 0). The 3-wire serial port exists
  but the CrowPanel does not wire it to the S3, and unlisted registers
  are test-only and must not be written. Power-up defaults: DE mode,
  800x480, normal operation. R0 default `0x2D` (`MODE`=1 DE, `GRB`=1,
  `STBYB`=1, `UPDN`=0, `SHLR`=1, `RES`=00 → 800x480); R1 default `0xA6`
  (`NBWB`=1 normally white, `SCI_ON`=0 pin control, `HFRC`=1 HiFRC,
  `DITHB`=1 dithering disabled, `BIST`=0 normal). Register writes take
  effect at the next falling edge of VSD (except GRB/STB).
- Power sequence (§6.1 / §7.4): `TPOR` ≤ 20 ms (VDD 0→90%); `RESET`
  10 ms; `TRST` ≥ 50 µs; source output black until 10 VSD after STBYB,
  then normal display. AC: `CLKIN` cycle ≥ 20 ns (50 MHz max); duty
  40–60%; VSD/HSD/data/DEN setup/hold all 8 ns min.
- Timing §6.6.1 Tables 16–17 (800x480 dual-gate): DCLK min 28.2 / typ
  29.2 / max 46.5 MHz; line total 908/928/1088 DCLK; `thpw` (HSD pulse)
  1/48/87, `thb+thpw=88` fixed; `thb` 87/40/1; `thfp` 20/40/200;
  vertical `tvd` 480; `tv` 517/525/712 H; `tvpw` 1/1/3,
  `tvpw+tvb=32H` fixed; `tvb` 31/31/29; `tvfp` 5/13/200. §7.5: CLKIN
  dual-gate typ 29.2 MHz, max 46.5 MHz.

### Discrepancies, flagged not resolved

1. The Elecrow wiki runs PCLK at **15 MHz**, below the EK9716's
   28.2 MHz minimum (§6.6.1) and §2's 20 MHz minimum for 800x480 —
   yet it is Elecrow's own working factory config. At 15 MHz, refresh =
   15,000,000 / (928×525) ≈ 30.8 Hz.
2. The wiki porch assignment is rotated vs the datasheet: wiki VSYNC
   front=1 / pulse=31 / back=13 vs datasheet pulse=1 / back=31 /
   front=13 (the datasheet max pulse width is 3H; the wiki's 31
   violates it on paper). Totals agree exactly (h 40+48+40+800=928;
   v 1+31+13+480=525); the TCON most likely keys off the VSYNC edge.
3. §2 says min 20 MHz, §6.6.1 says min 28.2 MHz — inconsistent within
   the datasheet itself.

None of these gate the emulator part: it consumes already-aggregated
rows, so it does not model the pixel clock or the porch timing. They
matter for the firmware's LCD_CAM register values and for real-panel
behaviour, and are unresolved until a real panel is driven and measured.

## What the part does

- Defaults to `backlight = true`, so a firmware that never drives the
  backlight pin still shows its picture once `DpiFormat` / `DpiRows`
  arrive.
- Size comes from `DpiFormat`, never from the board: board `W`/`H`/
  `FORMAT` pins are only the pre-boot hint. Omit `pins` completely and
  it still works (800x480, RGB565, BL 2, VSYNC 40).
- `DpiRows` are diffed against the framebuffer (`src != dst`): only rows
  whose bytes actually changed get a dirty bit, so identical re-sends
  cost zero redraws.
- `render_into` emits one contiguous dirty run per call (bridging gaps
  of at most 2 clean rows), capped to the buffer, converting only those
  rows from RGB565/BGR888 to RGBA with a direct 64 KiB lookup table
  (RGB565) or a byte shuffle (BGR888).
- `on_input("redraw")` marks the whole screen dirty, so a late-attaching
  viewer gets the current static frame on connect.
- Backlight low renders opaque black; VSYNC rising edges are counted
  (`vsync_frames` in `state`) — one per frame, the panel's frame rate.
- The data pins are **not** watched: at the pixel clock they change
  millions of times a second, and one message per pin per change cannot
  carry a video stream.

## What it does not model

The pixel clock and porch timing (see the discrepancies above),
brightness, rotation, the TE pin, or the EK73002 gate driver. Reads are
answered with zeros by the emulator, as for every part.

## Core gap

The emulator core (closed source, not in this repo) does not yet emit
`LcdEvent`s — FEATURES.md says LCD RGB "works" at firmware level but
frames are not exposed to any consumer. This part, the `LcdClaim` /
`LcdEvent` protocol (`proto/esp_cosim.proto`) and the `esp-part` hook
(`lcd()` / `on_lcd_event`) are staged and ready; until the core gains an
LCD_CAM frame emitter, the part shows only its pre-boot hint (black
800x480 with the backlight on) and the synthetic `LcdEvent`s of its
tests. The minimal core work: an LCD_CAM frame emitter in the closed
core that reads the GDMA-driven RGB stream (per the TRM §29.4.1
procedure above) and emits `LcdEvent { format, rows }` in the same
`DpiFormat` / `DpiRows` shape a DSI panel gets.

## State and inputs

`part display state` shows `backlight`, `streaming`, `width`, `height`,
`format=rgba-rows`, `dpi_format` (`rgb565` / `bgr888`), `frames`,
`rows_events`, `vsync_frames`. `part display input redraw` re-emits the
static frame for a late-attaching viewer.

## Build

```sh
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/parts/rgb_panel/Cargo.toml
cp examples/parts/rgb_panel/target/wasm32-unknown-unknown/release/rgb_panel.wasm examples/boards/crowpanel/
```

(The `wasm32-unknown-unknown` target and `wasm-pack` are not installed
on the VM this was written on; build the `.wasm` on a machine that has
them — the desktop/laptop do.)

## Tests

`cargo test` in this directory: 16 tests in debug, 17 in release (the
17th is the release-only full-frame timing test: a full 800x480
RGB565→RGBA `render_into` in under 1 ms, best of five runs).
