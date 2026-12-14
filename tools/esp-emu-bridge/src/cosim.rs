//! cosim-tcp server: Register handshake + DsiEvent emission.
//!
//! Wire (docs/protocol-freeze.md): consumer -> core is 4-byte LE
//! length + EmulatorMessage protobuf; core -> consumer adds a
//! 2-byte LE topic length + topic before the protobuf. The GUI
//! registers (field 4) claiming DSI vc 0; we ack (field 5) and then
//! stream `DsiEvent` (field 36): `command` (1: DsiCommand{dt,
//! data}), `format` (2: DpiFormat{streaming, width, height,
//! format 1=RGB565 / 2=BGR888}), `rows` (3: DpiRows{frame, y,
//! rows, pixels}).
//!
//! Frames come from the P4 DSI model's DW-GDMA scanout of the
//! guest framebuffer (board tap -> state queue). Emission follows
//! the frozen contract: format first (and on geometry/format
//! change), first frame whole, then changed-rows bands only, each
//! rows message at most 64 KiB of pixels, whole rows. A frame with
//! no changed rows emits nothing (content-frame semantics, as the
//! GUI's assembler counts published content frames).
//!
//! Stubbed, honestly: no `LcdEvent` (field 52) — RGB pixels flow
//! over control-tcp `part display render` as before. `sim_time_ns`
//! is not populated: the GUI's decoder does not read it and its
//! field number is not in the freeze doc's extracted contract.

use crate::state::{BridgeState, DsiQueued};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub fn serve(addr: &str, state: Arc<BridgeState>) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    eprintln!("[bridge] cosim-tcp listening on {addr} (Register handshake + DsiEvent stream)");
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                let state = state.clone();
                std::thread::spawn(move || handle(stream, state));
            }
            Err(e) => eprintln!("[bridge] cosim-tcp accept error: {e}"),
        }
    }
    Ok(())
}

fn read_exact(stream: &mut TcpStream, n: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; n];
    stream.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn handle(stream: TcpStream, state: Arc<BridgeState>) {
    let registered = Arc::new(AtomicBool::new(false));
    let alive = Arc::new(AtomicBool::new(true));
    // Reader: Register -> ack (written by the writer thread so the
    // socket has one writer); other consumer messages are read and
    // dropped (no parts host until Phase 1b).
    {
        let mut reader = match stream.try_clone() {
            Ok(r) => r,
            Err(_) => return,
        };
        let registered = registered.clone();
        let alive = alive.clone();
        std::thread::spawn(move || {
            while let Some(head) = read_exact(&mut reader, 4) {
                let n = u32::from_le_bytes(head.try_into().unwrap()) as usize;
                if n > 16 * 1024 * 1024 {
                    eprintln!("[bridge] cosim: refusing oversized frame ({n} bytes)");
                    break;
                }
                let msg = match read_exact(&mut reader, n) {
                    Some(m) => m,
                    None => break,
                };
                if is_register(&msg) && !registered.swap(true, Ordering::SeqCst) {
                    eprintln!("[bridge] cosim: consumer registered, streaming DsiEvent");
                }
            }
            alive.store(false, Ordering::SeqCst);
        });
    }
    // Writer: ack first once registered, then drain the DSI queue.
    let mut writer = stream;
    let mut acked = false;
    let mut enc = DsiEncoder::new();
    while alive.load(Ordering::SeqCst) {
        if !acked {
            if registered.load(Ordering::SeqCst) {
                if writer
                    .write_all(&register_ack_frame())
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    return;
                }
                acked = true;
            } else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
        }
        match state.dsi.pop() {
            Some(ev) => {
                for frame in enc.encode(ev) {
                    if writer.write_all(&frame).is_err() {
                        return;
                    }
                }
                if writer.flush().is_err() {
                    return;
                }
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// Stateful DsiEvent encoder: format tracking + changed-rows diff.
pub struct DsiEncoder {
    /// (width, height, wire format) last announced.
    announced: Option<(u32, u32, u64)>,
    /// Last frame sent, in wire-format bytes, for the row diff.
    last: Vec<u8>,
    frame_no: u64,
}

impl Default for DsiEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl DsiEncoder {
    pub fn new() -> Self {
        DsiEncoder {
            announced: None,
            last: Vec::new(),
            frame_no: 0,
        }
    }

    /// One queued event -> zero or more framed wire messages.
    pub fn encode(&mut self, ev: DsiQueued) -> Vec<Vec<u8>> {
        match ev {
            DsiQueued::Command { dt, data } => {
                let mut cmd = field(1, dt as u64);
                cmd.extend(ld(2, &data));
                vec![wrap(&ld(36, &ld(1, &cmd)))]
            }
            DsiQueued::Frame {
                width,
                height,
                raw_type,
                pixels,
            } => self.encode_frame(width, height, raw_type, &pixels),
        }
    }

    fn encode_frame(
        &mut self,
        width: u32,
        height: u32,
        raw_type: u32,
        pixels: &[u8],
    ) -> Vec<Vec<u8>> {
        // Wire format: 1 = RGB565_LE, 2 = BGR888 (protocol freeze).
        let (format, wire): (u64, Vec<u8>) = match raw_type {
            2 => (1, pixels.to_vec()), // RGB565 in, RGB565 out
            0 => {
                // RGB888 in -> BGR888 out (swap R and B).
                let mut out = Vec::with_capacity(pixels.len());
                for px in pixels.as_chunks::<3>().0 {
                    out.extend_from_slice(&[px[2], px[1], px[0]]);
                }
                (2, out)
            }
            12 => {
                // GRAY8 in -> RGB565 out.
                let mut out = Vec::with_capacity(pixels.len() * 2);
                for &g in pixels {
                    let v = ((g as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (g as u16 >> 3);
                    out.extend_from_slice(&v.to_le_bytes());
                }
                (1, out)
            }
            _ => return Vec::new(),
        };
        let bpp = if format == 1 { 2usize } else { 3 };
        let row_bytes = width as usize * bpp;
        if row_bytes == 0 || wire.len() < row_bytes * height as usize {
            return Vec::new();
        }
        let mut out = Vec::new();
        if self.announced != Some((width, height, format)) {
            self.announced = Some((width, height, format));
            self.last = Vec::new(); // first frame at new geometry is whole
            let mut f = field(1, 1); // streaming
            f.extend(field(2, width as u64));
            f.extend(field(3, height as u64));
            f.extend(field(4, format));
            out.push(wrap(&ld(36, &ld(2, &f))));
        }
        // Changed-row bands vs the last frame sent.
        let whole = self.last.len() != wire.len();
        let mut bands: Vec<(usize, usize)> = Vec::new(); // (y, rows)
        for y in 0..height as usize {
            let row = &wire[y * row_bytes..(y + 1) * row_bytes];
            let changed = whole || row != &self.last[y * row_bytes..(y + 1) * row_bytes];
            if changed {
                match bands.last_mut() {
                    Some((by, br)) if *by + *br == y => *br += 1,
                    _ => bands.push((y, 1)),
                }
            }
        }
        if bands.is_empty() {
            return out; // unchanged frame: no rows events
        }
        self.frame_no += 1;
        let max_rows = (64 * 1024 / row_bytes).max(1);
        for (y, rows) in bands {
            let mut done = 0;
            while done < rows {
                let n = (rows - done).min(max_rows);
                let px = &wire[(y + done) * row_bytes..(y + done + n) * row_bytes];
                let mut r = field(1, self.frame_no);
                r.extend(field(2, (y + done) as u64));
                r.extend(field(3, n as u64));
                r.extend(ld(4, px));
                out.push(wrap(&ld(36, &ld(3, &r))));
                done += n;
            }
        }
        self.last = wire;
        out
    }
}

/// Frame one EmulatorMessage for the consumer: length + topic + msg.
fn wrap(msg: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(2 + msg.len());
    payload.extend_from_slice(&0u16.to_le_bytes()); // empty topic
    payload.extend_from_slice(msg);
    let mut frame = (payload.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(&payload);
    frame
}

/// EmulatorMessage with field 4 (register) present? Minimal
/// protobuf field scan: tag varints, skipping by wire type.
pub fn is_register(msg: &[u8]) -> bool {
    let mut i = 0;
    while i < msg.len() {
        let (tag, next) = match read_varint(msg, i) {
            Some(v) => v,
            None => return false,
        };
        i = next;
        let (num, wire) = (tag >> 3, tag & 7);
        if num == 4 {
            return true;
        }
        i = match skip_field(msg, i, wire) {
            Some(n) => n,
            None => return false,
        };
    }
    false
}

fn read_varint(buf: &[u8], mut i: usize) -> Option<(u64, usize)> {
    let mut value: u64 = 0;
    let mut shift = 0;
    loop {
        let b = *buf.get(i)?;
        i += 1;
        value |= ((b & 0x7F) as u64) << shift;
        if b & 0x80 == 0 {
            return Some((value, i));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

fn skip_field(buf: &[u8], i: usize, wire: u64) -> Option<usize> {
    match wire {
        0 => read_varint(buf, i).map(|(_, n)| n),
        1 => Some(i + 8).filter(|n| *n <= buf.len()),
        2 => {
            let (len, n) = read_varint(buf, i)?;
            Some(n + len as usize).filter(|n| *n <= buf.len())
        }
        5 => Some(i + 4).filter(|n| *n <= buf.len()),
        _ => None,
    }
}

fn varint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut b = (n & 0x7F) as u8;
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

fn field(num: u64, value: u64) -> Vec<u8> {
    let mut out = varint(num << 3);
    out.extend(varint(value));
    out
}

fn ld(num: u64, inner: &[u8]) -> Vec<u8> {
    let mut out = varint((num << 3) | 2);
    out.extend(varint(inner.len() as u64));
    out.extend_from_slice(inner);
    out
}

/// RegisterAck frame as the GUI's cosim.rs parses it:
/// length + [topic-len + topic + EmulatorMessage{5: RegisterAck{5: true}}].
pub fn register_ack_frame() -> Vec<u8> {
    let mut ack_inner = varint(5 << 3); // field 5, varint
    ack_inner.extend(varint(1)); // accepted = true
    wrap(&ld(5, &ack_inner))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact Register message esp-emu-gui sends (cosim.rs).
    fn gui_register() -> Vec<u8> {
        let dsi_claim = ld(20, &[0x08, 0x00]); // Claim{20: DsiClaim{1: 0}}
        let mut reg = vec![0x08, 0x01]; // version = 1
        reg.extend(ld(2, b"esp-emu-gui"));
        reg.extend(ld(3, &dsi_claim));
        ld(4, &reg)
    }

    #[test]
    fn detects_gui_register() {
        assert!(is_register(&gui_register()));
        assert!(!is_register(&[]));
        assert!(!is_register(&[0x08, 0x01])); // field 1 only
        assert!(!is_register(&[0xFF, 0xFF])); // truncated varint tag
    }

    #[test]
    fn ack_frame_shape() {
        let frame = register_ack_frame();
        let n = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
        assert_eq!(n, frame.len() - 4);
        assert_eq!(&frame[4..6], &[0, 0]); // topic length
                                           // EmulatorMessage field 5, len 2, inner field 5 varint 1.
        assert_eq!(&frame[6..], &[0x2A, 0x02, 0x28, 0x01]);
    }

    fn frame_ev(w: u32, h: u32, fill: u8) -> DsiQueued {
        DsiQueued::Frame {
            width: w,
            height: h,
            raw_type: 2,
            pixels: vec![fill; (w * h * 2) as usize],
        }
    }

    #[test]
    fn first_frame_format_then_whole_rows() {
        let mut enc = DsiEncoder::new();
        let msgs = enc.encode(frame_ev(4, 2, 0xAA));
        assert_eq!(msgs.len(), 2); // format + one rows band
                                   // Unchanged frame: nothing.
        assert!(enc.encode(frame_ev(4, 2, 0xAA)).is_empty());
        // One row changed: one rows message, no format repeat.
        let mut px = vec![0xAA; 16];
        px[8..16].fill(0xBB);
        let msgs = enc.encode(DsiQueued::Frame {
            width: 4,
            height: 2,
            raw_type: 2,
            pixels: px,
        });
        assert_eq!(msgs.len(), 1);
    }

    #[test]
    fn rows_chunked_to_64kib() {
        let mut enc = DsiEncoder::new();
        // 1280x800 RGB565: row 2560 B, max 25 rows/message, 800 rows.
        let msgs = enc.encode(frame_ev(1280, 800, 0x11));
        assert_eq!(msgs.len(), 1 + 32);
        for m in &msgs[1..] {
            assert!(m.len() <= 64 * 1024 + 64, "rows message {} bytes", m.len());
        }
    }

    #[test]
    fn command_event_shape() {
        let mut enc = DsiEncoder::new();
        let msgs = enc.encode(DsiQueued::Command {
            dt: 0x39,
            data: vec![0x2A, 0x00, 0x00, 0x04, 0xFF],
        });
        assert_eq!(msgs.len(), 1);
        let m = &msgs[0];
        let n = u32::from_le_bytes(m[..4].try_into().unwrap()) as usize;
        assert_eq!(n, m.len() - 4);
        assert_eq!(&m[4..6], &[0, 0]); // topic
                                       // field 36 tag varint: (36<<3)|2 = 290 = 0xA2 0x02
        assert_eq!(&m[6..8], &[0xA2, 0x02]);
    }
}
