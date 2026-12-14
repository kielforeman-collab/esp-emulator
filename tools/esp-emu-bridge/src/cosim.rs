//! cosim-tcp server, Phase 1a bridge slice.
//!
//! Real: listener, framing (4-byte LE length; core->consumer adds
//! 2-byte LE topic length + topic), Register -> RegisterAck
//! handshake (EmulatorMessage field 4 / field 5, accepted=true).
//!
//! Stubbed, honestly: no `DsiEvent` (field 36) and no `LcdEvent`
//! (field 52) are emitted in this slice. RGB pixels flow over
//! control-tcp `part display render` (the GUI's RGB mode skips
//! cosim entirely); DSI frames need the P4 MIPI-DSI DPI model,
//! which is the next Phase 1a slice. A DSI-mode GUI therefore
//! registers successfully and receives no frames yet — it does not
//! receive faked ones.

use std::io::{Read, Write};
use std::net::TcpListener;

pub fn serve(addr: &str) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    eprintln!("[bridge] cosim-tcp listening on {addr} (handshake only this slice; no DsiEvent/LcdEvent yet)");
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                handle(stream);
            }
            Err(e) => eprintln!("[bridge] cosim-tcp accept error: {e}"),
        }
    }
    Ok(())
}

fn read_exact(stream: &mut std::net::TcpStream, n: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; n];
    stream.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn handle(mut stream: std::net::TcpStream) {
    loop {
        let head = match read_exact(&mut stream, 4) {
            Some(h) => h,
            None => return,
        };
        let n = u32::from_le_bytes(head.try_into().unwrap()) as usize;
        if n > 16 * 1024 * 1024 {
            eprintln!("[bridge] cosim: refusing oversized frame ({n} bytes)");
            return;
        }
        let msg = match read_exact(&mut stream, n) {
            Some(m) => m,
            None => return,
        };
        if is_register(&msg) {
            let ack = register_ack_frame();
            if stream.write_all(&ack).and_then(|_| stream.flush()).is_err() {
                return;
            }
            eprintln!("[bridge] cosim: consumer registered (ack sent; no frames this slice)");
        }
        // Other consumer messages (claims, bus replies) are read
        // and dropped this slice: no parts host until Phase 1b.
    }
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

fn ld(num: u64, inner: &[u8]) -> Vec<u8> {
    let mut out = varint((num << 3) | 2);
    out.extend(varint(inner.len() as u64));
    out.extend_from_slice(inner);
    out
}

/// RegisterAck frame as the GUI's cosim.rs parses it:
/// length + [topic-len + topic + EmulatorMessage{5: RegisterAck{5: true}}].
/// Topic is empty; the GUI skips it by length.
pub fn register_ack_frame() -> Vec<u8> {
    let mut ack_inner = varint(5 << 3); // field 5, varint
    ack_inner.extend(varint(1)); // accepted = true
    let msg = ld(5, &ack_inner);
    let mut payload = Vec::with_capacity(2 + msg.len());
    payload.extend_from_slice(&0u16.to_le_bytes()); // topic length 0
    payload.extend_from_slice(&msg);
    let mut frame = (payload.len() as u32).to_le_bytes().to_vec();
    frame.extend_from_slice(&payload);
    frame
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
}
