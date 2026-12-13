//! Virtual MIPI-DSI display panel: a `.wasm` part that holds a native-format
//! framebuffer, tracks disjoint dirty rows in a bitset, and writes RGBA bands
//! zero-copy into the shared buffer via `Device::render_into`.
//!
//! The framebuffer / dirty-bitset / conversion / band core lives in
//! `panel_common` (`PanelCore`) — this part adds only the DSI event source
//! and the DCS sleep/display state on top of it:
//! - Defaults to `on = true, asleep = false`, so a pure-DPI firmware that
//!   sends zero `DsiCommand`s displays immediately once `DpiFormat` /
//!   `DpiRows` arrive (a DPI panel has no reset or display on/off op —
//!   `esp_lcd_panel_reset` and `esp_lcd_panel_disp_on_off` both return
//!   `ESP_ERR_NOT_SUPPORTED` for it).
//! - Size comes from `DpiFormat`, never from commands: board `W`/`H`/`VC`/
//!   `FORMAT` pins are only the pre-boot hint. Omit `pins` completely and
//!   it still works (1280x800, VC 0, RGB565).
//! - `on_input("redraw")` marks the whole screen dirty, so a late-attaching
//!   viewer gets the current static frame on connect.
//!
//! What it does not model: brightness, rotation, TE pin, backlight/reset
//! GPIOs (watched, never required). Reads are answered with zeros by the
//! emulator, as for every part.

use esp_part::prelude::*;
use panel_common::{dpi_format_bpp, dpi_format_name, PanelCore};

/// Board settings, by name (see the plan §5.1). Defaults: 1280x800, VC 0,
/// FORMAT 1 (RGB565_LE).
const W: &str = "W";
const H: &str = "H";
const VC: &str = "VC";
const FORMAT: &str = "FORMAT";

/// DCS opcodes the part honours (only from DCS write data types).
const SLPIN: u8 = 0x10;
const SLPOUT: u8 = 0x11;
const DISPOFF: u8 = 0x28;
const DISPON: u8 = 0x29;

/// DCS write data types (MIPI DSI): short write, short write + 1 param,
/// long write. Any other `dt` (generic writes, reads) is not a DCS command.
const DCS_DT: [u32; 3] = [0x05, 0x15, 0x39];

pub struct DsiPanel {
    /// Shared framebuffer / dirty-bitset / band core.
    core: PanelCore,
    vc: u32,
    /// A pure-DPI panel is always on; only a DCS `DISPOFF` turns it off.
    on: bool,
    /// Only a DCS `SLPIN` puts it to sleep.
    asleep: bool,
    /// `DsiCommand` events seen.
    commands: u64,
}

impl Default for DsiPanel {
    fn default() -> Self {
        Self {
            core: PanelCore::default(),
            vc: 0,
            on: true,
            asleep: false,
            commands: 0,
        }
    }
}

impl DsiPanel {
    fn apply_command(&mut self, cmd: &DsiCommand) {
        self.commands += 1;
        if !DCS_DT.contains(&cmd.dt) {
            return; // Generic writes and reads are not DCS opcodes.
        }
        let Some(&op) = cmd.data.first() else { return };
        let (on, asleep) = match op {
            SLPIN => (self.on, true),
            SLPOUT => (self.on, false),
            DISPOFF => (false, self.asleep),
            DISPON => (true, self.asleep),
            _ => return, // An opcode this panel does not model: ignore it.
        };
        if on != self.on || asleep != self.asleep {
            self.on = on;
            self.asleep = asleep;
            // The glass changes (dark, or the held frame again), so the
            // next render must emit it.
            self.core.mark_all_dirty();
        }
    }
}

impl Device for DsiPanel {
    const NAME: &'static str = "dsi_panel";
    const ON_MESSAGE: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        let pin = |name: &str| config.pins.get(name).copied();
        self.core.width = pin(W).unwrap_or(1280);
        self.core.height = pin(H).unwrap_or(800);
        self.vc = pin(VC).unwrap_or(0);
        // An unknown FORMAT pin is ignored, matching rgb_panel
        // (audit L3): the pre-boot hint must never leave the
        // panel in a state its own `bpp()` does not understand,
        // with `dpi_format_name` reporting "unknown".
        self.core.dpi_format = pin(FORMAT)
            .map(|v| v as i32)
            .filter(|f| dpi_format_bpp(*f).is_some())
            .unwrap_or(DpiPixelFormat::Rgb565Le as i32);
    }

    fn claims(&self) -> Vec<Claim> {
        vec![dsi(self.vc)]
    }

    fn on_dsi_event(&mut self, event: &DsiEvent, _at_ns: u64) {
        match &event.what {
            Some(dsi_event::What::Command(cmd)) => self.apply_command(cmd),
            Some(dsi_event::What::Format(f)) => self.core.apply_format(f),
            Some(dsi_event::What::Rows(r)) => self.core.apply_rows(r),
            None => {}
        }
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
                .set("on", self.on)
                .set("asleep", self.asleep)
                .set("streaming", self.core.streaming)
                .set("width", self.core.width)
                .set("height", self.core.height)
                .set("format", "rgba-rows")
                .set("dpi_format", dpi_format_name(self.core.dpi_format))
                .set("vc", self.vc)
                .set("frames", self.core.frames)
                .set("rows_events", self.core.rows_events),
        )
    }

    /// Write one dirty band straight into `buf` (see
    /// `PanelCore::render_band`). When off or asleep the band is opaque
    /// black instead of converted pixels.
    fn render_into(&mut self, buf: &mut [u8]) -> usize {
        self.core.render_band(buf, !self.on || self.asleep)
    }
}

esp_part::export_part!(DsiPanel, buffer = 4194312);

#[cfg(test)]
mod tests {
    use super::*;

    fn configured() -> DsiPanel {
        let mut p = DsiPanel::default();
        p.configure(&PartConfig {
            pins: [
                ("W".to_string(), 1280),
                ("H".to_string(), 800),
                ("VC".to_string(), 0),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        });
        p
    }

    #[test]
    fn unknown_format_pin_is_ignored_at_configure() {
        // Audit L3: same guard rgb_panel already had.
        let mut p = DsiPanel::default();
        p.configure(&PartConfig {
            pins: [
                ("W".to_string(), 1280),
                ("H".to_string(), 800),
                ("FORMAT".to_string(), 99),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        });
        assert_eq!(p.core.dpi_format, DpiPixelFormat::Rgb565Le as i32);
    }

    fn format_event(width: u32, height: u32, format: i32) -> DsiEvent {
        DsiEvent {
            what: Some(dsi_event::What::Format(DpiFormat {
                streaming: true,
                width,
                height,
                format,
            })),
        }
    }

    fn rows_event(frame: u64, y: u32, rows: u32, pixels: Vec<u8>) -> DsiEvent {
        DsiEvent {
            what: Some(dsi_event::What::Rows(DpiRows {
                frame,
                y,
                rows,
                pixels,
            })),
        }
    }

    /// Feed a whole frame of one repeated RGB565 pixel value.
    fn feed_solid_rgb565(p: &mut DsiPanel, width: u32, height: u32, pixel: u16, frame: u64) {
        p.on_dsi_event(
            &format_event(width, height, DpiPixelFormat::Rgb565Le as i32),
            0,
        );
        let row = pixel.to_le_bytes();
        let mut pixels = vec![0u8; width as usize * height as usize * 2];
        for chunk in pixels.chunks_exact_mut(2) {
            chunk.copy_from_slice(&row);
        }
        p.on_dsi_event(&rows_event(frame, 0, height, pixels), 0);
    }

    fn header(buf: &[u8]) -> (u16, u16, u16, u16) {
        let w = |i: usize| u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]);
        (w(0), w(1), w(2), w(3))
    }

    #[test]
    fn defaults_to_lit_and_claims_vc0() {
        let p = DsiPanel::default();
        assert!(p.on);
        assert!(!p.asleep);
        assert_eq!(p.claims(), vec![dsi(0)]);
        let p = configured();
        assert_eq!((p.core.width, p.core.height, p.vc), (1280, 800, 0));
    }

    #[test]
    fn sleep_and_display_off_emit_black_then_restore() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 1280, 800, 0xF800, 1);
        let mut buf = vec![0u8; 4194312];
        assert!(p.render_into(&mut buf) > 0);
        // SLPIN via a DCS short write (dt 0x05, data [0x10]).
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand {
                    dt: 0x05,
                    data: vec![SLPIN],
                })),
            },
            0,
        );
        assert!(p.asleep);
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(&buf[8..12], &[0, 0, 0, 0xFF], "asleep frame is black");
        // SLPOUT restores the held (red) pixels.
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand {
                    dt: 0x05,
                    data: vec![SLPOUT],
                })),
            },
            0,
        );
        assert!(!p.asleep);
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(
            &buf[8..12],
            &[0xFF, 0, 0, 0xFF],
            "wake restores held pixels"
        );
        // DISPOFF / DISPON behave the same way.
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand {
                    dt: 0x15,
                    data: vec![DISPOFF, 0],
                })),
            },
            0,
        );
        assert!(!p.on);
        let n = p.render_into(&mut buf);
        assert_eq!(&buf[8..12], &[0, 0, 0, 0xFF]);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand {
                    dt: 0x39,
                    data: vec![DISPON],
                })),
            },
            0,
        );
        assert!(p.on);
        assert_eq!(p.render_into(&mut buf), 8 + 1280 * 800 * 4);
        // A generic write carrying 0x11 must NOT be read as SLPOUT...
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand {
                    dt: 0x03,
                    data: vec![SLPOUT],
                })),
            },
            0,
        );
        // ...and an unknown DCS opcode changes nothing.
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand {
                    dt: 0x05,
                    data: vec![0x99],
                })),
            },
            0,
        );
        assert!(!p.asleep && p.on);
        assert_eq!(p.render_into(&mut buf), 0, "no state change, no redraw");
    }

    #[test]
    fn redraw_input_reemits_a_static_screen() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 1280, 800, 0x07E0, 1);
        let mut buf = vec![0u8; 4194312];
        assert!(p.render_into(&mut buf) > 0);
        assert_eq!(p.render_into(&mut buf), 0);
        p.on_input("redraw");
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(header(&buf), (0, 800, 1280, 800));
        assert_eq!(&buf[8..12], &[0, 0xFF, 0, 0xFF]);
        assert_eq!(p.render_into(&mut buf), 0);
        p.on_input("nonsense");
        assert_eq!(p.render_into(&mut buf), 0, "unknown input is ignored");
    }

    #[test]
    fn command_before_format_is_safe() {
        // A DCS command arriving before the first DpiFormat took the same
        // path through mark_all_dirty and trapped the same way.
        let mut p = configured();
        p.on_dsi_event(
            &DsiEvent {
                what: Some(dsi_event::What::Command(DsiCommand {
                    dt: 0x05,
                    data: vec![DISPOFF],
                })),
            },
            0,
        );
        assert!(!p.on);
        feed_solid_rgb565(&mut p, 1280, 800, 0xF800, 1);
        let mut buf = vec![0u8; 4194312];
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(&buf[8..12], &[0, 0, 0, 0xFF], "display off renders black");
    }

    /// Release-mode timing: a full 1280x800 RGB565->RGBA `render_into`
    /// must complete in under 2 ms (plan §6 target). Debug builds are far
    /// slower, so this only runs under `--release`. Best of five runs: one
    /// run can catch scheduling noise when the suite runs tests in
    /// parallel, and the fastest run is what the code itself costs.
    #[test]
    #[cfg(not(debug_assertions))]
    fn full_frame_render_into_is_fast() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 1280, 800, 0x1234, 1);
        let mut buf = vec![0u8; 4194312];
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
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert!(
            best.as_micros() < 2000,
            "full 1280x800 render_into took {:?} at best, target <2 ms",
            best
        );
    }
}
