//! esp-emu-gui — native Rust GUI for esp-emu (Phase 4).
//!
//! A `winit` + `pixels` window showing the emulated MIPI-DSI display.
//! The GUI spawns the prebuilt `esp-emu` binary as a child process and
//! talks to it over `--cosim-tcp` (DSI frames, push) — the same
//! interface the Phase 0 spike proved — and `--control-tcp` (touch
//! input to the GT911 part, reset, part queries). It does not touch
//! the emulator core. The GUI *is* the panel: it claims DSI virtual
//! channel 0, so do not run it against an emulator started with a
//! `--cosim-board` that also claims vc 0. The board it *does* pass
//! loads only the GT911 touch part (`examples/boards/dsi-touch/`),
//! which claims I2C only and cannot fight the GUI's DSI claim.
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
//! as the browser demo and `tools/dsi-live.py` send them. A separate
//! input thread owns the control-tcp connection; the GUI thread hands
//! it events over a bounded channel. `--tap` / `--drag` fire the same
//! events on a schedule, for scripted verification.
//!
//! Keys (defaults — rebindable in Settings, saved to the config
//! file): `R` guest reset, `S` screenshot, `Q` quit, `H` hide/show
//! chrome, `P` pause/resume. The Reset *button* does a full
//! child-process restart (kill + respawn); `R` only resets the guest.
//! CLI: `--firmware <bin>`, `--esp-emu <path>`,
//! `--chip <esp32p4|esp32s3>`, `--cosim-tcp <addr>`,
//! `--control-tcp <addr>`, `--board <json>`, `--touch-part <name>`,
//! `--scaling <nearest|linear>`, `--tap "X,Y@SECS"` (repeatable),
//! `--drag "X1,Y1,X2,Y2@SECS"` (repeatable), `--secs <n>`
//! (auto-quit after n seconds, for scripted runs),
//! `--screenshot <path>` (PNG written at exit),
//! `--log <path>` (emulator stdout/stderr).
//!
//! Settings (Phase 4): firmware, board, scaling and key bindings
//! persist to `$XDG_CONFIG_HOME/esp-emu-gui/config.toml`
//! (`~/.config/esp-emu-gui/config.toml` fallback) when "Save
//! settings" is pressed in the chrome. CLI flags override saved
//! values when given.

mod chrome;
mod control;
mod cosim;
mod frame;
mod input;
mod settings;

use crate::chrome::{discover_boards, Chrome, ConsoleLog, HudData};
use crate::control::{run_control, send_input, ControlQuery, ControlStats, GuiInput, PartInfo};
use crate::cosim::{run_cosim, CosimStats};
use crate::frame::SharedFrame;
use crate::input::{parse_drag, parse_tap, window_to_guest};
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

fn screenshot(shared: &SharedFrame, path: &str) {
    let (f, _) = shared.get();
    match write_png(&f, path) {
        Ok(()) => println!("gui: screenshot {path} ({}x{})", f.width, f.height),
        Err(e) => eprintln!("gui: screenshot failed: {e}"),
    }
}

/// Map a window position (physical pixels) to guest panel
/// coordinates, using the latest frame's geometry. The `pixels`
/// surface stretches the guest framebuffer to fill the window.
fn map_to_guest(shared: &SharedFrame, window: &Window, px: f64, py: f64) -> (u16, u16) {
    let (f, _) = shared.get();
    let s = window.inner_size();
    window_to_guest(px, py, s.width as f64, s.height as f64, f.width, f.height)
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
    pid: u32,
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

/// Full child-process restart (the Reset button / Apply & restart):
/// kill the old child, wait for it, truncate the log file for the
/// new run, respawn with the given firmware/board. The cosim and
/// control threads reconnect on their own (same ports); the old
/// tee readers exit on EOF. Validates the paths first so a typo
/// can never kill a running session. Also stores the new pid in
/// `emu_pid` — `set_paused` signals through that atomic, and
/// without this update Pause after a Reset SIGSTOPs the dead
/// original pid (Phase 4 bug 1).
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
    let _ = proc.child.kill();
    let _ = proc.child.wait();
    match File::create(&cfg.log_path) {
        Ok(f) => {
            *log_sink.lock().map_err(|e| format!("log lock: {e}"))? = f;
        }
        Err(e) => return Err(format!("cannot create log {}: {e}", cfg.log_path)),
    }
    console.push("--- reset: emulator restarted ---".to_string());
    let child = spawn_emu(cfg, firmware, board, console, log_sink)
        .map_err(|e| format!("spawn failed: {e}"))?;
    proc.pid = child.id();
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

fn usage() -> ! {
    eprintln!("usage: esp-emu-gui --firmware <bin> [--esp-emu <path>] [--chip esp32p4] [--cosim-tcp 127.0.0.1:5597] [--control-tcp 127.0.0.1:5556] [--board examples/boards/dsi-touch/board.json] [--touch-part touch] [--scaling nearest|linear] [--tap \"X,Y@SECS\"] [--drag \"X1,Y1,X2,Y2@SECS\"] [--secs N] [--screenshot <png>] [--log <file>]");
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut cli_firmware = String::new();
    let mut cli_board = String::new();
    let mut cli_scaling = String::new();
    let mut esp_emu = "esp-emu".to_string();
    let mut chip = "esp32p4".to_string();
    let mut cosim_addr = "127.0.0.1:5597".to_string();
    let mut control_addr = "127.0.0.1:5556".to_string();
    let mut touch_part = "touch".to_string();
    let mut taps: Vec<input::ScriptedTap> = Vec::new();
    let mut drags: Vec<input::ScriptedDrag> = Vec::new();
    let mut secs: u64 = 0;
    let mut screenshot_path = String::new();
    let mut log_path = "esp-emu-gui-emu.log".to_string();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--firmware" => {
                cli_firmware = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--esp-emu" => {
                esp_emu = args.get(i + 1).cloned().unwrap_or(esp_emu);
                i += 2;
            }
            "--chip" => {
                chip = args.get(i + 1).cloned().unwrap_or(chip);
                i += 2;
            }
            "--cosim-tcp" => {
                cosim_addr = args.get(i + 1).cloned().unwrap_or(cosim_addr);
                i += 2;
            }
            "--control-tcp" => {
                control_addr = args.get(i + 1).cloned().unwrap_or(control_addr);
                i += 2;
            }
            "--board" => {
                cli_board = args.get(i + 1).cloned().unwrap_or(cli_board);
                i += 2;
            }
            "--touch-part" => {
                touch_part = args.get(i + 1).cloned().unwrap_or(touch_part);
                i += 2;
            }
            "--scaling" => {
                cli_scaling = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--tap" => {
                let s = args.get(i + 1).cloned().unwrap_or_default();
                match parse_tap(&s) {
                    Some(t) => taps.push(t),
                    None => {
                        eprintln!("gui: bad --tap {s:?} (want \"X,Y@SECS\")");
                        std::process::exit(2);
                    }
                }
                i += 2;
            }
            "--drag" => {
                let s = args.get(i + 1).cloned().unwrap_or_default();
                match parse_drag(&s) {
                    Some(d) => drags.push(d),
                    None => {
                        eprintln!("gui: bad --drag {s:?} (want \"X1,Y1,X2,Y2@SECS\")");
                        std::process::exit(2);
                    }
                }
                i += 2;
            }
            "--secs" => {
                secs = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(0);
                i += 2;
            }
            "--screenshot" => {
                screenshot_path = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--log" => {
                log_path = args.get(i + 1).cloned().unwrap_or(log_path);
                i += 2;
            }
            _ => i += 1,
        }
    }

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
    if !cli_scaling.is_empty() {
        settings.scaling = match cli_scaling.as_str() {
            "nearest" => settings::Scaling::Nearest,
            "linear" => settings::Scaling::Linear,
            other => {
                eprintln!("gui: bad --scaling {other:?} (want nearest|linear)");
                std::process::exit(2);
            }
        };
    }
    let firmware = settings.firmware.clone();
    let board = settings.board.clone();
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
    let emu = Arc::new(Mutex::new(EmuProc {
        pid: child.id(),
        child,
    }));

    let shared = Arc::new(SharedFrame::new(1280, 800));
    let stats = Arc::new(CosimStats::default());
    let stop = Arc::new(AtomicBool::new(false));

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
    // Wrapped in a reconnect loop: a Phase 4 Reset kills and
    // respawns the emulator on the same ports, and the consumer
    // must re-register with the new process (the wrapper sleeps
    // 200 ms between attempts; run_cosim itself waits up to 5 s
    // for a still-starting emulator).
    let io_shared = shared.clone();
    let io_stats = stats.clone();
    let io_stop = stop.clone();
    let io_addr = cosim_addr.clone();
    let io_handle = std::thread::spawn(move || loop {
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
    });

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
        let handle = std::thread::spawn(move || {
            run_control(
                &ctl_addr, &ctl_part, input_rx, query_rx, ctl_info, ctl_stop, ctl_stats,
            );
        });
        input_sender = Some(input_tx);
        query_sender = Some(query_tx);
        Some(handle)
    };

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
            .with_inner_size(LogicalSize::new(1280.0, 800.0)),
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
        1280,
        800,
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
    let mut pixels_width: u32 = 1280;
    let mut pixels_height: u32 = 800;

    // The chrome: egui panels around the guest texture.
    let boards = {
        let mut b = discover_boards();
        if !board.is_empty() && !b.contains(&board) {
            b.push(board.clone());
            b.sort();
        }
        b
    };
    let mut chrome = Chrome::new(&window, &pixels, settings, boards);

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
    // (A blank geometry frame also bumps the generation, so a
    // gen jump that straddles one is not a lost content frame.)
    let blanks = Arc::new(AtomicU64::new(0));
    let blanks_in = blanks.clone();
    let coalesced = Arc::new(AtomicU64::new(0));
    let coalesced_in = coalesced.clone();
    let restarts = Arc::new(AtomicU64::new(0));
    let restarts_in = restarts.clone();
    let core_speed_x100 = Arc::new(AtomicU64::new(0));
    let core_speed_in = core_speed_x100.clone();
    let mut last_presented_gen: u64 = u64::MAX;
    let user_events = Arc::new(AtomicU64::new(0));
    let redraws = Arc::new(AtomicU64::new(0));
    let user_events_in = user_events.clone();
    let redraws_in = redraws.clone();
    let mut last_title_update = Instant::now();
    let mut last_query = Instant::now() - Duration::from_secs(3); // poll at once
    let mut last_clock_ms: u64 = 0;
    let mut last_clock_wall = Instant::now();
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
    let mut cursor: (f64, f64) = (640.0, 400.0);
    let mut pressed = false;

    println!("gui: window open, presenting on new frames only (R = guest reset, S = screenshot, Q = quit, H = hide chrome, P = pause; chrome buttons do the same)");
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
        let is_redraw = matches!(
            event,
            Event::WindowEvent {
                event: WindowEvent::RedrawRequested,
                ..
            }
        );
        if egui_repaint && !is_redraw {
            input_dirty = true;
            window.request_redraw();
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
                if !guest_dirty && !chrome_dirty {
                    return;
                }
                // The pass below evaluates any pending input.
                input_dirty = false;
                if guest_dirty {
                    if f.width != pixels_width || f.height != pixels_height {
                        let _ = pixels.resize_buffer(f.width, f.height);
                        let _ = window
                            .request_inner_size(LogicalSize::new(f.width as f64, f.height as f64));
                        pixels_width = f.width;
                        pixels_height = f.height;
                    }
                    pixels.frame_mut().copy_from_slice(&f.rgba);
                }
                if chrome.visible {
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
                        parts: part_info_in.snapshot(),
                    };
                    let Some(cf) = chrome.frame(&window, &pixels, &hud, &console_in) else {
                        return;
                    };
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
                    if cf.actions.screenshot {
                        let path = if screenshot_path_clone.is_empty() {
                            "esp-emu-gui-screenshot.png".to_string()
                        } else {
                            screenshot_path_clone.clone()
                        };
                        screenshot(&shared_clone, &path);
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
                                if last_presented_gen != u64::MAX {
                                    let delta = gen.saturating_sub(last_presented_gen);
                                    if delta > 1 {
                                        coalesced_in.fetch_add(delta - 1, Ordering::Relaxed);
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
                                    coalesced_in.fetch_add(delta - 1, Ordering::Relaxed);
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
                if pressed && !egui_consumed {
                    let (gx, gy) = map_to_guest(&shared_clone, &window, position.x, position.y);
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
                        return;
                    }
                    pressed = true;
                    let (gx, gy) = map_to_guest(&shared_clone, &window, cursor.0, cursor.1);
                    if let Some(tx) = input_tx_in.as_ref() {
                        send_input(tx, &control_stats_in, GuiInput::TouchDown(gx, gy));
                    }
                }
                ElementState::Released => {
                    // Always release, even if egui consumed the
                    // release (press on the guest, release over a
                    // panel) — otherwise the guest stays pressed.
                    if pressed {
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
                let (gx, gy) = map_to_guest(&shared_clone, &window, location.x, location.y);
                match phase {
                    TouchPhase::Started => {
                        if egui_consumed {
                            return;
                        }
                        pressed = true;
                        cursor = (location.x, location.y);
                        if let Some(tx) = input_tx_in.as_ref() {
                            send_input(tx, &control_stats_in, GuiInput::TouchDown(gx, gy));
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
                        if pressed {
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
                // not left pressed.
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
                                ..
                            },
                        ..
                    },
                ..
            } => {
                if captured_key || egui_consumed {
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
                    screenshot(&shared_clone, &path);
                } else if code == keys.get(BindingAction::HideChrome) {
                    chrome.visible = !chrome.visible;
                    window.request_redraw();
                } else if code == keys.get(BindingAction::Pause) {
                    chrome.paused = !chrome.paused;
                    chrome.status = set_paused(chrome.paused, &emu_pid_in);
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
                        let _ = tx.try_send(ControlQuery::PartList);
                        for (name, _) in part_info_in.snapshot() {
                            let _ = tx.try_send(ControlQuery::PartState(name));
                        }
                        let _ = tx.try_send(ControlQuery::Clock);
                    }
                }
                // Core speed from `part clock` deltas vs wall time.
                let clock_ms = part_info_in.clock_ms.load(Ordering::Relaxed);
                if clock_ms > 0 {
                    if last_clock_ms > 0 && clock_ms != last_clock_ms {
                        let emu_dt = clock_ms.saturating_sub(last_clock_ms) as f64;
                        let wall_dt = last_clock_wall.elapsed().as_secs_f64() * 1000.0;
                        if wall_dt > 100.0 {
                            let pct = emu_dt / wall_dt * 100.0;
                            core_speed_in.store((pct * 100.0).round() as u64, Ordering::Relaxed);
                        }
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
                    || (chrome.visible && console_in.dirty())
                    || (chrome.visible && repaint_due)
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
                let wait_until = match repaint_deadline {
                    Some(d) => d.min(Instant::now() + Duration::from_millis(250)),
                    None => Instant::now() + Duration::from_millis(250),
                };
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
    let _ = io_handle.join();
    if let Some(h) = input_handle {
        let _ = h.join();
    }
    {
        let mut proc = emu.lock().unwrap();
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
        screenshot(&shared, &screenshot_path);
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
    println!(
        "gui:   coalesced generations skipped between presents: {}",
        coalesced.load(Ordering::Relaxed)
    );
    println!(
        "gui:   presents == received: {}",
        if presents == recv {
            "yes"
        } else {
            "NO — GUI dropped or duplicated frames"
        }
    );
    println!("gui:   rows_events: {rows} dsi payload bytes: {bytes}");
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
    println!("gui:   config: {}", settings::config_path().display());
    if recv == 0 {
        eprintln!("gui: no DSI frames arrived — check the emulator log {log_path}");
        std::process::exit(2);
    }
}
