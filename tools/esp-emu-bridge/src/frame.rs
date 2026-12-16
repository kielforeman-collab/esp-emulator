//! Frame tap + dirty-band encoding for `part display render`.
//!
//! The board model receives complete LCD_CAM / DSI frames (RGB565
//! LE) from esp32sim; the bridge stores the latest raw (Arc-shared
//! with the cosim queue, Phase 3) and converts to RGBA lazily, only
//! when a render poll actually asks — in DSI mode the GUI reads
//! pixels over cosim-tcp and nobody polls, so the old eager
//! per-frame conversion (2.54 ms/frame at 1280x800, 15% of a core
//! at 60 fps) was pure waste. Each render poll diffs against the
//! last frame actually sent, so the reply is the contiguous dirty
//! band the GUI expects (`ok <hex>`: 8-byte header
//! first_row/rows/width/height u16 LE + RGBA rows; `ok` alone =
//! nothing new). See docs/protocol-freeze.md and gui rgb.rs
//! `parse_render_reply`.

use crate::lock::LockPoison;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Frame geometry a guest may program (audit medium 20):
/// nonzero, each axis fits the u16 render-reply header, the
/// checked byte size is under the panel-frame cap, and the
/// pixel slice actually holds the frame. Anything else is
/// dropped whole, never truncated into a plausible frame.
pub fn valid_frame_geometry(width: u32, height: u32, bpp: usize, pixels_len: usize) -> bool {
    if width == 0 || height == 0 || width > u16::MAX as u32 || height > u16::MAX as u32 {
        return false;
    }
    if bpp == 0 || bpp > 4 {
        return false;
    }
    // Cap on pixels (the 32 MiB panel cap at RGB565), so the
    // RGBA form of a cap-sized frame still validates.
    match (width as usize).checked_mul(height as usize) {
        Some(px) => {
            px <= esp_parts_host::MAX_PANEL_FRAME_BYTES / 2
                && px.checked_mul(bpp).is_some_and(|bytes| pixels_len >= bytes)
        }
        None => false,
    }
}
use std::sync::{Arc, Mutex};

/// Latest raw frame, RGB565 LE, shared with the cosim queue.
#[derive(Clone)]
struct RawFrame {
    width: u32,
    height: u32,
    rgb565: Arc<[u8]>,
    seq: u64,
}

#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// RGBA8, width*height*4.
    pub rgba: Vec<u8>,
    /// Monotonic frame sequence from the core.
    pub seq: u64,
}

/// Shared between the emulator thread (board model writes), the
/// control thread (render polls read/diff), and state queries.
pub struct FrameTap {
    latest: Mutex<Option<RawFrame>>,
    /// Last frame handed to the GUI, for dirty-band diffing.
    sent: Mutex<Option<Frame>>,
    redraw: Mutex<bool>,
    pub frames: AtomicU64,
    /// Invalid-geometry drop already named (once).
    geometry_logged: AtomicBool,
}

impl Default for FrameTap {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameTap {
    pub fn new() -> Self {
        FrameTap {
            latest: Mutex::new(None),
            sent: Mutex::new(None),
            redraw: Mutex::new(false),
            frames: AtomicU64::new(0),
            geometry_logged: AtomicBool::new(false),
        }
    }

    /// Board-model entry: one complete RGB565 frame from LCD_CAM.
    pub fn push_rgb565(&self, width: u32, height: u32, rgb565: &[u8]) {
        self.push_rgb565_shared(width, height, Arc::from(rgb565));
    }

    /// Owned/shared entry (DSI scanout): no copy, no conversion
    /// until a render poll asks for pixels.
    pub fn push_rgb565_shared(&self, width: u32, height: u32, rgb565: Arc<[u8]>) {
        if !valid_frame_geometry(width, height, 2, rgb565.len()) {
            if !self.geometry_logged.swap(true, Ordering::SeqCst) {
                eprintln!(
                    "[bridge] frame {width}x{height} with {} pixel bytes refused:                      implausible geometry (further drops not logged)",
                    rgb565.len()
                );
            }
            return;
        }
        let seq = self.frames.fetch_add(1, Ordering::SeqCst) + 1;
        *self.latest.lock_poison() = Some(RawFrame {
            width,
            height,
            rgb565,
            seq,
        });
    }

    pub fn geometry(&self) -> Option<(u32, u32)> {
        self.latest
            .lock_poison()
            .as_ref()
            .map(|f| (f.width, f.height))
    }

    /// `part display input redraw`: next render sends the full frame.
    pub fn request_redraw(&self) {
        *self.redraw.lock_poison() = true;
    }

    /// Forget sent state (guest reset): next render is a full frame.
    pub fn reset(&self) {
        *self.sent.lock_poison() = None;
        *self.redraw.lock_poison() = true;
    }

    /// The `part display render` reply line (without newline).
    pub fn render_reply(&self) -> String {
        let raw = match self.latest.lock_poison().clone() {
            Some(f) => f,
            None => return "ok".to_string(),
        };
        let redraw = std::mem::take(&mut *self.redraw.lock_poison());
        let mut sent = self.sent.lock_poison();
        if !redraw {
            if let Some(prev) = sent.as_ref() {
                if prev.seq == raw.seq {
                    return "ok".to_string();
                }
            }
        }
        // Convert only now, only because a poll asked.
        let latest = Frame {
            width: raw.width,
            height: raw.height,
            rgba: rgb565_to_rgba(raw.width, raw.height, &raw.rgb565),
            seq: raw.seq,
        };
        let band = dirty_band(sent.as_ref(), &latest, redraw);
        *sent = Some(latest);
        match band {
            None => "ok".to_string(),
            Some((_first_row, _rows, bytes)) => format!("ok {}", hex_encode(&bytes)),
        }
    }
}

/// Compute the contiguous dirty band between `prev` (last sent) and
/// `next`. Returns (first_row, rows, header+RGBA bytes) ready for
/// hex encoding, or None when nothing changed. A geometry change
/// or forced redraw sends the full frame.
pub fn dirty_band(
    prev: Option<&Frame>,
    next: &Frame,
    force_full: bool,
) -> Option<(u16, u16, Vec<u8>)> {
    // Header fields are u16: refuse geometry that would
    // truncate, and frames whose RGBA does not match it.
    let (width16, height16) = (
        u16::try_from(next.width).ok()?,
        u16::try_from(next.height).ok()?,
    );
    if !valid_frame_geometry(next.width, next.height, 4, next.rgba.len())
        || next.rgba.len() != next.width as usize * next.height as usize * 4
    {
        return None;
    }
    let row_bytes = next.width as usize * 4;
    let full = |next: &Frame| {
        let mut out = Vec::with_capacity(8 + next.rgba.len());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&height16.to_le_bytes());
        out.extend_from_slice(&width16.to_le_bytes());
        out.extend_from_slice(&height16.to_le_bytes());
        out.extend_from_slice(&next.rgba);
        Some((0, height16, out))
    };
    if force_full {
        return full(next);
    }
    let prev = match prev {
        Some(p) if p.width == next.width && p.height == next.height => p,
        _ => return full(next),
    };
    let mut first: Option<usize> = None;
    let mut last: usize = 0;
    for row in 0..next.height as usize {
        let a = &prev.rgba[row * row_bytes..(row + 1) * row_bytes];
        let b = &next.rgba[row * row_bytes..(row + 1) * row_bytes];
        if a != b {
            if first.is_none() {
                first = Some(row);
            }
            last = row;
        }
    }
    let first = first?;
    let rows = last - first + 1;
    let (first16, rows16) = (u16::try_from(first).ok()?, u16::try_from(rows).ok()?);
    let mut out = Vec::with_capacity(8 + rows * row_bytes);
    out.extend_from_slice(&first16.to_le_bytes());
    out.extend_from_slice(&rows16.to_le_bytes());
    out.extend_from_slice(&width16.to_le_bytes());
    out.extend_from_slice(&height16.to_le_bytes());
    out.extend_from_slice(&next.rgba[first * row_bytes..(last + 1) * row_bytes]);
    Some((first16, rows16, out))
}

/// RGBA8 byte length for a `width`x`height` frame, or `None` on
/// overflow (audit L3: widen before multiplying, checked).
fn rgba_len(width: u32, height: u32) -> Option<usize> {
    (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)
}

pub fn rgb565_to_rgba(width: u32, height: u32, rgb565: &[u8]) -> Vec<u8> {
    // Invalid geometry converts to nothing, never a panic or
    // a guest-sized allocation (audit medium 20).
    if !valid_frame_geometry(width, height, 2, rgb565.len()) {
        return Vec::new();
    }
    let len = rgba_len(width, height).unwrap_or(0);
    let mut out = vec![0u8; len];
    rgb565_to_rgba_into(rgb565, &mut out);
    out
}

/// Iterator form (no per-pixel index arithmetic); AVX2 dispatch
/// as in the GUI converter (Phase 3: 0.16 vs 1.77 ms/frame).
pub fn rgb565_to_rgba_into(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 presence just checked.
            unsafe { rgb565_to_rgba_avx2(src, dst) }
            return;
        }
    }
    rgb565_to_rgba_scalar(src, dst);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn rgb565_to_rgba_avx2(src: &[u8], dst: &mut [u8]) {
    rgb565_to_rgba_scalar(src, dst);
}

// inline(always) (audit H4): called from the AVX2 target-feature
// wrapper above; without it LLVM may not inline across the
// target-feature boundary and silently fall back to baseline.
#[inline(always)]
fn rgb565_to_rgba_scalar(src: &[u8], dst: &mut [u8]) {
    for (px, out) in src
        .as_chunks::<2>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0)
    {
        let v = u16::from_le_bytes(*px) as u32;
        let r = (v >> 11) & 0x1F;
        let g = (v >> 5) & 0x3F;
        let b = v & 0x1F;
        out[0] = ((r << 3) | (r >> 2)) as u8;
        out[1] = ((g << 2) | (g >> 4)) as u8;
        out[2] = ((b << 3) | (b >> 2)) as u8;
        out[3] = 0xFF;
    }
}

pub fn hex_encode(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(data.len() * 2);
    for b in data {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xF) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, fill: u8, seq: u64) -> Frame {
        Frame {
            width: w,
            height: h,
            rgba: vec![fill; (w * h * 4) as usize],
            seq,
        }
    }

    #[test]
    fn rgb565_conversion() {
        // Pure red, green, blue, white in RGB565 LE.
        let px: Vec<u8> = [0xF800u16, 0x07E0, 0x001F, 0xFFFF]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let rgba = rgb565_to_rgba(4, 1, &px);
        assert_eq!(&rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&rgba[4..8], &[0, 255, 0, 255]);
        assert_eq!(&rgba[8..12], &[0, 0, 255, 255]);
        assert_eq!(&rgba[12..16], &[255, 255, 255, 255]);
    }

    #[test]
    fn dirty_band_none_when_unchanged() {
        let a = frame(4, 3, 7, 1);
        let b = frame(4, 3, 7, 2);
        assert!(dirty_band(Some(&a), &b, false).is_none());
    }

    #[test]
    fn dirty_band_contiguous_rows() {
        let a = frame(2, 4, 0, 1);
        let mut b = frame(2, 4, 0, 2);
        // Change rows 1 and 3 only: band must span 1..=3.
        b.rgba[8] = 9;
        b.rgba[3 * 8] = 9;
        let (first, rows, bytes) = dirty_band(Some(&a), &b, false).unwrap();
        assert_eq!((first, rows), (1, 3));
        // Header: first_row, rows, width, height u16 LE.
        assert_eq!(&bytes[..8], &[1, 0, 3, 0, 2, 0, 4, 0]);
        assert_eq!(bytes.len(), 8 + 3 * 2 * 4);
    }

    #[test]
    fn dirty_band_full_on_geometry_change_and_redraw() {
        let a = frame(2, 2, 0, 1);
        let b = frame(4, 2, 0, 2);
        let (first, rows, _) = dirty_band(Some(&a), &b, false).unwrap();
        assert_eq!((first, rows), (0, 2));
        let (first, rows, _) = dirty_band(Some(&b), &b, true).unwrap();
        assert_eq!((first, rows), (0, 2));
        let (first, rows, _) = dirty_band(None, &b, false).unwrap();
        assert_eq!((first, rows), (0, 2));
    }

    #[test]
    fn tap_render_reply_sequence() {
        let tap = FrameTap::new();
        assert_eq!(tap.render_reply(), "ok"); // no frame yet
        tap.push_rgb565(2, 2, &[0x00, 0xF8, 0, 0, 0, 0, 0, 0]);
        let r = tap.render_reply();
        assert!(r.starts_with("ok "));
        // Header hex: first_row=0 rows=2 width=2 height=2.
        assert!(r[3..].starts_with("0000020002000200"), "{r}");
        assert_eq!(tap.render_reply(), "ok"); // same seq, nothing new
        tap.request_redraw();
        assert!(tap.render_reply().starts_with("ok "));
        // Identical new frame: seq advanced but pixels unchanged.
        tap.push_rgb565(2, 2, &[0x00, 0xF8, 0, 0, 0, 0, 0, 0]);
        assert_eq!(tap.render_reply(), "ok");
        assert_eq!(tap.frames.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn rgba_len_checked() {
        // Audit L3.
        assert_eq!(rgba_len(1280, 800), Some(1280 * 800 * 4));
        assert_eq!(rgba_len(0, 800), Some(0));
        assert_eq!(rgba_len(u32::MAX, u32::MAX), None);
    }

    #[test]
    fn implausible_geometry_refused() {
        // Audit medium 20.
        assert!(valid_frame_geometry(1280, 800, 2, 1280 * 800 * 2));
        assert!(!valid_frame_geometry(0, 800, 2, 0));
        assert!(!valid_frame_geometry(1280, 0, 2, 0));
        assert!(!valid_frame_geometry(u32::MAX, u32::MAX, 2, 16));
        assert!(!valid_frame_geometry(70_000, 2, 2, 70_000 * 2 * 2));
        assert!(
            !valid_frame_geometry(1280, 800, 2, 100),
            "short pixel slice"
        );
        assert!(
            !valid_frame_geometry(8192, 8192, 2, 8192 * 8192 * 2),
            "over cap"
        );
        assert!(rgb565_to_rgba(u32::MAX, u32::MAX, &[0; 4]).is_empty());
        let tap = FrameTap::new();
        tap.push_rgb565(u32::MAX, 2, &[0; 8]);
        assert_eq!(tap.render_reply(), "ok");
        assert_eq!(tap.frames.load(Ordering::SeqCst), 0);
        // dirty_band refuses a frame whose RGBA mismatches.
        let mut bad = frame(2, 2, 0, 1);
        bad.rgba.truncate(4);
        assert!(dirty_band(None, &bad, true).is_none());
    }

    #[test]
    fn hex_encode_lowercase() {
        assert_eq!(hex_encode(&[0x00, 0xAB, 0xFF]), "00abff");
    }
    /// Phase 3: control-tap RGB565->RGBA conversion cost per frame.
    #[test]
    #[ignore]
    fn bench_display_tap() {
        let tap = FrameTap::new();
        let px = vec![0x5au8; 1280 * 800 * 2];
        let t = std::time::Instant::now();
        for _ in 0..300 {
            tap.push_rgb565(1280, 800, &px);
        }
        let ms = t.elapsed().as_secs_f64() * 1e3 / 300.0;
        eprintln!(
            "bench bridge tap push_rgb565 (lazy): {ms:.3} ms/frame, {:.1}% core @60fps",
            ms * 6.0
        );
        let t = std::time::Instant::now();
        let mut n = 0usize;
        for _ in 0..300 {
            tap.request_redraw();
            n += tap.render_reply().len();
        }
        let ms = t.elapsed().as_secs_f64() * 1e3 / 300.0;
        eprintln!("bench bridge tap render_reply full hex: {ms:.3} ms/poll ({n} bytes)");
    }
}
