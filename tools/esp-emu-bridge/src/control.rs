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
//! Hardening (audit blocker 4): bounded line length, read/write
//! timeouts, a cap on concurrent clients (thread per connection,
//! so one idle or stuck client no longer locks out the GUI —
//! a deliberate change from the closed core's single-client
//! semantics), and optional token auth. Bind policy: loopback
//! without a token is the GUI default and unchanged; a
//! non-loopback bind is refused unless a token is set
//! (`--control-token` / `ESP_CONTROL_TOKEN`), and warned about
//! loudly even then. With a token, the first line on a
//! connection must be `auth <token>` (`ok` / `err auth` +
//! close); the GUI generates one per session and passes it to
//! the bridge child via the environment, never argv.

use crate::lock::LockPoison;
use crate::state::{BridgeState, TouchEvent};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Longest command line accepted; commands are short (the hex
/// render replies are server-to-client). Longer = `err` + close.
const MAX_LINE: usize = 64 * 1024;
/// Concurrent control clients; the GUI is one, scripts a few.
const MAX_CLIENTS: usize = 16;
/// First line (auth) must arrive within this when a token is set.
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// Idle connections are reaped after this. Long because the GUI
/// holds its connection across pauses; lockout is prevented by
/// concurrency, this only reaps dead clients.
const IDLE_TIMEOUT: Duration = Duration::from_secs(3600);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct ControlConfig {
    pub token: Option<String>,
    pub idle_timeout: Duration,
    pub auth_timeout: Duration,
    pub max_line: usize,
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            token: None,
            idle_timeout: IDLE_TIMEOUT,
            auth_timeout: AUTH_TIMEOUT,
            max_line: MAX_LINE,
        }
    }
}

/// Bind policy, checked on the resolved address before binding:
/// non-loopback requires a token. Returns Ok(true) when the
/// caller should warn loudly (non-loopback with token).
/// Shared with cosim-tcp (audit high 10), which names its own
/// token flag/env in the refusal.
pub(crate) fn check_bind(
    service: &str,
    token_hint: &str,
    addr: &SocketAddr,
    token: &Option<String>,
) -> Result<bool, String> {
    if addr.ip().is_loopback() {
        Ok(false)
    } else if token.is_some() {
        Ok(true)
    } else {
        Err(format!(
            "{service} refusing non-loopback bind {addr} without a token: \
             set {token_hint}, or bind 127.0.0.1"
        ))
    }
}

pub fn serve(addr: &str, state: Arc<BridgeState>, token: Option<String>) -> std::io::Result<()> {
    let resolved = addr
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty address"))?;
    let cfg = ControlConfig {
        token,
        ..Default::default()
    };
    match check_bind(
        "control-tcp",
        "--control-token or ESP_CONTROL_TOKEN",
        &resolved,
        &cfg.token,
    ) {
        Ok(true) => eprintln!(
            "[bridge] WARNING: control-tcp binding non-loopback {resolved}; \
             token auth is on, but the channel is plaintext — anyone who \
             learns the token can reset the guest and drive parts"
        ),
        Ok(false) => {}
        Err(e) => return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, e)),
    }
    let listener = TcpListener::bind(resolved)?;
    eprintln!(
        "[bridge] control-tcp listening on {resolved}{}",
        if cfg.token.is_some() {
            " (token auth)"
        } else {
            ""
        }
    );
    serve_on(listener, state, cfg)
}

fn serve_on(
    listener: TcpListener,
    state: Arc<BridgeState>,
    cfg: ControlConfig,
) -> std::io::Result<()> {
    let clients = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                if clients.fetch_add(1, Ordering::SeqCst) >= MAX_CLIENTS {
                    clients.fetch_sub(1, Ordering::SeqCst);
                    eprintln!("[bridge] control-tcp: too many clients, refusing");
                    let mut stream = stream;
                    let _ = stream.write_all(b"err too many clients\n");
                    continue;
                }
                let state = state.clone();
                let cfg = cfg.clone();
                let clients = clients.clone();
                std::thread::spawn(move || {
                    handle(stream, &state, &cfg);
                    clients.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(e) => eprintln!("[bridge] control-tcp accept error: {e}"),
        }
    }
    Ok(())
}

/// Read one bounded line. Ok(None) = clean EOF; Err = reply
/// this error line, then close (oversized / bad UTF-8). A read
/// timeout surfaces as Err with an empty reply (close silently).
fn read_line_bounded(
    reader: &mut BufReader<std::net::TcpStream>,
    max_line: usize,
) -> Result<Option<String>, String> {
    let mut line = String::new();
    match reader
        .by_ref()
        .take(max_line as u64 + 1)
        .read_line(&mut line)
    {
        Ok(0) => Ok(None),
        Ok(_) if line.len() > max_line => Err("err line too long".to_string()),
        Ok(_) => Ok(Some(line)),
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
        {
            Err(String::new())
        }
        Err(_) => Err("err bad line".to_string()),
    }
}

fn reply(writer: &mut std::net::TcpStream, text: &str) -> bool {
    writer
        .write_all(text.as_bytes())
        .and_then(|_| writer.write_all(b"\n"))
        .and_then(|_| writer.flush())
        .is_ok()
}

/// Constant-time-ish token compare (length leak is fine here).
pub(crate) fn token_matches(given: &str, want: &str) -> bool {
    given.len() == want.len()
        && given
            .bytes()
            .zip(want.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

fn handle(stream: std::net::TcpStream, state: &BridgeState, cfg: &ControlConfig) {
    let peer = stream.peer_addr().ok();
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut writer = stream;
    // Auth phase: with a token, the first line must be
    // `auth <token>` and arrive promptly.
    if let Some(token) = &cfg.token {
        let _ = writer.set_read_timeout(Some(cfg.auth_timeout));
        match read_line_bounded(&mut reader, cfg.max_line) {
            Ok(Some(line)) => {
                let given = line.trim().strip_prefix("auth ").unwrap_or("");
                if !token_matches(given, token) {
                    eprintln!("[bridge] control-tcp: auth failed from {peer:?}, closing");
                    reply(&mut writer, "err auth");
                    return;
                }
                if !reply(&mut writer, "ok") {
                    return;
                }
            }
            Ok(None) => return,
            Err(e) => {
                if !e.is_empty() {
                    reply(&mut writer, &e);
                }
                return;
            }
        }
    }
    let _ = writer.set_read_timeout(Some(cfg.idle_timeout));
    loop {
        match read_line_bounded(&mut reader, cfg.max_line) {
            Ok(None) => return, // client disconnected
            Ok(Some(line)) => {
                let cmd = line.trim();
                // No token configured but the client authed
                // anyway (GUI token vs manually started bridge):
                // accept and say so, commands still work.
                if cfg.token.is_none() && cmd.starts_with("auth ") {
                    eprintln!(
                        "[bridge] control-tcp: auth line from {peer:?} but no token configured; accepting"
                    );
                    if !reply(&mut writer, "ok") {
                        return;
                    }
                    continue;
                }
                // Empty line: no reply (audit L1, HOST-INTERFACES).
                let Some(text) = dispatch(cmd, state) else {
                    continue;
                };
                if !reply(&mut writer, &text) {
                    return;
                }
            }
            Err(e) => {
                if !e.is_empty() {
                    reply(&mut writer, &e);
                }
                return;
            }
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
                let r = router.lock_poison();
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
                let mut r = router.lock_poison();
                if let Some(idx) = r.panel_part() {
                    r.parts[idx].on_input("redraw");
                }
            }
            state.panel_render_queue.lock_poison().clear();
            "ok".to_string()
        }
        ["part", name, "render"] => match &state.parts {
            Some(router) => {
                let mut r = router.lock_poison();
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
            let (down, x, y) = *state.touch_state.lock_poison();
            format!("ok down={} x={} y={}", down as u8, x, y)
        }
        ["part", name, "state"] => match &state.parts {
            Some(router) => {
                let mut r = router.lock_poison();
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
                    let mut r = router.lock_poison();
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
    let mut queue = state.panel_render_queue.lock_poison();
    if queue.is_empty() {
        let mut r = router.lock_poison();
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

    /// Spawn serve_on on an ephemeral loopback port.
    fn spawn_server(cfg: ControlConfig) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(state());
        std::thread::spawn(move || {
            let _ = serve_on(listener, state, cfg);
        });
        addr
    }

    fn connect(
        addr: std::net::SocketAddr,
    ) -> (std::net::TcpStream, BufReader<std::net::TcpStream>) {
        let stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        (stream, reader)
    }

    fn send(stream: &mut std::net::TcpStream, line: &str) {
        stream.write_all(line.as_bytes()).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
    }

    fn recv(reader: &mut BufReader<std::net::TcpStream>) -> String {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        line.trim().to_string()
    }

    /// Audit blocker 4: an oversized line is rejected and the
    /// connection closed; the server keeps serving others.
    #[test]
    fn oversized_line_rejected_and_closed() {
        let addr = spawn_server(ControlConfig {
            max_line: 1024,
            ..Default::default()
        });
        let (mut w, mut r) = connect(addr);
        send(&mut w, &"x".repeat(4096));
        assert_eq!(recv(&mut r), "err line too long");
        // Closed: next read is EOF.
        let mut line = String::new();
        assert_eq!(r.read_line(&mut line).unwrap(), 0);
        // A fresh client is served normally.
        let (mut w, mut r) = connect(addr);
        send(&mut w, "part list");
        assert_eq!(recv(&mut r), "ok display touch");
    }

    /// Audit blocker 4: an idle client neither blocks a second
    /// client nor holds its connection past the idle timeout.
    #[test]
    fn idle_client_timed_out_second_client_served() {
        let addr = spawn_server(ControlConfig {
            idle_timeout: Duration::from_millis(300),
            ..Default::default()
        });
        let (_idle_w, mut idle_r) = connect(addr);
        // Second client served while the first sits idle.
        let (mut w, mut r) = connect(addr);
        send(&mut w, "part list");
        assert_eq!(recv(&mut r), "ok display touch");
        // Idle connection reaped: EOF within the test timeout.
        let mut line = String::new();
        assert_eq!(idle_r.read_line(&mut line).unwrap(), 0);
    }

    /// Audit blocker 4: non-loopback bind refused without a
    /// token, allowed (with warning) with one; loopback as-is.
    #[test]
    fn non_loopback_bind_policy() {
        let lo: SocketAddr = "127.0.0.1:5556".parse().unwrap();
        let any: SocketAddr = "0.0.0.0:5556".parse().unwrap();
        let lan: SocketAddr = "192.168.1.10:5556".parse().unwrap();
        assert_eq!(check_bind("control-tcp", "hint", &lo, &None), Ok(false));
        assert_eq!(
            check_bind("control-tcp", "hint", &lo, &Some("t".into())),
            Ok(false)
        );
        assert!(check_bind("control-tcp", "hint", &any, &None).is_err());
        assert!(check_bind("control-tcp", "hint", &lan, &None).is_err());
        assert_eq!(
            check_bind("control-tcp", "hint", &any, &Some("t".into())),
            Ok(true)
        );
        // serve() itself refuses before binding.
        let err = serve("0.0.0.0:0", Arc::new(state()), None).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }

    /// Audit blocker 4: token auth — wrong/absent auth is
    /// `err auth` + close; correct auth then commands work.
    #[test]
    fn token_auth_required_when_configured() {
        let addr = spawn_server(ControlConfig {
            token: Some("s3cret".into()),
            ..Default::default()
        });
        // Command before auth: refused.
        let (mut w, mut r) = connect(addr);
        send(&mut w, "part list");
        assert_eq!(recv(&mut r), "err auth");
        // Wrong token: refused.
        let (mut w, mut r) = connect(addr);
        send(&mut w, "auth wrong");
        assert_eq!(recv(&mut r), "err auth");
        let mut line = String::new();
        assert_eq!(r.read_line(&mut line).unwrap(), 0);
        // Correct token: ok, then the contract as before.
        let (mut w, mut r) = connect(addr);
        send(&mut w, "auth s3cret");
        assert_eq!(recv(&mut r), "ok");
        send(&mut w, "part list");
        assert_eq!(recv(&mut r), "ok display touch");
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
