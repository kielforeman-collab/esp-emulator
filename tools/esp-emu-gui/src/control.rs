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

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::Arc;
use std::time::Duration;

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
/// Runs on its own (input) thread; never touches the GUI. Reconnects
/// once if the connection drops mid-run, then gives up with a message
/// (a dead control channel means taps silently do nothing — say so
/// loudly instead).
pub fn run_control(
    addr: &str,
    touch_part: &str,
    rx: Receiver<GuiInput>,
    stop: Arc<AtomicBool>,
    stats: Arc<ControlStats>,
) {
    let mut reconnects = 0;
    loop {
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
                eprintln!("control: nothing listening at {addr}: is esp-emu running with --control-tcp?");
                return;
            }
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        eprintln!("control: connected to {addr}");

        let reader_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("control: cannot clone stream: {e}");
                return;
            }
        };
        let mut reader = BufReader::new(reader_stream);
        let mut writer = stream;

        loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let ev = match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(ev) => ev,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            };
            let line = ev.command(touch_part);
            let mut reply = String::new();
            let outcome = (|| -> std::io::Result<String> {
                writer.write_all(line.as_bytes())?;
                writer.write_all(b"\n")?;
                writer.flush()?;
                reader.read_line(&mut reply)?;
                Ok(reply.trim().to_string())
            })();
            match outcome {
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

        reconnects += 1;
        if reconnects > 1 || stop.load(Ordering::SeqCst) {
            eprintln!("control: giving up on {addr} after {reconnects} reconnect(s)");
            return;
        }
        eprintln!("control: reconnecting to {addr} …");
    }
}
