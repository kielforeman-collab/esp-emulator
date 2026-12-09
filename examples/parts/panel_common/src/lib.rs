//! Shared core for the DPI display panels (`dsi_panel` and `rgb_panel`).
//!
//! The two panels were ~70% duplicated code: the expand tables, the
//! RGB565 lookup table, the `dpi_format_*` helpers, the dirty-bitset
//! methods, `convert_rows`, `apply_format`, `apply_rows`, and the
//! `render_into` band logic were near-verbatim copies — and the duplication
//! had already caused a repeated bug (the empty-bitset panic on
//! `mark_all_dirty` before the first `DpiFormat` was fixed in `dsi_panel`,
//! then had to be fixed again in `rgb_panel`). This crate holds that
//! shared core once, as `PanelCore`: a native-format framebuffer, a
//! per-row dirty bitset, and zero-copy RGBA band emission.
//!
//! What stays in each panel (deliberately *not* shared):
//! - `dsi_panel`: the DSI event source (`DsiEvent`), the DCS command
//!   channel (SLPIN/SLPOUT/DISPOFF/DISPON), the VC claim, and the
//!   `on`/`asleep` state that blanks the band.
//! - `rgb_panel`: the LCD_CAM event source (`LcdEvent`), the backlight
//!   and VSYNC pin watching (BL low blanks the band, VSYNC edges are
//!   counted), and the `lcd` claim.
//!
//! Behaviour contract (same as the two panels had before the split):
//! - `DpiRows` are diffed against the framebuffer (`src != dst`): only
//!   rows whose bytes actually changed get a dirty bit.
//! - `render_band` emits one contiguous dirty run per call (bridging gaps
//!   of at most 2 clean rows), capped to the buffer, converting only those
//!   rows from RGB565/BGR888 to RGBA with a direct 64 KiB lookup table
//!   (RGB565) or a byte shuffle (BGR888). The band layout is the 8-byte
//!   header (first row, row count, width, height, each 16 bits,
//!   little-endian) followed by `count * width * 4` RGBA bytes — the same
//!   `rgba-rows` layout as `co5300`.
//! - `streaming == false` keeps the framebuffer: what the glass shows
//!   when the stream stops is the last frame, not a blank screen.
//! - A malformed `DpiRows` (length mismatch, `y` past the bottom, zero
//!   rows) is ignored, never a trap — the u64 length check matters on
//!   wasm32, where a 32-bit `rows * width * bpp` can wrap.
//! - `mark_all_dirty` before the first `DpiFormat` is a no-op: the dirty
//!   bitset is still empty, and indexing it used to trap the wasm part.

use esp_part::prelude::*;

/// What `render_band` writes before the rows: the first row, how many
/// rows, and the panel's width and height, each 16 bits, little-endian.
/// Same layout as `co5300` (`format=rgba-rows`).
pub const HEADER: usize = 8;

/// Bytes per pixel of the incoming DPI format.
pub const BPP_RGB565: usize = 2;
pub const BPP_BGR888: usize = 3;

/// A `DpiFormat` we refuse: zero, over 4096 in either dimension, or a
/// framebuffer over 32 MiB (the WASM native cap is 64 MiB).
pub const MAX_DIM: u32 = 4096;
pub const MAX_FB_BYTES: usize = 32 * 1024 * 1024;

/// Rows bridged across when extending a dirty run: anti-aliased text
/// leaves 1–2 clean rows inside a changed block, and emitting them as
/// part of the band is cheaper than a second `render` call. Larger clean
/// regions are skipped.
pub const MAX_BRIDGE: usize = 2;

/// Opaque black, as the RGBA word the band writer stores: bytes
/// `R=0, G=0, B=0, A=0xFF` on a little-endian machine.
pub const BLACK_RGBA: u32 = 0xFF00_0000;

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

/// Direct RGB565 -> packed RGBA lookup table (256 KiB), built once on
/// first use: one table read per pixel beats three channel lookups plus
/// shifts, and the table stays hot in L2 across a whole frame. Built
/// lazily so a BGR888-only panel never pays for it.
static RGB565_TO_RGBA: std::sync::OnceLock<Box<[u32; 65536]>> = std::sync::OnceLock::new();

pub fn rgb565_lut() -> &'static [u32; 65536] {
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

pub fn dpi_format_name(format: i32) -> &'static str {
    if format == DpiPixelFormat::Rgb565Le as i32 {
        "rgb565"
    } else if format == DpiPixelFormat::Bgr888 as i32 {
        "bgr888"
    } else {
        "unknown"
    }
}

pub fn dpi_format_bpp(format: i32) -> Option<usize> {
    if format == DpiPixelFormat::Rgb565Le as i32 {
        Some(BPP_RGB565)
    } else if format == DpiPixelFormat::Bgr888 as i32 {
        Some(BPP_BGR888)
    } else {
        None
    }
}

/// The shared panel core: native-format framebuffer, per-row dirty
/// bitset, and the format/rows/band machinery. A panel owns one and adds
/// only its event source and its blanking semantics on top.
///
/// `width` / `height` / `dpi_format` are the *pre-boot hint* from the
/// board pins until the first `DpiFormat` arrives, then the geometry the
/// stream actually carries. The framebuffer is empty until that first
/// `DpiFormat` allocates it.
pub struct PanelCore {
    pub width: u32,
    pub height: u32,
    /// Incoming pixel format (`DpiPixelFormat` value): RGB565_LE or BGR888.
    pub dpi_format: i32,
    pub streaming: bool,
    /// Framebuffer in the incoming DPI format. Empty until the first
    /// `DpiFormat` allocates it.
    fb: Vec<u8>,
    /// One bit per row: set when the row's bytes changed since the last
    /// `render_band` emitted it.
    dirty: Vec<u64>,
    /// `DpiFormat` / `DpiRows` events seen.
    pub formats: u64,
    pub rows_events: u64,
    /// Distinct frames seen (`DpiRows.frame` values), for `state`.
    pub frames: u64,
    pub last_frame: u64,
}

impl Default for PanelCore {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            dpi_format: DpiPixelFormat::Rgb565Le as i32,
            streaming: false,
            fb: Vec::new(),
            dirty: Vec::new(),
            formats: 0,
            rows_events: 0,
            frames: 0,
            last_frame: u64::MAX,
        }
    }
}

impl PanelCore {
    pub fn bpp(&self) -> usize {
        dpi_format_bpp(self.dpi_format).unwrap_or(BPP_RGB565)
    }

    pub fn is_dirty(&self, row: usize) -> bool {
        row < self.height as usize && (self.dirty[row / 64] >> (row % 64)) & 1 == 1
    }

    pub fn mark_dirty(&mut self, row: usize) {
        if row < self.height as usize {
            self.dirty[row / 64] |= 1u64 << (row % 64);
        }
    }

    pub fn mark_all_dirty(&mut self) {
        // No DpiFormat yet: the dirty bitset is still empty, so there is
        // nothing to mark. The browser demo sends "redraw" the moment the
        // part attaches, before the firmware boots — indexing the empty
        // bitset here panicked, which in wasm is the "unreachable" trap
        // that killed the part and left the canvas blank for the run.
        // (is_dirty / clear_dirty only run from render_band, which returns
        // early while the framebuffer — and the bitset — is unallocated.)
        if self.dirty.is_empty() {
            return;
        }
        for row in 0..self.height as usize {
            self.dirty[row / 64] |= 1u64 << (row % 64);
        }
    }

    pub fn clear_dirty(&mut self, from: usize, count: usize) {
        for row in from..(from + count).min(self.height as usize) {
            self.dirty[row / 64] &= !(1u64 << (row % 64));
        }
    }

    pub fn first_dirty(&self) -> Option<usize> {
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
    /// LUT: a full 1280x800 frame measures under the 2 ms target in
    /// release. An index `while` loop measured 4.0 ms and a three-LUT
    /// chunk loop 5.7 ms on the same machine — the iterator form is what
    /// lets the loop vectorize.
    pub fn convert_rows(&self, start: usize, count: usize, out: &mut [u8]) {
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
                    let word =
                        0xFF00_0000u32 | (px[0] as u32) << 16 | (px[1] as u32) << 8 | px[2] as u32;
                    dst.copy_from_slice(&word.to_le_bytes());
                }
            }
        }
    }

    pub fn apply_format(&mut self, f: &DpiFormat) {
        self.formats += 1;
        self.streaming = f.streaming;
        let Some(bpp) = dpi_format_bpp(f.format) else {
            return;
        };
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

    pub fn apply_rows(&mut self, r: &DpiRows) {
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

    /// Write one dirty band straight into `buf`: the 8-byte header, then
    /// `count * width * 4` RGBA bytes. Returns 0 when the screen is still
    /// (nothing dirty) or no `DpiFormat` has arrived yet. When `blank`
    /// is true (panel off, asleep, or backlight off — the panel's own
    /// call) the band is opaque black instead of converted pixels.
    pub fn render_band(&mut self, buf: &mut [u8], blank: bool) -> usize {
        if self.fb.is_empty() || buf.len() <= HEADER {
            return 0;
        }
        let width = self.width as usize;
        let height = self.height as usize;
        let Some(start) = self.first_dirty() else {
            return 0;
        };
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
        for (i, v) in [
            start as u16,
            count as u16,
            self.width as u16,
            self.height as u16,
        ]
        .iter()
        .enumerate()
        {
            buf[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
        }
        let out = &mut buf[HEADER..HEADER + count * width * 4];
        if blank {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn format(width: u32, height: u32, format: i32) -> DpiFormat {
        DpiFormat {
            streaming: true,
            width,
            height,
            format,
        }
    }

    fn rows(frame: u64, y: u32, rows: u32, pixels: Vec<u8>) -> DpiRows {
        DpiRows {
            frame,
            y,
            rows,
            pixels,
        }
    }

    /// Feed a whole frame of one repeated RGB565 pixel value.
    fn feed_solid_rgb565(core: &mut PanelCore, width: u32, height: u32, pixel: u16, frame: u64) {
        core.apply_format(&format(width, height, DpiPixelFormat::Rgb565Le as i32));
        let row = pixel.to_le_bytes();
        let mut pixels = vec![0u8; width as usize * height as usize * 2];
        for chunk in pixels.chunks_exact_mut(2) {
            chunk.copy_from_slice(&row);
        }
        core.apply_rows(&rows(frame, 0, height, pixels));
    }

    fn header(buf: &[u8]) -> (u16, u16, u16, u16) {
        let w = |i: usize| u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]);
        (w(0), w(1), w(2), w(3))
    }

    #[test]
    fn rgb565_lut_has_exact_primary_values() {
        let lut = rgb565_lut();
        // Stored as a little-endian u32 word: bytes in memory are R, G, B, A.
        assert_eq!(lut[0xF800].to_le_bytes(), [0xFF, 0, 0, 0xFF]); // red
        assert_eq!(lut[0x07E0].to_le_bytes(), [0, 0xFF, 0, 0xFF]); // green
        assert_eq!(lut[0x001F].to_le_bytes(), [0, 0, 0xFF, 0xFF]); // blue
        assert_eq!(lut[0x0000].to_le_bytes(), [0, 0, 0, 0xFF]); // black
        assert_eq!(lut[0xFFFF].to_le_bytes(), [0xFF, 0xFF, 0xFF, 0xFF]); // white
                                                                         // Mid-grey 0x8410 (16,32,16): 16*255/31 = 131, 32*255/63 = 129.
        assert_eq!(lut[0x8410].to_le_bytes(), [131, 129, 131, 0xFF]);
    }

    #[test]
    fn dpi_format_helpers_name_known_and_unknown() {
        assert_eq!(dpi_format_name(DpiPixelFormat::Rgb565Le as i32), "rgb565");
        assert_eq!(dpi_format_name(DpiPixelFormat::Bgr888 as i32), "bgr888");
        assert_eq!(dpi_format_name(99), "unknown");
        assert_eq!(dpi_format_bpp(DpiPixelFormat::Rgb565Le as i32), Some(2));
        assert_eq!(dpi_format_bpp(DpiPixelFormat::Bgr888 as i32), Some(3));
        assert_eq!(dpi_format_bpp(99), None);
    }

    #[test]
    fn dirty_bitset_marks_clears_and_finds_first() {
        let mut core = PanelCore::default();
        core.apply_format(&format(128, 200, DpiPixelFormat::Rgb565Le as i32));
        // A fresh format marks everything dirty; drain it, then work the bits.
        let mut buf = vec![0u8; 8 + 200 * 128 * 4];
        assert!(core.render_band(&mut buf, false) > 0);
        assert_eq!(core.first_dirty(), None);
        core.mark_dirty(150);
        core.mark_dirty(3);
        assert!(core.is_dirty(3));
        assert!(core.is_dirty(150));
        assert!(!core.is_dirty(4));
        assert_eq!(core.first_dirty(), Some(3));
        core.clear_dirty(0, 4);
        assert!(!core.is_dirty(3));
        assert_eq!(core.first_dirty(), Some(150));
        // Out-of-range marks are ignored, never a trap.
        core.mark_dirty(200);
        core.mark_dirty(10_000);
        assert_eq!(core.first_dirty(), Some(150));
    }

    #[test]
    fn mark_all_dirty_before_format_is_safe() {
        // The browser demo sends "redraw" the moment the part attaches,
        // before the firmware has booted and sent its first DpiFormat.
        // That used to panic: mark_all_dirty indexed the still-empty
        // dirty bitset and the wasm instance trapped ("unreachable"),
        // leaving the canvas blank for the whole run.
        let mut core = PanelCore::default();
        core.mark_all_dirty();
        core.mark_all_dirty();
        feed_solid_rgb565(&mut core, 128, 64, 0x07E0, 1);
        let mut buf = vec![0u8; 8 + 64 * 128 * 4];
        let n = core.render_band(&mut buf, false);
        assert_eq!(n, 8 + 64 * 128 * 4);
        assert_eq!(&buf[8..12], &[0, 0xFF, 0, 0xFF]);
    }

    #[test]
    fn full_frame_renders_in_one_call_with_exact_pixels() {
        let mut core = PanelCore::default();
        core.apply_format(&format(1280, 800, DpiPixelFormat::Rgb565Le as i32));
        let mut pixels = vec![0u8; 1280 * 800 * 2];
        pixels[0..2].copy_from_slice(&0xF800u16.to_le_bytes());
        pixels[2..4].copy_from_slice(&0x07E0u16.to_le_bytes());
        pixels[4..6].copy_from_slice(&0x001Fu16.to_le_bytes());
        core.apply_rows(&rows(1, 0, 800, pixels));
        let mut buf = vec![0u8; 4194312];
        let n = core.render_band(&mut buf, false);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(header(&buf), (0, 800, 1280, 800));
        assert_eq!(&buf[8..12], &[0xFF, 0, 0, 0xFF]); // red
        assert_eq!(&buf[12..16], &[0, 0xFF, 0, 0xFF]); // green
        assert_eq!(&buf[16..20], &[0, 0, 0xFF, 0xFF]); // blue
        assert_eq!(&buf[20..24], &[0, 0, 0, 0xFF]); // black
        assert_eq!(
            core.render_band(&mut buf, false),
            0,
            "still screen costs nothing"
        );
    }

    #[test]
    fn bgr888_pixels_convert_to_rgba() {
        let mut core = PanelCore::default();
        core.apply_format(&format(4, 1, DpiPixelFormat::Bgr888 as i32));
        // One pixel: wire bytes B=10, G=20, R=30.
        core.apply_rows(&rows(1, 0, 1, vec![10, 20, 30, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        let mut buf = vec![0u8; 4194312];
        let n = core.render_band(&mut buf, false);
        assert_eq!(n, 8 + 4 * 4);
        assert_eq!(header(&buf), (0, 1, 4, 1));
        assert_eq!(&buf[8..12], &[30, 20, 10, 0xFF]);
    }

    #[test]
    fn disjoint_dirty_rows_emit_two_small_bands() {
        let mut core = PanelCore::default();
        core.apply_format(&format(1280, 800, DpiPixelFormat::Rgb565Le as i32));
        let white_row = vec![0xFFu8; 1280 * 2];
        let mut top = Vec::new();
        let mut bottom = Vec::new();
        for _ in 0..40 {
            top.extend_from_slice(&white_row);
            bottom.extend_from_slice(&white_row);
        }
        core.apply_rows(&rows(1, 0, 40, top));
        core.apply_rows(&rows(1, 760, 40, bottom));
        let mut buf = vec![0u8; 4194312];
        let n = core.render_band(&mut buf, false);
        assert_eq!(n, 8 + 1280 * 800 * 4, "first render is the full screen");
        // Now change only the two strips again (identical pixels are a
        // no-op, so use a different value) and watch the bands.
        let grey_row = vec![0x7Bu8; 1280 * 2];
        let mut top2 = Vec::new();
        let mut bottom2 = Vec::new();
        for _ in 0..40 {
            top2.extend_from_slice(&grey_row);
            bottom2.extend_from_slice(&grey_row);
        }
        core.apply_rows(&rows(2, 0, 40, top2));
        core.apply_rows(&rows(2, 760, 40, bottom2));
        let n1 = core.render_band(&mut buf, false);
        assert_eq!(n1, 8 + 40 * 1280 * 4);
        assert_eq!(header(&buf), (0, 40, 1280, 800));
        let n2 = core.render_band(&mut buf, false);
        assert_eq!(n2, 8 + 40 * 1280 * 4);
        assert_eq!(header(&buf), (760, 40, 1280, 800));
        assert_eq!(core.render_band(&mut buf, false), 0);
        assert!(
            n1 + n2 <= 410 * 1024,
            "two 40-row bands total {} bytes",
            n1 + n2
        );
    }

    #[test]
    fn small_buffer_drains_in_bands_to_zero() {
        let mut core = PanelCore::default();
        feed_solid_rgb565(&mut core, 1280, 800, 0xFFFF, 1);
        // 10 rows a call: 80 calls to drain 800 rows, then 0.
        let mut buf = vec![0u8; 8 + 10 * 1280 * 4];
        let mut calls = 0;
        let mut rows_seen = 0;
        loop {
            let n = core.render_band(&mut buf, false);
            if n == 0 {
                break;
            }
            let (first, count, w, h) = header(&buf);
            assert_eq!((w, h), (1280, 800));
            assert_eq!(n, 8 + count as usize * 1280 * 4);
            assert_eq!(first as usize, rows_seen);
            rows_seen += count as usize;
            calls += 1;
            assert!(calls <= 90, "banding did not drain");
        }
        assert_eq!((calls, rows_seen), (80, 800));
    }

    #[test]
    fn full_1080p_frame_bands_to_buffer_limit() {
        let mut core = PanelCore::default();
        feed_solid_rgb565(&mut core, 1920, 1080, 0xFFFF, 1);
        let mut buf = vec![0u8; 4194312];
        let max_rows = (buf.len() - 8) / (1920 * 4);
        let n1 = core.render_band(&mut buf, false);
        assert_eq!(n1, 8 + max_rows * 1920 * 4);
        assert_eq!(header(&buf), (0, max_rows as u16, 1920, 1080));
        let n2 = core.render_band(&mut buf, false);
        assert_eq!(n2, 8 + (1080 - max_rows) * 1920 * 4);
        assert_eq!(
            header(&buf),
            (max_rows as u16, (1080 - max_rows) as u16, 1920, 1080)
        );
        assert_eq!(core.render_band(&mut buf, false), 0);
    }

    #[test]
    fn identical_rows_set_no_dirty_bits() {
        let mut core = PanelCore::default();
        feed_solid_rgb565(&mut core, 1280, 800, 0x1234, 1);
        let mut buf = vec![0u8; 4194312];
        assert!(core.render_band(&mut buf, false) > 0);
        assert_eq!(core.render_band(&mut buf, false), 0);
        // Re-send the identical frame: no dirty bits, no render.
        feed_solid_rgb565(&mut core, 1280, 800, 0x1234, 2);
        assert_eq!(core.render_band(&mut buf, false), 0);
        assert_eq!(core.frames, 2);
    }

    #[test]
    fn format_change_reallocates_zeroed_and_marks_all_dirty() {
        let mut core = PanelCore::default();
        feed_solid_rgb565(&mut core, 640, 480, 0xFFFF, 1);
        assert_eq!((core.width, core.height), (640, 480));
        let mut buf = vec![0u8; 4194312];
        assert!(core.render_band(&mut buf, false) > 0);
        core.apply_format(&format(1280, 800, DpiPixelFormat::Rgb565Le as i32));
        assert_eq!((core.width, core.height), (1280, 800));
        // Zeroed buffer: the first pixel of the new frame is black, and the
        // whole screen is dirty again.
        let n = core.render_band(&mut buf, false);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(&buf[8..12], &[0, 0, 0, 0xFF]);
        // Shrink: no stale pixels.
        core.apply_format(&format(320, 240, DpiPixelFormat::Rgb565Le as i32));
        assert_eq!((core.width, core.height), (320, 240));
        let n = core.render_band(&mut buf, false);
        assert_eq!(n, 8 + 320 * 240 * 4);
        // Invalid dimensions are ignored, geometry unchanged.
        for (w, h) in [(0, 240), (320, 0), (5000, 240), (320, 5000)] {
            core.apply_format(&format(w, h, DpiPixelFormat::Rgb565Le as i32));
            assert_eq!(
                (core.width, core.height),
                (320, 240),
                "dims {w}x{h} must be ignored"
            );
        }
        // Unknown pixel format is ignored too.
        core.apply_format(&format(320, 240, 99));
        assert_eq!(core.dpi_format, DpiPixelFormat::Rgb565Le as i32);
    }

    #[test]
    fn huge_rows_cannot_wrap_the_length_check() {
        // On wasm32 a rows value of 2^26 with width 800 and bpp 2 wraps
        // `rows * width * bpp` to exactly 0 in 32-bit arithmetic, so the
        // old length check passed on an empty payload and the slice
        // indexing below it trapped the part. The u64 check must reject
        // it on every target, without panicking, leaving the frame
        // untouched.
        let mut core = PanelCore::default();
        feed_solid_rgb565(&mut core, 800, 480, 0x1234, 1);
        let mut buf = vec![0u8; 4194312];
        assert!(core.render_band(&mut buf, false) > 0, "first frame renders");
        core.apply_rows(&rows(1, 0, 1 << 26, vec![]));
        assert_eq!(
            core.render_band(&mut buf, false),
            0,
            "framebuffer must be untouched"
        );
    }

    #[test]
    fn blank_band_is_opaque_black_and_keeps_pixels() {
        let mut core = PanelCore::default();
        feed_solid_rgb565(&mut core, 800, 480, 0xF800, 1);
        let mut buf = vec![0u8; 1536008];
        assert!(core.render_band(&mut buf, false) > 0);
        core.mark_all_dirty();
        let n = core.render_band(&mut buf, true);
        assert_eq!(n, 8 + 800 * 480 * 4);
        assert_eq!(&buf[8..12], &[0, 0, 0, 0xFF], "blank band is black");
        // The held pixels survive underneath: un-blank and they come back.
        core.mark_all_dirty();
        let n = core.render_band(&mut buf, false);
        assert_eq!(n, 8 + 800 * 480 * 4);
        assert_eq!(
            &buf[8..12],
            &[0xFF, 0, 0, 0xFF],
            "un-blank restores held pixels"
        );
    }

    #[test]
    fn streaming_off_keeps_the_last_frame() {
        let mut core = PanelCore::default();
        feed_solid_rgb565(&mut core, 1280, 800, 0x001F, 1);
        let mut buf = vec![0u8; 4194312];
        assert!(core.render_band(&mut buf, false) > 0);
        core.apply_format(&DpiFormat {
            streaming: false,
            width: 1280,
            height: 800,
            format: DpiPixelFormat::Rgb565Le as i32,
        });
        assert!(!core.streaming);
        core.mark_all_dirty();
        let n = core.render_band(&mut buf, false);
        assert_eq!(n, 8 + 1280 * 800 * 4);
        assert_eq!(&buf[8..12], &[0, 0, 0xFF, 0xFF], "last frame kept");
    }

    #[test]
    fn rows_before_format_are_counted_but_nowhere_to_go() {
        let mut core = PanelCore::default();
        core.apply_rows(&rows(1, 0, 10, vec![0u8; 10 * 128 * 2]));
        assert_eq!(core.rows_events, 1);
        assert_eq!(core.frames, 1);
        feed_solid_rgb565(&mut core, 128, 64, 0x07E0, 2);
        let mut buf = vec![0u8; 8 + 64 * 128 * 4];
        let n = core.render_band(&mut buf, false);
        assert_eq!(n, 8 + 64 * 128 * 4);
        assert_eq!(&buf[8..12], &[0, 0xFF, 0, 0xFF]);
    }
}
