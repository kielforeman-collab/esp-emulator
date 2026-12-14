//! Frame tap + dirty-band encoding for `part display render`.
//!
//! The board model receives complete LCD_CAM frames (RGB565 LE)
//! from esp32sim; the bridge stores the latest as RGBA and diffs
//! each render poll against the last frame actually sent, so the
//! reply is the contiguous dirty band the GUI expects
//! (`ok <hex>`: 8-byte header first_row/rows/width/height u16 LE +
//! RGBA rows; `ok` alone = nothing new). See
//! docs/protocol-freeze.md and gui rgb.rs `parse_render_reply`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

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
    latest: Mutex<Option<Frame>>,
    /// Last frame handed to the GUI, for dirty-band diffing.
    sent: Mutex<Option<Frame>>,
    redraw: Mutex<bool>,
    pub frames: AtomicU64,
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
        }
    }

    /// Board-model entry: one complete RGB565 frame from LCD_CAM.
    pub fn push_rgb565(&self, width: u32, height: u32, rgb565: &[u8]) {
        let rgba = rgb565_to_rgba(width, height, rgb565);
        let seq = self.frames.fetch_add(1, Ordering::SeqCst) + 1;
        *self.latest.lock().unwrap() = Some(Frame {
            width,
            height,
            rgba,
            seq,
        });
    }

    pub fn geometry(&self) -> Option<(u32, u32)> {
        self.latest
            .lock()
            .unwrap()
            .as_ref()
            .map(|f| (f.width, f.height))
    }

    /// `part display input redraw`: next render sends the full frame.
    pub fn request_redraw(&self) {
        *self.redraw.lock().unwrap() = true;
    }

    /// Forget sent state (guest reset): next render is a full frame.
    pub fn reset(&self) {
        *self.sent.lock().unwrap() = None;
        *self.redraw.lock().unwrap() = true;
    }

    /// The `part display render` reply line (without newline).
    pub fn render_reply(&self) -> String {
        let latest = match self.latest.lock().unwrap().clone() {
            Some(f) => f,
            None => return "ok".to_string(),
        };
        let redraw = std::mem::take(&mut *self.redraw.lock().unwrap());
        let mut sent = self.sent.lock().unwrap();
        if !redraw {
            if let Some(prev) = sent.as_ref() {
                if prev.seq == latest.seq {
                    return "ok".to_string();
                }
            }
        }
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
    let row_bytes = next.width as usize * 4;
    let full = |next: &Frame| {
        let mut out = Vec::with_capacity(8 + next.rgba.len());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(next.height as u16).to_le_bytes());
        out.extend_from_slice(&(next.width as u16).to_le_bytes());
        out.extend_from_slice(&(next.height as u16).to_le_bytes());
        out.extend_from_slice(&next.rgba);
        Some((0, next.height as u16, out))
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
    let mut out = Vec::with_capacity(8 + rows * row_bytes);
    out.extend_from_slice(&(first as u16).to_le_bytes());
    out.extend_from_slice(&(rows as u16).to_le_bytes());
    out.extend_from_slice(&(next.width as u16).to_le_bytes());
    out.extend_from_slice(&(next.height as u16).to_le_bytes());
    out.extend_from_slice(&next.rgba[first * row_bytes..(last + 1) * row_bytes]);
    Some((first as u16, rows as u16, out))
}

pub fn rgb565_to_rgba(width: u32, height: u32, rgb565: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; (width * height * 4) as usize];
    for (i, px) in rgb565.as_chunks::<2>().0.iter().enumerate() {
        if i * 4 + 4 > out.len() {
            break;
        }
        let v = u16::from_le_bytes([px[0], px[1]]);
        let r = ((v >> 11) & 0x1F) as u8;
        let g = ((v >> 5) & 0x3F) as u8;
        let b = (v & 0x1F) as u8;
        out[i * 4] = (r << 3) | (r >> 2);
        out[i * 4 + 1] = (g << 2) | (g >> 4);
        out[i * 4 + 2] = (b << 3) | (b >> 2);
        out[i * 4 + 3] = 0xFF;
    }
    out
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
    fn hex_encode_lowercase() {
        assert_eq!(hex_encode(&[0x00, 0xAB, 0xFF]), "00abff");
    }
}
