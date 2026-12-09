//! cosim-tcp client: DSI frames from the emulator core into a shared
//! RGBA framebuffer.
//!
//! This is the Phase 0 spike's proven decode (`esp-emu-gui-spike`,
//! itself mirroring `tools/cosim_tcp/wire.py` and
//! `devices/dsi_view.py`), promoted into the GUI crate with the
//! printfs replaced by a shared frame + counters.
//!
//! Wire recap:
//!   consumer -> emu : 4-byte LE length + raw EmulatorMessage protobuf
//!   emu -> consumer : 4-byte LE length + [2-byte LE topic len + topic
//!                      + EmulatorMessage protobuf]
//! Register: EmulatorMessage field 4 = Register{1: varint 1,
//!   2: name, 3: Claim{20: DsiClaim{1: vc}}}
//! DsiEvent is EmulatorMessage field 36: 1=command, 2=format, 3=rows.
//! DpiFormat: 1=streaming, 2=width, 3=height, 4=format (1=RGB565, 2=BGR888).
//! DpiRows: 1=frame, 2=y, 3=rows, 4=pixels.
//!
//! The GUI is the panel: it claims DSI virtual channel 0, exactly
//! like the spike did. No `--cosim-board` is involved — a board part
//! claiming vc 0 would fight this consumer (one consumer per virtual
//! channel).

use crate::frame::{Frame, SharedFrame};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use winit::event_loop::EventLoopProxy;

// --- hand-rolled protobuf helpers (proven in the Phase 0 spike) ---

fn varint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut b = (n & 0x7f) as u8;
        n >>= 7;
        if n != 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            return out;
        }
    }
}

/// varint field: tag (num<<3)|0 + varint value
fn field(num: u64, value: u64) -> Vec<u8> {
    let mut out = varint(num << 3);
    out.extend(varint(value));
    out
}

/// length-delimited field: tag (num<<3)|2 + varint len + bytes
fn ld(num: u64, inner: &[u8]) -> Vec<u8> {
    let mut out = varint((num << 3) | 2);
    out.extend(varint(inner.len() as u64));
    out.extend_from_slice(inner);
    out
}

fn read_varint(buf: &[u8], mut i: usize) -> Option<(u64, usize)> {
    let mut v: u64 = 0;
    let mut shift = 0;
    loop {
        let b = *buf.get(i)?;
        i += 1;
        v |= ((b & 0x7f) as u64) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            return Some((v, i));
        }
        if shift >= 70 {
            return None;
        }
    }
}

/// Decode a protobuf message into (field_no, wire_type, payload)
/// where payload is the raw bytes for wire 2, or the varint bytes
/// for wire 0.
fn decode(buf: &[u8]) -> Vec<(u64, u64, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        let (tag, ni) = match read_varint(buf, i) {
            Some(t) => t,
            None => break,
        };
        i = ni;
        let num = tag >> 3;
        let wire = tag & 7;
        match wire {
            0 => {
                let (v, ni) = match read_varint(buf, i) {
                    Some(t) => t,
                    None => break,
                };
                i = ni;
                out.push((num, wire, varint(v)));
            }
            2 => {
                let (n, ni) = match read_varint(buf, i) {
                    Some(t) => t,
                    None => break,
                };
                i = ni;
                let n = n as usize;
                if i + n > buf.len() {
                    break;
                }
                out.push((num, wire, buf[i..i + n].to_vec()));
                i += n;
            }
            1 => {
                if i + 8 > buf.len() {
                    break;
                }
                out.push((num, wire, buf[i..i + 8].to_vec()));
                i += 8;
            }
            5 => {
                if i + 4 > buf.len() {
                    break;
                }
                out.push((num, wire, buf[i..i + 4].to_vec()));
                i += 4;
            }
            _ => break,
        }
    }
    out
}

fn varint_value(payload: &[u8]) -> u64 {
    read_varint(payload, 0).map(|(v, _)| v).unwrap_or(0)
}

fn read_exact(stream: &mut TcpStream, n: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

/// Counters shared with the GUI thread for the fps HUD / summary.
#[derive(Default)]
pub struct CosimStats {
    /// Distinct `DpiRows.frame` values seen.
    pub frames: AtomicU64,
    pub rows_events: AtomicU64,
    pub format_events: AtomicU64,
    pub command_events: AtomicU64,
    pub dsi_bytes: AtomicU64,
    /// Pixel format of the current DSI stream (1=RGB565, 2=BGR888).
    pub format: AtomicU64,
}

/// Convert one RGB565 row-chunk into RGBA8, writing into `dst`.
/// `src` is `pixels * 2` bytes LE RGB565; `dst` is `pixels * 4` bytes.
fn rgb565_to_rgba(src: &[u8], dst: &mut [u8]) {
    for (i, chunk) in src.chunks_exact(2).enumerate() {
        let v = u16::from_le_bytes([chunk[0], chunk[1]]);
        let r = ((v >> 11) & 0x1f) as u8;
        let g = ((v >> 5) & 0x3f) as u8;
        let b = (v & 0x1f) as u8;
        let o = i * 4;
        dst[o] = (r << 3) | (r >> 2);
        dst[o + 1] = (g << 2) | (g >> 4);
        dst[o + 2] = (b << 3) | (b >> 2);
        dst[o + 3] = 255;
    }
}

/// Convert one BGR888 row-chunk into RGBA8.
fn bgr888_to_rgba(src: &[u8], dst: &mut [u8]) {
    for (i, px) in src.chunks_exact(3).enumerate() {
        let o = i * 4;
        dst[o] = px[2];
        dst[o + 1] = px[1];
        dst[o + 2] = px[0];
        dst[o + 3] = 255;
    }
}

/// Connect to the emulator's cosim-tcp port, claim DSI vc 0, and feed
/// completed frames into `shared` until `stop` is set or the
/// connection drops. Runs on its own (IO) thread; never touches the
/// GUI. Wakes the event loop via `proxy` on each published frame.
pub fn run_cosim(
    addr: &str,
    shared: Arc<SharedFrame>,
    stop: Arc<AtomicBool>,
    stats: Arc<CosimStats>,
    proxy: EventLoopProxy<()>,
) {
    // Connect, waiting for an emulator still starting (wire.connect: 50 x 0.1s).
    let mut stream: Option<TcpStream> = None;
    for _ in 0..50 {
        match TcpStream::connect(addr) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
        if stop.load(Ordering::SeqCst) {
            return;
        }
    }
    let mut stream = match stream {
        Some(s) => s,
        None => {
            eprintln!("cosim: nothing listening at {addr}: is esp-emu running with --cosim-tcp?");
            return;
        }
    };
    let _ = stream.set_nodelay(true);
    eprintln!("cosim: connected to {addr}");

    // Register as "esp-emu-gui" with a DsiClaim vc 0.
    let dsi_claim = ld(20, &field(1, 0)); // Claim.dsi = DsiClaim{vc: 0}
    let mut reg = field(1, 1); // Register version(?) = 1
    reg.extend(ld(2, b"esp-emu-gui"));
    reg.extend(ld(3, &dsi_claim));
    let reg_msg = ld(4, &reg); // EmulatorMessage.register
    let mut frame = (reg_msg.len() as u32).to_le_bytes().to_vec();
    frame.extend(&reg_msg);
    if stream.write_all(&frame).is_err() {
        eprintln!("cosim: failed to send register");
        return;
    }

    // First frame back is the RegisterAck: EmulatorMessage field 5.
    let head = match read_exact(&mut stream, 4) {
        Ok(h) => h,
        Err(_) => {
            eprintln!("cosim: no ack frame");
            return;
        }
    };
    let n = u32::from_le_bytes(head.try_into().unwrap()) as usize;
    let payload = match read_exact(&mut stream, n) {
        Ok(p) => p,
        Err(_) => {
            eprintln!("cosim: short ack frame");
            return;
        }
    };
    if payload.len() < 2 {
        eprintln!("cosim: malformed ack frame");
        return;
    }
    let tl = u16::from_le_bytes(payload[..2].try_into().unwrap()) as usize;
    if 2 + tl > payload.len() {
        eprintln!("cosim: malformed ack frame");
        return;
    }
    let msg = &payload[2 + tl..];
    let mut accepted = false;
    let mut reason = String::new();
    for (num, _w, v) in decode(msg) {
        if num == 5 {
            for (an, _aw, av) in decode(&v) {
                if an == 5 {
                    accepted = varint_value(&av) != 0;
                }
                if an == 6 {
                    reason = String::from_utf8_lossy(&av).to_string();
                }
            }
        }
    }
    if !accepted {
        eprintln!("cosim: registration refused: {reason}");
        return;
    }
    eprintln!("cosim: registered ok");

    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));

    let mut width = 0usize;
    let mut height = 0usize;
    let mut bpp = 0usize;
    let mut work: Vec<u8> = Vec::new(); // working RGBA buffer
    let mut last_frame: u64 = 0;
    let mut have_frame = false;

    while !stop.load(Ordering::SeqCst) {
        let head = match read_exact(&mut stream, 4) {
            Ok(h) => h,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        };
        let n = u32::from_le_bytes(head.try_into().unwrap()) as usize;
        if n == 0 || n > 16 * 1024 * 1024 {
            eprintln!("cosim: implausible frame length {n}, stopping");
            break;
        }
        let payload = match read_exact(&mut stream, n) {
            Ok(p) => p,
            Err(_) => break,
        };
        if payload.len() < 2 {
            continue;
        }
        let tl = u16::from_le_bytes(payload[..2].try_into().unwrap()) as usize;
        if 2 + tl > payload.len() {
            continue;
        }
        let msg = &payload[2 + tl..];
        for (num, _w, v) in decode(msg) {
            if num != 36 {
                continue; // only DsiEvent
            }
            stats.dsi_bytes.fetch_add(v.len() as u64, Ordering::Relaxed);
            for (en, _ew, ev) in decode(&v) {
                match en {
                    1 => {
                        stats.command_events.fetch_add(1, Ordering::Relaxed);
                    }
                    2 => {
                        stats.format_events.fetch_add(1, Ordering::Relaxed);
                        let mut streaming = false;
                        let mut w = 0usize;
                        let mut h = 0usize;
                        let mut fmt = 0u64;
                        for (fn_, _fw, fv) in decode(&ev) {
                            match fn_ {
                                1 => streaming = varint_value(&fv) != 0,
                                2 => w = varint_value(&fv) as usize,
                                3 => h = varint_value(&fv) as usize,
                                4 => fmt = varint_value(&fv),
                                _ => {}
                            }
                        }
                        let new_bpp = match fmt {
                            1 => 2, // RGB565
                            2 => 3, // BGR888
                            _ => 0,
                        };
                        if new_bpp == 0 {
                            eprintln!("cosim: unknown pixel format {fmt}, stopping");
                            return;
                        }
                        stats.format.store(fmt, Ordering::Relaxed);
                        if (w, h, new_bpp) != (width, height, bpp) {
                            width = w;
                            height = h;
                            bpp = new_bpp;
                            work = vec![0u8; width * height * 4];
                            // Publish the blank frame of the new
                            // geometry so the GUI resizes its buffer.
                            shared.publish(Arc::new(Frame {
                                width: width as u32,
                                height: height as u32,
                                rgba: work.clone(),
                                content: false,
                            }));
                            let _ = proxy.send_event(());
                        }
                        eprintln!(
                            "cosim: stream {}: {}x{} fmt={} ({} bpp)",
                            if streaming { "on" } else { "off" },
                            width,
                            height,
                            fmt,
                            bpp
                        );
                    }
                    3 => {
                        stats.rows_events.fetch_add(1, Ordering::Relaxed);
                        let mut fno = 0u64;
                        let mut y = 0usize;
                        let mut rows = 0usize;
                        let mut pixels: Vec<u8> = Vec::new();
                        for (rn, _rw, rv) in decode(&ev) {
                            match rn {
                                1 => fno = varint_value(&rv),
                                2 => y = varint_value(&rv) as usize,
                                3 => rows = varint_value(&rv) as usize,
                                4 => pixels = rv,
                                _ => {}
                            }
                        }
                        if have_frame && fno != last_frame {
                            // Previous frame is complete: publish it.
                            stats.frames.fetch_add(1, Ordering::Relaxed);
                            shared.publish(Arc::new(Frame {
                                width: width as u32,
                                height: height as u32,
                                rgba: work.clone(),
                                content: true,
                            }));
                            let _ = proxy.send_event(());
                        }
                        last_frame = fno;
                        have_frame = true;
                        // Apply rows to the working buffer.
                        if width > 0 && !pixels.is_empty() {
                            let row_bytes = width * 4;
                            let at = y * row_bytes;
                            let need = rows * row_bytes;
                            let src_need = rows * width * bpp;
                            if at + need <= work.len() && pixels.len() >= src_need {
                                match bpp {
                                    2 => rgb565_to_rgba(
                                        &pixels[..src_need],
                                        &mut work[at..at + need],
                                    ),
                                    3 => bgr888_to_rgba(
                                        &pixels[..src_need],
                                        &mut work[at..at + need],
                                    ),
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Publish the in-progress frame on shutdown so the final
    // screenshot shows the latest content.
    if have_frame && width > 0 {
        shared.publish(Arc::new(Frame {
            width: width as u32,
            height: height as u32,
            rgba: work,
            content: true,
        }));
        let _ = proxy.send_event(());
    }
    eprintln!("cosim: io thread exiting");
}
