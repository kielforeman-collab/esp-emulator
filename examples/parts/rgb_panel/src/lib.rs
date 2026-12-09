//! Virtual parallel-RGB LCD panel: a `.wasm` part that holds a native-format
//! framebuffer, tracks disjoint dirty rows in a bitset, and writes RGBA bands
//! zero-copy into the shared buffer via `Device::render_into`.
//!
//! Modelled on `dsi_panel` (same 8-byte band header, same `rgba-rows`
//! layout, same RGB565 LUT), but for an LCD_CAM RGB stream instead of a
//! MIPI-DSI DPI stream:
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
//! - `DpiRows` are diffed against the framebuffer (`src != dst`): only rows
//!   whose bytes actually changed get a dirty bit, so identical re-sends
//!   cost zero redraws.
//! - `render_into` emits one contiguous dirty run per call (bridging gaps of
//!   at most 2 clean rows), capped to the buffer, converting only those rows
//!   from RGB565/BGR888 to RGBA with a direct 64 KiB lookup table (RGB565)
//!   or a byte shuffle (BGR888). A full 800x480 redraw fits in one call
//!   against the 1.5 MiB + 8 B buffer.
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

/// Board settings, by name. Defaults: 800x480, FORMAT 1 (RGB565_LE),
/// BL 2, VSYNC 40 — the CrowPanel 7.0-inch HMI (Elecrow wiki).
const W: &str = "W";
const H: &str = "H";
const FORMAT: &str = "FORMAT";
const BL: &str = "BL";
const VSYNC: &str = "VSYNC";

/// What `render_into` writes before the rows: the first row, how many rows,
/// and the panel's width and height, each 16 bits, little-endian. Same
/// layout as `dsi_panel` / `co5300` (`format=rgba-rows`).
const HEADER: usize = 8;

/// Bytes per pixel of the incoming RGB format.
const BPP_RGB565: usize = 2;
const BPP_BGR888: usize = 3;

/// A `DpiFormat` we refuse: zero, over 4096 in either dimension, or a
/// framebuffer over 32 MiB (the WASM native cap is 64 MiB).
const MAX_DIM: u32 = 4096;
const MAX_FB_BYTES: usize = 32 * 1024 * 1024;

/// Rows bridged across when extending a dirty run: anti-aliased text leaves
/// 1–2 clean rows inside a changed block, and emitting them as part of the
/// band is cheaper than a second `render` call. Larger clean regions are
/// skipped.
const MAX_BRIDGE: usize = 2;

/// Opaque black, as the RGBA word the band writer stores: bytes
/// `R=0, G=0, B=0, A=0xFF` on a little-endian machine.
const BLACK_RGBA: u32 = 0xFF00_0000;

/// 5-bit channel expanded to 8 bits: `(v * 255) / 31`.
const fn expand5() -> [u8; 32] {
    let mut t = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        t[i] = ((i * 255) / 31) as u8;
        i += 1;
    }
    t
}

/// 6-bit channel expanded to 8 bits: `(v * 255) / 63`.
const fn expand6() -> [u8; 64] {
    let mut t = [0u8; 64];
    let mut i = 0;
    while i < 64 {
        t[i] = ((i * 255) / 63) as u8;
        i += 1;
    }
    t
}

const R5: [u8; 32] = expand5();
const G6: [u8; 64] = expand6();
const B5: [u8; 32] = expand5();

/// Direct RGB565 -> packed RGBA lookup table (256 KiB), built once on first
/// use: one table read per pixel beats three channel lookups plus shifts,
/// and the table stays hot in L2 across a whole frame. Built lazily so a
/// BGR888-only panel never pays for it.
static RGB565_TO_RGBA: std::sync::OnceLock<Box<[u32; 65536]>> = std::sync::OnceLock::new();

fn rgb565_lut() -> &'static [u32; 65536] {
    RGB565_TO_RGBA.get_or_init(|| {
        let mut lut = Box::new([0u32; 65536]);
        for (i, w) in lut.iter_mut().enumerate() {
            let v = i as u16;
            *w = 0xFF00_0000u32
                | (B5[(v & 0x1F) as usize] as u32) << 16
                | (G6[((v >> 5) & 0x3F) as usize] as u32) << 8
                | R5[((v >> 11) & 0x1F) as usize] as u32;
        }
        lut
    })
}

fn dpi_format_name(format: i32) -> &'static str {
    if format == DpiPixelFormat::Rgb565Le as i32 {
        "rgb565"
    } else if format == DpiPixelFormat::Bgr888 as i32 {
        "bgr888"
    } else {
        "unknown"
    }
}

fn dpi_format_bpp(format: i32) -> Option<usize> {
    if format == DpiPixelFormat::Rgb565Le as i32 {
        Some(BPP_RGB565)
    } else if format == DpiPixelFormat::Bgr888 as i32 {
        Some(BPP_BGR888)
    } else {
        None
    }
}

/// The level bit for a GPIO pin number, or 0 for a pin number that does not
/// fit in a `u64` level mask.
fn bit(pin: u32) -> u64 {
    1u64.checked_shl(pin).unwrap_or(0)
}

pub struct RgbPanel {
    width: u32,
    height: u32,
    /// Incoming pixel format (`DpiPixelFormat` value): RGB565_LE or BGR888.
    dpi_format: i32,
    /// Backlight line (board pin `BL`, default GPIO2): low renders black.
    /// Defaults to on, so a firmware that never drives BL still shows.
    backlight: bool,
    streaming: bool,
    /// Backlight GPIO (board pin `BL`, default 2 on the CrowPanel).
    bl: u32,
    /// VSYNC GPIO (board pin `VSYNC`, default 40 on the CrowPanel).
    vsync: u32,
    /// Previous pin levels, for VSYNC rising-edge detection.
    prev_levels: u64,
    /// VSYNC rising edges seen (the frame rate, once per frame).
    vsync_frames: u64,
    /// Framebuffer in the incoming RGB format (768 KiB at 800x480 RGB565).
    /// Empty until the first `DpiFormat` allocates it.
    fb: Vec<u8>,
    /// One bit per row: set when the row's bytes changed since the last
    /// `render_into` emitted it.
    dirty: Vec<u64>,
    /// `DpiFormat` / `DpiRows` events seen.
    formats: u64,
    rows_events: u64,
    /// Distinct frames seen (`DpiRows.frame` values), for `state`.
    frames: u64,
    last_frame: u64,
}

impl Default for RgbPanel {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            dpi_format: DpiPixelFormat::Rgb565Le as i32,
            backlight: true,
            streaming: false,
            bl: 2,
            vsync: 40,
            prev_levels: bit(2),
            vsync_frames: 0,
            fb: Vec::new(),
            dirty: Vec::new(),
            formats: 0,
            rows_events: 0,
            frames: 0,
            last_frame: u64::MAX,
        }
    }
}

impl RgbPanel {
    fn bpp(&self) -> usize {
        dpi_format_bpp(self.dpi_format).unwrap_or(BPP_RGB565)
    }

    fn is_dirty(&self, row: usize) -> bool {
        row < self.height as usize && (self.dirty[row / 64] >> (row % 64)) & 1 == 1
    }

    fn mark_dirty(&mut self, row: usize) {
        if row < self.height as usize {
            self.dirty[row / 64] |= 1u64 << (row % 64);
        }
    }

    fn mark_all_dirty(&mut self) {
        // No DpiFormat yet: the dirty bitset is still empty, so there is
        // nothing to mark. The browser demo sends "redraw" the moment the
        // part attaches, before the firmware boots — indexing the empty
        // bitset here panicked in dsi_panel, which in wasm is the
        // "unreachable" trap that killed the part and left the canvas
        // blank for the run. (is_dirty / clear_dirty only run from
        // render_into, which returns early while the framebuffer — and the
        // bitset — is unallocated.)
        if self.dirty.is_empty() {
            return;
        }
        for row in 0..self.height as usize {
            self.dirty[row / 64] |= 1u64 << (row % 64);
        }
    }

    fn clear_dirty(&mut self, from: usize, count: usize) {
        for row in from..(from + count).min(self.height as usize) {
            self.dirty[row / 64] &= !(1u64 << (row % 64));
        }
    }

    fn first_dirty(&self) -> Option<usize> {
        for (word_idx, &word) in self.dirty.iter().enumerate() {
            if word != 0 {
                let row = word_idx * 64 + word.trailing_zeros() as usize;
                if row < self.height as usize {
                    return Some(row);
                }
            }
        }
        None
    }

    /// Convert `count` framebuffer rows starting at `start` into `out` as
    /// packed RGBA words. `out` holds exactly `count * width * 4` bytes.
    /// Chunk iterators (no per-pixel bounds checks) plus the direct 64 KiB
    /// LUT: a full 800x480 frame measures under the 1 ms target in release
    /// (see `full_frame_render_into_is_fast`).
    fn convert_rows(&self, start: usize, count: usize, out: &mut [u8]) {
        let width = self.width as usize;
        let bpp = self.bpp();
        for row in 0..count {
            let src_row = &self.fb[(start + row) * width * bpp..(start + row + 1) * width * bpp];
            let dst_row = &mut out[row * width * 4..(row + 1) * width * 4];
            if self.dpi_format == DpiPixelFormat::Rgb565Le as i32 {
                let lut = rgb565_lut();
                for (dst, px) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(2)) {
                    let v = u16::from_le_bytes([px[0], px[1]]);
                    dst.copy_from_slice(&lut[v as usize].to_le_bytes());
                }
            } else {
                // BGR888: bytes on the wire are blue, green, red.
                for (dst, px) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(3)) {
                    let word = 0xFF00_0000u32
                        | (px[0] as u32) << 16
                        | (px[1] as u32) << 8
                        | px[2] as u32;
                    dst.copy_from_slice(&word.to_le_bytes());
                }
            }
        }
    }

    fn apply_format(&mut self, f: &DpiFormat) {
        self.formats += 1;
        self.streaming = f.streaming;
        let Some(bpp) = dpi_format_bpp(f.format) else { return };
        if f.width == 0 || f.height == 0 || f.width > MAX_DIM || f.height > MAX_DIM {
            return;
        }
        let Some(size) = (f.width as usize)
            .checked_mul(f.height as usize)
            .and_then(|n| n.checked_mul(bpp))
        else {
            return;
        };
        if size > MAX_FB_BYTES {
            return;
        }
        if self.fb.is_empty()
            || f.width != self.width
            || f.height != self.height
            || f.format != self.dpi_format
        {
            self.width = f.width;
            self.height = f.height;
            self.dpi_format = f.format;
            // Zeroed: shrinking must leave no stale pixels behind.
            self.fb = vec![0u8; size];
            self.dirty = vec![0u64; (f.height as usize).div_ceil(64)];
            self.mark_all_dirty();
        }
        // `streaming == false` keeps the framebuffer: what the glass shows
        // when the stream stops is the panel's business, and it is the last
        // frame, not a blank screen.
    }

    fn apply_rows(&mut self, r: &DpiRows) {
        self.rows_events += 1;
        if r.frame != self.last_frame {
            self.frames += 1;
            self.last_frame = r.frame;
        }
        if self.fb.is_empty() {
            return; // No format yet: nowhere to put rows.
        }
        let bpp = self.bpp();
        let width = self.width as usize;
        let height = self.height as usize;
        let rows = r.rows as usize;
        let y = r.y as usize;
        // Length check in u64: on wasm32 (32-bit usize) a huge `rows`
        // wraps `rows * width * bpp` to a small number and passes the
        // check, and the slice indexing below then traps the part. The
        // event source is the local core, but a malformed event must
        // never kill the part.
        let expected = r.rows as u64 * width as u64 * bpp as u64;
        if expected != r.pixels.len() as u64 || y >= height || rows == 0 {
            return; // Malformed chunk: ignore rather than trap.
        }
        let rows = rows.min(height - y);
        for i in 0..rows {
            let row = y + i;
            let src = &r.pixels[i * width * bpp..(i + 1) * width * bpp];
            let dst = &mut self.fb[row * width * bpp..(row + 1) * width * bpp];
            if src != dst {
                dst.copy_from_slice(src);
                self.mark_dirty(row);
            }
        }
    }
}

impl Device for RgbPanel {
    const NAME: &'static str = "rgb_panel";
    const ON_MESSAGE: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        let pin = |name: &str| config.pins.get(name).copied();
        self.width = pin(W).unwrap_or(800);
        self.height = pin(H).unwrap_or(480);
        // An unknown FORMAT pin is ignored, like an unknown format in a
        // DpiFormat event: the pre-boot hint must never leave the panel
        // in a state its own `bpp()` does not understand.
        self.dpi_format = pin(FORMAT)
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
            Some(lcd_event::What::Format(f)) => self.apply_format(f),
            Some(lcd_event::What::Rows(r)) => self.apply_rows(r),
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
            self.mark_all_dirty();
        }
        self.prev_levels = levels;
    }

    /// Mark the whole screen dirty, so a reconnecting viewer gets the
    /// current static frame on its next `render`.
    fn on_input(&mut self, name: &str) {
        if name == "redraw" {
            self.mark_all_dirty();
        }
    }

    fn state(&self) -> Option<State> {
        Some(
            State::new()
                .set("backlight", self.backlight)
                .set("streaming", self.streaming)
                .set("width", self.width)
                .set("height", self.height)
                .set("format", "rgba-rows")
                .set("dpi_format", dpi_format_name(self.dpi_format))
                .set("frames", self.frames)
                .set("rows_events", self.rows_events)
                .set("vsync_frames", self.vsync_frames),
        )
    }

    /// Write one dirty band straight into `buf`: the 8-byte header, then
    /// `count * width * 4` RGBA bytes. Returns 0 when the screen is still
    /// (nothing dirty) or no `DpiFormat` has arrived yet. When the
    /// backlight is off the band is opaque black instead of converted
    /// pixels.
    fn render_into(&mut self, buf: &mut [u8]) -> usize {
        if self.fb.is_empty() || buf.len() <= HEADER {
            return 0;
        }
        let width = self.width as usize;
        let height = self.height as usize;
        let Some(start) = self.first_dirty() else { return 0 };
        let max_rows = (buf.len() - HEADER) / (width * 4);
        if max_rows == 0 {
            return 0;
        }
        // Extend across contiguous dirty rows, bridging gaps of at most
        // `MAX_BRIDGE` clean rows when a dirty row follows, and stop at the
        // buffer's row budget.
        let mut end = start + 1;
        while end < height && end - start < max_rows {
            if self.is_dirty(end) {
                end += 1;
                continue;
            }
            let mut look = end;
            while look < height && look - end < MAX_BRIDGE && !self.is_dirty(look) {
                look += 1;
            }
            if look < height && self.is_dirty(look) && look - start < max_rows {
                end = look + 1;
            } else {
                break;
            }
        }
        let count = (end - start).min(max_rows);
        for (i, v) in [start as u16, count as u16, self.width as u16, self.height as u16]
            .iter()
            .enumerate()
        {
            buf[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
        }
        let out = &mut buf[HEADER..HEADER + count * width * 4];
        if !self.backlight {
            for chunk in out.chunks_exact_mut(4) {
                chunk.copy_from_slice(&BLACK_RGBA.to_le_bytes());
            }
        } else {
            self.convert_rows(start, count, out);
        }
        self.clear_dirty(start, count);
        HEADER + count * width * 4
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
            what: Some(lcd_event::What::Rows(DpiRows { frame, y, rows, pixels })),
        }
    }

    /// Feed a whole frame of one repeated RGB565 pixel value.
    fn feed_solid_rgb565(p: &mut RgbPanel, width: u32, height: u32, pixel: u16, frame: u64) {
        p.on_lcd_event(&format_event(width, height, DpiPixelFormat::Rgb565Le as i32), 0);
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
        assert_eq!((p.width, p.height, p.bl, p.vsync), (800, 480, 2, 40));
    }

    #[test]
    fn full_frame_renders_in_one_call_with_exact_pixels() {
        let mut p = configured();
        // Pure red, green, blue in the first three pixels; the rest black.
        p.on_lcd_event(&format_event(800, 480, DpiPixelFormat::Rgb565Le as i32), 0);
        let mut pixels = vec![0u8; 800 * 480 * 2];
        pixels[0..2].copy_from_slice(&0xF800u16.to_le_bytes());
        pixels[2..4].copy_from_slice(&0x07E0u16.to_le_bytes());
        pixels[4..6].copy_from_slice(&0x001Fu16.to_le_bytes());
        p.on_lcd_event(&rows_event(1, 0, 480, pixels), 0);
        let mut buf = vec![0u8; 1536008];
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 800 * 480 * 4);
        assert_eq!(header(&buf), (0, 480, 800, 480));
        // RGBA bytes, in memory order: R, G, B, A.
        assert_eq!(&buf[8..12], &[0xFF, 0, 0, 0xFF]); // red
        assert_eq!(&buf[12..16], &[0, 0xFF, 0, 0xFF]); // green
        assert_eq!(&buf[16..20], &[0, 0, 0xFF, 0xFF]); // blue
        assert_eq!(&buf[20..24], &[0, 0, 0, 0xFF]); // black
        assert_eq!(p.render_into(&mut buf), 0, "still screen costs nothing");
        let state = p.state().unwrap();
        assert_eq!(state.get("format"), Some("rgba-rows"));
        assert_eq!(state.get("dpi_format"), Some("rgb565"));
        assert_eq!(state.get("backlight"), Some("true"));
        assert_eq!(state.get("frames"), Some("1"));
    }

    #[test]
    fn bgr888_pixels_convert_to_rgba() {
        let mut p = configured();
        p.on_lcd_event(&format_event(4, 1, DpiPixelFormat::Bgr888 as i32), 0);
        // One pixel: wire bytes B=10, G=20, R=30.
        p.on_lcd_event(&rows_event(1, 0, 1, vec![10, 20, 30, 0, 0, 0, 0, 0, 0, 0, 0, 0]), 0);
        let mut buf = vec![0u8; 1536008];
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 4 * 4);
        assert_eq!(header(&buf), (0, 1, 4, 1));
        assert_eq!(&buf[8..12], &[30, 20, 10, 0xFF]);
        let state = p.state().unwrap();
        assert_eq!(state.get("dpi_format"), Some("bgr888"));
    }

    #[test]
    fn disjoint_dirty_rows_emit_two_small_bands() {
        let mut p = configured();
        // Only rows 0..40 and 440..480 change; the middle stays black.
        p.on_lcd_event(&format_event(800, 480, DpiPixelFormat::Rgb565Le as i32), 0);
        let white_row = vec![0xFFu8; 800 * 2];
        let mut top = Vec::new();
        let mut bottom = Vec::new();
        for _ in 0..40 {
            top.extend_from_slice(&white_row);
            bottom.extend_from_slice(&white_row);
        }
        p.on_lcd_event(&rows_event(1, 0, 40, top), 0);
        p.on_lcd_event(&rows_event(1, 440, 40, bottom), 0);
        let mut buf = vec![0u8; 1536008];
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 800 * 480 * 4, "first render is the full screen");
        // Now change only the two strips again (identical pixels are a
        // no-op, so use a different value) and watch the bands.
        let grey_row = vec![0x7Bu8; 800 * 2];
        let mut top2 = Vec::new();
        let mut bottom2 = Vec::new();
        for _ in 0..40 {
            top2.extend_from_slice(&grey_row);
            bottom2.extend_from_slice(&grey_row);
        }
        p.on_lcd_event(&rows_event(2, 0, 40, top2), 0);
        p.on_lcd_event(&rows_event(2, 440, 40, bottom2), 0);
        let n1 = p.render_into(&mut buf);
        assert_eq!(n1, 8 + 40 * 800 * 4);
        assert_eq!(header(&buf), (0, 40, 800, 480));
        let n2 = p.render_into(&mut buf);
        assert_eq!(n2, 8 + 40 * 800 * 4);
        assert_eq!(header(&buf), (440, 40, 800, 480));
        assert_eq!(p.render_into(&mut buf), 0);
        assert!(n1 + n2 <= 300 * 1024, "two 40-row bands total {} bytes", n1 + n2);
    }

    #[test]
    fn small_buffer_drains_in_bands_to_zero() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 800, 480, 0xFFFF, 1);
        // 10 rows a call: 48 calls to drain 480 rows, then 0.
        let mut buf = vec![0u8; 8 + 10 * 800 * 4];
        let mut calls = 0;
        let mut rows_seen = 0;
        loop {
            let n = p.render_into(&mut buf);
            if n == 0 {
                break;
            }
            let (first, count, w, h) = header(&buf);
            assert_eq!((w, h), (800, 480));
            assert_eq!(n, 8 + count as usize * 800 * 4);
            assert_eq!(first as usize, rows_seen);
            rows_seen += count as usize;
            calls += 1;
            assert!(calls <= 60, "banding did not drain");
        }
        assert_eq!((calls, rows_seen), (48, 480));
    }

    #[test]
    fn full_1080p_frame_bands_in_six_calls() {
        // The 1.5 MiB buffer fits 200 rows of a 1920-wide frame, so a
        // 1080-row frame drains in 5 full bands of 200 plus a final 80.
        let mut p = configured();
        feed_solid_rgb565(&mut p, 1920, 1080, 0xFFFF, 1);
        let mut buf = vec![0u8; 1536008];
        let max_rows = (buf.len() - 8) / (1920 * 4);
        assert_eq!(max_rows, 200);
        let mut calls = 0;
        let mut rows_seen = 0;
        loop {
            let n = p.render_into(&mut buf);
            if n == 0 {
                break;
            }
            let (first, count, w, h) = header(&buf);
            assert_eq!((w, h), (1920, 1080));
            assert_eq!(n, 8 + count as usize * 1920 * 4);
            assert_eq!(first as usize, rows_seen);
            rows_seen += count as usize;
            calls += 1;
            assert!(calls <= 8, "banding did not drain");
        }
        assert_eq!((calls, rows_seen), (6, 1080));
    }

    #[test]
    fn identical_rows_set_no_dirty_bits() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 800, 480, 0x1234, 1);
        let mut buf = vec![0u8; 1536008];
        assert!(p.render_into(&mut buf) > 0);
        assert_eq!(p.render_into(&mut buf), 0);
        // Re-send the identical frame: no dirty bits, no render.
        feed_solid_rgb565(&mut p, 800, 480, 0x1234, 2);
        assert_eq!(p.render_into(&mut buf), 0);
        assert_eq!(p.state().unwrap().get("frames"), Some("2"));
    }

    #[test]
    fn format_change_reallocates_zeroed_and_marks_all_dirty() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 640, 480, 0xFFFF, 1);
        assert_eq!((p.width, p.height), (640, 480));
        let mut buf = vec![0u8; 1536008];
        assert!(p.render_into(&mut buf) > 0);
        p.on_lcd_event(&format_event(800, 480, DpiPixelFormat::Rgb565Le as i32), 0);
        assert_eq!((p.width, p.height), (800, 480));
        // Zeroed buffer: the first pixel of the new frame is black, and the
        // whole screen is dirty again.
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 800 * 480 * 4);
        assert_eq!(&buf[8..12], &[0, 0, 0, 0xFF]);
        // Shrink: no stale pixels.
        p.on_lcd_event(&format_event(320, 240, DpiPixelFormat::Rgb565Le as i32), 0);
        assert_eq!((p.width, p.height), (320, 240));
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 320 * 240 * 4);
        // Invalid dimensions are ignored, geometry unchanged.
        for (w, h) in [(0, 240), (320, 0), (5000, 240), (320, 5000)] {
            p.on_lcd_event(&format_event(w, h, DpiPixelFormat::Rgb565Le as i32), 0);
            assert_eq!((p.width, p.height), (320, 240), "dims {w}x{h} must be ignored");
        }
        // Unknown pixel format is ignored too.
        p.on_lcd_event(&format_event(320, 240, 99), 0);
        assert_eq!(p.dpi_format, DpiPixelFormat::Rgb565Le as i32);
    }

    #[test]
    fn huge_rows_cannot_wrap_the_length_check() {
        // On wasm32 a rows value of 2^26 with width 800 and bpp 2 wraps
        // `rows * width * bpp` to exactly 0 in 32-bit arithmetic, so the
        // old length check passed on an empty payload and the slice
        // indexing below it trapped the part. The u64 check must reject
        // it on every target, without panicking, leaving the frame
        // untouched.
        let mut p = configured();
        feed_solid_rgb565(&mut p, 800, 480, 0x1234, 1);
        let mut buf = vec![0u8; 1536008];
        assert!(p.render_into(&mut buf) > 0, "first frame renders");
        p.on_lcd_event(&rows_event(1, 0, 1 << 26, vec![]), 0);
        assert_eq!(p.render_into(&mut buf), 0, "framebuffer must be untouched");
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
        assert_eq!(p.dpi_format, DpiPixelFormat::Rgb565Le as i32);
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
        assert_eq!(&buf[8..12], &[0xFF, 0, 0, 0xFF], "backlight on restores held pixels");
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
    fn streaming_off_keeps_the_last_frame() {
        let mut p = configured();
        feed_solid_rgb565(&mut p, 800, 480, 0x001F, 1);
        let mut buf = vec![0u8; 1536008];
        assert!(p.render_into(&mut buf) > 0);
        p.on_lcd_event(
            &LcdEvent {
                what: Some(lcd_event::What::Format(DpiFormat {
                    streaming: false,
                    width: 800,
                    height: 480,
                    format: DpiPixelFormat::Rgb565Le as i32,
                })),
            },
            0,
        );
        assert!(!p.streaming);
        p.on_input("redraw");
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 800 * 480 * 4);
        assert_eq!(&buf[8..12], &[0, 0, 0xFF, 0xFF], "last frame kept");
    }

    #[test]
    fn redraw_before_format_is_safe() {
        // The browser demo sends "redraw" the moment the part attaches,
        // before the firmware has booted and sent its first DpiFormat.
        // That used to panic in dsi_panel: mark_all_dirty indexed the
        // still-empty dirty bitset and the wasm instance trapped
        // ("unreachable"), leaving the canvas blank for the whole run.
        let mut p = configured();
        p.on_input("redraw");
        p.on_input("redraw");
        feed_solid_rgb565(&mut p, 800, 480, 0x07E0, 1);
        let mut buf = vec![0u8; 1536008];
        let n = p.render_into(&mut buf);
        assert_eq!(n, 8 + 800 * 480 * 4);
        assert_eq!(&buf[8..12], &[0, 0xFF, 0, 0xFF]);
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
