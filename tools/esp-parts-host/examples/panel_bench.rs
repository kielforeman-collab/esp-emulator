//! Phase 1b panel-part throughput benchmark (plan: benchmark at
//! 1b start, wasmtime/native fast path is the fallback).
//!
//! Feeds full-change 1280x800 RGB565 frames to dsi_panel.wasm
//! through the host exactly as the bridge would (DpiFormat once,
//! DpiRows in <=64 KiB pieces, part_render drained per frame)
//! and times it. Also times the bridge's native RGB565->RGBA
//! conversion of the same frame for scale.
//!
//! usage: panel_bench <dsi_panel.wasm> [frames]

use esp_parts_host::proto::*;
use esp_parts_host::Part;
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

    // Full-change frame: every row differs every frame.
    let row_bytes = (w * 2) as usize;
    let rows_per_piece = (65536 / row_bytes) as u32;
    let mut frame = vec![0u8; row_bytes * h as usize];
    let t0 = Instant::now();
    let mut rendered = 0usize;
    for f in 0..frames {
        for (i, b) in frame.iter_mut().enumerate() {
            *b = ((i >> 8) as u8).wrapping_add(f as u8);
        }
        let mut y = 0;
        while y < dirty_rows {
            let rows = rows_per_piece.min(dirty_rows - y);
            let msg = EmulatorMessage {
                sim_time_ns: f as u64 * 16_666_667,
                payload: Some(emulator_message::Payload::DsiEvent(DsiEvent {
                    what: Some(dsi_event::What::Rows(DpiRows {
                        frame: f as u64 + 1,
                        y,
                        rows,
                        pixels: frame[y as usize * row_bytes..(y + rows) as usize * row_bytes]
                            .to_vec(),
                    })),
                })),
            };
            part.on_message(&msg);
            y += rows;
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
        "wasmi dsi_panel dirty={dirty}: {frames} frames {w}x{h} frames in {:.3}s = {:.2} ms/frame, {:.1} fps, rendered {rendered} bytes",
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
