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

use crate::state::{BridgeState, DsiQueued, DsiWait};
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
        let reader_state = state.clone();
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
            // Wake the writer so it notices EOF without polling.
            reader_state.dsi.wake();
        });
    }
    // Writer: ack first once registered, then drain the DSI queue.
    let mut writer = stream;
    let mut acked = false;
    let mut enc = DsiEncoder::new();
    let mut consumer = 0;
    let mut seen_reset_gen = state.dsi.reset_gen();
    let mut seen_wake_gen = state.dsi.wake_gen();
    // One buffer reused across drains (audit M1), one write per
    // drain (Phase 3): encode appends framed messages directly,
    // no per-message allocation or copy.
    let mut buf = Vec::with_capacity(256 * 1024);
    while alive.load(Ordering::SeqCst) {
        if !acked {
            if registered.load(Ordering::SeqCst) {
                // Single active consumer (audit M1): claiming here
                // supersedes any previous connection's writer,
                // which wakes and exits instead of stealing events.
                consumer = state.dsi.claim_consumer();
                seen_reset_gen = state.dsi.reset_gen();
                seen_wake_gen = state.dsi.wake_gen();
                if writer
                    .write_all(&register_ack_frame())
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    return;
                }
                acked = true;
            } else {
                // Handshake only; the steady-state drain below
                // blocks on the condvar instead of polling.
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
        }
        // Block until an event, a reset/wake, or supersession
        // (audit M1) — no 5 ms polling, no idle wakeups.
        let (wait, gen) = state.dsi.wait_event(consumer, seen_wake_gen);
        seen_wake_gen = gen;
        let ev = match wait {
            DsiWait::Event(ev) => ev,
            DsiWait::Superseded => return,
            DsiWait::Woken => continue,
        };
        if !alive.load(Ordering::SeqCst) {
            return;
        }
        buf.clear();
        sync_encoder(&state, &mut enc, &mut seen_reset_gen);
        enc.encode_into(ev, &mut buf);
        while let Some(ev) = state.dsi.pop_for(consumer) {
            // A reset mid-drain clears the queue, so anything
            // popped after it is post-reset and must not diff
            // against pre-reset pixels (audit H5).
            sync_encoder(&state, &mut enc, &mut seen_reset_gen);
            enc.encode_into(ev, &mut buf);
        }
        if !buf.is_empty() && (writer.write_all(&buf).is_err() || writer.flush().is_err()) {
            return;
        }
    }
}

/// Drop stale encoder state when the guest has reset since the
/// writer last looked (audit H5): the next frame re-announces its
/// format and is sent whole instead of diffing against pre-reset
/// pixels (or vanishing if identical). Returns true on a reset.
fn sync_encoder(state: &BridgeState, enc: &mut DsiEncoder, seen_reset_gen: &mut u64) -> bool {
    let gen = state.dsi.reset_gen();
    if gen == *seen_reset_gen {
        return false;
    }
    *seen_reset_gen = gen;
    *enc = DsiEncoder::new();
    true
}

/// Stateful DsiEvent encoder: format tracking + changed-rows diff.
/// Phase 3: messages are appended framed into one caller buffer
/// (pixel bytes copied exactly once, into the socket buffer), the
/// RGB565 wire frame is the scanout Arc itself (no copy), and the
/// row diff is slice equality (memcmp) against the last Arc.
pub struct DsiEncoder {
    /// (width, height, wire format) last announced.
    announced: Option<(u32, u32, u64)>,
    /// Last frame sent, in wire-format bytes, for the row diff.
    last: std::sync::Arc<[u8]>,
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
            last: std::sync::Arc::from([] as [u8; 0]),
            frame_no: 0,
        }
    }

    /// One queued event -> zero or more framed wire messages,
    /// appended to `out`.
    pub fn encode_into(&mut self, ev: DsiQueued, out: &mut Vec<u8>) {
        match ev {
            DsiQueued::Command { dt, data } => {
                let mut cmd = field(1, dt as u64);
                cmd.extend(ld(2, &data));
                out.extend_from_slice(&wrap(&ld(36, &ld(1, &cmd))));
            }
            DsiQueued::Frame {
                width,
                height,
                raw_type,
                pixels,
            } => self.encode_frame(width, height, raw_type, pixels, out),
        }
    }

    /// Test/bench convenience: split the framed stream back into
    /// per-message buffers.
    #[cfg(test)]
    pub fn encode(&mut self, ev: DsiQueued) -> Vec<Vec<u8>> {
        let mut buf = Vec::new();
        self.encode_into(ev, &mut buf);
        let mut msgs = Vec::new();
        let mut i = 0;
        while i + 4 <= buf.len() {
            let n = u32::from_le_bytes(buf[i..i + 4].try_into().unwrap()) as usize;
            msgs.push(buf[i..i + 4 + n].to_vec());
            i += 4 + n;
        }
        msgs
    }

    fn encode_frame(
        &mut self,
        width: u32,
        height: u32,
        raw_type: u32,
        pixels: std::sync::Arc<[u8]>,
        out: &mut Vec<u8>,
    ) {
        // Wire format: 1 = RGB565_LE, 2 = BGR888 (protocol freeze).
        let (format, wire): (u64, std::sync::Arc<[u8]>) = match raw_type {
            2 => (1, pixels), // RGB565 in, RGB565 out: zero copy
            0 => {
                // RGB888 in -> BGR888 out (swap R and B).
                let mut buf = Vec::with_capacity(pixels.len());
                for px in pixels.as_chunks::<3>().0 {
                    buf.extend_from_slice(&[px[2], px[1], px[0]]);
                }
                (2, std::sync::Arc::from(buf))
            }
            12 => {
                // GRAY8 in -> RGB565 out.
                let mut buf = Vec::with_capacity(pixels.len() * 2);
                for &g in pixels.iter() {
                    let v = ((g as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (g as u16 >> 3);
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                (1, std::sync::Arc::from(buf))
            }
            _ => return,
        };
        let bpp = if format == 1 { 2usize } else { 3 };
        let row_bytes = width as usize * bpp;
        if row_bytes == 0 || wire.len() < row_bytes * height as usize {
            return;
        }
        if self.announced != Some((width, height, format)) {
            self.announced = Some((width, height, format));
            self.last = std::sync::Arc::from([] as [u8; 0]); // first frame whole
            let mut f = field(1, 1); // streaming
            f.extend(field(2, width as u64));
            f.extend(field(3, height as u64));
            f.extend(field(4, format));
            out.extend_from_slice(&wrap(&ld(36, &ld(2, &f))));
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
            return; // unchanged frame: no rows events
        }
        self.frame_no += 1;
        // 64 KiB of pixels per DpiRows (audit H1): the
        // proto/esp_cosim.proto + proto/PART_ABI.md cap, so a
        // .wasm part with the minimum 131,072-byte buffer can
        // receive it and the wire frame stays far under the
        // 256 KiB cosim-tcp limit for every width. (Phase 3's
        // 256 KiB bands breached both.) Cost vs 256 KiB: 4x the
        // rows messages per full frame (32 vs 8 at 1280x800
        // RGB565), same pixel bytes; the writer still coalesces
        // a drain into one socket write, so this is per-message
        // framing/parse overhead only. A single row wider than
        // 64 KiB still goes whole — rows are never split.
        let max_rows = (64 * 1024 / row_bytes).max(1);
        for (y, rows) in bands {
            let mut done = 0;
            while done < rows {
                let n = (rows - done).min(max_rows);
                let px = &wire[(y + done) * row_bytes..(y + done + n) * row_bytes];
                append_rows_message(out, self.frame_no, (y + done) as u64, n as u64, px);
                done += n;
            }
        }
        self.last = wire;
    }
}

fn varint_len(mut n: u64) -> usize {
    let mut len = 1;
    while n >= 0x80 {
        n >>= 7;
        len += 1;
    }
    len
}

fn append_varint(out: &mut Vec<u8>, mut n: u64) {
    loop {
        let mut b = (n & 0x7F) as u8;
        n >>= 7;
        if n != 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            return;
        }
    }
}

fn append_field(out: &mut Vec<u8>, num: u64, value: u64) {
    append_varint(out, num << 3);
    append_varint(out, value);
}

fn append_ld_header(out: &mut Vec<u8>, num: u64, len: usize) {
    append_varint(out, (num << 3) | 2);
    append_varint(out, len as u64);
}

/// Append one framed DpiRows message: length + topic(0) +
/// EmulatorMessage{36: DsiEvent{3: DpiRows{1,2,3,4:pixels}}}.
/// Sizes are computed up front so pixels copy exactly once.
fn append_rows_message(out: &mut Vec<u8>, frame: u64, y: u64, rows: u64, px: &[u8]) {
    let r_len = varint_len(1 << 3)
        + varint_len(frame)
        + varint_len(2 << 3)
        + varint_len(y)
        + varint_len(3 << 3)
        + varint_len(rows)
        + varint_len((4 << 3) | 2)
        + varint_len(px.len() as u64)
        + px.len();
    let ev_len = varint_len((3 << 3) | 2) + varint_len(r_len as u64) + r_len;
    let msg_len = varint_len((36 << 3) | 2) + varint_len(ev_len as u64) + ev_len;
    out.reserve(4 + 2 + msg_len);
    out.extend_from_slice(&((2 + msg_len) as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // empty topic
    append_ld_header(out, 36, ev_len);
    append_ld_header(out, 3, r_len);
    append_field(out, 1, frame);
    append_field(out, 2, y);
    append_field(out, 3, rows);
    append_ld_header(out, 4, px.len());
    out.extend_from_slice(px);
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
    // Checked throughout (audit H2): a crafted length must not
    // overflow usize — panic in debug, or wrap to a small offset
    // and loop forever in is_register in release.
    match wire {
        0 => read_varint(buf, i).map(|(_, n)| n),
        1 => i.checked_add(8).filter(|n| *n <= buf.len()),
        2 => {
            let (len, n) = read_varint(buf, i)?;
            usize::try_from(len)
                .ok()
                .and_then(|len| n.checked_add(len))
                .filter(|n| *n <= buf.len())
        }
        5 => i.checked_add(4).filter(|n| *n <= buf.len()),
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
            pixels: std::sync::Arc::from(vec![fill; (w * h * 2) as usize]),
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
            pixels: std::sync::Arc::from(px),
        });
        assert_eq!(msgs.len(), 1);
    }

    #[test]
    fn rows_chunked_to_64kib() {
        // Audit H1: 64 KiB of pixels per DpiRows (proto cap).
        let mut enc = DsiEncoder::new();
        // 1280x800 RGB565: row 2560 B, max 25 rows/message
        // (25*2560 = 64,000 <= 65,536), 800 rows -> 32 messages.
        let msgs = enc.encode(frame_ev(1280, 800, 0x11));
        assert_eq!(msgs.len(), 1 + 32);
        for m in &msgs[1..] {
            assert!(m.len() <= 64 * 1024 + 64, "rows message {} bytes", m.len());
        }
        // Width whose row divides 256 KiB exactly (the old breach:
        // 128 rows x 2048 B = 262,144 B + header > 256 KiB wire).
        let mut enc = DsiEncoder::new();
        let msgs = enc.encode(frame_ev(1024, 128, 0x11));
        assert_eq!(msgs.len(), 1 + 4); // 32 rows/message
        for m in &msgs[1..] {
            assert!(m.len() <= 64 * 1024 + 64, "rows message {} bytes", m.len());
        }
    }

    #[test]
    fn skip_field_rejects_overflowing_lengths() {
        // Audit H2: crafted varint lengths near u64::MAX.
        let huge = varint(u64::MAX);
        // Wire type 2 (length-delimited) with len = u64::MAX.
        let mut msg = vec![(3 << 3) | 2];
        msg.extend(&huge);
        assert!(!is_register(&msg));
        assert_eq!(skip_field(&msg, 1, 2), None);
        // Fixed-width skips at the edge of usize.
        assert_eq!(skip_field(&[], usize::MAX, 1), None);
        assert_eq!(skip_field(&[], usize::MAX, 5), None);
        assert_eq!(skip_field(&[0; 8], 0, 1), Some(8));
        assert_eq!(skip_field(&[0; 4], 0, 5), Some(4));
        // A register field after a well-formed skipped field is
        // still found.
        let mut msg = vec![(3 << 3) | 2, 2, 0xAA, 0xBB];
        msg.extend(ld(4, &[0x08, 0x01]));
        assert!(is_register(&msg));
    }

    #[test]
    fn encoder_resets_on_guest_reset() {
        // Audit H5: same geometry + identical pixels after a
        // reset must re-announce format and resend the frame.
        let state = BridgeState::new("esp32p4");
        let mut enc = DsiEncoder::new();
        let mut seen = state.dsi.reset_gen();
        assert!(!sync_encoder(&state, &mut enc, &mut seen));
        assert_eq!(enc.encode(frame_ev(4, 2, 0xAA)).len(), 2);
        assert!(enc.encode(frame_ev(4, 2, 0xAA)).is_empty());
        state.dsi.reset();
        assert!(sync_encoder(&state, &mut enc, &mut seen));
        assert!(!sync_encoder(&state, &mut enc, &mut seen));
        assert_eq!(enc.encode(frame_ev(4, 2, 0xAA)).len(), 2);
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
    /// Phase 3 synthetic display benchmark (docs/core-speed-plan.md):
    /// 1280x800 RGB565 encode cost at full / partial / no change.
    /// Run: cargo test --release bench_display -- --ignored --nocapture
    /// ms/frame x 60 / 10 = % of one core at 60 fps.
    #[test]
    #[ignore]
    fn bench_display_encode() {
        let (w, h) = (1280u32, 800u32);
        let mk = |fill: u8| DsiQueued::Frame {
            width: w,
            height: h,
            raw_type: 2,
            pixels: std::sync::Arc::from(vec![fill; (w * h * 2) as usize]),
        };
        for (name, frames) in [
            (
                "full-change",
                (0..300)
                    .map(|i| mk(if i % 2 == 0 { 0x11 } else { 0x22 }))
                    .collect::<Vec<_>>(),
            ),
            ("unchanged", (0..300).map(|_| mk(0x11)).collect::<Vec<_>>()),
        ] {
            let mut enc = DsiEncoder::new();
            let t = std::time::Instant::now();
            let mut bytes = 0usize;
            let mut buf = Vec::new();
            for f in frames {
                buf.clear();
                enc.encode_into(f, &mut buf);
                bytes += buf.len();
            }
            let ms = t.elapsed().as_secs_f64() * 1e3 / 300.0;
            eprintln!("bench bridge encode {name}: {ms:.3} ms/frame, {:.1}% core @60fps, {bytes} wire bytes", ms * 6.0);
        }
        // Partial: 80 of 800 rows change each frame (muse-like UI update).
        let mut enc = DsiEncoder::new();
        let mut buf = Vec::new();
        let mut px = vec![0x11u8; (w * h * 2) as usize];
        let t = std::time::Instant::now();
        let mut bytes = 0usize;
        for i in 0..300 {
            let row = (i % 10) * 80;
            px[row * 2560..(row + 80) * 2560].fill(if i % 2 == 0 { 0x22 } else { 0x33 });
            let f = DsiQueued::Frame {
                width: w,
                height: h,
                raw_type: 2,
                pixels: std::sync::Arc::from(px.clone()),
            };
            buf.clear();
            enc.encode_into(f, &mut buf);
            bytes += buf.len();
        }
        let ms = t.elapsed().as_secs_f64() * 1e3 / 300.0;
        eprintln!("bench bridge encode partial-80rows: {ms:.3} ms/frame, {:.1}% core @60fps, {bytes} wire bytes", ms * 6.0);
    }

    fn cpu_ms() -> f64 {
        // utime+stime from /proc/self/stat (fields 14,15; 100 Hz).
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
        let f: Vec<&str> = stat
            .rsplit(')')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .collect();
        // f[0] is field 3 (state); utime is field 14 -> f[11].
        let ticks: u64 = f.get(11).and_then(|v| v.parse().ok()).unwrap_or(0)
            + f.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
        ticks as f64 * 10.0
    }

    /// Phase 3 transport gate: loopback cosim-tcp at synthetic
    /// 60 fps x 1280x800 full-change, encode + socket + read
    /// discard, process CPU (both threads). Plan: add memfd
    /// transport only if this profiles >10% of host CPU.
    #[test]
    #[ignore]
    fn bench_display_tcp_loopback() {
        use std::io::{Read, Write};
        let state = std::sync::Arc::new(crate::state::BridgeState::new("bench"));
        let st = state.clone();
        std::thread::spawn(move || {
            let _ = serve("127.0.0.1:18777", st);
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        let mut client = std::net::TcpStream::connect("127.0.0.1:18777").unwrap();
        let _ = client.set_nodelay(true);
        let reg = gui_register();
        client.write_all(&(reg.len() as u32).to_le_bytes()).unwrap();
        client.write_all(&reg).unwrap();
        let frames = 300usize;
        let msgs_expected = 1 + 1 + frames * 32; // ack + format + rows (64 KiB bands, audit H1)
        let reader = std::thread::spawn(move || {
            let mut msgs = 0usize;
            let mut bytes = 0usize;
            let mut head = [0u8; 4];
            let mut buf = vec![0u8; 256 * 1024];
            while msgs < msgs_expected {
                client.read_exact(&mut head).unwrap();
                let mut n = u32::from_le_bytes(head) as usize;
                bytes += 4 + n;
                while n > 0 {
                    let take = n.min(buf.len());
                    client.read_exact(&mut buf[..take]).unwrap();
                    n -= take;
                }
                msgs += 1;
            }
            bytes
        });
        let cpu0 = cpu_ms();
        let t = std::time::Instant::now();
        for i in 0..frames {
            state.dsi.push(DsiQueued::Frame {
                width: 1280,
                height: 800,
                raw_type: 2,
                pixels: std::sync::Arc::from(vec![
                    if i % 2 == 0 { 0x11 } else { 0x22 };
                    1280 * 800 * 2
                ]),
            });
            // Pace injection to 60 fps like the synthetic benchmark.
            let target = std::time::Duration::from_micros(16_667 * (i as u64 + 1));
            if t.elapsed() < target {
                std::thread::sleep(target - t.elapsed());
            }
        }
        let bytes = reader.join().unwrap();
        let wall = t.elapsed().as_secs_f64();
        let cpu = cpu_ms() - cpu0;
        eprintln!("bench tcp loopback 60fps full-change: {bytes} bytes in {wall:.2}s, process CPU {cpu:.0} ms = {:.1}% of one core", cpu / (wall * 10.0));
    }
}
