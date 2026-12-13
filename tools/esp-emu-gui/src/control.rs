//! control-tcp client: input + reset commands to the emulator.
//!
//! The emulator's `--control-tcp` channel is line-based: one command
//! per line, one reply line back. Part commands need a `--cosim-board`
//! (the GUI passes the touch-only board, see
//! `examples/boards/dsi-touch/`). Touch input goes to the GT911 part
//! exactly as the browser demo and `tools/dsi-live.py` send it:
//! `part touch input down:X,Y` etc. (PHASE0.md §4;
//! `examples/parts/gt911/src/lib.rs::on_input`).
//!
//! Runs on its own thread; the GUI thread hands it `GuiInput` values
//! over a bounded channel. Input is lossy-tolerant: if the channel is
//! full, a new event is dropped and counted (the consumer drains in
//! under a millisecond, so in practice this never fires — a human
//! cannot produce 64 pointer events before the next drain).

use crate::rgb::RgbPoller;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One input event for the emulated machine.
#[derive(Debug, Clone, Copy)]
pub enum GuiInput {
    /// Finger down at guest coordinates.
    TouchDown(u16, u16),
    /// Finger moves while down.
    TouchMove(u16, u16),
    /// Finger lifts.
    TouchUp,
    /// Short press: down and up again (the part holds it `TAP_NS`).
    TouchTap(u16, u16),
    /// Guest reset (control-tcp `reset`; the emulator process survives).
    Reset,
}

/// A read-only query for the emulator, answered over the same
/// control-tcp connection as the input events (the GUI thread sends
/// these on a ~2 s poll; the input thread interleaves them between
/// input events so a query can never jump the input queue).
#[derive(Debug, Clone)]
pub enum ControlQuery {
    /// `part list` — refresh the part-name list.
    PartList,
    /// `part NAME state` — refresh one part's state line.
    PartState(String),
    /// `part clock` — emulated time, for the core-speed HUD.
    Clock,
    /// `part NAME render` — poll the RGB panel's dirty band
    /// (Phase 3). The reply goes to the `RgbPoller`, not the
    /// part list. `ok` alone means nothing new — the expected
    /// no-emitter result.
    DisplayRender { part: String },
    /// `part NAME input redraw` — ask the RGB panel to re-emit
    /// its static frame on the next render poll.
    DisplayRedraw { part: String },
}

/// Part state shared with the GUI thread for the chrome's part list.
pub struct PartInfo {
    /// (part name, last `part NAME state` line, "" while unknown).
    pub parts: Mutex<Vec<(String, String)>>,
    /// Last `part clock` reading, emulated milliseconds.
    pub clock_ms: AtomicU64,
    /// Wall time of the last successful query round.
    pub updated: Mutex<Instant>,
}

impl Default for PartInfo {
    fn default() -> Self {
        Self {
            parts: Mutex::new(Vec::new()),
            clock_ms: AtomicU64::new(0),
            updated: Mutex::new(Instant::now()),
        }
    }
}

impl PartInfo {
    pub fn snapshot(&self) -> Vec<(String, String)> {
        self.parts.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl GuiInput {
    /// The control-tcp command line for this event (no trailing
    /// newline). `touch_part` is the board part name for the GT911.
    pub fn command(&self, touch_part: &str) -> String {
        match *self {
            GuiInput::TouchDown(x, y) => format!("part {touch_part} input down:{x},{y}"),
            GuiInput::TouchMove(x, y) => format!("part {touch_part} input move:{x},{y}"),
            GuiInput::TouchUp => format!("part {touch_part} input up"),
            GuiInput::TouchTap(x, y) => format!("part {touch_part} input tap:{x},{y}"),
            GuiInput::Reset => "reset".to_string(),
        }
    }
}

/// Counters shared with the GUI thread for the exit summary.
#[derive(Default)]
pub struct ControlStats {
    /// Commands written to control-tcp.
    pub sent: AtomicU64,
    /// Replies starting with `ok`.
    pub acked: AtomicU64,
    /// Send/recv errors and non-`ok` replies.
    pub errors: AtomicU64,
    /// Input events dropped because the channel was full.
    pub dropped: AtomicU64,
    /// Queries answered (part list / part state / clock).
    pub queries: AtomicU64,
}

/// One request/response round-trip on an open control-tcp stream.
fn transact(
    writer: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    line: &str,
) -> std::io::Result<String> {
    writer.write_all(line.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    let mut reply = String::new();
    reader.read_line(&mut reply)?;
    Ok(reply.trim().to_string())
}

/// Apply one query reply to the shared part info. `rgb` is the
/// RGB poller (Phase 3): a `DisplayRender` reply goes to it,
/// everything else to the part list.
fn apply_query(
    query: &ControlQuery,
    reply: &str,
    part_info: &PartInfo,
    rgb: &Option<Arc<Mutex<RgbPoller>>>,
) {
    match query {
        ControlQuery::DisplayRender { .. } => {
            if let Some(poller) = rgb {
                if let Ok(mut p) = poller.lock() {
                    p.apply(reply);
                }
            }
            *part_info.updated.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
            return;
        }
        ControlQuery::DisplayRedraw { .. } => {
            *part_info.updated.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
            return;
        }
        _ => {}
    }
    match query {
        ControlQuery::PartList => {
            // `part list` answers `ok` plus the names; `ok` alone
            // means no parts.
            let names: Vec<(String, String)> = reply
                .strip_prefix("ok")
                .unwrap_or("")
                .split_whitespace()
                .map(|n| (n.to_string(), String::new()))
                .collect();
            let mut parts = part_info.parts.lock().unwrap_or_else(|e| e.into_inner());
            // Keep state lines for parts that are still listed.
            let mut next = Vec::new();
            for (name, _) in names {
                let old = parts
                    .iter()
                    .find(|(n, _)| n == &name)
                    .map(|(_, s)| s.clone())
                    .unwrap_or_default();
                next.push((name, old));
            }
            *parts = next;
        }
        ControlQuery::PartState(name) => {
            // `ok NAME=VALUE...`, `ok` alone (no state), or `err`.
            let state = reply.strip_prefix("ok").unwrap_or(reply).trim();
            let mut parts = part_info.parts.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(slot) = parts.iter_mut().find(|(n, _)| n == name) {
                slot.1 = if state.is_empty() {
                    "(no state)".to_string()
                } else {
                    state.to_string()
                };
            }
        }
        ControlQuery::Clock => {
            // `ok MS` — emulated milliseconds.
            if let Some(ms) = reply
                .strip_prefix("ok")
                .and_then(|s| s.trim().parse::<u64>().ok())
            {
                part_info.clock_ms.store(ms, Ordering::Relaxed);
            }
        }
        // DisplayRender / DisplayRedraw are handled above.
        _ => {}
    }
    *part_info.updated.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
}

/// Send one input event, dropping it (and counting it) if the bounded
/// channel is full. Called from the GUI thread only.
pub fn send_input(tx: &SyncSender<GuiInput>, stats: &ControlStats, ev: GuiInput) {
    match tx.try_send(ev) {
        Ok(()) => {}
        Err(std::sync::mpsc::TrySendError::Full(_)) => {
            stats.dropped.fetch_add(1, Ordering::Relaxed);
            eprintln!("control: input channel full, dropping {ev:?}");
        }
        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
            stats.errors.fetch_add(1, Ordering::Relaxed);
            eprintln!("control: input thread gone, dropping {ev:?}");
        }
    }
}

/// Connect to the emulator's control-tcp port and forward `GuiInput`
/// events as command lines until `stop` is set or the channel closes.
/// Runs on its own (input) thread; never touches the GUI.
///
/// Reconnects without a cap while the GUI runs: a Phase 4 Reset
/// kills and respawns the emulator on the same ports, and the
/// control thread must come back with it (the old one-reconnect
/// cap predates restart support and would strand the thread after
/// a reset). A query round-trip runs between input events on the
/// same connection; a query that times out (e.g. while the child
/// is SIGSTOP-paused) is dropped and retried on the next poll.
/// `rgb` is the RGB poller (Phase 3): present in RGB mode, None
/// for DSI.
pub fn run_control(
    addr: &str,
    touch_part: &str,
    rx: Receiver<GuiInput>,
    query_rx: Receiver<ControlQuery>,
    part_info: Arc<PartInfo>,
    stop: Arc<AtomicBool>,
    stats: Arc<ControlStats>,
    rgb: Option<Arc<Mutex<RgbPoller>>>,
) {
    loop {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        // Connect, waiting for an emulator still starting (50 x 0.1 s,
        // same pattern as the cosim client).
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
        let stream = match stream {
            Some(s) => s,
            None => {
                // Emulator gone (e.g. mid-reset): wait and retry
                // rather than giving up — the next spawn listens on
                // the same port.
                eprintln!("control: nothing listening at {addr}, retrying …");
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        eprintln!("control: connected to {addr}");

        let reader_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(e) => {
                // Audit M4: reconnect like every other failure
                // here. Returning would kill the input thread for
                // the rest of the run over a transient error
                // (e.g. fd exhaustion), stranding touch/reset.
                eprintln!("control: cannot clone stream: {e}; reconnecting …");
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        };
        let mut reader = BufReader::new(reader_stream);
        let mut writer = stream;

        loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            // Answer one pending query first, if any — non-blocking,
            // so input is never starved by the ~2 s poll.
            if let Ok(query) = query_rx.try_recv() {
                let line = match &query {
                    ControlQuery::PartList => "part list".to_string(),
                    ControlQuery::PartState(name) => format!("part {name} state"),
                    ControlQuery::Clock => "part clock".to_string(),
                    ControlQuery::DisplayRender { part } => format!("part {part} render"),
                    ControlQuery::DisplayRedraw { part } => {
                        format!("part {part} input redraw")
                    }
                };
                match transact(&mut writer, &mut reader, &line) {
                    Ok(rep) => {
                        stats.sent.fetch_add(1, Ordering::Relaxed);
                        stats.queries.fetch_add(1, Ordering::Relaxed);
                        if rep.starts_with("ok") {
                            stats.acked.fetch_add(1, Ordering::Relaxed);
                        } else {
                            stats.errors.fetch_add(1, Ordering::Relaxed);
                            eprintln!("control: {line} -> {rep:.120}");
                        }
                        apply_query(&query, &rep, &part_info, &rgb);
                    }
                    Err(e) => {
                        stats.errors.fetch_add(1, Ordering::Relaxed);
                        eprintln!("control: {line} failed: {e}");
                        break; // drop out to reconnect
                    }
                }
                continue;
            }
            let ev = match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(ev) => ev,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            };
            let line = ev.command(touch_part);
            match transact(&mut writer, &mut reader, &line) {
                Ok(rep) => {
                    stats.sent.fetch_add(1, Ordering::Relaxed);
                    if rep.starts_with("ok") {
                        stats.acked.fetch_add(1, Ordering::Relaxed);
                    } else {
                        stats.errors.fetch_add(1, Ordering::Relaxed);
                        eprintln!("control: {line} -> {rep}");
                    }
                    eprintln!("control: {line} -> {rep}");
                }
                Err(e) => {
                    stats.errors.fetch_add(1, Ordering::Relaxed);
                    eprintln!("control: {line} failed: {e}");
                    break; // drop out to reconnect
                }
            }
        }

        if stop.load(Ordering::SeqCst) {
            return;
        }
        eprintln!("control: reconnecting to {addr} …");
        std::thread::sleep(Duration::from_millis(200));
    }
}
