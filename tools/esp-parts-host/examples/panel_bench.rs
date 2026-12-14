//! Phase 1b panel-part throughput benchmark (plan: benchmark at
//! 1b start, wasmtime/native fast path is the fallback).
//!
//! Feeds 1280x800 RGB565 frames to dsi_panel.wasm through the
//! host exactly as the bridge does since slice 2 (DpiFormat on
//! change, PanelFeed dirty-row diffing, DpiRows in <=64 KiB
//! pieces, part_render drained per frame) and times it. The
//! dirty fraction is a contiguous band that moves each frame,
//! so the diffing — not the bench — decides what crosses.
//! Also times the bridge's native RGB565->RGBA conversion of
//! the same frame for scale.
//!
//! usage: panel_bench <dsi_panel.wasm> [frames] [dirty-fraction]

use esp_parts_host::proto::*;
use esp_parts_host::{PanelFeed, Part};
use std::time::Instant;

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: panel_bench <dsi_panel.wasm> [frames]");
    let frames: u32 = std::env::args()
        .nth(2)
        .map(|s| s.parse().unwrap())
        .unwrap_or(120);
    let dirty: f64 = std::env::args()
        .nth(3)
        .map(|s| s.parse().unwrap())
        .unwrap_or(1.0);

    let wasm = std::fs::read(&path).expect("read wasm");
    let mut part = Part::load("display", &wasm, &PartConfig::default()).expect("load dsi_panel");
    println!("loaded {} claims={:?}", part.name, part.claims.len());

    let (w, h) = (1280u32, 800u32);
    let dirty_rows = ((h as f64 * dirty) as u32).max(1);
    let fmt = EmulatorMessage {
        sim_time_ns: 0,
        payload: Some(emulator_message::Payload::DsiEvent(DsiEvent {
            what: Some(dsi_event::What::Format(DpiFormat {
                streaming: true,
                width: w,
                height: h,
                format: DpiPixelFormat::Rgb565Le as i32,
            })),
        })),
    };
    part.on_message(&fmt);

    // Frame with a moving dirty band of `dirty_rows` rows: the
    // rest of the screen is still, as a mostly-static UI is.
    let row_bytes = (w * 2) as usize;
    let mut frame = vec![0u8; row_bytes * h as usize];
    for (i, b) in frame.iter_mut().enumerate() {
        *b = (i >> 8) as u8;
    }
    let mut feed = PanelFeed::default();
    // Prime: first frame whole (not timed), render drained.
    for rows in feed.feed(0, w, h, DpiPixelFormat::Rgb565Le as i32, 2, &frame) {
        part.on_message(&EmulatorMessage {
            sim_time_ns: 0,
            payload: Some(emulator_message::Payload::DsiEvent(DsiEvent {
                what: Some(dsi_event::What::Rows(rows)),
            })),
        });
    }
    while !part.render().is_empty() {}
    let rows_before = feed.rows_sent;
    let t0 = Instant::now();
    let mut rendered = 0usize;
    for f in 0..frames {
        let band_y = ((f as usize * 37) % (h as usize)) as u32;
        for row in 0..dirty_rows {
            let y = (band_y + row) % h;
            for b in &mut frame[y as usize * row_bytes..(y as usize + 1) * row_bytes] {
                *b = b.wrapping_add(1);
            }
        }
        for rows in feed.feed(
            f as u64 + 1,
            w,
            h,
            DpiPixelFormat::Rgb565Le as i32,
            2,
            &frame,
        ) {
            part.on_message(&EmulatorMessage {
                sim_time_ns: f as u64 * 16_666_667,
                payload: Some(emulator_message::Payload::DsiEvent(DsiEvent {
                    what: Some(dsi_event::What::Rows(rows)),
                })),
            });
        }
        loop {
            let band = part.render();
            if band.is_empty() {
                break;
            }
            rendered += band.len();
        }
    }
    let dt = t0.elapsed();
    println!(
        "wasmi dsi_panel dirty={dirty} (PanelFeed diffing, {} rows/frame sent): {frames} frames {w}x{h} in {:.3}s = {:.2} ms/frame, {:.1} fps, rendered {rendered} bytes",
        (feed.rows_sent - rows_before) / frames as u64,
        dt.as_secs_f64(),
        dt.as_secs_f64() * 1000.0 / frames as f64,
        frames as f64 / dt.as_secs_f64()
    );

    // Native scale: bridge RGB565 -> RGBA conversion, same frame.
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let t0 = Instant::now();
    for _ in 0..frames {
        for (px, out) in frame
            .as_chunks::<2>()
            .0
            .iter()
            .zip(rgba.as_chunks_mut::<4>().0)
        {
            let v = u16::from_le_bytes([px[0], px[1]]);
            out[0] = ((v >> 11) & 0x1f) as u8 * 255 / 31;
            out[1] = ((v >> 5) & 0x3f) as u8 * 255 / 63;
            out[2] = (v & 0x1f) as u8 * 255 / 31;
            out[3] = 255;
        }
        std::hint::black_box(&rgba);
    }
    let dt = t0.elapsed();
    println!(
        "native RGB565->RGBA: {:.2} ms/frame ({:.1} fps)",
        dt.as_secs_f64() * 1000.0 / frames as f64,
        frames as f64 / dt.as_secs_f64()
    );
}
