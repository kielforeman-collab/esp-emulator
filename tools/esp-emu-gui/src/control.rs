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
//!
//! Paused input (audit L9): while the child is SIGSTOP-paused the
//! GUI sets a shared `paused` flag and this thread *holds* input
//! in a bounded queue instead of transacting against a stopped
//! process (which used to burn a 2 s reply timeout per event,
//! count an error, and lose the event). Held input is delivered
//! in order on resume, ahead of queries and newer input. Edge
//! cases, all deliberate:
//! - queue full (64 held): the *newest* event is dropped and
//!   counted in `dropped`, logged once per hold episode —
//!   dropping the oldest could orphan a TouchUp from its
//!   TouchDown, dropping the newest keeps the held prefix a
//!   coherent gesture;
//! - full restart (Reset button / Apply & restart) while held:
//!   the GUI bumps a session generation and held input is
//!   discarded + counted — it was aimed at the old guest
//!   session. This applies to any restart attempt, success or
//!   failure: the attempt is the session boundary. A *guest*
//!   reset (`GuiInput::Reset`, R key) is ordinary held input
//!   and is delivered on resume like any other event;
//! - shutdown while held: held input is discarded + counted;
//! - rapid pause toggling: the flag is checked before every
//!   transact and between held deliveries, so re-pausing
//!   mid-drain stops delivery with order preserved; a pause
//!   that lands mid-transact suspends the reply deadline
//!   (see `transact`) instead of erroring;
//! - queries while paused: dropped, not held — they are a
//!   periodic refresh and would be stale on resume (the GUI
//!   already skips sending them while paused; this covers
//!   ones queued just before the pause).

use crate::rgb::RgbPoller;
use std::collections::VecDeque;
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
    /// Input events held while paused (audit L9), cumulative.
    /// Discards from the held queue (overflow, restart,
    /// shutdown) count in `dropped`, like channel drops.
    pub held: AtomicU64,
    /// Input events held right now (paused banner).
    pub held_now: AtomicU64,
    /// Input latency (B v2 slice 2): GUI queue -> control-tcp
    /// `ok` reply, microseconds. Held-while-paused time is
    /// excluded (stamp resets on resume delivery), so this is
    /// queue + round-trip, not pause duration. It is NOT
    /// guest-visible latency (firmware poll + frame present
    /// add on top) — the UI labels it as ack latency.
    pub latency_last_us: AtomicU64,
    pub latency_avg_us: AtomicU64,
    pub latency_max_us: AtomicU64,
    pub latency_samples: AtomicU64,
}

impl ControlStats {
    pub fn record_latency(&self, us: u64) {
        self.latency_last_us.store(us, Ordering::Relaxed);
        let n = self.latency_samples.fetch_add(1, Ordering::Relaxed);
        // EMA with alpha 1/8 after the first sample.
        let avg = self.latency_avg_us.load(Ordering::Relaxed);
        let next = if n == 0 { us } else { avg + us / 8 - avg / 8 };
        self.latency_avg_us.store(next, Ordering::Relaxed);
        self.latency_max_us.fetch_max(us, Ordering::Relaxed);
    }
}

/// What a reply-read timeout means, given the pause/stop
/// flags. Pure, so the matrix is unit-tested.
#[derive(Debug, PartialEq, Eq)]
enum TimeoutAction {
    /// Paused mid-transact: the command is in the socket
    /// buffer and the stopped child will answer on SIGCONT.
    /// Keep waiting for the same reply — re-sending would
    /// duplicate the command, and counting an error would
    /// blame the user for pausing (audit L9).
    KeepWaiting,
    /// Shutting down: abandon the wait so the thread can be
    /// joined (the child is killed after the join).
    Abort,
    /// Neither paused nor stopping: a real timeout.
    Fail,
}

fn timeout_action(paused: bool, stop: bool) -> TimeoutAction {
    if stop {
        TimeoutAction::Abort
    } else if paused {
        TimeoutAction::KeepWaiting
    } else {
        TimeoutAction::Fail
    }
}

/// Why a transact did not produce a reply.
enum TransactError {
    Io(std::io::Error),
    /// Abandoned for shutdown while waiting out a pause.
    Stopped,
}

/// One request/response round-trip on an open control-tcp
/// stream. The 2 s read timeout is a deadline on *unpaused*
/// time: a timeout that fires while the child is SIGSTOPped
/// just re-arms the wait (the reply arrives after SIGCONT),
/// so pausing mid-transact neither errors nor loses the
/// event. Shutdown abandons the wait within one timeout
/// period. Partial reply bytes accumulate across retries —
/// `read_line` appends, so a reply split by the pause is
/// still read whole.
fn transact(
    writer: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    line: &str,
    paused: &AtomicBool,
    stop: &AtomicBool,
) -> Result<String, TransactError> {
    writer
        .write_all(line.as_bytes())
        .and_then(|()| writer.write_all(b"\n"))
        .and_then(|()| writer.flush())
        .map_err(TransactError::Io)?;
    let mut reply = String::new();
    loop {
        match reader.read_line(&mut reply) {
            Ok(0) => {
                return Err(TransactError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "control-tcp closed",
                )))
            }
            Ok(_) => return Ok(reply.trim().to_string()),
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                match timeout_action(paused.load(Ordering::SeqCst), stop.load(Ordering::SeqCst)) {
                    TimeoutAction::KeepWaiting => continue,
                    TimeoutAction::Abort => return Err(TransactError::Stopped),
                    TimeoutAction::Fail => return Err(TransactError::Io(e)),
                }
            }
            Err(e) => return Err(TransactError::Io(e)),
        }
    }
}

/// Bounded FIFO of input held while paused (audit L9).
/// Overflow drops the newest event (see module docs) and
/// reports `log_once` only for the first overflow until the
/// queue next drains empty, so a long pause with a script
/// hammering input logs one warning, not hundreds.
struct HeldQueue {
    queue: VecDeque<(GuiInput, Instant)>,
    cap: usize,
    overflow_logged: bool,
}

enum HeldPush {
    Held,
    /// Queue full: incoming event dropped. `log_once` is true
    /// only for the first overflow of this hold episode.
    DroppedOverflow {
        log_once: bool,
    },
}

impl HeldQueue {
    fn new(cap: usize) -> Self {
        Self {
            queue: VecDeque::new(),
            cap,
            overflow_logged: false,
        }
    }

    fn push(&mut self, ev: (GuiInput, Instant)) -> HeldPush {
        if self.queue.len() >= self.cap {
            let log_once = !self.overflow_logged;
            self.overflow_logged = true;
            return HeldPush::DroppedOverflow { log_once };
        }
        self.queue.push_back(ev);
        HeldPush::Held
    }

    fn pop_front(&mut self) -> Option<(GuiInput, Instant)> {
        let ev = self.queue.pop_front();
        if self.queue.is_empty() {
            // Episode over: the next overflow logs again.
            self.overflow_logged = false;
        }
        ev
    }

    /// Discard everything held (restart / shutdown); returns
    /// how many events were dropped.
    fn clear(&mut self) -> usize {
        let n = self.queue.len();
        self.queue.clear();
        self.overflow_logged = false;
        n
    }

    fn len(&self) -> usize {
        self.queue.len()
    }

    fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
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
pub fn send_input(tx: &SyncSender<(GuiInput, Instant)>, stats: &ControlStats, ev: GuiInput) {
    match tx.try_send((ev, Instant::now())) {
        Ok(()) => {}
        Err(std::sync::mpsc::TrySendError::Full(_)) => {
            stats.dropped.fetch_add(1, Ordering::Relaxed);
            log_warn!("control: input channel full, dropping {ev:?}");
        }
        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
            stats.errors.fetch_add(1, Ordering::Relaxed);
            log_error!("control: input thread gone, dropping {ev:?}");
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
/// same connection; queries are skipped while paused (stale on
/// resume) and input is held instead of transacted (audit L9 —
/// see the module docs for the exact semantics). `session_gen`
/// is bumped by the GUI on every full-restart attempt; a change
/// discards held input aimed at the old session. `rgb` is the
/// RGB poller (Phase 3): present in RGB mode, None for DSI.
#[allow(clippy::too_many_arguments)]
pub fn run_control(
    addr: &str,
    touch_part: &str,
    rx: Receiver<(GuiInput, Instant)>,
    query_rx: Receiver<ControlQuery>,
    part_info: Arc<PartInfo>,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    session_gen: Arc<AtomicU64>,
    stats: Arc<ControlStats>,
    rgb: Option<Arc<Mutex<RgbPoller>>>,
    token: Option<String>,
) {
    // Held input lives outside the reconnect loop: a dropped
    // connection (Reset respawn) must not lose it — only a
    // session-generation change, overflow, or shutdown
    // discards it.
    let mut held = HeldQueue::new(64);
    let mut seen_gen = session_gen.load(Ordering::SeqCst);
    // Discard held input with accounting + one log line.
    // A macro because it mutates `held` and reads `stats`
    // from several loop exits.
    macro_rules! sync_held_now {
        () => {
            stats.held_now.store(held.len() as u64, Ordering::Relaxed)
        };
    }
    macro_rules! discard_held {
        ($why:expr) => {{
            let n = held.clear();
            sync_held_now!();
            if n > 0 {
                stats.dropped.fetch_add(n as u64, Ordering::Relaxed);
                log_warn!("control: discarded {n} held input event(s) ({})", $why);
            }
        }};
    }
    'reconnect: loop {
        if stop.load(Ordering::SeqCst) {
            discard_held!("shutdown");
            return;
        }
        if session_gen.load(Ordering::SeqCst) != seen_gen {
            seen_gen = session_gen.load(Ordering::SeqCst);
            discard_held!("emulator restart");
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
                discard_held!("shutdown");
                return;
            }
        }
        let stream = match stream {
            Some(s) => s,
            None => {
                // Emulator gone (e.g. mid-reset): wait and retry
                // rather than giving up — the next spawn listens on
                // the same port. Input arriving meanwhile stays
                // in the bounded channel (or the held queue).
                log_warn!("control: nothing listening at {addr}, retrying …");
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        log_info!("control: connected to {addr}");

        let reader_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(e) => {
                // Audit M4: reconnect like every other failure
                // here. Returning would kill the input thread for
                // the rest of the run over a transient error
                // (e.g. fd exhaustion), stranding touch/reset.
                log_warn!("control: cannot clone stream: {e}; reconnecting …");
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        };
        let mut reader = BufReader::new(reader_stream);
        let mut writer = stream;
        // Token auth (audit blocker 4): first line on the
        // connection. A non-ok reply means the core has no
        // token configured (or a different one): log and carry
        // on — commands still work in the no-token case, and a
        // token mismatch closes server-side, so the reconnect
        // loop surfaces it instead of hanging.
        if let Some(token) = &token {
            match transact(
                &mut writer,
                &mut reader,
                &format!("auth {token}"),
                &paused,
                &stop,
            ) {
                Ok(rep) if rep == "ok" => {}
                Ok(rep) => {
                    log_warn!("control: auth reply {rep:?} (core without token?)")
                }
                Err(_) => {
                    log_warn!("control: auth failed, reconnecting …");
                    std::thread::sleep(Duration::from_millis(500));
                    continue 'reconnect;
                }
            }
        }
        // Log "delivering N held" once per resume drain, not
        // per event.
        let mut drain_announced = false;

        loop {
            if stop.load(Ordering::SeqCst) {
                discard_held!("shutdown");
                return;
            }
            if session_gen.load(Ordering::SeqCst) != seen_gen {
                seen_gen = session_gen.load(Ordering::SeqCst);
                discard_held!("emulator restart");
                drain_announced = false;
            }
            if paused.load(Ordering::SeqCst) {
                drain_announced = false;
                // Queries queued before the pause are stale:
                // drop them (debug only — the GUI already
                // skips sending new ones while paused).
                while let Ok(query) = query_rx.try_recv() {
                    log_debug!("control: dropping {query:?} query while paused");
                }
                // Hold input instead of transacting against a
                // stopped child (audit L9). Wait briefly for
                // the next event so resume is noticed within
                // 100 ms even with no input arriving.
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(ev) => {
                        // Drain everything already queued, so
                        // the channel empties into the held
                        // queue and overflow accounting is
                        // in one place.
                        let mut ev = ev;
                        loop {
                            match held.push(ev) {
                                HeldPush::Held => {
                                    stats.held.fetch_add(1, Ordering::Relaxed);
                                    sync_held_now!();
                                    log_debug!("control: holding {:?} while paused", ev.0);
                                }
                                HeldPush::DroppedOverflow { log_once } => {
                                    stats.dropped.fetch_add(1, Ordering::Relaxed);
                                    if log_once {
                                        log_warn!(
                                            "control: held-input queue full ({}), dropping newest input while paused",
                                            held.len()
                                        );
                                    }
                                }
                            }
                            match rx.try_recv() {
                                Ok(next) => ev = next,
                                Err(_) => break,
                            }
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        discard_held!("shutdown");
                        return;
                    }
                }
                continue;
            }
            // Not paused. Held input first: it is older than
            // anything in the channels and older than queries.
            let ev = if !held.is_empty() {
                if !drain_announced {
                    log_info!(
                        "control: delivering {} held input event(s) after resume",
                        held.len()
                    );
                    drain_announced = true;
                }
                {
                    let (ev, _queued_at) = held.pop_front().expect("held checked non-empty");
                    sync_held_now!();
                    // Latency excludes the pause itself.
                    (ev, Instant::now())
                }
            } else {
                drain_announced = false;
                // Answer one pending query first, if any —
                // non-blocking, so input is never starved by
                // the ~2 s poll.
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
                    match transact(&mut writer, &mut reader, &line, &paused, &stop) {
                        Ok(rep) => {
                            stats.sent.fetch_add(1, Ordering::Relaxed);
                            stats.queries.fetch_add(1, Ordering::Relaxed);
                            if rep.starts_with("ok") {
                                stats.acked.fetch_add(1, Ordering::Relaxed);
                            } else {
                                stats.errors.fetch_add(1, Ordering::Relaxed);
                                log_warn!("control: {line} -> {rep:.120}");
                            }
                            apply_query(&query, &rep, &part_info, &rgb);
                        }
                        Err(TransactError::Stopped) => {
                            discard_held!("shutdown");
                            return;
                        }
                        Err(TransactError::Io(e)) => {
                            stats.errors.fetch_add(1, Ordering::Relaxed);
                            log_warn!("control: {line} failed: {e}");
                            break; // drop out to reconnect
                        }
                    }
                    continue;
                }
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(ev) => ev,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        discard_held!("shutdown");
                        return;
                    }
                }
            };
            let (ev, queued_at) = ev;
            let line = ev.command(touch_part);
            match transact(&mut writer, &mut reader, &line, &paused, &stop) {
                Ok(rep) => {
                    stats.sent.fetch_add(1, Ordering::Relaxed);
                    if rep.starts_with("ok") {
                        stats.acked.fetch_add(1, Ordering::Relaxed);
                        stats.record_latency(queued_at.elapsed().as_micros() as u64);
                        // Per-event ack: debug chatter (audit
                        // L5). It used to print unconditionally
                        // — twice on a non-ok reply.
                        log_debug!("control: {line} -> {rep}");
                    } else {
                        stats.errors.fetch_add(1, Ordering::Relaxed);
                        log_warn!("control: {line} -> {rep}");
                    }
                }
                Err(TransactError::Stopped) => {
                    discard_held!("shutdown");
                    return;
                }
                Err(TransactError::Io(e)) => {
                    stats.errors.fetch_add(1, Ordering::Relaxed);
                    log_warn!("control: {line} failed: {e}");
                    break; // drop out to reconnect
                }
            }
        }

        if stop.load(Ordering::SeqCst) {
            discard_held!("shutdown");
            return;
        }
        log_warn!("control: reconnecting to {addr} …");
        std::thread::sleep(Duration::from_millis(200));
        continue 'reconnect;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn latency_stats_ema_and_max() {
        let st = ControlStats::default();
        st.record_latency(800);
        assert_eq!(st.latency_avg_us.load(Ordering::Relaxed), 800);
        st.record_latency(1600);
        assert_eq!(st.latency_last_us.load(Ordering::Relaxed), 1600);
        assert_eq!(st.latency_max_us.load(Ordering::Relaxed), 1600);
        assert_eq!(st.latency_samples.load(Ordering::Relaxed), 2);
        let avg = st.latency_avg_us.load(Ordering::Relaxed);
        assert!(avg > 800 && avg < 1600, "{avg}");
    }

    #[test]
    fn held_queue_order_overflow_and_clear() {
        let mut q = HeldQueue::new(3);
        assert!(matches!(
            q.push((GuiInput::TouchDown(1, 2), Instant::now())),
            HeldPush::Held
        ));
        assert!(matches!(
            q.push((GuiInput::TouchMove(3, 4), Instant::now())),
            HeldPush::Held
        ));
        assert!(matches!(
            q.push((GuiInput::TouchUp, Instant::now())),
            HeldPush::Held
        ));
        // Full: newest dropped, first overflow logs, second
        // does not (one warning per hold episode).
        match q.push((GuiInput::TouchTap(9, 9), Instant::now())) {
            HeldPush::DroppedOverflow { log_once } => assert!(log_once),
            HeldPush::Held => panic!("expected overflow"),
        }
        match q.push((GuiInput::Reset, Instant::now())) {
            HeldPush::DroppedOverflow { log_once } => assert!(!log_once),
            HeldPush::Held => panic!("expected overflow"),
        }
        // FIFO order preserved; the held prefix is the whole
        // gesture, the dropped events were the newest.
        assert!(matches!(
            q.pop_front(),
            Some((GuiInput::TouchDown(1, 2), _))
        ));
        assert!(matches!(
            q.pop_front(),
            Some((GuiInput::TouchMove(3, 4), _))
        ));
        assert!(matches!(q.pop_front(), Some((GuiInput::TouchUp, _))));
        assert!(q.pop_front().is_none());
        // After draining empty, a new overflow logs again.
        for _ in 0..3 {
            q.push((GuiInput::TouchUp, Instant::now()));
        }
        match q.push((GuiInput::TouchUp, Instant::now())) {
            HeldPush::DroppedOverflow { log_once } => assert!(log_once),
            HeldPush::Held => panic!("expected overflow"),
        }
        // Clear (restart/shutdown) reports the discard count.
        assert_eq!(q.clear(), 3);
        assert!(q.is_empty());
        assert_eq!(q.clear(), 0);
    }

    #[test]
    fn timeout_action_matrix() {
        assert_eq!(timeout_action(false, false), TimeoutAction::Fail);
        assert_eq!(timeout_action(true, false), TimeoutAction::KeepWaiting);
        assert_eq!(timeout_action(false, true), TimeoutAction::Abort);
        // Shutdown wins over pause: the join must not hang.
        assert_eq!(timeout_action(true, true), TimeoutAction::Abort);
    }

    /// Fake control-tcp server: accepts one connection, records
    /// command lines, replies `ok` to each. Returns the addr
    /// and a receiver of recorded lines.
    fn fake_server() -> (String, Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let _ = tx.send(line.trim().to_string());
                            let _ = writer.write_all(b"ok\n");
                            let _ = writer.flush();
                        }
                    }
                }
            }
        });
        (addr, rx)
    }

    struct ControlFixture {
        input_tx: SyncSender<(GuiInput, Instant)>,
        stop: Arc<AtomicBool>,
        paused: Arc<AtomicBool>,
        session_gen: Arc<AtomicU64>,
        stats: Arc<ControlStats>,
        handle: std::thread::JoinHandle<()>,
        commands: Receiver<String>,
    }

    fn control_fixture(paused: bool) -> ControlFixture {
        control_fixture_token(paused, None)
    }

    fn control_fixture_token(paused: bool, token: Option<String>) -> ControlFixture {
        let (addr, commands) = fake_server();
        let (input_tx, input_rx) = sync_channel::<(GuiInput, Instant)>(64);
        let (_query_tx, query_rx) = sync_channel::<ControlQuery>(16);
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(paused));
        let session_gen = Arc::new(AtomicU64::new(0));
        let stats = Arc::new(ControlStats::default());
        let handle = {
            let stop = stop.clone();
            let paused = paused.clone();
            let session_gen = session_gen.clone();
            let stats = stats.clone();
            std::thread::spawn(move || {
                run_control(
                    &addr,
                    "touch",
                    input_rx,
                    query_rx,
                    Arc::new(PartInfo::default()),
                    stop,
                    paused,
                    session_gen,
                    stats,
                    None,
                    token,
                )
            })
        };
        ControlFixture {
            input_tx,
            stop,
            paused,
            session_gen,
            stats,
            handle,
            commands,
        }
    }

    impl ControlFixture {
        fn finish(self) {
            self.stop.store(true, Ordering::SeqCst);
            self.handle.join().unwrap();
        }
    }

    #[test]
    fn auth_line_sent_first_when_token_set() {
        // Audit blocker 4: with a token, `auth <token>` is the
        // first line on the connection, before any input.
        let fx = control_fixture_token(false, Some("s3cret".into()));
        assert_eq!(
            fx.commands.recv_timeout(Duration::from_secs(5)).unwrap(),
            "auth s3cret"
        );
        fx.input_tx
            .send((GuiInput::TouchUp, Instant::now()))
            .unwrap();
        let cmd = fx.commands.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(cmd.contains("input up"), "{cmd}");
        fx.finish();
    }

    #[test]
    fn input_held_while_paused_delivered_in_order_on_resume() {
        // Audit L9: no transact against the stopped child, no
        // error, delivery in order after resume.
        let fx = control_fixture(true);
        fx.input_tx
            .send((GuiInput::TouchDown(10, 20), Instant::now()))
            .unwrap();
        fx.input_tx
            .send((GuiInput::TouchUp, Instant::now()))
            .unwrap();
        // Nothing reaches the server while paused.
        assert!(
            fx.commands
                .recv_timeout(Duration::from_millis(500))
                .is_err(),
            "command leaked while paused"
        );
        assert_eq!(fx.stats.errors.load(Ordering::Relaxed), 0);
        assert_eq!(fx.stats.held.load(Ordering::Relaxed), 2);
        fx.paused.store(false, Ordering::SeqCst);
        assert_eq!(
            fx.commands.recv_timeout(Duration::from_secs(5)).unwrap(),
            "part touch input down:10,20"
        );
        assert_eq!(
            fx.commands.recv_timeout(Duration::from_secs(5)).unwrap(),
            "part touch input up"
        );
        // Acks land after delivery; give the thread a moment.
        for _ in 0..50 {
            if fx.stats.acked.load(Ordering::Relaxed) == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(fx.stats.acked.load(Ordering::Relaxed), 2);
        assert_eq!(fx.stats.errors.load(Ordering::Relaxed), 0);
        assert_eq!(fx.stats.dropped.load(Ordering::Relaxed), 0);
        fx.finish();
    }

    #[test]
    fn held_input_discarded_on_session_generation_change() {
        // Full restart while held: stale-session input is
        // discarded + counted, never delivered to the new
        // session even after resume.
        let fx = control_fixture(true);
        fx.input_tx
            .send((GuiInput::TouchTap(5, 5), Instant::now()))
            .unwrap();
        for _ in 0..50 {
            if fx.stats.held.load(Ordering::Relaxed) == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(fx.stats.held.load(Ordering::Relaxed), 1);
        fx.session_gen.fetch_add(1, Ordering::SeqCst);
        fx.paused.store(false, Ordering::SeqCst);
        assert!(
            fx.commands
                .recv_timeout(Duration::from_millis(700))
                .is_err(),
            "held input delivered after restart"
        );
        assert_eq!(fx.stats.dropped.load(Ordering::Relaxed), 1);
        assert_eq!(fx.stats.errors.load(Ordering::Relaxed), 0);
        fx.finish();
    }
}
