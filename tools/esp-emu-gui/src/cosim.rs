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

use crate::frame::{valid_geometry, Frame, SharedFrame};

/// Largest cosim frame the GUI reads (audit medium 20): the
/// ack and every later frame share this cap, checked from
/// the length header before any allocation. A 64 KiB-rows
/// DpiRows message is far under it.
const MAX_COSIM_FRAME: usize = 16 * 1024 * 1024;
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
                // Compare before casting/adding: a hostile or
                // corrupt length near u64::MAX would overflow
                // `i + n` (panic in debug, wrap in release).
                if n > (buf.len() - i) as u64 {
                    break;
                }
                let n = n as usize;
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

/// Borrowed variant of `decode` for the rows hot path (Phase 3):
/// length-delimited payloads are slices of the input, varint
/// payloads carry their value. The old path copied every 64 KiB
/// rows chunk three times (outer decode, inner decode, DpiRows).
/// Same stop-on-malformed semantics as `decode`.
fn decode_borrowed(buf: &[u8]) -> Vec<(u64, u64, &[u8], u64)> {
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
                out.push((num, wire, &buf[i..ni], v));
                i = ni;
            }
            2 => {
                let (n, ni) = match read_varint(buf, i) {
                    Some(t) => t,
                    None => break,
                };
                i = ni;
                if n > (buf.len() - i) as u64 {
                    break;
                }
                let n = n as usize;
                out.push((num, wire, &buf[i..i + n], 0));
                i += n;
            }
            1 => {
                if i + 8 > buf.len() {
                    break;
                }
                out.push((num, wire, &buf[i..i + 8], 0));
                i += 8;
            }
            5 => {
                if i + 4 > buf.len() {
                    break;
                }
                out.push((num, wire, &buf[i..i + 4], 0));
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

/// Parsed `DpiFormat` (DsiEvent field 2): 1=streaming, 2=width,
/// 3=height, 4=format (1=RGB565, 2=BGR888). `bpp` is 0 for an
/// unknown format, which the caller treats as fatal.
struct DpiFormat {
    streaming: bool,
    width: usize,
    height: usize,
    format: u64,
    bpp: usize,
}

fn parse_dpi_format(ev: &[u8]) -> DpiFormat {
    let mut f = DpiFormat {
        streaming: false,
        width: 0,
        height: 0,
        format: 0,
        bpp: 0,
    };
    for (num, _w, v) in decode(ev) {
        match num {
            1 => f.streaming = varint_value(&v) != 0,
            // Checked narrowing: a width past u32 is invalid
            // geometry (0), never a truncated plausible one.
            2 => {
                f.width = usize::try_from(varint_value(&v))
                    .ok()
                    .filter(|w| *w <= 8192)
                    .unwrap_or(0)
            }
            3 => {
                f.height = usize::try_from(varint_value(&v))
                    .ok()
                    .filter(|h| *h <= 8192)
                    .unwrap_or(0)
            }
            4 => f.format = varint_value(&v),
            _ => {}
        }
    }
    f.bpp = match f.format {
        1 => 2, // RGB565
        2 => 3, // BGR888
        _ => 0,
    };
    f
}

/// Parsed `DpiRows` (DsiEvent field 3): 1=frame, 2=y, 3=rows,
/// 4=pixels.
struct DpiRows<'a> {
    frame: u64,
    y: usize,
    rows: usize,
    pixels: &'a [u8],
}

fn parse_dpi_rows<'a>(ev: &'a [u8]) -> DpiRows<'a> {
    let mut r = DpiRows {
        frame: 0,
        y: 0,
        rows: 0,
        pixels: &[],
    };
    for (num, _w, v, value) in decode_borrowed(ev) {
        match num {
            1 => r.frame = value,
            2 => r.y = value as usize,
            3 => r.rows = value as usize,
            4 => r.pixels = v,
            _ => {}
        }
    }
    r
}

fn read_exact(stream: &mut TcpStream, n: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    stream.read_exact(&mut buf)?;
    Ok(buf)
}

/// Counters shared with the GUI thread for the fps HUD / summary.
#[derive(Default)]
pub struct CosimStats {
    /// Content frames published to the GUI for presentation (on
    /// completion, partial when the next frame starts, or the
    /// session-end flush when a Reset drops the connection —
    /// the event loop is still running then and does present
    /// it). The final-shutdown flush is deliberately NOT
    /// counted: it is published after the event loop has
    /// exited, so it can never be presented or coalesced, and
    /// counting it broke the summary identity
    /// `presents + coalesced == received` by 1 (Dec 13 live
    /// run). It still lands in the shared framebuffer, so the
    /// exit screenshot shows it. See `flush_counts_as_received`.
    pub frames: AtomicU64,
    pub rows_events: AtomicU64,
    pub format_events: AtomicU64,
    pub command_events: AtomicU64,
    pub dsi_bytes: AtomicU64,
    /// Pixel format of the current DSI stream (1=RGB565, 2=BGR888).
    pub format: AtomicU64,
}

/// Publish a content frame into the shared framebuffer.
/// `count_as_received` is true for frames the GUI can still
/// present or coalesce (they belong in `stats.frames` /
/// `received`) and false only for the final-shutdown flush,
/// which is published so the exit screenshot shows the latest
/// content and must not enter the presents/coalesced
/// accounting. The caller wakes the event loop.
fn publish_frame(shared: &SharedFrame, stats: &CosimStats, frame: Frame, count_as_received: bool) {
    if count_as_received {
        stats.frames.fetch_add(1, Ordering::Relaxed);
    }
    shared.publish(Arc::new(frame));
}

/// Whether the session-end flush of the in-progress partial
/// frame counts as `received`. A Reset drops the cosim
/// connection while the event loop keeps running: the flush is
/// presented like any other frame (verified live — excluding
/// it made presents exceed received by 1), so it counts. Final
/// shutdown sets `stop` after the event loop has exited: the
/// flush can only reach the exit screenshot, never a present,
/// so it must not count.
fn flush_counts_as_received(stop_requested: bool) -> bool {
    !stop_requested
}

/// Convert one RGB565 row-chunk into RGBA8, writing into `dst`.
/// `src` is `pixels * 2` bytes LE RGB565; `dst` is `pixels * 4` bytes.
fn rgb565_to_rgba(src: &[u8], dst: &mut [u8]) {
    // Phase 3: the iterator form auto-vectorizes only with AVX2
    // in the target (0.16 ms/frame at 1280x800) vs 1.77 ms on
    // the generic x86-64 baseline, so dispatch at runtime.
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
        let r = (v >> 11) & 0x1f;
        let g = (v >> 5) & 0x3f;
        let b = v & 0x1f;
        out[0] = ((r << 3) | (r >> 2)) as u8;
        out[1] = ((g << 2) | (g >> 4)) as u8;
        out[2] = ((b << 3) | (b >> 2)) as u8;
        out[3] = 255;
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

/// Assembles `DpiRows` chunks into complete frames (audit M2).
///
/// The old inline logic published a frame only when the *next*
/// frame's first rows arrived — a systematic one-frame lag
/// (~1 s at 1 fps), the first frame held until frame 2, and a
/// stale pre-reset frame published after a guest reset. This
/// assembler publishes as soon as every row of the current
/// frame has been covered, and falls back to publishing the
/// partial frame when the next frame starts, so partial frames
/// are still shown exactly once. At session end the unpublished
/// partial is flushed to the shared framebuffer; whether it
/// counts as received depends on why the session ended (see
/// `flush_counts_as_received`).
struct FrameAssembler {
    width: usize,
    height: usize,
    bpp: usize,
    work: Vec<u8>,
    covered: Vec<bool>,
    covered_rows: usize,
    current: Option<u64>,
    published: bool,
}

impl FrameAssembler {
    fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            bpp: 0,
            work: Vec::new(),
            covered: Vec::new(),
            covered_rows: 0,
            current: None,
            published: false,
        }
    }

    /// Adopt a new geometry; returns the blank frame to publish
    /// so the GUI resizes its buffer. Any in-progress frame of
    /// the old geometry is dropped, never published stale.
    fn set_geometry(&mut self, width: usize, height: usize, bpp: usize) -> Frame {
        // Caller validates; refuse here too rather than
        // allocate from wire geometry (audit medium 20).
        if !valid_geometry(width as u32, height as u32)
            || width > u32::MAX as usize
            || height > u32::MAX as usize
            || !(2..=3).contains(&bpp)
        {
            return Frame::blank(self.width as u32, self.height as u32);
        }
        self.width = width;
        self.height = height;
        self.bpp = bpp;
        self.work = vec![0u8; width * height * 4]; // valid_geometry bounds this
        self.covered = vec![false; height];
        self.covered_rows = 0;
        self.current = None;
        self.published = false;
        Frame {
            width: width as u32,
            height: height as u32,
            rgba: self.work.clone(),
            content: false,
        }
    }

    fn snapshot(&self) -> Frame {
        Frame {
            width: self.width as u32,
            height: self.height as u32,
            rgba: self.work.clone(),
            content: true,
        }
    }

    fn start_frame(&mut self, fno: u64) {
        self.current = Some(fno);
        self.published = false;
        self.covered.iter_mut().for_each(|c| *c = false);
        self.covered_rows = 0;
    }

    /// Apply one `DpiRows` chunk. Returns the frames to publish
    /// now: a completed current frame, and/or the previous
    /// frame if it never completed before this one started.
    fn apply_rows(&mut self, fno: u64, y: usize, rows: usize, pixels: &[u8]) -> Vec<Frame> {
        let mut out = Vec::new();
        if self.current != Some(fno) {
            if self.current.is_some() && !self.published && self.width > 0 {
                out.push(self.snapshot());
            }
            self.start_frame(fno);
        }
        if self.width > 0 && !pixels.is_empty() {
            let row_bytes = self.width * 4;
            let src_need = rows.saturating_mul(self.width).saturating_mul(self.bpp);
            let in_bounds = y.checked_add(rows).is_some_and(|end| end <= self.height)
                && pixels.len() >= src_need;
            if in_bounds {
                let at = y * row_bytes;
                let need = rows * row_bytes;
                match self.bpp {
                    2 => rgb565_to_rgba(&pixels[..src_need], &mut self.work[at..at + need]),
                    3 => bgr888_to_rgba(&pixels[..src_need], &mut self.work[at..at + need]),
                    _ => {}
                }
                if self.bpp == 2 || self.bpp == 3 {
                    for row in y..y + rows {
                        if !self.covered[row] {
                            self.covered[row] = true;
                            self.covered_rows += 1;
                        }
                    }
                }
            }
        }
        if !self.published && self.height > 0 && self.covered_rows >= self.height {
            self.published = true;
            out.push(self.snapshot());
        }
        out
    }

    /// The in-progress frame if it was never published (shutdown
    /// path), so the final screenshot shows the latest content.
    fn take_unpublished(&mut self) -> Option<Frame> {
        if self.current.is_some() && !self.published && self.width > 0 {
            self.published = true;
            Some(self.snapshot())
        } else {
            None
        }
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
            log_warn!("cosim: nothing listening at {addr}: is esp-emu running with --cosim-tcp?");
            return;
        }
    };
    let _ = stream.set_nodelay(true);
    log_info!("cosim: connected to {addr}");

    // Register as "esp-emu-gui" with a DsiClaim vc 0.
    let dsi_claim = ld(20, &field(1, 0)); // Claim.dsi = DsiClaim{vc: 0}
    let mut reg = field(1, 1); // Register version(?) = 1
    reg.extend(ld(2, b"esp-emu-gui"));
    reg.extend(ld(3, &dsi_claim));
    let reg_msg = ld(4, &reg); // EmulatorMessage.register
    let mut frame = (reg_msg.len() as u32).to_le_bytes().to_vec();
    frame.extend(&reg_msg);
    if stream.write_all(&frame).is_err() {
        log_warn!("cosim: failed to send register");
        return;
    }

    // First frame back is the RegisterAck: EmulatorMessage field 5.
    let head = match read_exact(&mut stream, 4) {
        Ok(h) => h,
        Err(_) => {
            log_warn!("cosim: no ack frame");
            return;
        }
    };
    let n = u32::from_le_bytes(head.try_into().unwrap()) as usize;
    if n == 0 || n > MAX_COSIM_FRAME {
        log_warn!("cosim: implausible ack length {n}, stopping");
        return;
    }
    let payload = match read_exact(&mut stream, n) {
        Ok(p) => p,
        Err(_) => {
            log_warn!("cosim: short ack frame");
            return;
        }
    };
    if payload.len() < 2 {
        log_warn!("cosim: malformed ack frame");
        return;
    }
    let tl = u16::from_le_bytes(payload[..2].try_into().unwrap()) as usize;
    if 2 + tl > payload.len() {
        log_warn!("cosim: malformed ack frame");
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
        log_error!("cosim: registration refused: {reason}");
        return;
    }
    log_info!("cosim: registered ok");

    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));

    let mut width = 0usize;
    let mut height = 0usize;
    let mut bpp = 0usize;
    let mut assembler = FrameAssembler::new();
    let mut payload_buf: Vec<u8> = Vec::new(); // reused per message (Phase 3)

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
        if n == 0 || n > MAX_COSIM_FRAME {
            log_error!("cosim: implausible frame length {n}, stopping");
            break;
        }
        payload_buf.resize(n, 0);
        if stream.read_exact(&mut payload_buf).is_err() {
            break;
        }
        let payload = &payload_buf[..];
        if payload.len() < 2 {
            continue;
        }
        let tl = u16::from_le_bytes(payload[..2].try_into().unwrap()) as usize;
        if 2 + tl > payload.len() {
            continue;
        }
        let msg = &payload[2 + tl..];
        for (num, _w, v, _value) in decode_borrowed(msg) {
            if num != 36 {
                continue; // only DsiEvent
            }
            stats.dsi_bytes.fetch_add(v.len() as u64, Ordering::Relaxed);
            for (en, _ew, ev, _value) in decode_borrowed(v) {
                match en {
                    1 => {
                        stats.command_events.fetch_add(1, Ordering::Relaxed);
                    }
                    2 => {
                        stats.format_events.fetch_add(1, Ordering::Relaxed);
                        let f = parse_dpi_format(ev);
                        let (streaming, fmt, new_bpp) = (f.streaming, f.format, f.bpp);
                        if new_bpp == 0 {
                            log_error!("cosim: unknown pixel format {fmt}, stopping");
                            return;
                        }
                        if !valid_geometry(f.width as u32, f.height as u32)
                            || f.width > u32::MAX as usize
                            || f.height > u32::MAX as usize
                        {
                            log_error!(
                                "cosim: implausible geometry {}x{}, stopping",
                                f.width,
                                f.height
                            );
                            return;
                        }
                        stats.format.store(fmt, Ordering::Relaxed);
                        if (f.width, f.height, new_bpp) != (width, height, bpp) {
                            width = f.width;
                            height = f.height;
                            bpp = new_bpp;
                            // Publish the blank frame of the new
                            // geometry so the GUI resizes its buffer.
                            let blank = assembler.set_geometry(width, height, bpp);
                            shared.publish(Arc::new(blank));
                            let _ = proxy.send_event(());
                        }
                        log_info!(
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
                        let r = parse_dpi_rows(ev);
                        // Publish on completion (all rows covered),
                        // not on next-frame arrival (audit M2).
                        for frame in assembler.apply_rows(r.frame, r.y, r.rows, r.pixels) {
                            // A frame completing after `stop` is set (event
                            // loop exited, main joining this thread) can
                            // never be presented or coalesced; publish it
                            // for the exit screenshot without counting it,
                            // same rule as the session-end flush below.
                            // Counting it broke presents+coalesced==received
                            // by the frames in the 500 ms read-timeout window
                            // (Phase 1a DSI live runs: 1-2 frames at 2 fps).
                            publish_frame(&shared, &stats, frame, !stop.load(Ordering::SeqCst));
                            let _ = proxy.send_event(());
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Publish the in-progress frame at session end. On final
    // shutdown (`stop` set, event loop already exited) it only
    // feeds the exit screenshot and is not counted in `frames`
    // — counting it made `presents + coalesced == received`
    // fail by 1 (Dec 13 live run). On a Reset connection drop
    // the loop is still running and presents the flush, so it
    // counts like any other frame.
    if let Some(frame) = assembler.take_unpublished() {
        let count = flush_counts_as_received(stop.load(Ordering::SeqCst));
        publish_frame(&shared, &stats, frame, count);
        let _ = proxy.send_event(());
    }
    log_info!("cosim: io thread exiting");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RGB565 chunk for a 2-wide panel: `rows` rows of one colour.
    fn chunk(rows: usize, v: u16) -> Vec<u8> {
        v.to_le_bytes().repeat(rows * 2)
    }

    fn assembler() -> FrameAssembler {
        let mut a = FrameAssembler::new();
        let blank = a.set_geometry(2, 4, 2);
        assert!(!blank.content);
        a
    }

    #[test]
    fn implausible_geometry_refused() {
        // Audit medium 20: wire geometry must not size
        // allocations; ack/frame lengths share the cap.
        let mut a = FrameAssembler::new();
        let blank = a.set_geometry(usize::MAX, usize::MAX, 2);
        assert_eq!((blank.width, blank.height), (2, 2));
        assert_eq!((a.width, a.height), (0, 0), "geometry not adopted");
        let _ = a.set_geometry(8192, 8192, 2);
        assert_eq!((a.width, a.height), (0, 0));
        // DpiFormat with a width past u32 parses as invalid (0).
        let mut ev = field(1, 1);
        ev.extend(field(2, u64::from(u32::MAX) + 1));
        ev.extend(field(3, 800));
        ev.extend(field(4, 1));
        let f = parse_dpi_format(&ev);
        assert_eq!(f.width, 0);
        assert!(!valid_geometry(f.width as u32, f.height as u32));
    }

    #[test]
    fn publishes_on_completion_not_next_frame() {
        // Audit M2: the frame must come out when its last rows
        // land, without waiting for frame 2 to start.
        let mut a = assembler();
        assert!(a.apply_rows(1, 0, 2, &chunk(2, 0xffff)).is_empty());
        let out = a.apply_rows(1, 2, 2, &chunk(2, 0xffff));
        assert_eq!(out.len(), 1);
        assert!(out[0].content);
        assert_eq!(&out[0].rgba[..4], &[255, 255, 255, 255]);
        // Frame 2 starting must not republish frame 1.
        assert!(a.apply_rows(2, 0, 2, &chunk(2, 0x0000)).is_empty());
        // And shutdown has nothing unpublished for frame 1; the
        // partial frame 2 comes out once.
        assert!(a.take_unpublished().is_some());
        assert!(a.take_unpublished().is_none());
    }

    #[test]
    fn partial_frame_published_once_when_next_starts() {
        let mut a = assembler();
        assert!(a.apply_rows(1, 0, 2, &chunk(2, 0xffff)).is_empty());
        // Frame 2 starts before frame 1 completed: frame 1 is
        // published (partial), exactly once.
        let out = a.apply_rows(2, 0, 4, &chunk(4, 0x0000));
        assert_eq!(out.len(), 2);
        assert_eq!(&out[0].rgba[..4], &[255, 255, 255, 255]);
        assert_eq!(&out[1].rgba[..4], &[0, 0, 0, 255]);
        assert!(a.take_unpublished().is_none());
    }

    #[test]
    fn reset_numbering_and_geometry_change_drop_stale() {
        let mut a = assembler();
        // Complete frame 7, then a reset restarts numbering at 1:
        // the completed frame is not republished.
        assert_eq!(a.apply_rows(7, 0, 4, &chunk(4, 0xffff)).len(), 1);
        assert!(a.apply_rows(1, 0, 2, &chunk(2, 0x0000)).is_empty());
        // Geometry change drops the partial frame entirely.
        let blank = a.set_geometry(2, 2, 2);
        assert!(!blank.content);
        assert!(a.take_unpublished().is_none());
        assert_eq!(a.apply_rows(1, 0, 2, &chunk(2, 0xffff)).len(), 1);
    }

    #[test]
    fn out_of_bounds_rows_do_not_complete_frame() {
        let mut a = assembler();
        // y+rows past the panel height: rejected, no coverage.
        assert!(a.apply_rows(1, 3, 2, &chunk(2, 0xffff)).is_empty());
        assert!(a.apply_rows(1, 0, 3, &chunk(3, 0xffff)).is_empty());
        assert_eq!(a.apply_rows(1, 3, 1, &chunk(1, 0xffff)).len(), 1);
    }

    #[test]
    fn shutdown_flush_accounting_depends_on_stop() {
        // Dec 13 live run: the final-shutdown flush was counted
        // in `frames` (received) but never presented or
        // coalesced (event loop already exited), so
        // `presents + coalesced == received` failed by 1. It
        // must still reach the shared framebuffer (exit
        // screenshot) without entering the accounting. A Reset
        // connection drop is the opposite: the loop is running
        // and presents the flush, so it must count — excluding
        // it made presents exceed received by 1 in the fix's
        // first live re-run.
        assert!(!flush_counts_as_received(true));
        assert!(flush_counts_as_received(false));

        let shared = SharedFrame::new(2, 4);
        let stats = CosimStats::default();
        let mut a = assembler();

        // In-session completed frame: counted.
        let out = a.apply_rows(1, 0, 4, &chunk(4, 0xffff));
        assert_eq!(out.len(), 1);
        for frame in out {
            publish_frame(&shared, &stats, frame, true);
        }
        assert_eq!(stats.frames.load(Ordering::Relaxed), 1);
        let gen_before_flush = shared.generation();

        // Partial frame 2, flushed at final shutdown: published
        // to the shared framebuffer, not counted as received.
        assert!(a.apply_rows(2, 0, 2, &chunk(2, 0x0000)).is_empty());
        let flush = a.take_unpublished().expect("partial frame flushed");
        publish_frame(&shared, &stats, flush, flush_counts_as_received(true));
        assert_eq!(stats.frames.load(Ordering::Relaxed), 1);
        assert_eq!(shared.generation(), gen_before_flush + 1);
        let (frame, _) = shared.get();
        assert!(frame.content);
        assert_eq!(&frame.rgba[..4], &[0, 0, 0, 255]);

        // Partial frame 3, flushed on a Reset drop: counted,
        // because the running event loop will present it.
        assert!(a.apply_rows(3, 0, 2, &chunk(2, 0xffff)).is_empty());
        let flush = a.take_unpublished().expect("partial frame flushed");
        publish_frame(&shared, &stats, flush, flush_counts_as_received(false));
        assert_eq!(stats.frames.load(Ordering::Relaxed), 2);
    }

    // --- audit M7: decoder / converter tests ---

    /// Wire-type 1 (64-bit) field with raw payload bytes.
    fn fixed64(num: u64, payload: [u8; 8]) -> Vec<u8> {
        let mut out = varint((num << 3) | 1);
        out.extend_from_slice(&payload);
        out
    }

    /// Wire-type 5 (32-bit) field with raw payload bytes.
    fn fixed32(num: u64, payload: [u8; 4]) -> Vec<u8> {
        let mut out = varint((num << 3) | 5);
        out.extend_from_slice(&payload);
        out
    }

    #[test]
    fn varint_encoder_round_trips_boundaries() {
        // Exact encodings at the 7-bit group boundaries.
        assert_eq!(varint(0), [0x00]);
        assert_eq!(varint(127), [0x7f]);
        assert_eq!(varint(128), [0x80, 0x01]);
        assert_eq!(varint(300), [0xac, 0x02]);
        assert_eq!(varint(16_384), [0x80, 0x80, 0x01]);
        assert_eq!(
            varint(u64::MAX),
            [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]
        );
        for v in [0, 1, 63, 127, 128, 300, 16_383, 16_384, 1 << 32, u64::MAX] {
            let enc = varint(v);
            assert_eq!(read_varint(&enc, 0), Some((v, enc.len())), "value {v}");
        }
    }

    #[test]
    fn read_varint_offset_and_truncation() {
        let buf = [0xaa, 0xac, 0x02, 0xbb];
        // Reads at an offset and reports the next index.
        assert_eq!(read_varint(&buf, 1), Some((300, 3)));
        // Empty input, offset past the end, and a continuation
        // byte with nothing after it are all None, not a panic.
        assert_eq!(read_varint(&[], 0), None);
        assert_eq!(read_varint(&buf, buf.len()), None);
        assert_eq!(read_varint(&buf, buf.len() + 10), None);
        assert_eq!(read_varint(&[0x80], 0), None);
        assert_eq!(read_varint(&[0xff, 0xff], 0), None);
    }

    #[test]
    fn read_varint_rejects_overlong_beyond_64_bits() {
        // Ten continuation bytes: the shift >= 70 guard fires.
        assert_eq!(read_varint(&[0xff; 10], 0), None);
        // Eleven bytes, even with a terminator, is rejected.
        let mut eleven = vec![0xff; 10];
        eleven.push(0x01);
        assert_eq!(read_varint(&eleven, 0), None);
        // But the canonical 10-byte u64::MAX is accepted.
        let max = varint(u64::MAX);
        assert_eq!(max.len(), 10);
        assert_eq!(read_varint(&max, 0), Some((u64::MAX, 10)));
    }

    #[test]
    fn decode_empty_and_mixed_fields_in_order() {
        assert!(decode(&[]).is_empty());
        let mut buf = field(1, 300);
        buf.extend(ld(2, b"hi"));
        buf.extend(field(1, 7)); // duplicate field, kept in order
        buf.extend(ld(3, &[])); // empty length-delimited payload
        buf.extend(field(536_870_911, 1)); // largest legal field no.
        let out = decode(&buf);
        assert_eq!(out.len(), 5);
        assert_eq!((out[0].0, out[0].1), (1, 0));
        assert_eq!(varint_value(&out[0].2), 300);
        assert_eq!(out[1], (2, 2, b"hi".to_vec()));
        assert_eq!((out[2].0, varint_value(&out[2].2)), (1, 7));
        assert_eq!(out[3], (3, 2, Vec::new()));
        assert_eq!((out[4].0, varint_value(&out[4].2)), (536_870_911, 1));
    }

    #[test]
    fn decode_unknown_fields_do_not_disturb_known_ones() {
        // Unknown fields of every wire type interleaved between
        // known ones: the known fields still parse, in order.
        let mut buf = field(1, 42);
        buf.extend(field(50, 1));
        buf.extend(ld(51, b"skip me"));
        buf.extend(fixed64(52, [1, 2, 3, 4, 5, 6, 7, 8]));
        buf.extend(fixed32(53, [9, 10, 11, 12]));
        buf.extend(field(2, 43));
        let known: Vec<(u64, u64)> = decode(&buf)
            .iter()
            .filter(|(num, _, _)| *num <= 2)
            .map(|(num, _, v)| (*num, varint_value(v)))
            .collect();
        assert_eq!(known, [(1, 42), (2, 43)]);
    }

    #[test]
    fn decode_wire_types_1_and_5_payloads() {
        let mut buf = fixed64(4, [0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]);
        buf.extend(fixed32(5, [0xde, 0xad, 0xbe, 0xef]));
        buf.extend(field(6, 1)); // parsing continues after them
        let out = decode(&buf);
        assert_eq!(out.len(), 3);
        // Payloads are the raw bytes, order preserved.
        assert_eq!(out[0], (4, 1, vec![8, 7, 6, 5, 4, 3, 2, 1]));
        assert_eq!(out[1], (5, 5, vec![0xde, 0xad, 0xbe, 0xef]));
        assert_eq!((out[2].0, varint_value(&out[2].2)), (6, 1));
    }

    #[test]
    fn decode_unknown_wire_type_stops_but_keeps_prior() {
        // Wire types 3/4 (deprecated groups) and 6/7 (invalid):
        // decoding stops there; fields already read survive, and
        // nothing after the bad tag is misparsed as a field.
        for wire in [3u64, 4, 6, 7] {
            let mut buf = field(1, 1);
            buf.extend(varint((2 << 3) | wire));
            buf.extend(field(3, 3));
            let out = decode(&buf);
            assert_eq!(out.len(), 1, "wire type {wire}");
            assert_eq!((out[0].0, varint_value(&out[0].2)), (1, 1));
        }
    }

    #[test]
    fn decode_truncated_inputs_stop_cleanly() {
        // Each tail is a truncated field of a different shape;
        // after a valid field, decode keeps the valid one and
        // stops — no panic, no phantom field.
        let tails: Vec<Vec<u8>> = vec![
            vec![0x80],                             // truncated tag varint
            vec![0x08],                             // varint tag, no value
            vec![0x08, 0x80],                       // truncated varint value
            vec![(1 << 3) | 2],                     // ld tag, no length
            vec![(1 << 3) | 2, 0x80],               // truncated ld length
            [(1 << 3) | 2, 5, b'a', b'b'].to_vec(), // ld payload short
            fixed64(1, [0; 8])[..8].to_vec(),       // 64-bit payload short
            fixed32(1, [0; 4])[..4].to_vec(),       // 32-bit payload short
        ];
        for tail in tails {
            assert!(decode(&tail).is_empty(), "tail {tail:02x?}");
            let mut buf = field(9, 9);
            buf.extend_from_slice(&tail);
            let out = decode(&buf);
            assert_eq!(out.len(), 1, "tail {tail:02x?}");
            assert_eq!((out[0].0, varint_value(&out[0].2)), (9, 9));
        }
    }

    #[test]
    fn decode_huge_length_delimited_does_not_overflow() {
        // A corrupt/hostile length near u64::MAX must be rejected
        // as truncated, not overflow `i + n` (panic in debug,
        // wrap-and-slice in release).
        for len in [u64::MAX, u64::MAX - 1, 1 << 63, 6] {
            let mut buf = field(9, 9);
            buf.extend(varint((1 << 3) | 2));
            buf.extend(varint(len));
            buf.extend_from_slice(b"12345"); // 5 bytes available
            let out = decode(&buf);
            assert_eq!(out.len(), 1, "len {len}");
            assert_eq!(out[0].0, 9);
        }
        // Exactly the available length is accepted.
        let mut buf = varint((1 << 3) | 2);
        buf.extend(varint(5));
        buf.extend_from_slice(b"12345");
        assert_eq!(decode(&buf), [(1, 2, b"12345".to_vec())]);
    }

    #[test]
    fn varint_value_defaults_and_trailing_bytes() {
        assert_eq!(varint_value(&[]), 0);
        assert_eq!(varint_value(&[0x80]), 0); // truncated
        assert_eq!(varint_value(&varint(300)), 300);
        // Trailing bytes after the varint are ignored.
        assert_eq!(varint_value(&[0x01, 0xff, 0xff]), 1);
    }

    #[test]
    fn rgb565_known_pixels() {
        // Black, white, primaries, and mid-tones checking the
        // bit-replication expansion (not a plain shift, which
        // would cap white at 248/252/248).
        let cases: [(u16, [u8; 4]); 7] = [
            (0x0000, [0, 0, 0, 255]),
            (0xffff, [255, 255, 255, 255]),
            (0xf800, [255, 0, 0, 255]),
            (0x07e0, [0, 255, 0, 255]),
            (0x001f, [0, 0, 255, 255]),
            (0x4208, [66, 65, 66, 255]),
            (0x1234, [16, 69, 165, 255]),
        ];
        for (v, want) in cases {
            let mut dst = [0u8; 4];
            rgb565_to_rgba(&v.to_le_bytes(), &mut dst);
            assert_eq!(dst, want, "pixel {v:#06x}");
        }
    }

    #[test]
    fn rgb565_multiple_pixels_and_trailing_byte() {
        let mut src = Vec::new();
        src.extend(0xf800u16.to_le_bytes());
        src.extend(0x001fu16.to_le_bytes());
        src.push(0xaa); // trailing half-pixel: ignored
        let mut dst = [0xeeu8; 12];
        rgb565_to_rgba(&src, &mut dst);
        assert_eq!(&dst[..4], &[255, 0, 0, 255]);
        assert_eq!(&dst[4..8], &[0, 0, 255, 255]);
        // Nothing written past the converted pixels.
        assert_eq!(&dst[8..], &[0xee; 4]);
    }

    #[test]
    fn bgr888_known_pixels_and_trailing_bytes() {
        // Source order is B,G,R; destination R,G,B,A.
        let src = [
            0, 0, 0, // black
            255, 255, 255, // white
            0, 0, 255, // red
            0, 255, 0, // green
            255, 0, 0, // blue
            30, 20, 10, // arbitrary: R=10 G=20 B=30
            0xaa, 0xbb, // trailing partial pixel: ignored
        ];
        let mut dst = [0xeeu8; 28];
        bgr888_to_rgba(&src, &mut dst);
        assert_eq!(&dst[..4], &[0, 0, 0, 255]);
        assert_eq!(&dst[4..8], &[255, 255, 255, 255]);
        assert_eq!(&dst[8..12], &[255, 0, 0, 255]);
        assert_eq!(&dst[12..16], &[0, 255, 0, 255]);
        assert_eq!(&dst[16..20], &[0, 0, 255, 255]);
        assert_eq!(&dst[20..24], &[10, 20, 30, 255]);
        assert_eq!(&dst[24..], &[0xee; 4]);
    }

    /// One EmulatorMessage carrying a DsiEvent (field 36) with a
    /// single sub-field, as it arrives off the wire.
    fn dsi_event(sub_field: u64, inner: &[u8]) -> Vec<u8> {
        ld(36, &ld(sub_field, inner))
    }

    /// Feed one wire message through the same decode + parse +
    /// assemble steps `run_cosim` performs (minus the socket),
    /// returning any frames published.
    fn feed(a: &mut FrameAssembler, msg: &[u8]) -> Vec<Frame> {
        let mut out = Vec::new();
        for (num, _w, v, _value) in decode_borrowed(msg) {
            if num != 36 {
                continue;
            }
            for (en, _ew, ev, _value) in decode_borrowed(v) {
                match en {
                    2 => {
                        let f = parse_dpi_format(ev);
                        assert_ne!(f.bpp, 0, "unknown format {}", f.format);
                        a.set_geometry(f.width, f.height, f.bpp);
                    }
                    3 => {
                        let r = parse_dpi_rows(ev);
                        out.extend(a.apply_rows(r.frame, r.y, r.rows, r.pixels));
                    }
                    _ => {}
                }
            }
        }
        out
    }

    #[test]
    fn synthetic_rgb565_format_and_rows_stream_publishes_frame() {
        // Audit M7: a synthetic DpiFormat + DpiRows stream,
        // encoded as real protobuf bytes, through decode, the
        // field parsers, and frame assembly.
        let mut format = field(1, 1); // streaming
        format.extend(field(2, 2)); // width
        format.extend(field(3, 2)); // height
        format.extend(field(4, 1)); // RGB565
        format.extend(field(99, 7)); // unknown field: skipped
        let mut a = FrameAssembler::new();
        assert!(feed(&mut a, &dsi_event(2, &format)).is_empty());

        // Row 0: red, green. Row 1: blue, white. Sent as two
        // DpiRows chunks; the frame publishes on the second.
        let row = |y: u64, px: [u16; 2]| {
            let mut pixels = Vec::new();
            for p in px {
                pixels.extend(p.to_le_bytes());
            }
            let mut rows = field(1, 1); // frame
            rows.extend(field(2, y));
            rows.extend(field(3, 1)); // rows
            rows.extend(ld(4, &pixels));
            rows.extend(ld(98, b"future")); // unknown field: skipped
            dsi_event(3, &rows)
        };
        assert!(feed(&mut a, &row(0, [0xf800, 0x07e0])).is_empty());
        let out = feed(&mut a, &row(1, [0x001f, 0xffff]));
        assert_eq!(out.len(), 1);
        assert!(out[0].content);
        assert_eq!((out[0].width, out[0].height), (2, 2));
        assert_eq!(
            out[0].rgba,
            [
                255, 0, 0, 255, // red
                0, 255, 0, 255, // green
                0, 0, 255, 255, // blue
                255, 255, 255, 255, // white
            ]
        );
    }

    #[test]
    fn synthetic_bgr888_stream_and_unknown_format() {
        let mut format = field(1, 1);
        format.extend(field(2, 2));
        format.extend(field(3, 1));
        format.extend(field(4, 2)); // BGR888
        let mut a = FrameAssembler::new();
        assert!(feed(&mut a, &dsi_event(2, &format)).is_empty());

        let mut rows = field(1, 5); // frame
        rows.extend(field(2, 0));
        rows.extend(field(3, 1));
        rows.extend(ld(4, &[0, 0, 255, 255, 0, 0])); // red, blue in BGR
        let out = feed(&mut a, &dsi_event(3, &rows));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].rgba, [255, 0, 0, 255, 0, 0, 255, 255]);

        // Unknown pixel format parses to bpp 0, which run_cosim
        // treats as fatal; missing fields default to zero.
        let mut bad = field(4, 7);
        bad.extend(field(2, 2));
        let f = parse_dpi_format(&bad);
        assert_eq!((f.format, f.bpp, f.width, f.height), (7, 0, 2, 0));
        let f = parse_dpi_format(&[]);
        assert_eq!((f.streaming, f.format, f.bpp), (false, 0, 0));
        let r = parse_dpi_rows(&[]);
        assert_eq!((r.frame, r.y, r.rows, r.pixels.len()), (0, 0, 0, 0));
    }
    /// Phase 3 synthetic display benchmark: GUI-side DpiRows parse +
    /// RGB565->RGBA convert + assemble + snapshot, 1280x800.
    /// Run: cargo test --release bench_display -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_display_gui_decode() {
        let (w, h) = (1280usize, 800usize);
        // Pre-encode one full frame as 256KiB-band DpiRows messages.
        let px = vec![0x5au8; w * h * 2];
        let max_rows = 256 * 1024 / (w * 2);
        let mut msgs: Vec<Vec<u8>> = Vec::new();
        let mut y = 0;
        while y < h {
            let n = max_rows.min(h - y);
            let mut r = field(1, 1);
            r.extend(field(2, y as u64));
            r.extend(field(3, n as u64));
            r.extend(ld(4, &px[y * w * 2..(y + n) * w * 2]));
            msgs.push(r);
            y += n;
        }
        let mut a = FrameAssembler::new();
        a.set_geometry(w, h, 2);
        let t = std::time::Instant::now();
        let mut published = 0usize;
        for i in 0..300u64 {
            for m in &msgs {
                let rows = parse_dpi_rows(m);
                published += a.apply_rows(i + 1, rows.y, rows.rows, rows.pixels).len();
            }
        }
        let ms = t.elapsed().as_secs_f64() * 1e3 / 300.0;
        eprintln!("bench gui decode+convert+assemble full: {ms:.3} ms/frame, {:.1}% core @60fps, published {published}", ms * 6.0);
        // Conversion alone.
        let mut dst = vec![0u8; w * h * 4];
        let t = std::time::Instant::now();
        for _ in 0..300 {
            rgb565_to_rgba(&px, &mut dst);
            std::hint::black_box(&dst);
        }
        let ms = t.elapsed().as_secs_f64() * 1e3 / 300.0;
        eprintln!(
            "bench gui rgb565_to_rgba alone: {ms:.3} ms/frame, {:.1}% core @60fps",
            ms * 6.0
        );
    }
}
