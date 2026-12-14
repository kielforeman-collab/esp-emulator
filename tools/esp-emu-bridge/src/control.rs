//! control-tcp server: the line-based contract from
//! docs/protocol-freeze.md, byte-for-byte reply formats:
//!
//! - `part list` -> `ok display touch`
//! - `part <name> state` -> `ok NAME=VALUE ...`
//! - `part clock` -> `ok <emulated_ms>`
//! - `part display render` -> `ok <hex>` dirty band, `ok` = nothing new
//! - `part display input redraw` -> `ok` (full frame next poll)
//! - `part touch input down:X,Y|move:X,Y|up|tap:X,Y` -> `ok`
//! - `reset` -> `ok` (guest reset; process survives)
//! - anything else -> `err ...`
//!
//! Single-client semantics, matching the closed core as measured in
//! Phase 0: connections are served one at a time, in order.

use crate::state::{BridgeState, TouchEvent};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub fn serve(addr: &str, state: Arc<BridgeState>) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    eprintln!("[bridge] control-tcp listening on {addr}");
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                handle(stream, &state);
            }
            Err(e) => eprintln!("[bridge] control-tcp accept error: {e}"),
        }
    }
    Ok(())
}

fn handle(stream: std::net::TcpStream, state: &BridgeState) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut writer = stream;
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return, // GUI disconnected; accept the next
            Ok(_) => {
                let reply = dispatch(line.trim(), state);
                if writer
                    .write_all(reply.as_bytes())
                    .and_then(|_| writer.write_all(b"\n"))
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

/// One command -> one reply line. Pure apart from state effects,
/// so the contract is unit-tested without sockets.
pub fn dispatch(cmd: &str, state: &BridgeState) -> String {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    match parts.as_slice() {
        ["reset"] => {
            state.reset_requested.store(true, Ordering::SeqCst);
            "ok".to_string()
        }
        ["part", "list"] => "ok display touch".to_string(),
        ["part", "clock"] => format!("ok {}", state.clock_ms()),
        ["part", "display", "render"] => state.tap.render_reply(),
        ["part", "display", "input", "redraw"] => {
            state.tap.request_redraw();
            "ok".to_string()
        }
        ["part", "display", "state"] => {
            let (w, h) = state.tap.geometry().unwrap_or((0, 0));
            format!(
                "ok CHIP={} WIDTH={} HEIGHT={} FRAMES={}",
                state.chip_name,
                w,
                h,
                state.tap.frames.load(Ordering::SeqCst)
            )
        }
        ["part", "touch", "state"] => {
            let (down, x, y) = *state.touch_state.lock().unwrap();
            format!("ok DOWN={} X={} Y={}", down as u8, x, y)
        }
        ["part", _name, "state"] => "ok".to_string(),
        ["part", _name, "input", input] => match parse_touch(input) {
            Some(ev) => {
                state.queue_touch(ev);
                "ok".to_string()
            }
            None => format!("err bad input {input:?}"),
        },
        _ => format!("err unknown command {cmd:?}"),
    }
}

fn parse_xy(s: &str) -> Option<(u16, u16)> {
    let (x, y) = s.split_once(',')?;
    Some((x.parse().ok()?, y.parse().ok()?))
}

pub fn parse_touch(input: &str) -> Option<TouchEvent> {
    if input == "up" {
        return Some(TouchEvent::Up);
    }
    if let Some(xy) = input.strip_prefix("down:") {
        let (x, y) = parse_xy(xy)?;
        return Some(TouchEvent::Down(x, y));
    }
    if let Some(xy) = input.strip_prefix("move:") {
        let (x, y) = parse_xy(xy)?;
        return Some(TouchEvent::Move(x, y));
    }
    if let Some(xy) = input.strip_prefix("tap:") {
        let (x, y) = parse_xy(xy)?;
        return Some(TouchEvent::Tap(x, y));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> BridgeState {
        BridgeState::new("esp32s3")
    }

    #[test]
    fn contract_replies() {
        let s = state();
        assert_eq!(dispatch("part list", &s), "ok display touch");
        assert_eq!(dispatch("part clock", &s), "ok 0");
        s.clock_ms.store(1234, Ordering::SeqCst);
        assert_eq!(dispatch("part clock", &s), "ok 1234");
        assert_eq!(dispatch("part display render", &s), "ok");
        assert_eq!(dispatch("part display input redraw", &s), "ok");
        assert!(dispatch("part display state", &s).starts_with("ok CHIP=esp32s3"));
        assert_eq!(dispatch("part touch state", &s), "ok DOWN=0 X=0 Y=0");
        assert_eq!(dispatch("part nosuch state", &s), "ok");
        assert!(dispatch("bogus", &s).starts_with("err"));
        assert!(dispatch("", &s).starts_with("err"));
    }

    #[test]
    fn touch_input_queued_and_state_tracked() {
        let s = state();
        assert_eq!(dispatch("part touch input down:400,240", &s), "ok");
        assert_eq!(dispatch("part touch state", &s), "ok DOWN=1 X=400 Y=240");
        assert_eq!(dispatch("part touch input move:401,241", &s), "ok");
        assert_eq!(dispatch("part touch input up", &s), "ok");
        assert_eq!(dispatch("part touch state", &s), "ok DOWN=0 X=401 Y=241");
        assert_eq!(s.take_touch().len(), 3);
        assert!(dispatch("part touch input down:1", &s).starts_with("err"));
        assert!(dispatch("part touch input sideways", &s).starts_with("err"));
    }

    #[test]
    fn reset_sets_flag() {
        let s = state();
        assert_eq!(dispatch("reset", &s), "ok");
        assert!(s.reset_requested.load(Ordering::SeqCst));
    }

    #[test]
    fn render_flows_through_dispatch() {
        let s = state();
        s.tap.push_rgb565(2, 1, &[0x00, 0xF8, 0x1F, 0x00]);
        let r = dispatch("part display render", &s);
        // ok + hex(header 0000 0100 0200 0100 + red,blue RGBA)
        assert_eq!(r, "ok 0000010002000100ff0000ff0000ffff");
        assert_eq!(dispatch("part display render", &s), "ok");
    }
}
