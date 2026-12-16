//! RGB panel support (Phase 3): board parsing, `part display
//! render` reply decoding, and the poller that applies RGB rows
//! to the shared frame.
//!
//! The DSI path (Phases 0–2) gets frames pushed over cosim-tcp.
//! The RGB path has no push: the closed emulator core emits no
//! `LcdEvent`s, so the only way pixels reach a consumer is the
//! control-tcp `part display render` call, which returns the
//! panel part's dirty band (or `ok` alone while still — the
//! expected result until Espressif ships an RGB frame emitter).
//! This module is the complete, correct half of that: board
//! geometry from `board.json`, reply parsing, band application.
//! The with-emitter half is untested, not passed (see PHASE3.md).

use crate::frame::{rgba_len, valid_geometry, Frame, SharedFrame};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Which display the board carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayKind {
    /// MIPI-DSI panel: frames arrive pushed over cosim-tcp.
    Dsi,
    /// Parallel-RGB panel: frames are polled via
    /// `part display render` over control-tcp.
    Rgb,
}

/// What the GUI needs from a board file.
#[derive(Debug, Clone)]
pub struct BoardDisplay {
    pub kind: DisplayKind,
    /// Guest geometry. DSI: 1280×800 (the real geometry comes
    /// from the first `DpiFormat` event, not the board). RGB:
    /// the `W`/`H` pins from `board.json`, else the CrowPanel
    /// 800×480 default.
    pub width: u32,
    pub height: u32,
    /// The display part's name in the board (`"display"`).
    pub part_name: String,
}

impl Default for BoardDisplay {
    fn default() -> Self {
        Self {
            kind: DisplayKind::Dsi,
            width: 1280,
            height: 800,
            part_name: "display".to_string(),
        }
    }
}

/// The chip to pass to `esp-emu` for this board when no `--chip`
/// flag is given. The only RGB board is the CrowPanel (ESP32-S3);
/// everything else is the P4 DSI build.
pub fn chip_for_board(display: &BoardDisplay) -> &'static str {
    match display.kind {
        DisplayKind::Rgb => "esp32s3",
        DisplayKind::Dsi => "esp32p4",
    }
}

fn pin_u32(pins: &serde_json::Value, name: &str, fallback: u32) -> u32 {
    // Checked narrowing + geometry bound (audit medium 20):
    // a board W/H past the cap falls back, never truncates
    // into a plausible geometry or sizes an allocation.
    pins.get(name)
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v > 0 && *v <= 8192)
        .unwrap_or(fallback)
}

/// Parse a board.json's text for its display part. A board with
/// no display part (e.g. `dsi-touch`, which carries only the GT911)
/// is DSI: the GUI itself claims DSI vc 0 over cosim-tcp.
pub fn parse_board_text(text: &str) -> Option<BoardDisplay> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let parts = v.get("parts")?;
    let Some(display) = parts.get("display") else {
        // No display part (e.g. the dsi-touch board, GT911 only):
        // DSI, the GUI claims vc 0 itself.
        return Some(BoardDisplay::default());
    };
    let module = display.get("module").and_then(|m| m.as_str()).unwrap_or("");
    let pins = display.get("pins").cloned().unwrap_or_default();
    // Match the module's file stem exactly (audit L4): a
    // substring test would also claim a hypothetical
    // `my_rgb_panel_old.wasm` as the RGB panel.
    let stem = std::path::Path::new(module)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if stem == "rgb_panel" {
        Some(BoardDisplay {
            kind: DisplayKind::Rgb,
            width: pin_u32(&pins, "W", 800),
            height: pin_u32(&pins, "H", 480),
            part_name: "display".to_string(),
        })
    } else {
        // dsi_panel, or an unrecognised display module: DSI.
        Some(BoardDisplay::default())
    }
}

/// Read and parse a board.json file. None when unreadable or
/// unparsable — the caller falls back to the DSI default.
pub fn parse_board(path: &str) -> Option<BoardDisplay> {
    let text = std::fs::read_to_string(path).ok()?;
    parse_board_text(&text)
}

/// One dirty band from `part display render`.
#[derive(Debug, Clone)]
pub struct RenderBand {
    pub first_row: u16,
    pub rows: u16,
    pub width: u16,
    pub height: u16,
    /// RGBA8 rows, `rows * width * 4` bytes.
    pub rgba: Vec<u8>,
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 2);
    for pair in b.chunks_exact(2) {
        out.push((hex_val(pair[0])? << 4) | hex_val(pair[1])?);
    }
    Some(out)
}

/// Parse a `part display render` reply: `ok <hex>` where the hex
/// decodes to the 8-byte `render_into` header (first_row, rows,
/// width, height, u16 LE each) followed by RGBA rows — the same
/// layout as `dsi_panel` / `co5300` (`format=rgba-rows`) — or
/// `ok` alone when the panel has nothing new (the expected
/// no-emitter result). Returns `Ok(None)` for "nothing new",
/// `Ok(Some(band))` for rows, `Err(reason)` for anything else.
pub fn parse_render_reply(reply: &str) -> Result<Option<RenderBand>, String> {
    let Some(hex) = reply.strip_prefix("ok") else {
        return Err(format!("not ok: {reply:.80}"));
    };
    let hex = hex.trim();
    if hex.is_empty() {
        return Ok(None);
    }
    let bytes = hex_decode(hex).ok_or_else(|| "bad hex in render reply".to_string())?;
    if bytes.len() < 8 {
        return Err(format!("render reply too short: {} bytes", bytes.len()));
    }
    let first_row = u16::from_le_bytes([bytes[0], bytes[1]]);
    let rows = u16::from_le_bytes([bytes[2], bytes[3]]);
    let width = u16::from_le_bytes([bytes[4], bytes[5]]);
    let height = u16::from_le_bytes([bytes[6], bytes[7]]);
    if rows == 0 {
        return Ok(None);
    }
    // Geometry validation (audit medium 20): nonzero, under
    // the allocation cap, and the band inside the frame.
    if !valid_geometry(width as u32, height as u32)
        || first_row as u32 + rows as u32 > height as u32
    {
        return Err(format!(
            "render reply implausible geometry: first_row={first_row} rows={rows} width={width} height={height}"
        ));
    }
    let want = 8usize + rows as usize * width as usize * 4;
    if bytes.len() != want {
        return Err(format!(
            "render reply length mismatch: got {} bytes, want {want} (rows={rows} width={width})",
            bytes.len()
        ));
    }
    Ok(Some(RenderBand {
        first_row,
        rows,
        width,
        height,
        rgba: bytes[8..].to_vec(),
    }))
}

/// Applies `part display render` replies to the shared frame.
/// Owned by the control thread (see `control.rs`); the GUI
/// thread reads the shared frame exactly as for DSI.
pub struct RgbPoller {
    shared: Arc<SharedFrame>,
    width: u32,
    height: u32,
    work: Vec<u8>,
    /// Render calls made.
    pub polls: AtomicU64,
    /// Rows applied to the working buffer.
    pub rows_applied: AtomicU64,
    /// Content frames published.
    pub frames: AtomicU64,
    /// Replies that failed to parse.
    pub errors: AtomicU64,
}

impl RgbPoller {
    pub fn new(shared: Arc<SharedFrame>, width: u32, height: u32) -> Self {
        let (width, height) = if valid_geometry(width, height) {
            (width, height)
        } else {
            (800, 480)
        };
        let work = vec![0u8; rgba_len(width, height).unwrap_or(800 * 480 * 4)];
        shared.publish(Arc::new(Frame {
            width,
            height,
            rgba: work.clone(),
            content: false,
        }));
        Self {
            shared,
            width,
            height,
            work,
            polls: AtomicU64::new(0),
            rows_applied: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            errors: AtomicU64::new(0),
        }
    }

    /// Apply one render reply. Returns true when a content frame
    /// was published (the GUI will present it).
    pub fn apply(&mut self, reply: &str) -> bool {
        self.polls.fetch_add(1, Ordering::Relaxed);
        let band = match parse_render_reply(reply) {
            Ok(Some(b)) => b,
            Ok(None) => return false,
            Err(e) => {
                self.errors.fetch_add(1, Ordering::Relaxed);
                log_warn!("rgb: {e}");
                return false;
            }
        };
        // The firmware's DpiFormat overrides the board hint on
        // arrival, so a band may carry new geometry: resize the
        // working buffer (and publish a blank of the new size so
        // the GUI resizes its pixels buffer first).
        if band.width as u32 != self.width || band.height as u32 != self.height {
            self.width = band.width as u32;
            self.height = band.height as u32;
            // parse_render_reply validated the geometry.
            self.work = vec![0u8; rgba_len(self.width, self.height).unwrap_or(0)];
            self.shared.publish(Arc::new(Frame {
                width: self.width,
                height: self.height,
                rgba: self.work.clone(),
                content: false,
            }));
        }
        let row_bytes = self.width as usize * 4;
        let at = band.first_row as usize * row_bytes;
        let need = band.rows as usize * row_bytes;
        if at + need > self.work.len() || band.rgba.len() < need {
            self.errors.fetch_add(1, Ordering::Relaxed);
            log_warn!(
                "rgb: band out of bounds (first_row={} rows={} width={})",
                band.first_row,
                band.rows,
                band.width
            );
            return false;
        }
        self.work[at..at + need].copy_from_slice(&band.rgba[..need]);
        self.rows_applied
            .fetch_add(band.rows as u64, Ordering::Relaxed);
        self.frames.fetch_add(1, Ordering::Relaxed);
        self.shared.publish(Arc::new(Frame {
            width: self.width,
            height: self.height,
            rgba: self.work.clone(),
            content: true,
        }));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::SharedFrame;

    #[test]
    fn board_text_rgb() {
        let b = parse_board_text(
            r#"{"parts":{"display":{"module":"rgb_panel.wasm","pins":{"BL":2,"VSYNC":40}},"touch":{"module":"gt911.wasm","pins":{"SCL":20,"SDA":19}}}}"#,
        )
        .unwrap();
        assert_eq!(b.kind, DisplayKind::Rgb);
        assert_eq!((b.width, b.height), (800, 480));
        assert_eq!(chip_for_board(&b), "esp32s3");
    }

    #[test]
    fn board_text_rgb_pins_override() {
        let b = parse_board_text(
            r#"{"parts":{"display":{"module":"rgb_panel.wasm","pins":{"W":640,"H":480}}}}"#,
        )
        .unwrap();
        assert_eq!((b.width, b.height), (640, 480));
    }

    #[test]
    fn board_text_dsi_and_touch_only() {
        let b = parse_board_text(r#"{"parts":{"display":{"module":"dsi_panel.wasm"}}}"#).unwrap();
        assert_eq!(b.kind, DisplayKind::Dsi);
        assert_eq!(chip_for_board(&b), "esp32p4");
        // No display part at all (dsi-touch board): still DSI.
        let b = parse_board_text(r#"{"parts":{"touch":{"module":"gt911.wasm"}}}"#).unwrap();
        assert_eq!(b.kind, DisplayKind::Dsi);
        assert!(parse_board_text("not json").is_none());
        assert!(parse_board_text("{}").is_none());
    }

    fn hex_of(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn render_reply_implausible_geometry_refused() {
        // Audit medium 20.
        let hex_of = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        // width 0, rows 1: length matches, geometry does not.
        let raw = vec![0u8, 0, 1, 0, 0, 0, 1, 0];
        assert!(parse_render_reply(&format!("ok {}", hex_of(&raw))).is_err());
        // Band past the frame bottom.
        let mut raw = vec![1u8, 0, 1, 0, 2, 0, 1, 0];
        raw.extend([0u8; 8]);
        assert!(parse_render_reply(&format!("ok {}", hex_of(&raw))).is_err());
        // Board geometry past the cap falls back, not truncates.
        let b = parse_board_text(
            r#"{"parts":{"display":{"module":"rgb_panel.wasm","pins":{"W":4294967296,"H":99999}}}}"#,
        )
        .unwrap();
        assert_eq!((b.width, b.height), (800, 480));
    }

    #[test]
    fn render_reply_ok_alone_means_nothing_new() {
        assert!(parse_render_reply("ok").unwrap().is_none());
        assert!(parse_render_reply("ok ").unwrap().is_none());
    }

    #[test]
    fn render_reply_band_parses() {
        // 2x1 band: header (first_row=0, rows=1, w=2, h=1) + 8 RGBA bytes.
        let mut raw = vec![0u8, 0, 1, 0, 2, 0, 1, 0];
        raw.extend([255, 0, 0, 255, 0, 255, 0, 255]);
        let band = parse_render_reply(&format!("ok {}", hex_of(&raw)))
            .unwrap()
            .unwrap();
        assert_eq!(
            (band.first_row, band.rows, band.width, band.height),
            (0, 1, 2, 1)
        );
        assert_eq!(band.rgba, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    }

    #[test]
    fn render_reply_rejects_bad_input() {
        assert!(parse_render_reply("err no such part").is_err());
        assert!(parse_render_reply("ok zz").is_err());
        assert!(parse_render_reply("ok 0").is_err()); // odd hex
        assert!(parse_render_reply("ok 0000010002000100").is_err()); // header only, rows=1
                                                                     // rows=0 with a header present is still "nothing new".
        let raw = [0u8, 0, 0, 0, 2, 0, 1, 0];
        assert!(parse_render_reply(&format!("ok {}", hex_of(&raw)))
            .unwrap()
            .is_none());
    }

    #[test]
    fn poller_applies_band_and_counts_ok_alone() {
        let shared = Arc::new(SharedFrame::new(2, 1));
        let mut p = RgbPoller::new(shared.clone(), 2, 1);
        assert!(!p.apply("ok")); // nothing new: no publish
        assert_eq!(p.polls.load(Ordering::Relaxed), 1);
        assert_eq!(p.frames.load(Ordering::Relaxed), 0);
        let mut raw = vec![0u8, 0, 1, 0, 2, 0, 1, 0];
        raw.extend([9, 8, 7, 255, 6, 5, 4, 255]);
        assert!(p.apply(&format!("ok {}", hex_of(&raw))));
        assert_eq!(p.rows_applied.load(Ordering::Relaxed), 1);
        assert_eq!(p.frames.load(Ordering::Relaxed), 1);
        let (f, _) = shared.get();
        assert!(f.content);
        assert_eq!(&f.rgba[..8], &[9, 8, 7, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn board_text_rgb_stem_must_match_exactly() {
        // Audit L4: substring lookalikes are not the RGB panel;
        // a path prefix on the real module still is.
        let b = parse_board_text(r#"{"parts":{"display":{"module":"my_rgb_panel_old.wasm"}}}"#)
            .unwrap();
        assert_eq!(b.kind, DisplayKind::Dsi);
        let b = parse_board_text(
            r#"{"parts":{"display":{"module":"parts/rgb_panel.wasm","pins":{"W":800,"H":480}}}}"#,
        )
        .unwrap();
        assert_eq!(b.kind, DisplayKind::Rgb);
    }

    #[test]
    fn poller_geometry_change_resizes_and_publishes() {
        // Audit L4: a band carrying new geometry (the firmware's
        // DpiFormat overriding the board hint) resizes the work
        // buffer, publishes a blank of the new size, then the
        // content frame.
        let shared = Arc::new(SharedFrame::new(2, 1));
        let mut p = RgbPoller::new(shared.clone(), 2, 1);
        let gen0 = shared.generation();
        // 4x2 panel, one full-width row at first_row=1.
        let mut raw = vec![1u8, 0, 1, 0, 4, 0, 2, 0];
        raw.extend([1, 2, 3, 255].repeat(4));
        assert!(p.apply(&format!("ok {}", hex_of(&raw))));
        assert_eq!((p.width, p.height), (4, 2));
        // Blank publish + content publish.
        assert_eq!(shared.generation(), gen0 + 2);
        let (f, _) = shared.get();
        assert!(f.content);
        assert_eq!((f.width, f.height), (4, 2));
        assert_eq!(f.rgba.len(), 4 * 2 * 4);
        // Row 0 is the blank, row 1 is the band.
        assert_eq!(&f.rgba[..16], &[0u8; 16]);
        assert_eq!(&f.rgba[16..20], &[1, 2, 3, 255]);
        assert_eq!(p.frames.load(Ordering::Relaxed), 1);
        assert_eq!(p.errors.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn poller_rejects_out_of_bounds_band() {
        let shared = Arc::new(SharedFrame::new(2, 1));
        let mut p = RgbPoller::new(shared.clone(), 2, 1);
        // first_row=1 on a 1-row panel: out of bounds.
        let mut raw = vec![1u8, 0, 1, 0, 2, 0, 1, 0];
        raw.extend([1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(!p.apply(&format!("ok {}", hex_of(&raw))));
        assert_eq!(p.errors.load(Ordering::Relaxed), 1);
    }
}
