//! control-tcp server: the line-based contract from
//! docs/protocol-freeze.md, byte-for-byte reply formats:
//!
//! - `part list` -> `ok display touch`
//! - `part <name> state` -> `ok NAME=VALUE ...`
//! - `part clock` -> `ok <emulated_ms>`
//! - `part display render` -> `ok <hex>` dirty band, `ok` = nothing new.
//!   With a board panel part (DSI/LCD claim) the band is the
//!   part's own `part_render` output — same 8-byte-header
//!   rgba-rows layout the GUI already parses — drained one
//!   band per poll; without one, the native frame tap serves.
//! - `part <name> render` -> same, for any board part.
//! - `part display input redraw` -> `ok` (full frame next poll;
//!   also handed to the panel part as its `redraw` input)
//! - `part touch input down:X,Y|move:X,Y|up|tap:X,Y` -> `ok`
//! - `reset` -> `ok` (guest reset; process survives)
//! - empty line -> no reply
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
                // Empty line: no reply (audit L1, HOST-INTERFACES).
                let Some(reply) = dispatch(line.trim(), state) else {
                    continue;
                };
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

/// One command -> one reply line, or `None` for an empty line
/// (no reply, audit L1). Pure apart from state effects, so the
/// contract is unit-tested without sockets.
pub fn dispatch(cmd: &str, state: &BridgeState) -> Option<String> {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    let reply = match parts.as_slice() {
        [] => return None,
        ["reset"] => {
            state.reset_requested.store(true, Ordering::SeqCst);
            "ok".to_string()
        }
        ["part", "list"] => match &state.parts {
            Some(router) => {
                let r = router.lock().unwrap();
                let mut names: Vec<String> = vec!["display".into()];
                for p in &r.parts {
                    if !names.contains(&p.board_name) {
                        names.push(p.board_name.clone());
                    }
                }
                format!("ok {}", names.join(" "))
            }
            None => "ok display touch".to_string(),
        },
        ["part", "clock"] => format!("ok {}", state.clock_ms()),
        ["part", "display", "render"] => {
            panel_render_reply(state).unwrap_or_else(|| state.tap.render_reply())
        }
        ["part", "display", "input", "redraw"] => {
            state.tap.request_redraw();
            if let Some(router) = &state.parts {
                let mut r = router.lock().unwrap();
                if let Some(idx) = r.panel_part() {
                    r.parts[idx].on_input("redraw");
                }
            }
            state.panel_render_queue.lock().unwrap().clear();
            "ok".to_string()
        }
        ["part", name, "render"] => match &state.parts {
            Some(router) => {
                let mut r = router.lock().unwrap();
                match r.parts.iter().position(|p| p.board_name == *name) {
                    Some(idx) => {
                        let bands = r.render_bands(idx);
                        match bands.into_iter().next() {
                            Some(band) => format!("ok {}", hex(&band)),
                            None => "ok".to_string(),
                        }
                    }
                    None => format!("err no part {name:?}"),
                }
            }
            None => format!("err no part {name:?}"),
        },
        ["part", "display", "state"] => {
            let (w, h) = state.tap.geometry().unwrap_or((0, 0));
            // Lowercase keys (audit L2), matching the panel parts
            // (`width=… height=… frames=…`). The GUI shows state
            // lines verbatim (gui control.rs/chrome.rs), so no
            // parser depends on the old uppercase spelling.
            format!(
                "ok chip={} width={} height={} frames={}",
                state.chip_name,
                w,
                h,
                state.tap.frames.load(Ordering::SeqCst)
            )
        }
        ["part", "touch", "state"] => {
            let (down, x, y) = *state.touch_state.lock().unwrap();
            format!("ok down={} x={} y={}", down as u8, x, y)
        }
        ["part", name, "state"] => match &state.parts {
            Some(router) => {
                let mut r = router.lock().unwrap();
                match r.part_named(name).and_then(|p| p.state()) {
                    Some(st) if !st.values.is_empty() => format!(
                        "ok {}",
                        st.values
                            .iter()
                            .map(|(k, v)| format!("{k}={v}"))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                    _ => "ok".to_string(),
                }
            }
            None => "ok".to_string(),
        },
        ["part", name, "input", input] => match parse_touch(input) {
            Some(ev) if *name == "touch" => {
                state.queue_touch(ev);
                "ok".to_string()
            }
            _ => match &state.parts {
                Some(router) => {
                    let mut r = router.lock().unwrap();
                    match r.part_named(name) {
                        Some(p) => {
                            p.on_input(input);
                            "ok".to_string()
                        }
                        None => format!("err no part {name:?}"),
                    }
                }
                None => format!("err bad input {input:?}"),
            },
        },
        _ => format!("err unknown command {cmd:?}"),
    };
    Some(reply)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// One render band from the board panel part, if the board has
/// one. Bands queue so a multi-band frame reaches the GUI one
/// poll at a time, in order; `Some("ok")` is nothing new.
fn panel_render_reply(state: &BridgeState) -> Option<String> {
    let router = state.parts.as_ref()?;
    let mut queue = state.panel_render_queue.lock().unwrap();
    if queue.is_empty() {
        let mut r = router.lock().unwrap();
        let idx = r.panel_part()?;
        queue.extend(r.render_bands(idx));
    }
    Some(match queue.pop_front() {
        Some(band) => format!("ok {}", hex(&band)),
        None => "ok".to_string(),
    })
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

    /// dispatch, unwrapped: every non-empty command replies.
    fn d(cmd: &str, s: &BridgeState) -> String {
        dispatch(cmd, s).expect("non-empty command must reply")
    }

    #[test]
    fn contract_replies() {
        let s = state();
        assert_eq!(d("part list", &s), "ok display touch");
        assert_eq!(d("part clock", &s), "ok 0");
        s.clock_ms.store(1234, Ordering::SeqCst);
        assert_eq!(d("part clock", &s), "ok 1234");
        assert_eq!(d("part display render", &s), "ok");
        assert_eq!(d("part display input redraw", &s), "ok");
        assert!(
            d("part display state", &s).starts_with("ok chip=esp32s3 width=0 height=0 frames=0")
        );
        assert_eq!(d("part touch state", &s), "ok down=0 x=0 y=0");
        assert_eq!(d("part nosuch state", &s), "ok");
        assert!(d("bogus", &s).starts_with("err"));
        // Audit L1: empty / whitespace-only lines get no reply.
        assert_eq!(dispatch("", &s), None);
        assert_eq!(dispatch("   ", &s), None);
    }

    #[test]
    fn touch_input_queued_and_state_tracked() {
        let s = state();
        assert_eq!(d("part touch input down:400,240", &s), "ok");
        assert_eq!(d("part touch state", &s), "ok down=1 x=400 y=240");
        assert_eq!(d("part touch input move:401,241", &s), "ok");
        assert_eq!(d("part touch input up", &s), "ok");
        assert_eq!(d("part touch state", &s), "ok down=0 x=401 y=241");
        assert_eq!(s.take_touch().len(), 3);
        assert!(d("part touch input down:1", &s).starts_with("err"));
        assert!(d("part touch input sideways", &s).starts_with("err"));
    }

    #[test]
    fn reset_sets_flag() {
        let s = state();
        assert_eq!(d("reset", &s), "ok");
        assert!(s.reset_requested.load(Ordering::SeqCst));
    }

    #[test]
    fn render_flows_through_dispatch() {
        let s = state();
        s.tap.push_rgb565(2, 1, &[0x00, 0xF8, 0x1F, 0x00]);
        let r = d("part display render", &s);
        // ok + hex(header 0000 0100 0200 0100 + red,blue RGBA)
        assert_eq!(r, "ok 0000010002000100ff0000ff0000ffff");
        assert_eq!(d("part display render", &s), "ok");
    }
}
