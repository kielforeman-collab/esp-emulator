//! Virtual parallel-RGB LCD panel: a `.wasm` part that holds a native-format
//! framebuffer, tracks disjoint dirty rows in a bitset, and writes RGBA bands
//! zero-copy into the shared buffer via `Device::render_into`.
//!
//! The framebuffer / dirty-bitset / conversion / band core lives in
//! `panel_common` (`PanelCore`) — this part adds only the LCD_CAM event
//! source and the backlight / VSYNC pin watching on top of it:
//! - The panel claims the LCD_CAM host ([`lcd`]) and is told the video
//!   stream as `LcdEvent`s: a `DpiFormat`, then `DpiRows`. There is no
//!   command channel: an RGB panel has no command path from the host. The
//!   CrowPanel's driver, a Fitipower EK9716BD3, is pin-strapped to its
//!   power-up defaults (DE mode, 800x480, normal operation — datasheet §7.1:
//!   R0 = 0x2D, R1 = 0xA6) and takes no init sequence from the firmware.
//!   What the firmware does configure is the LCD_CAM host itself (ESP32-S3
//!   TRM Ch. 29): `RGB_MODE_EN` (`LCD_CTRL_REG` bit 31), the frame geometry
//!   (`LCD_CTRL_REG` / `LCD_CTRL1_REG` / `LCD_CTRL2_REG`: `HA_WIDTH` /
//!   `HT_WIDTH` / `VA_HEIGHT` / `VT_HEIGHT` / `HSYNC_WIDTH` /
//!   `VSYNC_WIDTH`), the back/front porches (`LCD_MISC_REG`: `VBK_CYCLELEN`
//!   / `VFK_CYCLELEN`; `LCD_CTRL_REG`: `HB_FRONT`), and the pixel format
//!   (`LCD_RGB_YUV_REG` `CONV_BYPASS` = 0, TRM §29.3.6.2: 0 = bypass the
//!   RGB-to-YUV converter, i.e. RGB565 passthrough). The full register
//!   trace, with document + section for every value, is in the part's
//!   README.md; the part itself consumes only the resulting `LcdEvent`
//!   stream, so no register value is hardcoded here.
//! - Defaults to `backlight = true`, so a firmware that never drives the
//!   backlight pin still shows its picture once `DpiFormat` / `DpiRows`
//!   arrive. The backlight line (default GPIO2 on the CrowPanel) and the
//!   VSYNC line (default GPIO40) are watched, never required: pulling BL
//!   low renders opaque black, and VSYNC rising edges are counted in
//!   `state` (`vsync_frames`). The data pins are NOT watched — at the
//!   pixel clock they change millions of times a second, and one message
//!   per pin per change cannot carry a video stream; the pixels travel as
//!   `LcdEvent`, exactly as a DSI panel's do as `DsiEvent`.
//! - Size comes from `DpiFormat`, never from the board: board `W`/`H`/
//!   `FORMAT` pins are only the pre-boot hint. Omit `pins` completely and
//!   it still works (800x480, RGB565, BL 2, VSYNC 40).
//! - `on_input("redraw")` marks the whole screen dirty, so a late-attaching
//!   viewer gets the current static frame on connect.
//!
//! What it does not model: the pixel clock and porch timing (the part
//! consumes already-aggregated rows, so the 15 MHz Elecrow PCLK — below the
//! EK9716 datasheet §6.6.1 minimum of 28.2 MHz for 800x480 — does not gate
//! anything here; see README.md), brightness, rotation, the TE pin, or the
//! EK73002 gate driver. Reads are answered with zeros by the emulator, as
//! for every part.
//!
//! Core gap: the emulator core (closed source, not in this repo) does not
//! yet emit `LcdEvent`s — FEATURES.md says LCD RGB "works" at firmware
//! level but frames are not exposed to any consumer. This part, the
//! `LcdClaim` / `LcdEvent` protocol and the `esp-part` hook are staged and
//! ready; until the core gains an LCD_CAM frame emitter, the part shows
//! only its pre-boot hint (black 800x480 with the backlight on) and the
//! synthetic `LcdEvent`s of the tests below.

use esp_part::prelude::*;
use panel_common::{dpi_format_bpp, dpi_format_name, PanelCore};

/// Board settings, by name. Defaults: 800x480, FORMAT 1 (RGB565_LE),
/// BL 2, VSYNC 40 — the CrowPanel 7.0-inch HMI (Elecrow wiki).
const W: &str = "W";
const H: &str = "H";
const FORMAT: &str = "FORMAT";
const BL: &str = "BL";
const VSYNC: &str = "VSYNC";

/// The level bit for a GPIO pin number, or 0 for a pin number that does not
/// fit in a `u64` level mask.
fn bit(pin: u32) -> u64 {
    1u64.checked_shl(pin).unwrap_or(0)
}

pub struct RgbPanel {
    /// Shared framebuffer / dirty-bitset / band core.
    core: PanelCore,
    /// Backlight line (board pin `BL`, default GPIO2): low renders black.
    /// Defaults to on, so a firmware that never drives BL still shows.
    backlight: bool,
    /// Backlight GPIO (board pin `BL`, default 2 on the CrowPanel).
    bl: u32,
    /// VSYNC GPIO (board pin `VSYNC`, default 40 on the CrowPanel).
    vsync: u32,
    /// Previous pin levels, for VSYNC rising-edge detection.
    prev_levels: u64,
    /// VSYNC rising edges seen (the frame rate, once per frame).
    vsync_frames: u64,
}

impl Default for RgbPanel {
    fn default() -> Self {
        Self {
            core: PanelCore::default(),
            backlight: true,
            bl: 2,
            vsync: 40,
            prev_levels: bit(2),
            vsync_frames: 0,
        }
    }
}

impl Device for RgbPanel {
    const NAME: &'static str = "rgb_panel";
    const ON_MESSAGE: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        let pin = |name: &str| config.pins.get(name).copied();
        self.core.width = pin(W).unwrap_or(800);
        self.core.height = pin(H).unwrap_or(480);
        // An unknown FORMAT pin is ignored, like an unknown format in a
        // DpiFormat event: the pre-boot hint must never leave the panel
        // in a state its own `bpp()` does not understand.
        self.core.dpi_format = pin(FORMAT)
            .map(|v| v as i32)
            .filter(|f| dpi_format_bpp(*f).is_some())
            .unwrap_or(DpiPixelFormat::Rgb565Le as i32);
        self.bl = pin(BL).unwrap_or(2);
        self.vsync = pin(VSYNC).unwrap_or(40);
        // Backlight assumed on, VSYNC low, until a level arrives.
        self.prev_levels = bit(self.bl);
    }

    fn claims(&self) -> Vec<Claim> {
        vec![lcd(), watches(bit(self.bl) | bit(self.vsync))]
    }

    fn on_lcd_event(&mut self, event: &LcdEvent, _at_ns: u64) {
        match &event.what {
            Some(lcd_event::What::Format(f)) => self.core.apply_format(f),
            Some(lcd_event::What::Rows(r)) => self.core.apply_rows(r),
            None => {}
        }
    }

    /// Backlight and VSYNC levels: a backlight change marks the whole
    /// screen dirty (black, or the held frame again), and a VSYNC rising
    /// edge counts one frame.
    fn on_pins(&mut self, levels: u64, _now_ns: u64) {
        let bl_on = (levels & bit(self.bl)) != 0;
        let vsync = (levels & bit(self.vsync)) != 0;
        let prev_vsync = (self.prev_levels & bit(self.vsync)) != 0;
        if vsync && !prev_vsync {
            self.vsync_frames += 1;
        }
        if bl_on != self.backlight {
            self.backlight = bl_on;
            self.core.mark_all_dirty();
        }
        self.prev_levels = levels;
    }

    /// Mark the whole screen dirty, so a reconnecting viewer gets the
    /// current static frame on its next `render`.
    fn on_input(&mut self, name: &str) {
        if name == "redraw" {
            self.core.mark_all_dirty();
        }
    }

    fn state(&self) -> Option<State> {
        Some(
            State::new()
                .set("backlight", self.backlight)
                .set("streaming", self.core.streaming)
                .set("width", self.core.width)
                .set("height", self.core.height)
                .set("format", "rgba-rows")
                .set("dpi_format", dpi_format_name(self.core.dpi_format))
                .set("frames", self.core.frames)
                .set("rows_events", self.core.rows_events)
                .set("vsync_frames", self.vsync_frames),
        )
    }

    /// Write one dirty band straight into `buf` (see
    /// `PanelCore::render_band`). When the backlight is off the band is
    /// opaque black instead of converted pixels.
    fn render_into(&mut self, buf: &mut [u8]) -> usize {
        self.core.render_band(buf, !self.backlight)
    }
}

esp_part::export_part!(RgbPanel, buffer = 1536008);

#[cfg(test)]
mod tests {
    use super::*;

    fn configured() -> RgbPanel {
        let mut p = RgbPanel::default();
        p.configure(&PartConfig {
            pins: [
                ("W".to_string(), 800),
                ("H".to_string(), 480),
                ("BL".to_string(), 2),
                ("VSYNC".to_string(), 40),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        });
        p
    }

    fn format_event(width: u32, height: u32, format: i32) -> LcdEvent {
        LcdEvent {
            what: Some(lcd_event::What::Format(DpiFormat {
                streaming: true,
                width,
                height,
                format,
            })),
        }
    }

    fn rows_event(frame: u64, y: u32, rows: u32, pixels: Vec<u8>) -> LcdEvent {
        LcdEvent {
            what: Some(lcd_event::What::Rows(DpiRows {
                frame,
                y,
                rows,
                pixels,
            })),
        }
    }

    /// Feed a whole frame of one repeated RGB565 pixel value.
    fn feed_solid_rgb565(p: &mut RgbPanel, width: u32, height: u32, pixel: u16, frame: u64) {
        p.on_lcd_event(
            &format_event(width, height, DpiPixelFormat::Rgb565Le as i32),
            0,
        );
        let row = pixel.to_le_bytes();
        let mut pixels = vec![0u8; width as usize * height as usize * 2];
        for chunk in pixels.chunks_exact_mut(2) {
            chunk.copy_from_slice(&row);
        }
        p.on_lcd_event(&rows_event(frame, 0, height, pixels), 0);
    }

    fn header(buf: &[u8]) -> (u16, u16, u16, u16) {
        let w = |i: usize| u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]);
        (w(0), w(1), w(2), w(3))
    }

    #[test]
    fn defaults_to_lit_and_claims_lcd() {
        let p = RgbPanel::default();
        assert!(p.backlight);
        assert_eq!(p.claims(), vec![lcd(), watches(bit(2) | bit(40))]);
        let p = configured();
        assert_eq!(
            (p.core.width, p.core.height, p.bl, p.vsync),
            (800, 480, 2, 40)
        );
    }

    #[test]
    fn unknown_format_pin_is_ignored_at_configure() {
        let mut p = RgbPanel::default();
        p.configure(&PartConfig {
            pins: [
                ("W".to_string(), 800),
                ("H".to_string(), 480),
                ("FORMAT".to_string(), 99),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        });
        assert_eq!(p.core.dpi_format, DpiPixelFormat::Rgb565Le as i32);
    }

    #[test]
    fn backlight_off_emits_black_then_restores() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 800, 480, 0xF800, 1);
        let mut buf = vec![0u8; 1536008];
        assert!(p.render_into(&mut buf) > 0);
        // BL low: GPIO2 clear, VSYNC still low.
        p.on_pins(0, 0);
        assert!(!p.backlight);
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 800 * 480 * 4);
        assert_eq!(&buf[8..12], &[0, 0, 0, 0xFF], "backlight off is black");
        // BL high again: the held (red) pixels come back.
        p.on_pins(bit(2), 0);
        assert!(p.backlight);
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 800 * 480 * 4);
        assert_eq!(
            &buf[8..12],
            &[0xFF, 0, 0, 0xFF],
            "backlight on restores held pixels"
        );
        assert_eq!(p.render_into(&mut buf), 0, "no change, no redraw");
    }

    #[test]
    fn vsync_rising_edges_are_counted_once_each() {
        let mut p = configured();
        assert_eq!(p.vsync_frames, 0);
        // Rising edge: VSYNC high with BL high.
        p.on_pins(bit(2) | bit(40), 0);
        assert_eq!(p.vsync_frames, 1);
        // Held high across a second call: no second count.
        p.on_pins(bit(2) | bit(40), 0);
        assert_eq!(p.vsync_frames, 1);
        // Falling edge: no count.
        p.on_pins(bit(2), 0);
        assert_eq!(p.vsync_frames, 1);
        // Second rising edge: counts.
        p.on_pins(bit(2) | bit(40), 0);
        assert_eq!(p.vsync_frames, 2);
        assert_eq!(p.state().unwrap().get("vsync_frames"), Some("2"));
    }

    #[test]
    fn redraw_input_reemits_a_static_screen() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 800, 480, 0x07E0, 1);
        let mut buf = vec![0u8; 1536008];
        assert!(p.render_into(&mut buf) > 0);
        assert_eq!(p.render_into(&mut buf), 0);
        p.on_input("redraw");
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 800 * 480 * 4);
        assert_eq!(header(&buf), (0, 480, 800, 480));
        assert_eq!(&buf[8..12], &[0, 0xFF, 0, 0xFF]);
        assert_eq!(p.render_into(&mut buf), 0);
        p.on_input("nonsense");
        assert_eq!(p.render_into(&mut buf), 0, "unknown input is ignored");
    }

    #[test]
    fn pins_before_format_are_safe() {
        // Backlight and VSYNC levels arriving before the first DpiFormat
        // take the same path through mark_all_dirty and must not trap.
        let mut p = configured();
        p.on_pins(0, 0); // BL off before any frame exists.
        assert!(!p.backlight);
        p.on_pins(bit(2) | bit(40), 0); // BL on + a VSYNC edge.
        assert!(p.backlight);
        assert_eq!(p.vsync_frames, 1);
        feed_solid_rgb565(&mut p, 800, 480, 0xF800, 1);
        let mut buf = vec![0u8; 1536008];
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 800 * 480 * 4);
        assert_eq!(&buf[8..12], &[0xFF, 0, 0, 0xFF]);
    }

    /// Release-mode timing: a full 800x480 RGB565->RGBA `render_into`
    /// must complete in under 1 ms. Debug builds are far slower, so this
    /// only runs under `--release`. Best of five runs: one run can catch
    /// scheduling noise when the suite runs tests in parallel, and the
    /// fastest run is what the code itself costs.
    #[test]
    #[cfg(not(debug_assertions))]
    fn full_frame_render_into_is_fast() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 800, 480, 0x1234, 1);
        let mut buf = vec![0u8; 1536008];
        // Warm once (page faults, allocator, LUT build), then time the
        // real call.
        assert!(p.render_into(&mut buf) > 0);
        let mut best = std::time::Duration::MAX;
        let mut n = 0;
        for _ in 0..5 {
            p.on_input("redraw");
            let start = std::time::Instant::now();
            n = p.render_into(&mut buf);
            best = best.min(start.elapsed());
        }
        assert_eq!(n, 8 + 800 * 480 * 4);
        assert!(
            best.as_micros() < 1000,
            "full 800x480 render_into took {:?} at best, target <1 ms",
            best
        );
    }
}
