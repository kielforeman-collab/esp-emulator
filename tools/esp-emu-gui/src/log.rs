//! Minimal levelled logger (audit L5).
//!
//! The GUI used to print through 127 bare `println!`/`eprintln!`
//! call sites (78 by the time this landed — the audit batches
//! and the M8 split removed some): no levels, no timestamps, and
//! the `--log` file got only the emulator child's output, not
//! the GUI's own lines. This module is the whole replacement —
//! deliberately not the `log` crate plus a backend: the GUI
//! needs exactly four levels, an elapsed-time stamp, and a tee
//! into the existing log sink, and a dependency would add a
//! facade, a backend choice, and env-filter parsing for no
//! behaviour the GUI wants.
//!
//! Format: `[+12.345s INFO] gui: ...` — elapsed seconds since
//! process start (monotonic; wall-clock time is useless for
//! correlating with frame/clock deltas), level, then the
//! message unchanged. The message text is preserved verbatim
//! after the prefix, so the SUMMARY block stays parseable by
//! the same substring/regex greps the live harness uses
//! (`grep SUMMARY`, `presents \+ coalesced == received: yes`).
//!
//! Routing: error/warn go to stderr, info/debug to stdout —
//! the same split the old `eprintln!`/`println!` sites had, so
//! `2>` redirection behaves as before. Once [`init_file`] has
//! run, every emitted line is also written to the `--log`
//! file, interleaved with the emulator's own output in the
//! same sink the tee readers use. Lines emitted before the log
//! file exists (settings warning, board line) are buffered
//! (bounded) and flushed into the file by `init_file`, so the
//! file gets the GUI's lines from the start of the run. On a
//! Reset the log file is truncated and the sink swapped
//! (audit M10 ordering); GUI lines follow the sink, so
//! pre-reset GUI lines are truncated away exactly like the
//! emulator's — the file always holds the current session.
//!
//! Default level is `info`: every status line that was visible
//! before stays visible. `debug` (`--verbose`) adds the
//! per-event chatter (control-tcp acks, blank frames, held
//! input) that used to print unconditionally and drown the
//! status lines during a drag.

use std::fmt;
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// Log severity, most severe first. A line is emitted when its
/// level is at or above the configured maximum verbosity
/// (error < warn < info < debug in verbosity order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Level {
    Error = 0,
    Warn = 1,
    Info = 2,
    Debug = 3,
}

impl Level {
    pub(crate) fn parse(s: &str) -> Option<Level> {
        match s {
            "error" => Some(Level::Error),
            "warn" => Some(Level::Warn),
            "info" => Some(Level::Info),
            "debug" => Some(Level::Debug),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }

    fn from_u8(v: u8) -> Level {
        match v {
            0 => Level::Error,
            1 => Level::Warn,
            3 => Level::Debug,
            _ => Level::Info,
        }
    }
}

/// Pure filter decision, unit-tested without touching the
/// global state.
pub(crate) fn should_log(level: Level, max: Level) -> bool {
    level <= max
}

/// Pure line format, unit-tested: `[+12.345s INFO] message`.
pub(crate) fn format_line(elapsed_secs: f64, level: Level, msg: &str) -> String {
    format!("[+{elapsed_secs:.3}s {}] {msg}", level.name())
}

static MAX_LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);
static START: OnceLock<Instant> = OnceLock::new();
static FILE_SINK: OnceLock<Arc<Mutex<File>>> = OnceLock::new();
/// Lines emitted before the log file exists, flushed by
/// [`init_file`]. Bounded: a run that never opens the log
/// (CLI error, missing firmware) must not grow this forever.
static PRE_FILE_BUFFER: Mutex<Vec<String>> = Mutex::new(Vec::new());
const PRE_FILE_CAP: usize = 200;

/// Set the maximum verbosity (from `--log-level` / `--verbose`).
/// Called once at startup, before any thread spawns.
pub(crate) fn set_level(level: Level) {
    MAX_LEVEL.store(level as u8, Ordering::SeqCst);
}

pub(crate) fn init(level: Level) {
    MAX_LEVEL.store(level as u8, Ordering::SeqCst);
    let _ = START.set(Instant::now());
}

/// Attach the `--log` file sink and flush any buffered
/// pre-file lines into it. Called once, when the log file is
/// created; later calls are ignored (the sink `Arc` itself is
/// swapped internally on Reset — see emu.rs — so the handle
/// stays valid across restarts).
pub(crate) fn init_file(sink: Arc<Mutex<File>>) {
    if FILE_SINK.set(sink.clone()).is_err() {
        return;
    }
    let buffered: Vec<String> = {
        let mut buf = PRE_FILE_BUFFER.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *buf)
    };
    if let Ok(mut f) = sink.lock() {
        for line in buffered {
            let _ = writeln!(f, "{line}");
        }
        let _ = f.flush();
    }
}

pub(crate) fn enabled(level: Level) -> bool {
    should_log(level, Level::from_u8(MAX_LEVEL.load(Ordering::Relaxed)))
}

/// Emit one line. Prefer the `log_error!` / `log_warn!` /
/// `log_info!` / `log_debug!` macros, which skip formatting
/// entirely when the level is filtered out.
pub(crate) fn log(level: Level, args: fmt::Arguments) {
    if !enabled(level) {
        return;
    }
    let elapsed = START.get_or_init(Instant::now).elapsed().as_secs_f64();
    let line = format_line(elapsed, level, &args.to_string());
    match level {
        Level::Error | Level::Warn => eprintln!("{line}"),
        Level::Info | Level::Debug => println!("{line}"),
    }
    match FILE_SINK.get() {
        Some(sink) => {
            if let Ok(mut f) = sink.lock() {
                let _ = writeln!(f, "{line}");
                let _ = f.flush();
            }
        }
        None => {
            let mut buf = PRE_FILE_BUFFER.lock().unwrap_or_else(|e| e.into_inner());
            if buf.len() < PRE_FILE_CAP {
                buf.push(line);
            }
        }
    }
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        if $crate::log::enabled($crate::log::Level::Error) {
            $crate::log::log($crate::log::Level::Error, format_args!($($arg)*));
        }
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        if $crate::log::enabled($crate::log::Level::Warn) {
            $crate::log::log($crate::log::Level::Warn, format_args!($($arg)*));
        }
    };
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        if $crate::log::enabled($crate::log::Level::Info) {
            $crate::log::log($crate::log::Level::Info, format_args!($($arg)*));
        }
    };
}

#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        if $crate::log::enabled($crate::log::Level::Debug) {
            $crate::log::log($crate::log::Level::Debug, format_args!($($arg)*));
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_filtering() {
        // Default (info): status and above visible, debug hidden.
        assert!(should_log(Level::Error, Level::Info));
        assert!(should_log(Level::Warn, Level::Info));
        assert!(should_log(Level::Info, Level::Info));
        assert!(!should_log(Level::Debug, Level::Info));
        // Verbose: everything.
        for l in [Level::Error, Level::Warn, Level::Info, Level::Debug] {
            assert!(should_log(l, Level::Debug));
        }
        // Error-only: only errors.
        assert!(should_log(Level::Error, Level::Error));
        assert!(!should_log(Level::Warn, Level::Error));
        assert!(!should_log(Level::Info, Level::Error));
    }

    #[test]
    fn level_parse_is_strict() {
        assert_eq!(Level::parse("error"), Some(Level::Error));
        assert_eq!(Level::parse("warn"), Some(Level::Warn));
        assert_eq!(Level::parse("info"), Some(Level::Info));
        assert_eq!(Level::parse("debug"), Some(Level::Debug));
        // No silent fallbacks (audit M9 applies to the new flag
        // too): case variants, synonyms and junk are errors at
        // the CLI layer because parse returns None.
        assert_eq!(Level::parse("warning"), None);
        assert_eq!(Level::parse("INFO"), None);
        assert_eq!(Level::parse("verbose"), None);
        assert_eq!(Level::parse(""), None);
    }

    #[test]
    fn line_format_keeps_message_verbatim() {
        // The SUMMARY block must stay greppable: message text
        // intact after the prefix.
        let line = format_line(65.1234, Level::Info, "gui: SUMMARY t=65.1s");
        assert_eq!(line, "[+65.123s INFO] gui: SUMMARY t=65.1s");
        assert!(line.contains("gui: SUMMARY"));
        let line = format_line(0.0, Level::Warn, "control: retrying …");
        assert_eq!(line, "[+0.000s WARN] control: retrying …");
    }
}
