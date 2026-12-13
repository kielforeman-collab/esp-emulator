//! esp-emu-gui — native Rust GUI for esp-emu (Phases 3–5).
//!
//! A `winit` + `pixels` window showing the emulated display.
//! The GUI spawns the prebuilt `esp-emu` binary as a child process
//! and talks to it over `--cosim-tcp` (DSI frames, push) — the same
//! interface the Phase 0 spike proved — and `--control-tcp` (touch
//! input to the GT911 part, reset, part queries). It does not touch
//! the emulator core. The GUI *is* the panel: it claims DSI virtual
//! channel 0, so do not run it against an emulator started with a
//! `--cosim-board` that also claims vc 0. The board it *does* pass
//! loads only the GT911 touch part (`examples/boards/dsi-touch/`),
//! which claims I2C only and cannot fight the GUI's DSI claim.
//!
//! RGB boards (Phase 3, CrowPanel) have no cosim push — the core
//! emits no `LcdEvent`s — so the GUI polls `part display render`
//! over control-tcp instead and skips the cosim thread. Until
//! Espressif ships an RGB frame emitter the RGB view shows boot /
//! log only, with `frames=0` in the part state: the expected
//! no-emitter result, not a failure.
//!
//! Present model: the IO thread publishes completed frames into a
//! shared framebuffer and wakes the event loop; the GUI thread
//! presents only when a new frame is ready (`ControlFlow::Wait` +
//! 250 ms wakeups for the `--secs` timer and the fps title). A still
//! guest screen means no presents — no spin-loop CPU burn. The egui
//! chrome (Phase 4) renders in a second pass on the same surface
//! and only ever *adds* presents (console refresh, hover); it never
//! drops a guest frame. Hiding the chrome restores the Phase 1/2
//! present path exactly.
//!
//! Input model: mouse press/move/release and `WindowEvent::Touch`
//! map window coordinates to guest coordinates and go to the GT911
//! part over control-tcp (`part touch input down:X,Y` etc.), exactly
//! as the browser demo and `tools/dsi-live.py` send them. The
//! mapping inverts pixels' scaling matrix (letterbox-aware), so
//! taps land on the right guest pixel at any window size. A
//! separate input thread owns the control-tcp connection; the GUI
//! thread hands it events over a bounded channel. `--tap` / `--drag`
//! fire the same events on a schedule, for scripted verification.
//! A press is held until the next egui pass before it is sent to
//! the guest: egui's `consumed` for a press is based on the
//! previous frame's hover, so a click jumping straight onto a
//! chrome button reads as not-consumed at press time; the pass
//! recomputes hover from the press position and swallows the
//! click if it is over chrome, sends it as touch otherwise.
//!
//! Keys (defaults — rebindable in Settings, saved to the config
//! file): `R` guest reset, `S` screenshot, `Q` quit, `H` hide/show
//! chrome, `P` pause/resume, `F5` full reset (restart emulator),
//! `F` fit window to guest. The Reset *button* does a full
//! child-process restart (kill + respawn); `R` only resets the guest.
//! CLI: `--firmware <bin>`, `--esp-emu <path>`,
//! `--chip <esp32p4|esp32s3>`, `--cosim-tcp <addr>`,
//! `--control-tcp <addr>`, `--board <json>`, `--touch-part <name>`,
//! `--scaling <nearest|linear>`, `--window-size <WxH>`,
//! `--tap "X,Y@SECS"` (repeatable),
//! `--drag "X1,Y1,X2,Y2@SECS"` (repeatable), `--secs <n>`
//! (auto-quit after n seconds, for scripted runs),
//! `--screenshot <path>` (PNG written at exit),
//! `--log <path>` (emulator stdout/stderr).
//!
//! Settings (Phase 4): firmware, board, scaling and key bindings
//! persist to `$XDG_CONFIG_HOME/esp-emu-gui/config.toml`
//! (`~/.config/esp-emu-gui/config.toml` fallback) when "Save
//! settings" is pressed in the chrome. CLI flags override saved
//! values when given. The window size and zoom are saved on exit
//! automatically, so the window comes back where it was.

mod chrome;
mod control;
mod cosim;
mod frame;
mod input;
mod rgb;
mod settings;

use crate::chrome::{discover_boards, discover_firmware, Chrome, ConsoleLog, HudData};
use crate::control::{run_control, send_input, ControlQuery, ControlStats, GuiInput, PartInfo};
use crate::cosim::{run_cosim, CosimStats};
use crate::frame::SharedFrame;
use crate::input::{parse_drag, parse_tap, window_to_guest};
use crate::rgb::{chip_for_board, parse_board, BoardDisplay, DisplayKind, RgbPoller};
use crate::settings::BindingAction;
use pixels::{Pixels, SurfaceTexture};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use winit::dpi::LogicalSize;
use winit::event::{ElementState, Event, KeyEvent, MouseButton, Touch, TouchPhase, WindowEvent};
use winit::event_loop::{ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::Window;

fn write_png(frame: &frame::Frame, path: &str) -> std::io::Result<()> {
    let file = File::create(path)?;
    let mut encoder = png::Encoder::new(file, frame.width, frame.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&frame.rgba)?;
    writer.finish()?;
    Ok(())
}

/// Write the shared frame to `path` as a PNG. `context` is
/// "live" (key/button press) or "exit" (the `--screenshot` file
/// written at shutdown): the two used to log the identical line,
/// so one X press in a run with `--screenshot` looked like a
/// double-handled screenshot in the log.
fn screenshot(shared: &SharedFrame, path: &str, context: &str) {
    let (f, _) = shared.get();
    match write_png(&f, path) {
        Ok(()) => println!(
            "gui: {context} screenshot {path} ({}x{})",
            f.width, f.height
        ),
        Err(e) => eprintln!("gui: screenshot failed: {e}"),
    }
}

/// This process's user + system CPU time, in clock ticks
/// (Linux `/proc/self/stat` fields 14–15). Used for the GUI-CPU
/// HUD / summary: (ticks / CLK_TCK) / wall-seconds * 100 is the
/// percent of one core. None on other platforms.
#[cfg(target_os = "linux")]
fn proc_cpu_ticks() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // Field 2 (comm) may contain spaces and parens: split after
    // the last ')'. After comm, field 3 is state, so utime
    // (field 14) is index 11 and stime (field 15) index 12.
    let after = stat.rfind(')')?;
    let fields: Vec<&str> = stat[after + 2..].split_whitespace().collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(utime + stime)
}

#[cfg(not(target_os = "linux"))]
fn proc_cpu_ticks() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
fn clk_tck() -> f64 {
    let t = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if t > 0 {
        t as f64
    } else {
        100.0
    }
}

#[cfg(not(target_os = "linux"))]
fn clk_tck() -> f64 {
    100.0
}

/// Map a window position (physical pixels) to guest panel
/// coordinates, using the latest frame's geometry and the current
/// display scaling (letterbox-aware — see `input.rs`).
fn map_to_guest(
    shared: &SharedFrame,
    window: &Window,
    px: f64,
    py: f64,
    scaling: settings::Scaling,
) -> (u16, u16) {
    let (f, _) = shared.get();
    let s = window.inner_size();
    window_to_guest(
        px,
        py,
        s.width as f64,
        s.height as f64,
        f.width,
        f.height,
        scaling,
    )
}

/// Content generations lost between two presents. The generation
/// jump minus one (the frame actually presented), minus a blank
/// generation skipped in between: a blank (content=false) frame
/// bumps the generation but is not a content frame, so counting
/// it as coalesced inflates the presents shortfall (bug 5 — the
/// 1–6 frame shortfall in the Dell runs included at least one
/// such blank on geometry change).
fn coalesced_delta(delta: u64, last_presented: u64, gen: u64, blank_gen: u64) -> u64 {
    if delta <= 1 {
        return 0;
    }
    let blank_skipped = blank_gen > last_presented && blank_gen < gen;
    delta - 1 - u64::from(blank_skipped)
}

/// Core speed as a percent of real time, from two `part clock`
/// readings and the wall time between the moments those readings
/// were *observed to change* (audit H1). The old code reset the
/// wall baseline on every AboutToWait pass (~250 ms cadence)
/// while the clock delta spanned the ~2 s query cadence,
/// inflating the HUD number roughly 8-20x. Returns None for a
/// first reading, an unchanged/backwards clock, or a wall
/// interval too short to measure (<= 100 ms).
fn core_speed_pct(prev_ms: u64, new_ms: u64, wall_dt_ms: f64) -> Option<f64> {
    if prev_ms == 0 || new_ms <= prev_ms || wall_dt_ms <= 100.0 {
        return None;
    }
    Some((new_ms - prev_ms) as f64 / wall_dt_ms * 100.0)
}

/// A deferred mouse press (audit M12): winit's `MouseInput`
/// carries no position, so the press is recorded with the last
/// known cursor position — which may be stale if no
/// `CursorMoved` preceded the click (synthetic XTest clicks,
/// a first click after launch). `cursor_seq` counts
/// `CursorMoved` events; `known` is false until the first one.
struct PendingPress {
    pos: (f64, f64),
    known: bool,
    cursor_seq: u64,
}

/// Resolve a deferred press to the position it most likely
/// happened at, once the next egui pass runs. Motion that
/// arrived after the press but before the pass (the synthetic
/// warp-then-click order) wins over the stale recorded
/// position; then egui's own latest pointer position; then
/// the recorded position as the last resort.
fn resolve_press_position(
    press: &PendingPress,
    cursor: (f64, f64),
    cursor_seq: u64,
    egui_pos: Option<(f64, f64)>,
) -> (f64, f64) {
    if cursor_seq != press.cursor_seq {
        return cursor;
    }
    if !press.known {
        if let Some(p) = egui_pos {
            return p;
        }
    }
    press.pos
}

/// Everything needed to (re)spawn the emulator child.
struct EmuConfig {
    esp_emu: String,
    chip: String,
    cosim_addr: String,
    control_addr: String,
    log_path: String,
}

/// The running emulator child, shared with the event loop so the
/// Reset button / Pause can reach it. Reader threads (spawned in
/// `spawn_emu`) hold the pipes, not this struct.
struct EmuProc {
    child: Child,
    // No pid field (audit L11): it was write-only. Pause/resume
    // signal through the `emu_pid` atomic, which restart_emu
    // updates; that atomic is the live pid.
}

/// One reader thread per child stream: every line goes to the log
/// file *and* the chrome console — the two agree line for line.
/// The thread exits on EOF (child killed / exited).
fn spawn_tee_reader<R: std::io::Read + Send + 'static>(
    reader: R,
    console: Arc<ConsoleLog>,
    log_sink: Arc<Mutex<File>>,
) {
    std::thread::spawn(move || {
        let mut br = BufReader::new(reader);
        let mut line = String::new();
        loop {
            line.clear();
            match br.read_line(&mut line) {
                Ok(0) => break, // EOF: child gone
                Ok(_) => {
                    let text = line.trim_end_matches(['\n', '\r']).to_string();
                    if let Ok(mut f) = log_sink.lock() {
                        let _ = writeln!(f, "{text}");
                        let _ = f.flush();
                    }
                    console.push(text);
                }
                Err(_) => break,
            }
        }
    });
}

/// Spawn the emulator with piped stdout/stderr. The caller owns
/// the returned `Child` (in `EmuProc`); the pipes are owned by
/// the tee-reader threads.
fn spawn_emu(
    cfg: &EmuConfig,
    firmware: &str,
    board: &str,
    console: &Arc<ConsoleLog>,
    log_sink: &Arc<Mutex<File>>,
) -> std::io::Result<Child> {
    println!(
        "gui: spawning {} --chip {} --firmware {} --cosim-tcp {} --control-tcp {} --net user{}",
        cfg.esp_emu,
        cfg.chip,
        firmware,
        cfg.cosim_addr,
        cfg.control_addr,
        if board.is_empty() {
            String::new()
        } else {
            format!(" --cosim-board {board}")
        }
    );
    let mut cmd = Command::new(&cfg.esp_emu);
    cmd.arg("--chip")
        .arg(&cfg.chip)
        .arg("--firmware")
        .arg(firmware)
        .arg("--cosim-tcp")
        .arg(&cfg.cosim_addr)
        .arg("--control-tcp")
        .arg(&cfg.control_addr)
        .arg("--net")
        .arg("user");
    if !board.is_empty() {
        cmd.arg("--cosim-board").arg(board);
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    if let Some(out) = child.stdout.take() {
        spawn_tee_reader(out, console.clone(), log_sink.clone());
    }
    if let Some(err) = child.stderr.take() {
        spawn_tee_reader(err, console.clone(), log_sink.clone());
    }
    Ok(child)
}

/// Spawn a replacement emulator and give it a short grace
/// period to prove it stays up. `Exited` is kept distinct from
/// a spawn error: a child that starts but dies immediately is
/// the expected shape of a port-bind failure while the old
/// child still holds the cosim/control ports, whereas a spawn
/// error (missing/non-executable binary) means no replacement
/// is possible at all and the old session must be left alone.
enum SpawnOutcome {
    Up(Child),
    Exited(String),
}

fn spawn_and_grace(
    cfg: &EmuConfig,
    firmware: &str,
    board: &str,
    console: &Arc<ConsoleLog>,
    log_sink: &Arc<Mutex<File>>,
) -> Result<SpawnOutcome, String> {
    let mut child = spawn_emu(cfg, firmware, board, console, log_sink)
        .map_err(|e| format!("spawn failed: {e}"))?;
    // ~300 ms: long enough for a startup bind/config failure to
    // surface, short enough that Reset still feels immediate.
    for _ in 0..12 {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(SpawnOutcome::Exited(status.to_string())),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cannot poll new emulator: {e}"));
            }
        }
    }
    Ok(SpawnOutcome::Up(child))
}

/// Full child-process restart (the Reset button / Apply & restart):
/// respawn with the given firmware/board, then retire the old
/// child. The cosim and control threads reconnect on their own
/// (same ports); the old tee readers exit on EOF. Validates the
/// paths first so a typo can never kill a running session. Also
/// stores the new pid in `emu_pid` — `set_paused` signals
/// through that atomic, and without this update Pause after a
/// Reset SIGSTOPs the dead original pid (Phase 4 bug 1).
///
/// Ordering (audit M10): the replacement is spawned *before*
/// the old child is killed and before the log is truncated, so
/// a spawn failure (bad `esp-emu` path, missing binary) leaves
/// the running session and its log untouched. The one wrinkle
/// is ports: the old child still holds the cosim/control
/// listeners, so a replacement that dies immediately is most
/// likely a bind failure — in that case the old child is
/// retired and the spawn retried once with the ports free.
/// The log is truncated only once a replacement is actually
/// up, so a failed restart keeps the old run's diagnostics.
/// (Startup lines the new child prints during the grace poll
/// land in the console but are truncated out of the log file;
/// everything after the swap is logged as before.)
fn restart_emu(
    emu: &Arc<Mutex<EmuProc>>,
    emu_pid: &Arc<AtomicU32>,
    cfg: &EmuConfig,
    firmware: &str,
    board: &str,
    console: &Arc<ConsoleLog>,
    log_sink: &Arc<Mutex<File>>,
) -> Result<(), String> {
    if !std::path::Path::new(firmware).exists() {
        return Err(format!("firmware {firmware} does not exist"));
    }
    if !board.is_empty() && !std::path::Path::new(board).exists() {
        return Err(format!("board {board} does not exist"));
    }
    let mut proc = emu.lock().map_err(|e| format!("emu lock: {e}"))?;
    // Spawn first: on a spawn error nothing has been touched.
    let child = match spawn_and_grace(cfg, firmware, board, console, log_sink)? {
        SpawnOutcome::Up(child) => child,
        SpawnOutcome::Exited(status) => {
            // Most likely the old child's ports. Retire it and
            // retry once; the log is still not truncated, so if
            // the retry also dies the old diagnostics survive.
            console.push(format!(
                "--- reset: replacement exited immediately ({status}); retiring old emulator and retrying ---"
            ));
            let _ = proc.child.kill();
            let _ = proc.child.wait();
            match spawn_and_grace(cfg, firmware, board, console, log_sink) {
                Ok(SpawnOutcome::Up(child)) => child,
                Ok(SpawnOutcome::Exited(status)) => {
                    emu_pid.store(0, Ordering::SeqCst);
                    return Err(format!(
                        "new emulator exited immediately ({status}); log preserved at {}",
                        cfg.log_path
                    ));
                }
                Err(e) => {
                    emu_pid.store(0, Ordering::SeqCst);
                    return Err(format!("{e}; log preserved at {}", cfg.log_path));
                }
            }
        }
    };
    // A replacement is up: truncate the log for the new run.
    // If even that fails, kill the replacement; the old child
    // (if it was not already retired for the retry) keeps its
    // session and log.
    let mut child = child;
    match File::create(&cfg.log_path) {
        Ok(f) => match log_sink.lock() {
            Ok(mut sink) => *sink = f,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("log lock: {e}"));
            }
        },
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("cannot create log {}: {e}", cfg.log_path));
        }
    }
    console.push("--- reset: emulator restarted ---".to_string());
    // Retire the old child (a no-op if the retry path already
    // did) and install the replacement.
    let _ = proc.child.kill();
    let _ = proc.child.wait();
    emu_pid.store(child.id(), Ordering::SeqCst);
    proc.child = child;
    Ok(())
}

/// SIGSTOP (pause) / SIGCONT (resume) the emulator child. The
/// core stops mid-tick; the cosim thread spins on its 500 ms read
/// timeout and the control thread on its 2 s reply timeout, and
/// both resume cleanly — no reconnect storm, no lost frames
/// (the guest simply produces none while stopped).
fn set_paused(paused: bool, pid: &Arc<AtomicU32>) -> String {
    let pid = pid.load(Ordering::SeqCst);
    if pid == 0 {
        return "pause: no emulator running".to_string();
    }
    let sig = if paused { libc::SIGSTOP } else { libc::SIGCONT };
    let rc = unsafe { libc::kill(pid as libc::pid_t, sig) };
    if rc == 0 {
        if paused {
            "paused (SIGSTOP)".to_string()
        } else {
            "resumed (SIGCONT)".to_string()
        }
    } else {
        format!("pause failed: {}", std::io::Error::last_os_error())
    }
}

const USAGE: &str = "usage: esp-emu-gui --firmware <bin> [--esp-emu <path>] [--chip esp32p4] [--cosim-tcp 127.0.0.1:5597] [--control-tcp 127.0.0.1:5556] [--board examples/boards/dsi-touch/board.json] [--touch-part touch] [--scaling nearest|linear] [--window-size 1920x800] [--tap \"X,Y@SECS\"] [--drag \"X1,Y1,X2,Y2@SECS\"] [--secs N] [--screenshot <png>] [--log <file>]";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

/// Parsed command line. Empty strings mean "not given" for the
/// settings-backed fields (firmware/board/chip), so saved
/// settings supply them; the rest carry their defaults here.
#[derive(Debug, PartialEq)]
struct Cli {
    firmware: String,
    board: String,
    scaling: Option<settings::Scaling>,
    chip: String,
    window_size: Option<(u32, u32)>,
    esp_emu: String,
    cosim_addr: String,
    control_addr: String,
    touch_part: String,
    taps: Vec<input::ScriptedTap>,
    drags: Vec<input::ScriptedDrag>,
    secs: u64,
    screenshot: String,
    log: String,
}

enum CliParse {
    Run(Box<Cli>),
    Help,
}

/// Strict CLI parsing (audit M9): an unknown flag, a flag with
/// no value, or an unparsable value is an error, never a silent
/// fallback. The old loop ignored unknown flags outright, so a
/// typo (`--firmare`, `--sclae`) ran with the saved settings and
/// no sign anything was wrong; `--secs abc` silently disabled
/// the deadline the same way. A value that itself starts with
/// `--` counts as missing (no legitimate value here does;
/// `--board ""` remains the way to run without touch).
fn parse_args(args: &[String]) -> Result<CliParse, String> {
    let mut cli = Cli {
        firmware: String::new(),
        board: String::new(),
        scaling: None,
        chip: String::new(),
        window_size: None,
        esp_emu: "esp-emu".to_string(),
        cosim_addr: "127.0.0.1:5597".to_string(),
        control_addr: "127.0.0.1:5556".to_string(),
        touch_part: "touch".to_string(),
        taps: Vec::new(),
        drags: Vec::new(),
        secs: 0,
        screenshot: String::new(),
        log: "esp-emu-gui-emu.log".to_string(),
    };
    fn value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
        match args.get(*i + 1) {
            Some(v) if !v.starts_with("--") => {
                *i += 2;
                Ok(v.as_str())
            }
            _ => Err(format!("{flag} needs a value")),
        }
    }
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => return Ok(CliParse::Help),
            "--firmware" => cli.firmware = value(args, &mut i, "--firmware")?.to_string(),
            "--esp-emu" => cli.esp_emu = value(args, &mut i, "--esp-emu")?.to_string(),
            "--chip" => cli.chip = value(args, &mut i, "--chip")?.to_string(),
            "--window-size" => {
                let s = value(args, &mut i, "--window-size")?;
                cli.window_size =
                    Some(parse_window_size(s).ok_or_else(|| {
                        format!("bad --window-size {s:?} (want WxH, e.g. 1920x800)")
                    })?);
            }
            "--cosim-tcp" => cli.cosim_addr = value(args, &mut i, "--cosim-tcp")?.to_string(),
            "--control-tcp" => cli.control_addr = value(args, &mut i, "--control-tcp")?.to_string(),
            "--board" => cli.board = value(args, &mut i, "--board")?.to_string(),
            "--touch-part" => cli.touch_part = value(args, &mut i, "--touch-part")?.to_string(),
            "--scaling" => {
                let s = value(args, &mut i, "--scaling")?;
                cli.scaling = Some(match s {
                    "nearest" => settings::Scaling::Nearest,
                    "linear" => settings::Scaling::Linear,
                    other => return Err(format!("bad --scaling {other:?} (want nearest|linear)")),
                });
            }
            "--tap" => {
                let s = value(args, &mut i, "--tap")?;
                let tap =
                    parse_tap(s).ok_or_else(|| format!("bad --tap {s:?} (want \"X,Y@SECS\")"))?;
                cli.taps.push(tap);
            }
            "--drag" => {
                let s = value(args, &mut i, "--drag")?;
                let drag = parse_drag(s)
                    .ok_or_else(|| format!("bad --drag {s:?} (want \"X1,Y1,X2,Y2@SECS\")"))?;
                cli.drags.push(drag);
            }
            "--secs" => {
                let s = value(args, &mut i, "--secs")?;
                cli.secs = s
                    .parse()
                    .map_err(|_| format!("bad --secs {s:?} (want whole seconds, e.g. 60)"))?;
            }
            "--screenshot" => cli.screenshot = value(args, &mut i, "--screenshot")?.to_string(),
            "--log" => cli.log = value(args, &mut i, "--log")?.to_string(),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(CliParse::Run(Box::new(cli)))
}

fn parse_window_size(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.split_once('x')?;
    let w: u32 = w.trim().parse().ok()?;
    let h: u32 = h.trim().parse().ok()?;
    if w > 0 && h > 0 {
        Some((w, h))
    } else {
        None
    }
}

/// Send one control query, logging a drop instead of swallowing
/// it (audit L9): a full query channel used to drop PartList /
/// Clock silently, so the HUD could go stale with no sign why.
fn send_query(tx: &std::sync::mpsc::SyncSender<ControlQuery>, query: ControlQuery, what: &str) {
    use std::sync::mpsc::TrySendError;
    match tx.try_send(query) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            eprintln!("gui: query channel full, dropping {what} query");
        }
        Err(TrySendError::Disconnected(_)) => {
            eprintln!("gui: control thread gone, dropping {what} query");
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cli = match parse_args(&args[1..]) {
        Ok(CliParse::Run(cli)) => *cli,
        Ok(CliParse::Help) => {
            println!("{USAGE}");
            return;
        }
        Err(e) => {
            eprintln!("gui: {e}");
            usage();
        }
    };
    let Cli {
        firmware: cli_firmware,
        board: cli_board,
        scaling: cli_scaling,
        chip: cli_chip,
        window_size: cli_window_size,
        esp_emu,
        cosim_addr,
        control_addr,
        touch_part,
        taps,
        drags,
        secs,
        screenshot: screenshot_path,
        log: log_path,
    } = cli;

    // Settings: saved defaults first, CLI flags override when given.
    let (mut settings, settings_warning) = settings::load();
    if let Some(w) = settings_warning {
        eprintln!("gui: {w}");
    }
    if !cli_firmware.is_empty() {
        settings.firmware = cli_firmware;
    }
    if !cli_board.is_empty() {
        settings.board = cli_board;
    }
    if let Some((w, h)) = cli_window_size {
        settings.window_width = w;
        settings.window_height = h;
    }
    if let Some(scaling) = cli_scaling {
        settings.scaling = scaling;
    }
    let firmware = settings.firmware.clone();
    let board = settings.board.clone();
    // What display does this board carry? The chip follows the
    // board when --chip was not given (the only RGB board is the
    // CrowPanel, ESP32-S3; everything else is the P4 DSI build).
    let board_display: BoardDisplay = if board.is_empty() {
        BoardDisplay::default()
    } else {
        parse_board(&board).unwrap_or_default()
    };
    let is_rgb = board_display.kind == DisplayKind::Rgb;
    // Single assignment: --chip wins, else the board's chip.
    // (Was a `let mut` default plus a reassignment, which the
    // compiler flagged as a never-read value.)
    let chip = if !cli_chip.is_empty() {
        cli_chip
    } else {
        chip_for_board(&board_display).to_string()
    };
    println!(
        "gui: board {board} -> {:?} {}x{} (chip {chip})",
        board_display.kind, board_display.width, board_display.height
    );
    if is_rgb {
        println!("gui: RGB mode: polling part display render (no DSI stream; frames=0 is the expected no-emitter result)");
    }
    if firmware.is_empty() || !std::path::Path::new(&firmware).exists() {
        eprintln!("gui: --firmware <bin> is required and must exist (or save one in Settings)");
        usage();
    }
    // Fail loudly if the touch board is missing: without the GT911
    // part loaded, taps would be silently dropped by control-tcp.
    if !board.is_empty() && !std::path::Path::new(&board).exists() {
        eprintln!("gui: --board {board} does not exist — touch needs the GT911 part; build it per examples/boards/dsi-touch/README.md (or pass --board \"\" to run without touch)");
        std::process::exit(1);
    }

    let start = Instant::now();
    let run_deadline = if secs > 0 {
        Some(start + Duration::from_secs(secs))
    } else {
        None
    };

    let cfg = EmuConfig {
        esp_emu,
        chip,
        cosim_addr: cosim_addr.clone(),
        control_addr: control_addr.clone(),
        log_path: log_path.clone(),
    };
    let console = Arc::new(ConsoleLog::new(1000));
    let log_file = match File::create(&log_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("gui: cannot create log file {log_path}: {e}");
            std::process::exit(1);
        }
    };
    let log_sink = Arc::new(Mutex::new(log_file));
    println!("gui: emulator log: {log_path}");
    if board.is_empty() {
        println!("gui: touch disabled: no --board (no GT911 part loaded)");
    } else {
        println!(
            "gui: touch: part \"{touch_part}\" via control-tcp {control_addr} (board {board})"
        );
    }
    let child = match spawn_emu(&cfg, &firmware, &board, &console, &log_sink) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("gui: failed to spawn {}: {e}", cfg.esp_emu);
            std::process::exit(1);
        }
    };
    let emu_pid = Arc::new(AtomicU32::new(child.id()));
    let emu = Arc::new(Mutex::new(EmuProc { child }));

    let shared = Arc::new(SharedFrame::new(board_display.width, board_display.height));
    let stats = Arc::new(CosimStats::default());
    let stop = Arc::new(AtomicBool::new(false));

    // RGB mode: the poller owns the working buffer and applies
    // `part display render` replies to the shared frame. The
    // control thread gets a handle to it (see run_control).
    let rgb_poller: Option<Arc<Mutex<RgbPoller>>> = if is_rgb {
        Some(Arc::new(Mutex::new(RgbPoller::new(
            shared.clone(),
            board_display.width,
            board_display.height,
        ))))
    } else {
        None
    };

    let event_loop = match EventLoop::new() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("gui: event loop: {e}");
            let _ = emu.lock().map(|mut p| p.child.kill());
            std::process::exit(1);
        }
    };
    let proxy = event_loop.create_proxy();

    // IO thread: cosim-tcp DSI consumer -> shared framebuffer.
    // Skipped in RGB mode — there is no DSI stream to consume;
    // the poller (above) is the frame source instead. Wrapped in
    // a reconnect loop: a Phase 4 Reset kills and respawns the
    // emulator on the same ports, and the consumer must
    // re-register with the new process (the wrapper sleeps 200 ms
    // between attempts; run_cosim itself waits up to 5 s for a
    // still-starting emulator).
    let io_handle = if is_rgb {
        None
    } else {
        let io_shared = shared.clone();
        let io_stats = stats.clone();
        let io_stop = stop.clone();
        let io_addr = cosim_addr.clone();
        Some(std::thread::spawn(move || loop {
            run_cosim(
                &io_addr,
                io_shared.clone(),
                io_stop.clone(),
                io_stats.clone(),
                proxy.clone(),
            );
            if io_stop.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }))
    };

    // Input thread: control-tcp client for touch + reset + queries.
    // The GUI thread hands it events over a bounded channel
    // (capacity 64; input is lossy-tolerant — see control.rs) and
    // queries over a second channel.
    let control_stats = Arc::new(ControlStats::default());
    let part_info = Arc::new(PartInfo::default());
    let mut input_sender: Option<std::sync::mpsc::SyncSender<GuiInput>> = None;
    let mut query_sender: Option<std::sync::mpsc::SyncSender<ControlQuery>> = None;
    let input_handle = if board.is_empty() {
        None
    } else {
        let (input_tx, input_rx) = sync_channel::<GuiInput>(64);
        let (query_tx, query_rx) = sync_channel::<ControlQuery>(16);
        let ctl_stats = control_stats.clone();
        let ctl_stop = stop.clone();
        let ctl_addr = control_addr.clone();
        let ctl_part = touch_part.clone();
        let ctl_info = part_info.clone();
        let ctl_rgb = rgb_poller.clone();
        let handle = std::thread::spawn(move || {
            run_control(
                &ctl_addr, &ctl_part, input_rx, query_rx, ctl_info, ctl_stop, ctl_stats, ctl_rgb,
            );
        });
        input_sender = Some(input_tx);
        query_sender = Some(query_tx);
        Some(handle)
    };
    // RGB mode: ask the panel to re-emit its static frame once,
    // so a first render poll has something to return (when the
    // emitter exists). Queued on the query channel — the control
    // thread sends it on first connect.
    if is_rgb {
        if let Some(tx) = query_sender.as_ref() {
            send_query(
                tx,
                ControlQuery::DisplayRedraw {
                    part: board_display.part_name.clone(),
                },
                "display redraw",
            );
        }
    }

    // Scripted taps/drags, expanded into a time-ordered queue of
    // GuiInput values fired from AboutToWait. A drag is down, three
    // interpolated moves, then up, ~150 ms apart — the same values a
    // real pointer drag produces.
    let mut scripted: VecDeque<(Duration, GuiInput)> = VecDeque::new();
    for t in &taps {
        scripted.push_back((
            Duration::from_secs_f64(t.at_secs),
            GuiInput::TouchTap(t.x, t.y),
        ));
    }
    for d in &drags {
        let base = Duration::from_secs_f64(d.at_secs);
        let step = Duration::from_millis(150);
        scripted.push_back((base, GuiInput::TouchDown(d.x1, d.y1)));
        for k in 1..=3 {
            let f = k as f64 / 4.0;
            let x = (d.x1 as f64 + (d.x2 as f64 - d.x1 as f64) * f).round() as u16;
            let y = (d.y1 as f64 + (d.y2 as f64 - d.y1 as f64) * f).round() as u16;
            scripted.push_back((base + step * k, GuiInput::TouchMove(x, y)));
        }
        scripted.push_back((base + step * 4, GuiInput::TouchUp));
    }
    // Sort by fire time (taps and drags interleave).
    {
        let mut v: Vec<(Duration, GuiInput)> = scripted.drain(..).collect();
        v.sort_by_key(|(at, _)| *at);
        scripted = v.into();
    }

    let window = match event_loop.create_window(
        Window::default_attributes()
            .with_title("esp-emu-gui")
            .with_inner_size(LogicalSize::new(
                settings.window_width as f64,
                settings.window_height as f64,
            )),
    ) {
        Ok(w) => Arc::new(w),
        Err(e) => {
            eprintln!("gui: window: {e}");
            stop.store(true, Ordering::SeqCst);
            let _ = emu.lock().map(|mut p| p.child.kill());
            std::process::exit(1);
        }
    };
    let size = window.inner_size();
    let mut pixels = match Pixels::new(
        board_display.width,
        board_display.height,
        SurfaceTexture::new(size.width, size.height, window.clone()),
    ) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("gui: pixels surface: {e}");
            stop.store(true, Ordering::SeqCst);
            let _ = emu.lock().map(|mut p| p.child.kill());
            std::process::exit(1);
        }
    };
    // Display scaling from settings (nearest is the default, the
    // Phases 1–3 behaviour). set_scaling_mode alone does not
    // recompute the scaling matrix — a surface resize does.
    pixels.set_scaling_mode(settings.scaling.pixels_mode());
    {
        let s = window.inner_size();
        let _ = pixels.resize_surface(s.width, s.height);
    }
    let mut pixels_width: u32 = board_display.width;
    let mut pixels_height: u32 = board_display.height;

    // The chrome: egui panels around the guest texture.
    let boards = {
        let mut b = discover_boards();
        if !board.is_empty() && !b.contains(&board) {
            b.push(board.clone());
            b.sort();
        }
        b
    };
    let firmware_files = discover_firmware();
    // Live settings snapshot for the exit save (window size/zoom).
    let settings_snapshot = Arc::new(Mutex::new(settings.clone()));
    let mut chrome = Chrome::new(
        &window,
        &pixels,
        settings,
        boards,
        firmware_files,
        settings_snapshot.clone(),
    );

    // NOTE: `presents` must be an Arc<AtomicU64>, not a plain u64:
    // the event-loop closure is `move`, and a plain u64 would be
    // copied into it — increments inside would never reach the
    // summary printed after `run` returns. (This exact trap shipped
    // in the first Phase 1 build, which reported 0 presents while
    // actually presenting.)
    let presents = Arc::new(AtomicU64::new(0));
    let presents_in = presents.clone();
    // Blank (content=false) frames presented, and generations
    // skipped between presents: the instruments for the Phase 4
    // presents shortfall (2–5 frames in 150–300 s AGC runs).
    // Blank frames are published only on geometry change and are
    // NOT counted in `received`, so a shortfall with blanks == 0
    // and coalesced == received - presents is winit coalescing
    // two `request_redraw`s into one RedrawRequested, not loss.
    // A blank generation straddled by a gen jump is excluded
    // from `coalesced` via `SharedFrame::blank_gen` — see
    // `coalesced_delta`.
    let blanks = Arc::new(AtomicU64::new(0));
    let blanks_in = blanks.clone();
    let coalesced = Arc::new(AtomicU64::new(0));
    let coalesced_in = coalesced.clone();
    let restarts = Arc::new(AtomicU64::new(0));
    let restarts_in = restarts.clone();
    let core_speed_x100 = Arc::new(AtomicU64::new(0));
    let core_speed_in = core_speed_x100.clone();
    // GUI process CPU, percent of one core x100 (1 s samples).
    let gui_cpu_x100 = Arc::new(AtomicU64::new(0));
    let gui_cpu_in = gui_cpu_x100.clone();
    // Window size, packed (w << 32 | h), for the exit save.
    let window_size_packed = Arc::new(AtomicU64::new(0));
    let window_size_in = window_size_packed.clone();
    let mut last_presented_gen: u64 = u64::MAX;
    let user_events = Arc::new(AtomicU64::new(0));
    let redraws = Arc::new(AtomicU64::new(0));
    let user_events_in = user_events.clone();
    let redraws_in = redraws.clone();
    // Chrome (egui) passes run, for the spin instrument: a
    // chrome-only pass is throttled to ~60/s (see below), so this
    // should stay in the same order of magnitude as elapsed
    // seconds, not 10k+/s.
    let chrome_passes = Arc::new(AtomicU64::new(0));
    let chrome_passes_in = chrome_passes.clone();
    let mut last_title_update = Instant::now();
    let mut last_query = Instant::now() - Duration::from_secs(3); // poll at once
    let mut last_rgb_poll = Instant::now() - Duration::from_secs(1); // poll at once
    let mut last_clock_ms: u64 = 0;
    let mut last_clock_wall = Instant::now();
    let mut last_cpu_sample: Option<(u64, Instant)> = None;
    let start_cpu_ticks = proc_cpu_ticks();
    let rgb_part = board_display.part_name.clone();
    let gui_stats = stats.clone();
    let fb_shared = shared.clone();
    let screenshot_path_clone = screenshot_path.clone();
    let shared_clone = shared.clone();
    let input_tx_in = input_sender.clone();
    let query_tx_in = query_sender.clone();
    let control_stats_in = control_stats.clone();
    let part_info_in = part_info.clone();
    let emu_in = emu.clone();
    let emu_pid_in = emu_pid.clone();
    let console_in = console.clone();
    let log_sink_in = log_sink.clone();
    let mut restart_pending: Option<(String, String)> = None;
    // Set when an input event egui may need to evaluate arrives
    // (mouse, key, focus … — anything egui-winit reports as
    // repaint-worthy). The RedrawRequested guard treats it as
    // chrome-dirty: without it a click while the child is paused
    // (no frames, no console lines) is dropped by the guard and
    // never evaluated — Phase 4 bug 2, chrome dead while paused.
    // Cleared when a pass runs; input arriving mid-pass sets it
    // again for the next redraw.
    let mut input_dirty = false;
    // Earliest deadline from egui's repaint callback (cursor
    // blink, animations). AboutToWait wakes for it instead of
    // redrawing immediately — see the fallback wake path below.
    let mut repaint_deadline: Option<Instant> = None;
    // Pointer state for touch: last known cursor position (physical
    // pixels) and whether the left button / a finger is down.
    // `cursor_known` is false until the first CursorMoved/Touch:
    // before that, `cursor` is just the window centre and a press
    // must not silently resolve there (audit M12). `cursor_seq`
    // counts CursorMoved events so a deferred press can tell
    // whether motion arrived after it.
    let mut cursor: (f64, f64) = (640.0, 400.0);
    let mut cursor_known = false;
    let mut cursor_seq: u64 = 0;
    let mut pressed = false;
    // Deferred mouse press: a press egui did not consume at press
    // time (no prior hover — a synthetic click jumping straight
    // onto a chrome button, or a real first click) is held here
    // until the next egui pass, which recomputes hover from the
    // press position; `pointer_over_egui()` then decides: over
    // chrome -> swallow, over guest -> send TouchDown. Sending it
    // at press time was the 0/6 chrome-click bug: egui's
    // `consumed` for a press is based on the *previous* frame's
    // hover, so a button click with no prior hover went to the
    // guest as touch before egui ever saw it.
    let mut pending_press: Option<PendingPress> = None;
    let mut pending_release = false;
    // Last chrome (egui) pass time, for the ~60/s chrome-only
    // pass throttle (spin fix, see RedrawRequested below).
    let mut last_chrome_pass = Instant::now();

    // Key names come from the live bindings, so the help line
    // can never disagree with the actual keys (the old hardcoded
    // "(H)" lied as soon as hide_chrome was rebound to KeyK).
    {
        let keys = &chrome.settings.keys;
        println!(
            "gui: window open, presenting on new frames only ({} = guest reset, {} = screenshot, {} = quit, {} = hide chrome, {} = pause, {} = full reset, {} = fit window; chrome buttons do the same)",
            keys.short_name(BindingAction::GuestReset),
            keys.short_name(BindingAction::Screenshot),
            keys.short_name(BindingAction::Quit),
            keys.short_name(BindingAction::HideChrome),
            keys.short_name(BindingAction::Pause),
            keys.short_name(BindingAction::FullReset),
            keys.short_name(BindingAction::FitWindow),
        );
    }
    let r = event_loop.run(move |event, elwt| {
        // Feed winit events to egui first, and route a keypress
        // to an in-progress rebind before anything else sees it.
        // `egui_consumed` gates the guest handling below: an event
        // egui consumed (a click on a panel, typing in a text
        // field) must not also reach the guest as touch input.
        let mut egui_consumed = false;
        let mut egui_repaint = false;
        let mut captured_key = false;
        if let Event::WindowEvent {
            event:
                WindowEvent::KeyboardInput {
                    event:
                        KeyEvent {
                            physical_key: PhysicalKey::Code(code),
                            state: ElementState::Pressed,
                            repeat: false,
                            ..
                        },
                    ..
                },
            ..
        } = &event
        {
            if chrome.capturing.is_some() {
                if *code == KeyCode::Escape {
                    chrome.cancel_capture();
                } else {
                    chrome.capture_key(*code);
                }
                captured_key = true;
            }
        }
        if !captured_key {
            if let Event::WindowEvent { event: we, .. } = &event {
                if chrome.visible {
                    let resp = chrome.on_window_event(&window, we);
                    egui_consumed = resp.consumed;
                    egui_repaint = resp.repaint;
                }
            }
        }
        // egui-winit reports repaint=true for RedrawRequested
        // itself: re-arming here makes every redraw schedule the
        // next one, so the loop never waits — the Phase 4 runs
        // showed ~83k RedrawRequested/s burning ~1 core. Only
        // re-arm for real input events, and remember that egui has
        // input to evaluate (see `input_dirty`): the guard below
        // must run a pass for it even with no new guest frame.
        //
        // The Phase 4 fix only set `input_dirty` when egui asked
        // for a repaint, but a pass can be needed even then: a
        // button click while paused flips state via the pass
        // itself, and AboutToWait only wakes on `input_dirty`.
        // So any input event (mouse, key, focus, cursor move)
        // marks it — RedrawRequested itself is excluded, so a
        // pass never re-arms itself.
        let is_redraw = matches!(
            event,
            Event::WindowEvent {
                event: WindowEvent::RedrawRequested,
                ..
            }
        );
        if !is_redraw {
            if egui_repaint {
                input_dirty = true;
                window.request_redraw();
            } else if matches!(
                event,
                Event::WindowEvent {
                    event: WindowEvent::MouseInput { .. }
                        | WindowEvent::CursorMoved { .. }
                        | WindowEvent::KeyboardInput { .. }
                        | WindowEvent::ModifiersChanged { .. }
                        | WindowEvent::Focused { .. }
                        | WindowEvent::MouseWheel { .. }
                        | WindowEvent::Touch { .. },
                    ..
                }
            ) {
                input_dirty = true;
            }
        }

        match event {
            Event::UserEvent(()) => {
                user_events_in.fetch_add(1, Ordering::Relaxed);
                window.request_redraw();
            }
            Event::WindowEvent {
                event: WindowEvent::RedrawRequested,
                ..
            } => {
                redraws_in.fetch_add(1, Ordering::Relaxed);
                let (f, gen) = shared_clone.get();
                let guest_dirty = gen != last_presented_gen;
                // Chrome-only redraws: new console lines, egui
                // asked for another repaint (hover, cursor blink),
                // or input arrived that egui has not evaluated yet
                // (`input_dirty` — a click while paused, with no
                // guest frame to drive a pass, still needs one).
                // `dirty()` peeks without consuming: the chrome
                // itself consumes the flag when it refreshes its
                // cached console lines (see chrome.rs).
                let chrome_dirty =
                    chrome.visible && (console_in.dirty() || chrome.needs_repaint() || input_dirty);
                // A deferred press must resolve even when nothing
                // else is dirty (chrome hidden + unknown cursor
                // position, audit M12).
                if !guest_dirty && !chrome_dirty && pending_press.is_none() {
                    return;
                }
                // Chrome-only pass throttle (spin fix): with no new
                // guest frame, a pass is only for the chrome itself
                // (console, hover, blink). egui can ask for a
                // repaint every pass, so an unthrottled loop here
                // spins at 10k+/s burning a core — the Phase 4
                // runs showed 11.7k–116k redraws/s. Cap chrome-only
                // passes at ~60/s; guest-frame passes and passes
                // with unevaluated input are exempt (input latency
                // matters more than the throttle).
                if chrome.visible
                    && !guest_dirty
                    && !input_dirty
                    && last_chrome_pass.elapsed() < Duration::from_millis(16)
                {
                    return;
                }
                // The pass below evaluates any pending input.
                input_dirty = false;
                if guest_dirty {
                    if f.width != pixels_width || f.height != pixels_height {
                        // Audit M11: a failed resize used to be
                        // discarded and the copy below then
                        // panicked on the length mismatch. Only
                        // adopt the new geometry when the resize
                        // actually happened.
                        match pixels.resize_buffer(f.width, f.height) {
                            Ok(()) => {
                                let zoom = chrome.settings.window_scale.clamp(0.25, 4.0);
                                let _ = window.request_inner_size(LogicalSize::new(
                                    f.width as f64 * zoom as f64,
                                    f.height as f64 * zoom as f64,
                                ));
                                pixels_width = f.width;
                                pixels_height = f.height;
                            }
                            Err(e) => {
                                eprintln!(
                                    "gui: resize_buffer {}x{} failed: {e}; skipping frame copy",
                                    f.width, f.height
                                );
                            }
                        }
                    }
                    // Belt and braces for the same panic path:
                    // never copy into a buffer of a different
                    // size than the frame.
                    if pixels.frame_mut().len() == f.rgba.len() {
                        pixels.frame_mut().copy_from_slice(&f.rgba);
                    } else {
                        eprintln!(
                            "gui: frame buffer {} bytes != guest frame {} bytes; skipping copy",
                            pixels.frame_mut().len(),
                            f.rgba.len()
                        );
                    }
                }
                if chrome.visible {
                    last_chrome_pass = Instant::now();
                    chrome_passes_in.fetch_add(1, Ordering::Relaxed);
                    let el = start.elapsed().as_secs_f64();
                    let recv = gui_stats.frames.load(Ordering::Relaxed);
                    let hud = HudData {
                        fps: if el > 0.0 {
                            presents_in.load(Ordering::Relaxed) as f64 / el
                        } else {
                            0.0
                        },
                        frames_received: recv,
                        frames_presented: presents_in.load(Ordering::Relaxed),
                        geometry: (f.width, f.height),
                        format: match gui_stats.format.load(Ordering::Relaxed) {
                            1 => "RGB565".to_string(),
                            2 => "BGR888".to_string(),
                            _ => "?".to_string(),
                        },
                        core_speed_pct: core_speed_in.load(Ordering::Relaxed) as f64 / 100.0,
                        gui_cpu_pct: gui_cpu_in.load(Ordering::Relaxed) as f64 / 100.0,
                        parts: part_info_in.snapshot(),
                    };
                    let Some(cf) = chrome.frame(&window, &pixels, &hud, &console_in) else {
                        return;
                    };
                    // Resolve a deferred mouse press now that the
                    // pass has recomputed hover from the press
                    // position. Over chrome: egui evaluated the
                    // click, swallow it — it must never reach the
                    // guest as touch (the 0/6 chrome-click bug).
                    // Over the guest: send the TouchDown now, at
                    // the position it happened.
                    if let Some(press) = pending_press.take() {
                        let (px, py) = resolve_press_position(
                            &press,
                            cursor,
                            cursor_seq,
                            chrome.pointer_latest_pos(window.scale_factor()),
                        );
                        if chrome.pointer_over_egui() {
                            pending_release = false;
                        } else {
                            let (gx, gy) = map_to_guest(
                                &shared_clone,
                                &window,
                                px,
                                py,
                                chrome.settings.scaling,
                            );
                            cursor = (px, py);
                            pressed = true;
                            if let Some(tx) = input_tx_in.as_ref() {
                                send_input(tx, &control_stats_in, GuiInput::TouchDown(gx, gy));
                            }
                            if pending_release {
                                pending_release = false;
                                pressed = false;
                                if let Some(tx) = input_tx_in.as_ref() {
                                    send_input(tx, &control_stats_in, GuiInput::TouchUp);
                                }
                            }
                        }
                    }
                    // The scaling choice changed in the settings
                    // panel: apply it now (mode + surface resize,
                    // which recomputes the scaling matrix).
                    if chrome.take_scaling_dirty() {
                        pixels.set_scaling_mode(chrome.settings.scaling.pixels_mode());
                        let s = window.inner_size();
                        let _ = pixels.resize_surface(s.width, s.height);
                    }
                    // Act on the chrome's buttons after the pass.
                    if cf.actions.hide {
                        chrome.visible = false;
                    }
                    if cf.actions.fit_window {
                        let zoom = chrome.settings.window_scale.clamp(0.25, 4.0);
                        let _ = window.request_inner_size(LogicalSize::new(
                            f.width as f64 * zoom as f64,
                            f.height as f64 * zoom as f64,
                        ));
                    }
                    if cf.actions.screenshot {
                        let path = if screenshot_path_clone.is_empty() {
                            "esp-emu-gui-screenshot.png".to_string()
                        } else {
                            screenshot_path_clone.clone()
                        };
                        screenshot(&shared_clone, &path, "live");
                    }
                    if cf.actions.guest_reset {
                        if let Some(tx) = input_tx_in.as_ref() {
                            send_input(tx, &control_stats_in, GuiInput::Reset);
                        }
                    }
                    if cf.actions.pause_toggle {
                        chrome.paused = !chrome.paused;
                        chrome.status = set_paused(chrome.paused, &emu_pid_in);
                    }
                    if cf.actions.save_settings {
                        match chrome.settings.save() {
                            Ok(path) => {
                                chrome.settings_dirty = false;
                                chrome.status = format!("settings saved to {}", path.display());
                            }
                            Err(e) => {
                                chrome.status = format!("save failed: {e}");
                            }
                        }
                    }
                    if cf.actions.reset || cf.actions.apply_session {
                        restart_pending = Some((
                            chrome.settings.firmware.clone(),
                            chrome.settings.board.clone(),
                        ));
                    }
                    // Render: guest texture first, chrome panels over
                    // it, one present. A chrome-only redraw still
                    // presents the current guest frame — that is not
                    // a new guest present and is not counted.
                    let render_result = pixels.render_with(|encoder, view, context| {
                        context.scaling_renderer.render(encoder, view);
                        let pass = encoder.begin_render_pass(&pixels::wgpu::RenderPassDescriptor {
                            label: Some("egui"),
                            color_attachments: &[Some(pixels::wgpu::RenderPassColorAttachment {
                                view,
                                depth_slice: None,
                                resolve_target: None,
                                ops: pixels::wgpu::Operations {
                                    load: pixels::wgpu::LoadOp::Load,
                                    store: pixels::wgpu::StoreOp::Store,
                                },
                            })],
                            depth_stencil_attachment: None,
                            ..Default::default()
                        });
                        chrome.render(
                            &mut pass.forget_lifetime(),
                            &cf.paint_jobs,
                            &cf.screen_descriptor,
                        );
                        Ok(())
                    });
                    match render_result {
                        Ok(()) => {
                            // Only content frames count toward the
                            // recalibrated exit (presents == received);
                            // blank startup/geometry frames are
                            // rendered but not counted.
                            if guest_dirty {
                                if f.content {
                                    presents_in.fetch_add(1, Ordering::Relaxed);
                                } else {
                                    // Blank frame (startup, or a
                                    // geometry change): expected,
                                    // rare, and NOT in `received`.
                                    blanks_in.fetch_add(1, Ordering::Relaxed);
                                    eprintln!("gui: blank frame presented (gen {gen})");
                                }
                                // Generations skipped between
                                // presents: winit coalesces several
                                // `request_redraw`s into one
                                // RedrawRequested, so a burst of
                                // frames presents only the latest.
                                // A blank generation in between is
                                // not a lost content frame — see
                                // `coalesced_delta`.
                                if last_presented_gen != u64::MAX {
                                    let delta = gen.saturating_sub(last_presented_gen);
                                    let lost = coalesced_delta(
                                        delta,
                                        last_presented_gen,
                                        gen,
                                        shared_clone.blank_gen(),
                                    );
                                    if lost > 0 {
                                        coalesced_in.fetch_add(lost, Ordering::Relaxed);
                                    }
                                }
                                last_presented_gen = gen;
                            }
                        }
                        Err(e) => {
                            eprintln!("gui: render error: {e} (resizing surface)");
                            let s = window.inner_size();
                            let _ = pixels.resize_surface(s.width, s.height);
                        }
                    }
                } else {
                    // Chrome hidden: a deferred press can only be
                    // left over from hiding the chrome mid-click;
                    // with no chrome to hit, it is a guest press.
                    if let Some(press) = pending_press.take() {
                        let (px, py) = resolve_press_position(
                            &press,
                            cursor,
                            cursor_seq,
                            chrome.pointer_latest_pos(window.scale_factor()),
                        );
                        let (gx, gy) =
                            map_to_guest(&shared_clone, &window, px, py, chrome.settings.scaling);
                        cursor = (px, py);
                        pressed = true;
                        if let Some(tx) = input_tx_in.as_ref() {
                            send_input(tx, &control_stats_in, GuiInput::TouchDown(gx, gy));
                        }
                        if pending_release {
                            pending_release = false;
                            pressed = false;
                            if let Some(tx) = input_tx_in.as_ref() {
                                send_input(tx, &control_stats_in, GuiInput::TouchUp);
                            }
                        }
                    }
                    match pixels.render() {
                        Ok(()) => {
                            // Chrome hidden: the guard above already
                            // ensured a new guest generation.
                            if f.content {
                                presents_in.fetch_add(1, Ordering::Relaxed);
                            } else {
                                blanks_in.fetch_add(1, Ordering::Relaxed);
                                eprintln!("gui: blank frame presented (gen {gen})");
                            }
                            if last_presented_gen != u64::MAX {
                                let delta = gen.saturating_sub(last_presented_gen);
                                if delta > 1 {
                                    let lost = coalesced_delta(
                                        delta,
                                        last_presented_gen,
                                        gen,
                                        shared_clone.blank_gen(),
                                    );
                                    if lost > 0 {
                                        coalesced_in.fetch_add(lost, Ordering::Relaxed);
                                    }
                                }
                            }
                            last_presented_gen = gen;
                        }
                        Err(e) => {
                            eprintln!("gui: render error: {e} (resizing surface)");
                            let s = window.inner_size();
                            let _ = pixels.resize_surface(s.width, s.height);
                        }
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                if let Err(e) = pixels.resize_surface(size.width, size.height) {
                    eprintln!("gui: resize surface error: {e}");
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CursorMoved { position, .. },
                ..
            } => {
                cursor = (position.x, position.y);
                cursor_known = true;
                cursor_seq = cursor_seq.wrapping_add(1);
                if pressed && !egui_consumed {
                    let (gx, gy) = map_to_guest(
                        &shared_clone,
                        &window,
                        position.x,
                        position.y,
                        chrome.settings.scaling,
                    );
                    if let Some(tx) = input_tx_in.as_ref() {
                        send_input(tx, &control_stats_in, GuiInput::TouchMove(gx, gy));
                    }
                }
            }
            Event::WindowEvent {
                event:
                    WindowEvent::MouseInput {
                        button: MouseButton::Left,
                        state,
                        ..
                    },
                ..
            } => match state {
                ElementState::Pressed => {
                    if egui_consumed {
                        // egui already knows this press is over a
                        // panel (prior hover): it will evaluate the
                        // click in the next pass. Never send it to
                        // the guest as well.
                        return;
                    }
                    if !chrome.visible && cursor_known {
                        // No chrome to hit: straight to the guest.
                        pressed = true;
                        let (gx, gy) = map_to_guest(
                            &shared_clone,
                            &window,
                            cursor.0,
                            cursor.1,
                            chrome.settings.scaling,
                        );
                        if let Some(tx) = input_tx_in.as_ref() {
                            send_input(tx, &control_stats_in, GuiInput::TouchDown(gx, gy));
                        }
                        return;
                    }
                    // Chrome hidden but the cursor position was
                    // never reported (audit M12): defer like the
                    // visible case so motion arriving before the
                    // next pass can still place the press, instead
                    // of firing at the window centre.
                    // Chrome visible, press not consumed yet: egui's
                    // `consumed` for a press is based on the
                    // *previous* frame's hover, so a click that
                    // jumps straight onto a button (no prior hover —
                    // every synthetic XTest click, and a real first
                    // click) reads as not-consumed here even though
                    // it IS over a button. Hold the press until the
                    // next pass recomputes hover from the press
                    // position; the pass resolves it (see
                    // RedrawRequested above). Sending it now was
                    // the 0/6 chrome-click bug on the Dell.
                    // Audit L8: a second press before the first
                    // resolves must not overwrite it (lost press,
                    // unmatched release). Ignore it; the pending
                    // press still resolves on the next pass.
                    if pending_press.is_none() {
                        pending_press = Some(PendingPress {
                            pos: cursor,
                            known: cursor_known,
                            cursor_seq,
                        });
                        pending_release = false;
                    }
                }
                ElementState::Released => {
                    // Always release, even if egui consumed the
                    // release (press on the guest, release over a
                    // panel) — otherwise the guest stays pressed.
                    if pending_press.is_some() {
                        // Press never reached the guest yet: a
                        // click-and-release faster than one pass.
                        // Remember it so the resolution sends a
                        // matched Down+Up pair (or swallows both
                        // if the press was over chrome).
                        pending_release = true;
                    } else if pressed {
                        pressed = false;
                        if let Some(tx) = input_tx_in.as_ref() {
                            send_input(tx, &control_stats_in, GuiInput::TouchUp);
                        }
                    }
                }
            },
            Event::WindowEvent {
                event:
                    WindowEvent::Touch(Touch {
                        phase, location, ..
                    }),
                ..
            } => {
                let (gx, gy) = map_to_guest(
                    &shared_clone,
                    &window,
                    location.x,
                    location.y,
                    chrome.settings.scaling,
                );
                match phase {
                    TouchPhase::Started => {
                        if egui_consumed {
                            return;
                        }
                        cursor = (location.x, location.y);
                        cursor_known = true;
                        if !chrome.visible {
                            pressed = true;
                            if let Some(tx) = input_tx_in.as_ref() {
                                send_input(tx, &control_stats_in, GuiInput::TouchDown(gx, gy));
                            }
                            return;
                        }
                        // Same deferral as a mouse press: a tap
                        // jumps straight onto a button with no
                        // prior hover, so `consumed` is stale at
                        // press time. Resolve after the next pass.
                        // Touch carries its own location, so the
                        // position is always known.
                        // Audit L8: as the mouse path — never
                        // overwrite an unresolved press.
                        if pending_press.is_none() {
                            pending_press = Some(PendingPress {
                                pos: cursor,
                                known: true,
                                cursor_seq,
                            });
                            pending_release = false;
                        }
                    }
                    TouchPhase::Moved => {
                        cursor = (location.x, location.y);
                        if pressed && !egui_consumed {
                            if let Some(tx) = input_tx_in.as_ref() {
                                send_input(tx, &control_stats_in, GuiInput::TouchMove(gx, gy));
                            }
                        }
                    }
                    TouchPhase::Ended | TouchPhase::Cancelled => {
                        if pending_press.is_some() {
                            pending_release = true;
                        } else if pressed {
                            pressed = false;
                            if let Some(tx) = input_tx_in.as_ref() {
                                send_input(tx, &control_stats_in, GuiInput::TouchUp);
                            }
                        }
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Focused(false),
                ..
            } => {
                // Stuck-pressed safety: a release outside the window
                // may never arrive — lift the finger so the guest is
                // not left pressed. A deferred press is dropped
                // too: with focus gone there is no pass coming to
                // resolve it, and a stale Down must never fire.
                if pending_press.take().is_some() {
                    pending_release = false;
                }
                if pressed {
                    pressed = false;
                    if let Some(tx) = input_tx_in.as_ref() {
                        send_input(tx, &control_stats_in, GuiInput::TouchUp);
                    }
                }
            }
            Event::WindowEvent {
                event:
                    WindowEvent::KeyboardInput {
                        event:
                            KeyEvent {
                                physical_key: PhysicalKey::Code(code),
                                state: ElementState::Pressed,
                                repeat,
                                ..
                            },
                        ..
                    },
                ..
            } => {
                // Held keys auto-repeat: without this guard one
                // long press fires the binding once per repeat —
                // the duplicate screenshot log lines in the Dell
                // Run H (one X press, two log lines) were a repeat
                // (or the exit screenshot, now labelled "exit").
                if repeat || captured_key {
                    return;
                }
                // Bindings yield only when a text field has
                // focus — typing "s" in the firmware field must
                // not take a screenshot. But `egui_consumed` alone
                // must NOT swallow a binding: with no text field
                // focused, a bound key (e.g. the hide-chrome key)
                // has to act even if egui reports it consumed.
                // That was the hide-key flakiness: with
                // hide_chrome=KeyJ, neither J nor K hid the
                // chrome, because the consumed check dropped the
                // press whenever egui had just handled it.
                if chrome.text_edit_focused() {
                    return;
                }
                // Key bindings come from Settings (defaults: Q quit,
                // S screenshot, H hide chrome, R guest reset,
                // P pause). Rebinding in the settings panel changes
                // these live — no restart needed.
                let keys = &chrome.settings.keys;
                if code == keys.get(BindingAction::Quit) {
                    elwt.exit();
                } else if code == keys.get(BindingAction::GuestReset) {
                    if let Some(tx) = input_tx_in.as_ref() {
                        send_input(tx, &control_stats_in, GuiInput::Reset);
                    } else {
                        eprintln!("gui: reset unavailable (no control-tcp input thread)");
                    }
                } else if code == keys.get(BindingAction::Screenshot) {
                    let path = if screenshot_path_clone.is_empty() {
                        "esp-emu-gui-screenshot.png".to_string()
                    } else {
                        screenshot_path_clone.clone()
                    };
                    screenshot(&shared_clone, &path, "live");
                } else if code == keys.get(BindingAction::HideChrome) {
                    chrome.visible = !chrome.visible;
                    window.request_redraw();
                } else if code == keys.get(BindingAction::Pause) {
                    chrome.paused = !chrome.paused;
                    chrome.status = set_paused(chrome.paused, &emu_pid_in);
                } else if code == keys.get(BindingAction::FullReset) {
                    restart_pending = Some((
                        chrome.settings.firmware.clone(),
                        chrome.settings.board.clone(),
                    ));
                } else if code == keys.get(BindingAction::FitWindow) {
                    let (f, _) = shared_clone.get();
                    let zoom = chrome.settings.window_scale.clamp(0.25, 4.0);
                    let _ = window.request_inner_size(LogicalSize::new(
                        f.width as f64 * zoom as f64,
                        f.height as f64 * zoom as f64,
                    ));
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => elwt.exit(),
            Event::AboutToWait => {
                // Fire due scripted taps/drags through the same input
                // path a real pointer event uses.
                while let Some((at, _)) = scripted.front() {
                    if start.elapsed() >= *at {
                        let (_, ev) = scripted.pop_front().unwrap();
                        if let Some(tx) = input_tx_in.as_ref() {
                            send_input(tx, &control_stats_in, ev);
                        }
                    } else {
                        break;
                    }
                }
                // A Reset / Apply & restart from the chrome runs
                // here, not in the render arm: killing + respawning
                // the child blocks briefly and must not stall a
                // present.
                if let Some((fw, bd)) = restart_pending.take() {
                    match restart_emu(
                        &emu_in,
                        &emu_pid_in,
                        &cfg,
                        &fw,
                        &bd,
                        &console_in,
                        &log_sink_in,
                    ) {
                        Ok(()) => {
                            restarts_in.fetch_add(1, Ordering::Relaxed);
                            chrome.status = format!("restarted with {fw}");
                            chrome.paused = false;
                        }
                        Err(e) => {
                            chrome.status = format!("restart failed: {e}");
                        }
                    }
                }
                if let Some(d) = run_deadline {
                    if Instant::now() >= d {
                        elwt.exit();
                        return;
                    }
                }
                // Part queries, ~2 s cadence, skipped while paused
                // (a stopped child cannot answer; the reply would
                // time out and spam the control thread's errors).
                if !chrome.paused && last_query.elapsed() >= Duration::from_secs(2) {
                    last_query = Instant::now();
                    if let Some(tx) = query_tx_in.as_ref() {
                        send_query(tx, ControlQuery::PartList, "part list");
                        for (name, _) in part_info_in.snapshot() {
                            send_query(tx, ControlQuery::PartState(name), "part state");
                        }
                        send_query(tx, ControlQuery::Clock, "clock");
                    }
                }
                // RGB render polls, ~500 ms cadence, skipped while
                // paused (a stopped child cannot answer; the reply
                // would time out and spam the control thread's
                // errors). Each poll is one `part display render`
                // round-trip; `ok` alone means nothing new.
                if is_rgb && !chrome.paused && last_rgb_poll.elapsed() >= Duration::from_millis(500)
                {
                    last_rgb_poll = Instant::now();
                    if let Some(tx) = query_tx_in.as_ref() {
                        send_query(
                            tx,
                            ControlQuery::DisplayRender {
                                part: rgb_part.clone(),
                            },
                            "display render",
                        );
                    }
                }
                // Core speed from `part clock` deltas vs wall time.
                // The wall baseline resets only when a *new* clock
                // reading is observed, so both deltas span the
                // same interval (audit H1: resetting it every pass
                // inflated the HUD number ~8-20x).
                let clock_ms = part_info_in.clock_ms.load(Ordering::Relaxed);
                if clock_ms > 0 && clock_ms != last_clock_ms {
                    let wall_dt = last_clock_wall.elapsed().as_secs_f64() * 1000.0;
                    if let Some(pct) = core_speed_pct(last_clock_ms, clock_ms, wall_dt) {
                        core_speed_in.store((pct * 100.0).round() as u64, Ordering::Relaxed);
                    }
                    last_clock_ms = clock_ms;
                    last_clock_wall = Instant::now();
                }
                // Fallback wake path: if a frame arrived but no
                // UserEvent-driven redraw happened (e.g. proxy
                // delivery lost), request one here. New console
                // lines ride the same path (peeked, not consumed:
                // the chrome pass consumes the flag when it
                // refreshes its cached lines).
                //
                // egui repaint requests (cursor blink, animations)
                // do NOT redraw immediately here: `needs_repaint`
                // stays true while a delayed repaint is pending, so
                // an immediate redraw would re-arm every pass and
                // spin while a text field has focus. Instead the
                // repaint callback (see chrome.rs) records the
                // deadline, and AboutToWait wakes for it — the
                // WaitUntil below is min(deadline, now + 250 ms).
                if let Some(d) = chrome.take_repaint_deadline() {
                    repaint_deadline = Some(match repaint_deadline {
                        Some(prev) => prev.min(d),
                        None => d,
                    });
                }
                let repaint_due = repaint_deadline.is_some_and(|d| d <= Instant::now());
                if repaint_due {
                    repaint_deadline = None;
                }
                if fb_shared.generation() != last_presented_gen
                    // A deferred press (incl. chrome-hidden with an
                    // unknown cursor position, audit M12) needs a
                    // pass to resolve even with no new frame.
                    || pending_press.is_some()
                    || (chrome.visible && console_in.dirty())
                    || (chrome.visible && repaint_due)
                    // Pending input must wake a pass (a click while
                    // paused, with no guest frame to drive one) —
                    // but not faster than the 16 ms chrome-only
                    // throttle, or the wake/redraw cycle spins.
                    || (chrome.visible
                        && input_dirty
                        && last_chrome_pass.elapsed() >= Duration::from_millis(16))
                {
                    window.request_redraw();
                }
                if last_title_update.elapsed() >= Duration::from_secs(1) {
                    let el = start.elapsed().as_secs_f64();
                    let recv = gui_stats.frames.load(Ordering::Relaxed);
                    let fps = if el > 0.0 {
                        presents_in.load(Ordering::Relaxed) as f64 / el
                    } else {
                        0.0
                    };
                    // GUI CPU sample (Linux) + window size tracking
                    // for the exit save.
                    if let Some(ticks) = proc_cpu_ticks() {
                        if let Some((last_ticks, last_wall)) = last_cpu_sample {
                            let dt = last_wall.elapsed().as_secs_f64();
                            if dt > 0.1 {
                                let cpu =
                                    (ticks.saturating_sub(last_ticks)) as f64 / clk_tck() / dt
                                        * 100.0;
                                gui_cpu_in.store((cpu * 100.0).round() as u64, Ordering::Relaxed);
                            }
                        }
                        last_cpu_sample = Some((ticks, Instant::now()));
                    }
                    // Save the LOGICAL size, not the physical one:
                    // `inner_size` is physical pixels, but the
                    // setting is reloaded as logical (see
                    // `settings::logical_size`) — saving physical
                    // grew the window every launch on HiDPI.
                    let ws = window.inner_size();
                    let (lw, lh) =
                        settings::logical_size(ws.width, ws.height, window.scale_factor());
                    window_size_in.store(((lw as u64) << 32) | lh as u64, Ordering::Relaxed);
                    window.set_title(&format!(
                        "esp-emu-gui — {fps:.2} fps — frame {recv} — {firmware}{}",
                        if chrome.paused { " — PAUSED" } else { "" }
                    ));
                    last_title_update = Instant::now();
                }
                // Idle wait: 250 ms, or sooner if egui asked for a
                // repaint by then (cursor blink / animation). With
                // no pending repaint the loop sleeps here instead of
                // spinning on RedrawRequested.
                let mut wait_until = match repaint_deadline {
                    Some(d) => d.min(Instant::now() + Duration::from_millis(250)),
                    None => Instant::now() + Duration::from_millis(250),
                };
                // A pending input pass throttled by the 16 ms
                // chrome-only cap must wake promptly when the cap
                // expires, not at the 250 ms cadence — otherwise a
                // click right after a chrome pass waits up to
                // 250 ms to be evaluated.
                if chrome.visible && input_dirty {
                    wait_until = wait_until.min(last_chrome_pass + Duration::from_millis(16));
                }
                elwt.set_control_flow(ControlFlow::WaitUntil(wait_until));
            }
            _ => {}
        }
    });
    if let Err(e) = r {
        eprintln!("gui: event loop error: {e}");
    }

    // Shutdown: stop the IO thread, kill the emulator, report.
    stop.store(true, Ordering::SeqCst);
    if let Some(h) = io_handle {
        let _ = h.join();
    }
    if let Some(h) = input_handle {
        let _ = h.join();
    }
    {
        let mut proc = emu.lock().unwrap_or_else(|e| e.into_inner());
        match proc.child.try_wait() {
            Ok(Some(status)) => println!("gui: emulator exited: {status}"),
            _ => {
                let _ = proc.child.kill();
                match proc.child.wait() {
                    Ok(status) => println!("gui: emulator killed: {status}"),
                    Err(e) => eprintln!("gui: emulator wait error: {e}"),
                }
            }
        }
    }
    if !screenshot_path.is_empty() {
        screenshot(&shared, &screenshot_path, "exit");
    }

    let el = start.elapsed().as_secs_f64();
    let recv = stats.frames.load(Ordering::Relaxed);
    let presents = presents.load(Ordering::Relaxed);
    let rows = stats.rows_events.load(Ordering::Relaxed);
    let bytes = stats.dsi_bytes.load(Ordering::Relaxed);
    println!("gui: SUMMARY t={el:.1}s");
    println!(
        "gui:   frames received: {recv} ({:.2} fps over {el:.1}s)",
        recv as f64 / el
    );
    println!("gui:   frames presented: {presents}");
    println!(
        "gui:   blank frames presented (content=false): {}",
        blanks.load(Ordering::Relaxed)
    );
    let coal = coalesced.load(Ordering::Relaxed);
    println!("gui:   coalesced generations skipped between presents: {coal}");
    println!(
        "gui:   presents == received: {}",
        if presents == recv {
            "yes"
        } else {
            "NO — GUI dropped or duplicated frames"
        }
    );
    // The accounting check: every content frame received is either
    // presented or skipped as coalesced (winit merged two redraw
    // requests). Blank generations are excluded from `coalesced`
    // via `coalesced_delta`, so a mismatch here is a real
    // discrepancy, not the blank-frame artefact.
    println!(
        "gui:   presents + coalesced == received: {} ({} + {} = {} vs {})",
        if presents + coal == recv { "yes" } else { "NO" },
        presents,
        coal,
        presents + coal,
        recv
    );
    println!(
        "gui:   chrome passes: {} ({:.1}/s)",
        chrome_passes.load(Ordering::Relaxed),
        chrome_passes.load(Ordering::Relaxed) as f64 / el
    );
    // Audit L2: format/command events were counted but never
    // shown; they are the first thing to check when a stream
    // produces rows without formats (or vice versa).
    println!(
        "gui:   rows_events: {rows} format_events: {} command_events: {} dsi payload bytes: {bytes}",
        stats.format_events.load(Ordering::Relaxed),
        stats.command_events.load(Ordering::Relaxed)
    );
    println!(
        "gui:   user_events: {} redraws_requested: {}",
        user_events.load(Ordering::Relaxed),
        redraws.load(Ordering::Relaxed)
    );
    println!(
        "gui:   input sent: {} acked: {} errors: {} dropped: {}",
        control_stats.sent.load(Ordering::Relaxed),
        control_stats.acked.load(Ordering::Relaxed),
        control_stats.errors.load(Ordering::Relaxed),
        control_stats.dropped.load(Ordering::Relaxed)
    );
    println!(
        "gui:   queries answered: {} restarts: {} console lines: {}",
        control_stats.queries.load(Ordering::Relaxed),
        restarts.load(Ordering::Relaxed),
        console.len()
    );
    if let Some(t0) = start_cpu_ticks {
        if let Some(t1) = proc_cpu_ticks() {
            let cpu = (t1.saturating_sub(t0)) as f64 / clk_tck() / el * 100.0;
            println!("gui:   gui cpu: {cpu:.1}% of one core (avg over run)");
        }
    }
    if is_rgb {
        if let Some(p) = &rgb_poller {
            let p = p.lock().unwrap_or_else(|e| e.into_inner());
            println!(
                "gui:   RGB render polls: {} rows applied: {} frames: {} errors: {}",
                p.polls.load(Ordering::Relaxed),
                p.rows_applied.load(Ordering::Relaxed),
                p.frames.load(Ordering::Relaxed),
                p.errors.load(Ordering::Relaxed)
            );
            println!(
                "gui:   RGB mode: 0 DSI frames is expected (no LcdEvent emitter in the core yet)"
            );
        }
    }
    println!("gui:   config: {}", settings::config_path().display());
    // Window size + zoom are remembered on exit: the live size
    // from the run, the live zoom from the chrome's snapshot.
    // Only those fields are touched — everything else keeps its
    // explicit-save semantics.
    let packed = window_size_packed.load(Ordering::Relaxed);
    if packed != 0 {
        let w = (packed >> 32) as u32;
        let h = (packed & 0xffffffff) as u32;
        let scale = settings_snapshot.lock().ok().map(|snap| snap.window_scale);
        // Audit M5: exit_save_to refuses to overwrite an
        // unparsable config with defaults (the old load+save
        // here destroyed the saved settings in that case).
        match settings::exit_save_to(&settings::config_path(), w, h, scale) {
            Ok(s) => println!(
                "gui: window size {w}x{h} (zoom {}) saved to {}",
                s.window_scale,
                settings::config_path().display()
            ),
            Err(e) => eprintln!("gui: {e}"),
        }
    }
    if recv == 0 && !is_rgb {
        eprintln!("gui: no DSI frames arrived — check the emulator log {log_path}");
        std::process::exit(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesced_delta_counts_only_content_gens() {
        // No jump, no loss.
        assert_eq!(coalesced_delta(0, 10, 10, 0), 0);
        assert_eq!(coalesced_delta(1, 10, 11, 0), 0);
        // Jump of 3 with no blank in between: 2 content frames
        // skipped (gens 11, 12 presented as 13).
        assert_eq!(coalesced_delta(3, 10, 13, 0), 2);
        // Same jump, but gen 12 was the blank geometry frame:
        // only 1 content frame lost — the blank must not count.
        assert_eq!(coalesced_delta(3, 10, 13, 12), 1);
        // Blank at the presented gen itself, or at/below the last
        // presented gen, is not "in between": no deduction.
        assert_eq!(coalesced_delta(3, 10, 13, 13), 2);
        assert_eq!(coalesced_delta(3, 10, 13, 10), 2);
        assert_eq!(coalesced_delta(3, 10, 13, 9), 2);
        // Jump of 2 straddling exactly one blank: no content lost.
        assert_eq!(coalesced_delta(2, 10, 12, 11), 0);
    }

    #[test]
    fn core_speed_pct_measures_same_interval() {
        // Audit H1: 1000 ms of guest clock over 2000 ms of wall
        // time is 50% of real time — not the ~800% the old
        // per-pass baseline reset produced.
        assert_eq!(core_speed_pct(10_000, 11_000, 2_000.0), Some(50.0));
        assert_eq!(core_speed_pct(10_000, 12_000, 2_000.0), Some(100.0));
        // First reading, unchanged, backwards (reset), and
        // too-short wall intervals produce no sample.
        assert_eq!(core_speed_pct(0, 11_000, 2_000.0), None);
        assert_eq!(core_speed_pct(10_000, 10_000, 2_000.0), None);
        assert_eq!(core_speed_pct(10_000, 500, 2_000.0), None);
        assert_eq!(core_speed_pct(10_000, 11_000, 100.0), None);
    }

    #[test]
    fn press_position_resolution() {
        // Audit M12. Known position, no motion since: as recorded.
        let known = PendingPress {
            pos: (100.0, 50.0),
            known: true,
            cursor_seq: 3,
        };
        assert_eq!(
            resolve_press_position(&known, (100.0, 50.0), 3, Some((9.0, 9.0))),
            (100.0, 50.0)
        );
        // Motion arrived after the press (synthetic warp): the
        // newer cursor position wins over the stale recording.
        assert_eq!(
            resolve_press_position(&known, (300.0, 200.0), 4, None),
            (300.0, 200.0)
        );
        // Never-known position: egui's pointer beats the centre
        // placeholder; with neither, the placeholder is the
        // documented last resort.
        let unknown = PendingPress {
            pos: (640.0, 400.0),
            known: false,
            cursor_seq: 0,
        };
        assert_eq!(
            resolve_press_position(&unknown, (640.0, 400.0), 0, Some((12.0, 34.0))),
            (12.0, 34.0)
        );
        assert_eq!(
            resolve_press_position(&unknown, (640.0, 400.0), 0, None),
            (640.0, 400.0)
        );
        assert_eq!(
            resolve_press_position(&unknown, (300.0, 200.0), 1, None),
            (300.0, 200.0)
        );
    }
    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn parse_ok(v: &[&str]) -> Cli {
        match parse_args(&args(v)) {
            Ok(CliParse::Run(cli)) => *cli,
            Ok(CliParse::Help) => panic!("unexpected help for {v:?}"),
            Err(e) => panic!("unexpected parse error for {v:?}: {e}"),
        }
    }

    fn parse_err(v: &[&str]) -> String {
        match parse_args(&args(v)) {
            Err(e) => e,
            Ok(_) => panic!("expected parse error for {v:?}"),
        }
    }

    #[test]
    fn cli_defaults_and_full_parse() {
        let cli = parse_ok(&[]);
        assert_eq!(cli.esp_emu, "esp-emu");
        assert_eq!(cli.cosim_addr, "127.0.0.1:5597");
        assert_eq!(cli.secs, 0);
        assert!(cli.firmware.is_empty());

        let cli = parse_ok(&[
            "--firmware",
            "fw.bin",
            "--board",
            "",
            "--scaling",
            "linear",
            "--window-size",
            "1920x800",
            "--tap",
            "10,20@1.5",
            "--drag",
            "1,2,3,4@2",
            "--secs",
            "60",
            "--log",
            "run.log",
        ]);
        assert_eq!(cli.firmware, "fw.bin");
        assert_eq!(cli.board, "");
        assert_eq!(cli.scaling, Some(settings::Scaling::Linear));
        assert_eq!(cli.window_size, Some((1920, 800)));
        assert_eq!(cli.taps.len(), 1);
        assert_eq!(cli.drags.len(), 1);
        assert_eq!(cli.secs, 60);
        assert_eq!(cli.log, "run.log");
        assert!(matches!(parse_args(&args(&["--help"])), Ok(CliParse::Help)));
    }

    #[test]
    fn cli_rejects_unknown_missing_and_unparsable() {
        // Audit M9: every one of these used to be silently
        // ignored or defaulted.
        assert!(parse_err(&["--firmare", "fw.bin"]).contains("unknown argument"));
        assert!(parse_err(&["--sclae", "linear"]).contains("unknown argument"));
        assert!(parse_err(&["positional"]).contains("unknown argument"));
        assert!(parse_err(&["--firmware"]).contains("needs a value"));
        assert!(parse_err(&["--firmware", "--secs", "5"]).contains("needs a value"));
        assert!(parse_err(&["--secs"]).contains("needs a value"));
        assert!(parse_err(&["--secs", "abc"]).contains("bad --secs"));
        assert!(parse_err(&["--secs", "-5"]).contains("bad --secs"));
        assert!(parse_err(&["--secs", "1.5"]).contains("bad --secs"));
        assert!(parse_err(&["--window-size", "big"]).contains("bad --window-size"));
        assert!(parse_err(&["--scaling", "smooth"]).contains("bad --scaling"));
        assert!(parse_err(&["--tap", "soon"]).contains("bad --tap"));
        assert!(parse_err(&["--drag", "later"]).contains("bad --drag"));
    }

    // --- restart_emu (audit M10) ---------------------------------
    // Fake emulator scripts: one that stays up, one that exits
    // immediately, and a missing binary. Unix-only (shell
    // scripts + sleep), like the GUI's own pause signalling.

    #[cfg(unix)]
    struct RestartFixture {
        dir: std::path::PathBuf,
        firmware: String,
        log_path: String,
        emu: Arc<Mutex<EmuProc>>,
        emu_pid: Arc<AtomicU32>,
        console: Arc<ConsoleLog>,
        log_sink: Arc<Mutex<File>>,
        old_pid: u32,
    }

    #[cfg(unix)]
    fn restart_fixture(name: &str) -> RestartFixture {
        let dir =
            std::env::temp_dir().join(format!("esp-emu-gui-restart-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let firmware = dir.join("fw.bin");
        std::fs::write(&firmware, b"fake").unwrap();
        let log_path = dir.join("emu.log");
        std::fs::write(&log_path, "old run diagnostics\n").unwrap();
        let log_sink = Arc::new(Mutex::new(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&log_path)
                .unwrap(),
        ));
        // The "old session": a long sleep standing in for esp-emu.
        let old = Command::new("sleep").arg("60").spawn().unwrap();
        let old_pid = old.id();
        RestartFixture {
            firmware: firmware.to_string_lossy().into_owned(),
            log_path: log_path.to_string_lossy().into_owned(),
            emu: Arc::new(Mutex::new(EmuProc { child: old })),
            emu_pid: Arc::new(AtomicU32::new(old_pid)),
            console: Arc::new(ConsoleLog::new(100)),
            log_sink,
            old_pid,
            dir,
        }
    }

    #[cfg(unix)]
    fn write_script(dir: &std::path::Path, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    fn cfg_for(fx: &RestartFixture, esp_emu: String) -> EmuConfig {
        EmuConfig {
            esp_emu,
            chip: "esp32p4".to_string(),
            cosim_addr: "127.0.0.1:5597".to_string(),
            control_addr: "127.0.0.1:5556".to_string(),
            log_path: fx.log_path.clone(),
        }
    }

    #[cfg(unix)]
    fn old_child_running(fx: &RestartFixture) -> bool {
        fx.emu.lock().unwrap().child.try_wait().unwrap().is_none()
    }

    #[cfg(unix)]
    fn cleanup(fx: &RestartFixture) {
        let mut proc = fx.emu.lock().unwrap();
        let _ = proc.child.kill();
        let _ = proc.child.wait();
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[cfg(unix)]
    #[test]
    fn restart_spawn_failure_leaves_old_session_and_log() {
        // Audit M10: a missing binary must not kill the running
        // session or truncate its log.
        let fx = restart_fixture("spawn-fail");
        let cfg = cfg_for(
            &fx,
            fx.dir
                .join("no-such-esp-emu")
                .to_string_lossy()
                .into_owned(),
        );
        let err = restart_emu(
            &fx.emu,
            &fx.emu_pid,
            &cfg,
            &fx.firmware,
            "",
            &fx.console,
            &fx.log_sink,
        )
        .unwrap_err();
        assert!(err.contains("spawn failed"), "{err}");
        assert!(old_child_running(&fx), "old session must survive");
        assert_eq!(fx.emu_pid.load(Ordering::SeqCst), fx.old_pid);
        assert_eq!(
            std::fs::read_to_string(&fx.log_path).unwrap(),
            "old run diagnostics\n"
        );
        cleanup(&fx);
    }

    #[cfg(unix)]
    #[test]
    fn restart_success_swaps_child_and_truncates_log() {
        let fx = restart_fixture("success");
        let script = write_script(&fx.dir, "fake-esp-emu", "#!/bin/sh\nexec sleep 60\n");
        let cfg = cfg_for(&fx, script);
        restart_emu(
            &fx.emu,
            &fx.emu_pid,
            &cfg,
            &fx.firmware,
            "",
            &fx.console,
            &fx.log_sink,
        )
        .unwrap();
        assert_ne!(fx.emu_pid.load(Ordering::SeqCst), fx.old_pid);
        assert!(old_child_running(&fx), "replacement must be up");
        // Log truncated for the new run (old diagnostics gone).
        assert_eq!(std::fs::read_to_string(&fx.log_path).unwrap(), "");
        cleanup(&fx);
    }

    #[cfg(unix)]
    #[test]
    fn restart_immediate_exit_preserves_log() {
        // A replacement that dies at once (twice: probe + retry
        // with ports free) fails the restart, but the old log
        // is preserved for diagnosis.
        let fx = restart_fixture("immediate-exit");
        let script = write_script(&fx.dir, "dying-esp-emu", "#!/bin/sh\nexit 3\n");
        let cfg = cfg_for(&fx, script);
        let err = restart_emu(
            &fx.emu,
            &fx.emu_pid,
            &cfg,
            &fx.firmware,
            "",
            &fx.console,
            &fx.log_sink,
        )
        .unwrap_err();
        assert!(err.contains("exited immediately"), "{err}");
        assert!(err.contains("log preserved"), "{err}");
        let log = std::fs::read_to_string(&fx.log_path).unwrap();
        assert!(log.contains("old run diagnostics"), "log: {log:?}");
        cleanup(&fx);
    }
}
