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
//! `--log <path>` (emulator stdout/stderr plus the GUI's own
//! levelled log lines), `--verbose` / `--log-level
//! <error|warn|info|debug>` (default info; audit L5).
//!
//! Settings (Phase 4): firmware, board, scaling and key bindings
//! persist to `$XDG_CONFIG_HOME/esp-emu-gui/config.toml`
//! (`~/.config/esp-emu-gui/config.toml` fallback) when "Save
//! settings" is pressed in the chrome. CLI flags override saved
//! values when given. The window size and zoom are saved on exit

#[macro_use]
mod log;
mod app;
mod chrome;
mod cli;
mod control;
mod cosim;
mod emu;
mod frame;
mod input;
mod library;
mod rgb;
mod settings;
mod surface;

use crate::app::{clk_tck, proc_cpu_ticks, screenshot, send_query, App};
use crate::chrome::{discover_boards, discover_firmware, Chrome, ConsoleLog};
use crate::cli::{parse_args, usage, Cli, CliParse, USAGE};
use crate::control::{run_control, ControlQuery, ControlStats, GuiInput, PartInfo};
use crate::cosim::{run_cosim, CosimStats};
use crate::emu::{spawn_emu, EmuConfig, EmuProc};
use crate::frame::SharedFrame;
use crate::rgb::{chip_for_board, parse_board, BoardDisplay, DisplayKind, RgbPoller};
use crate::settings::BindingAction;
use std::collections::VecDeque;
use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use surface::{Pixels, SurfaceTexture};
use winit::dpi::LogicalSize;
use winit::event_loop::EventLoop;
use winit::window::Window;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cli = match parse_args(&args[1..]) {
        Ok(CliParse::Run(cli)) => *cli,
        Ok(CliParse::Help) => {
            println!("{USAGE}");
            return;
        }
        Err(e) => {
            log_error!("gui: {e}");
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
        log_level,
        screen_launcher,
        pause_at,
        profile: cli_profile,
        capture: cli_capture,
        zoom: cli_zoom,
        pixel_grid: cli_pixel_grid,
        touch_viz: cli_touch_viz,
        overlay: cli_overlay,
        hold_touch,
    } = cli;
    // Audit L5: levelled logging from here on; the file tee
    // attaches when the log file is created below (earlier
    // lines are buffered and flushed into it).
    log::init(log_level);

    // Settings: saved defaults first, CLI flags override when given.
    let (mut settings, settings_warning) = settings::load();
    if let Some(w) = settings_warning {
        log_warn!("gui: {w}");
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
    // B v2 slice 2 CLI overrides.
    if !cli_profile.is_empty() {
        let prof = settings::SessionProfile::builtins()
            .into_iter()
            .chain(settings.profiles.iter().cloned())
            .find(|p| p.name.eq_ignore_ascii_case(&cli_profile));
        match prof {
            Some(p) => {
                settings.apply_profile(&p);
                log_info!("gui: profile applied: {}", p.name);
            }
            None => {
                log_error!("gui: unknown --profile {cli_profile:?}");
                usage();
            }
        }
    }
    if let Some(c) = cli_capture {
        settings.capture_mode = c;
    }
    if let Some(z) = cli_zoom {
        settings.zoom_mode = z;
    }
    if cli_pixel_grid {
        settings.pixel_grid = true;
    }
    if let Some(v) = cli_touch_viz {
        settings.touch_viz = v;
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
    log_info!(
        "gui: board {board} -> {:?} {}x{} (chip {chip})",
        board_display.kind,
        board_display.width,
        board_display.height
    );
    if is_rgb {
        log_info!("gui: RGB mode: polling part display render (no DSI stream; frames=0 is the expected no-emitter result)");
    }
    // B v2 launcher: no firmware configured = open the
    // launcher and spawn on Launch. A configured-but-missing
    // firmware is still a hard error (typo must not silently
    // become a launcher).
    let launcher_first = firmware.is_empty();
    if !firmware.is_empty() && !std::path::Path::new(&firmware).exists() {
        log_error!("gui: --firmware {firmware} does not exist");
        usage();
    }
    // Fail loudly if the touch board is missing: without the GT911
    // part loaded, taps would be silently dropped by control-tcp.
    if !board.is_empty() && !std::path::Path::new(&board).exists() {
        log_error!("gui: --board {board} does not exist — touch needs the GT911 part; build it per examples/boards/dsi-touch/README.md (or pass --board \"\" to run without touch)");
        std::process::exit(1);
    }

    let start = Instant::now();
    let run_deadline = if secs > 0 {
        Some(start + Duration::from_secs(secs))
    } else {
        None
    };

    // control-tcp token (audit blocker 4): ESP_CONTROL_TOKEN
    // from the environment wins (manually started bridge);
    // otherwise generate one per GUI session for the bridge
    // child. The closed core has no auth, so no token there.
    let control_token = std::env::var("ESP_CONTROL_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .or_else(|| {
            if esp_emu.contains("bridge") {
                Some(crate::emu::generate_control_token())
            } else {
                None
            }
        });
    let cfg = EmuConfig {
        esp_emu,
        chip,
        cosim_addr: cosim_addr.clone(),
        control_addr: control_addr.clone(),
        control_token: control_token.clone(),
        log_path: log_path.clone(),
        jit: settings.jit,
        pacing: settings.pacing,
        speed_limit: settings.speed_limit,
    };
    let console = Arc::new(ConsoleLog::new(1000));
    let log_file = match File::create(&log_path) {
        Ok(f) => f,
        Err(e) => {
            log_error!("gui: cannot create log file {log_path}: {e}");
            std::process::exit(1);
        }
    };
    let log_sink = Arc::new(Mutex::new(log_file));
    log::init_file(log_sink.clone());
    log_info!("gui: emulator log: {log_path}");
    if board.is_empty() {
        log_info!("gui: touch disabled: no --board (no GT911 part loaded)");
    } else {
        log_info!(
            "gui: touch: part \"{touch_part}\" via control-tcp {control_addr} (board {board})"
        );
    }
    let child = if launcher_first {
        None
    } else {
        match spawn_emu(&cfg, &firmware, &board, &console, &log_sink) {
            Ok(c) => Some(c),
            Err(e) => {
                log_error!("gui: failed to spawn {}: {e}", cfg.esp_emu);
                std::process::exit(1);
            }
        }
    };
    let emu_pid = crate::emu::new_emu_pid(child.as_ref());
    let emu = Arc::new(Mutex::new(EmuProc { child }));
    let launched = Arc::new(AtomicBool::new(!launcher_first));

    let shared = Arc::new(SharedFrame::new(board_display.width, board_display.height));
    let stats = Arc::new(CosimStats::default());
    let stop = Arc::new(AtomicBool::new(false));

    // RGB mode: the poller owns the working buffer and applies
    // `part display render` replies to the shared frame. The
    // control thread gets a handle to it (see run_control).
    // Always created (B v2 board switching): polls only fire
    // in RGB mode, but launching CrowPanel from a DSI session
    // (or vice versa) must not need a GUI restart.
    let rgb_poller: Option<Arc<Mutex<RgbPoller>>> = Some(Arc::new(Mutex::new(RgbPoller::new(
        shared.clone(),
        board_display.width,
        board_display.height,
    ))));

    let event_loop = match EventLoop::new() {
        Ok(el) => el,
        Err(e) => {
            log_error!("gui: event loop: {e}");
            let _ = emu.lock().map(|mut p| {
                if let Some(c) = p.child.as_mut() {
                    let _ = c.kill();
                }
            });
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
    let io_handle = if false {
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
    // Audit L9: pause flag + session generation shared with
    // the control thread (held input) and the App (toggle /
    // restart).
    let paused_flag = Arc::new(AtomicBool::new(false));
    let session_gen = Arc::new(AtomicU64::new(0));
    let mut input_sender: Option<std::sync::mpsc::SyncSender<(GuiInput, Instant)>> = None;
    let mut query_sender: Option<std::sync::mpsc::SyncSender<ControlQuery>> = None;
    let input_handle = if false {
        None
    } else {
        let (input_tx, input_rx) = sync_channel::<(GuiInput, Instant)>(64);
        let (query_tx, query_rx) = sync_channel::<ControlQuery>(16);
        let ctl_stats = control_stats.clone();
        let ctl_stop = stop.clone();
        let ctl_addr = control_addr.clone();
        let ctl_part = touch_part.clone();
        let ctl_info = part_info.clone();
        let ctl_rgb = rgb_poller.clone();
        let ctl_token = control_token.clone();
        let ctl_paused = paused_flag.clone();
        let ctl_gen = session_gen.clone();
        let handle = std::thread::spawn(move || {
            run_control(
                &ctl_addr, &ctl_part, input_rx, query_rx, ctl_info, ctl_stop, ctl_paused, ctl_gen,
                ctl_stats, ctl_rgb, ctl_token,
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
    if let Some(h) = hold_touch {
        scripted.push_back((
            Duration::from_secs_f64(h.at_secs),
            GuiInput::TouchDown(h.x, h.y),
        ));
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
            log_error!("gui: window: {e}");
            stop.store(true, Ordering::SeqCst);
            let _ = emu.lock().map(|mut p| {
                if let Some(c) = p.child.as_mut() {
                    let _ = c.kill();
                }
            });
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
            log_error!("gui: guest surface: {e}");
            stop.store(true, Ordering::SeqCst);
            let _ = emu.lock().map(|mut p| {
                if let Some(c) = p.child.as_mut() {
                    let _ = c.kill();
                }
            });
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
    let pixels_width: u32 = board_display.width;
    let pixels_height: u32 = board_display.height;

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
    chrome.has_session = !launcher_first;
    if launcher_first || screen_launcher {
        chrome.screen = crate::chrome::Screen::Launcher;
    }
    match cli_overlay.as_str() {
        "palette" => chrome.palette_open = true,
        "shortcuts" => chrome.shortcuts_open = true,
        _ => {}
    }
    if !launcher_first {
        chrome
            .settings
            .record_launch(&firmware, &board, &cfg.chip.clone(), library::now_unix());
    }

    // NOTE: `presents` must be an Arc<AtomicU64>, not a plain u64:
    // the event-loop closure is `move`, and a plain u64 would be
    // copied into it — increments inside would never reach the
    // summary printed after `run` returns. (This exact trap shipped
    // in the first Phase 1 build, which reported 0 presents while
    // actually presenting.)
    // Summary counters, shared with the App (see app.rs): the
    // event loop increments them through its clones, and the
    // summary below reads them after `run` returns.
    let presents = Arc::new(AtomicU64::new(0));
    let blanks = Arc::new(AtomicU64::new(0));
    let coalesced = Arc::new(AtomicU64::new(0));
    let restarts = Arc::new(AtomicU64::new(0));
    let core_speed_x100 = Arc::new(AtomicU64::new(0));
    let gui_cpu_x100 = Arc::new(AtomicU64::new(0));
    let window_size_packed = Arc::new(AtomicU64::new(0));
    let user_events = Arc::new(AtomicU64::new(0));
    let redraws = Arc::new(AtomicU64::new(0));
    let chrome_passes = Arc::new(AtomicU64::new(0));
    let upload_bytes = Arc::new(AtomicU64::new(0));
    let upload_bands = Arc::new(AtomicU64::new(0));
    let start_cpu_ticks = proc_cpu_ticks();
    let rgb_part = board_display.part_name.clone();

    // Key names come from the live bindings, so the help line
    // can never disagree with the actual keys (the old hardcoded
    // "(H)" lied as soon as hide_chrome was rebound to KeyK).
    {
        let keys = &chrome.settings.keys;
        log_info!(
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

    let mut app = App {
        window,
        pixels,
        pixels_width,
        pixels_height,
        chrome,
        shared: shared.clone(),
        stats: stats.clone(),
        console: console.clone(),
        input_tx: input_sender,
        query_tx: query_sender,
        control_stats: control_stats.clone(),
        part_info: part_info.clone(),
        emu: emu.clone(),
        emu_pid: emu_pid.clone(),
        paused_flag: paused_flag.clone(),
        session_gen: session_gen.clone(),
        cfg,
        log_sink: log_sink.clone(),
        screenshot_path: screenshot_path.clone(),
        firmware: firmware.clone(),
        is_rgb,
        rgb_part,
        scripted,
        start,
        run_deadline,
        presents: presents.clone(),
        blanks: blanks.clone(),
        coalesced: coalesced.clone(),
        restarts: restarts.clone(),
        core_speed_x100: core_speed_x100.clone(),
        gui_cpu_x100: gui_cpu_x100.clone(),
        window_size_packed: window_size_packed.clone(),
        user_events: user_events.clone(),
        redraws: redraws.clone(),
        chrome_passes: chrome_passes.clone(),
        upload_bytes: upload_bytes.clone(),
        upload_bands: upload_bands.clone(),
        last_presented_gen: u64::MAX,
        last_title_update: Instant::now(),
        // Poll at once on the first AboutToWait.
        last_query: Instant::now() - Duration::from_secs(3),
        last_rgb_poll: Instant::now() - Duration::from_secs(1),
        last_clock_ms: 0,
        last_clock_wall: Instant::now(),
        last_cpu_sample: None,
        restart_pending: None,
        launch_pending: None,
        board: board.clone(),
        launched: launched.clone(),
        fps_instant: 0.0,
        last_fps_sample: (0, Instant::now()),
        input_dirty: false,
        repaint_deadline: None,
        cursor: (640.0, 400.0),
        cursor_known: false,
        cursor_seq: 0,
        pressed: false,
        pending_press: None,
        pending_release: false,
        last_chrome_pass: Instant::now(),
        pause_at: pause_at.map(Duration::from_secs_f64),
        modifiers: winit::event::Modifiers::default(),
        capture_active: false,
        finger: (640, 400),
        active_touches: std::collections::HashMap::new(),
        recent_tap: None,
    };
    let r = event_loop.run(move |event, elwt| app.handle_event(event, elwt));
    if let Err(e) = r {
        log_error!("gui: event loop error: {e}");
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
        if let Some(child) = proc.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => log_info!("gui: emulator exited: {status}"),
                _ => {
                    let _ = child.kill();
                    match child.wait() {
                        Ok(status) => log_info!("gui: emulator killed: {status}"),
                        Err(e) => log_error!("gui: emulator wait error: {e}"),
                    }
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
    log_info!("gui: SUMMARY t={el:.1}s");
    log_info!(
        "gui:   frames received: {recv} ({:.2} fps over {el:.1}s)",
        recv as f64 / el
    );
    log_info!("gui:   frames presented: {presents}");
    log_info!(
        "gui:   blank frames presented (content=false): {}",
        blanks.load(Ordering::Relaxed)
    );
    let coal = coalesced.load(Ordering::Relaxed);
    log_info!("gui:   coalesced generations skipped between presents: {coal}");
    log_info!(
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
    log_info!(
        "gui:   presents + coalesced == received: {} ({} + {} = {} vs {})",
        if presents + coal == recv { "yes" } else { "NO" },
        presents,
        coal,
        presents + coal,
        recv
    );
    log_info!(
        "gui:   chrome passes: {} ({:.1}/s)",
        chrome_passes.load(Ordering::Relaxed),
        chrome_passes.load(Ordering::Relaxed) as f64 / el
    );
    // Audit L2: format/command events were counted but never
    // shown; they are the first thing to check when a stream
    // produces rows without formats (or vice versa).
    log_info!(
        "gui:   rows_events: {rows} format_events: {} command_events: {} dsi payload bytes: {bytes}",
        stats.format_events.load(Ordering::Relaxed),
        stats.command_events.load(Ordering::Relaxed)
    );
    log_info!(
        "gui:   guest texture upload: {} bytes in {} bands ({:.1} KiB/present avg over {} presents)",
        upload_bytes.load(Ordering::Relaxed),
        upload_bands.load(Ordering::Relaxed),
        upload_bytes.load(Ordering::Relaxed) as f64 / 1024.0
            / presents.max(1) as f64,
        presents
    );
    log_info!(
        "gui:   user_events: {} redraws_requested: {}",
        user_events.load(Ordering::Relaxed),
        redraws.load(Ordering::Relaxed)
    );
    log_info!(
        "gui:   input sent: {} acked: {} errors: {} dropped: {} held: {}",
        control_stats.sent.load(Ordering::Relaxed),
        control_stats.acked.load(Ordering::Relaxed),
        control_stats.errors.load(Ordering::Relaxed),
        control_stats.dropped.load(Ordering::Relaxed),
        control_stats.held.load(Ordering::Relaxed)
    );
    log_info!(
        "gui:   input ack latency: avg {:.2} ms max {:.2} ms ({} samples)",
        control_stats.latency_avg_us.load(Ordering::Relaxed) as f64 / 1000.0,
        control_stats.latency_max_us.load(Ordering::Relaxed) as f64 / 1000.0,
        control_stats.latency_samples.load(Ordering::Relaxed)
    );
    log_info!(
        "gui:   queries answered: {} restarts: {} console lines: {}",
        control_stats.queries.load(Ordering::Relaxed),
        restarts.load(Ordering::Relaxed),
        console.len()
    );
    if let Some(t0) = start_cpu_ticks {
        if let Some(t1) = proc_cpu_ticks() {
            let cpu = (t1.saturating_sub(t0)) as f64 / clk_tck() / el * 100.0;
            log_info!("gui:   gui cpu: {cpu:.1}% of one core (avg over run)");
        }
    }
    if is_rgb {
        if let Some(p) = &rgb_poller {
            let p = p.lock().unwrap_or_else(|e| e.into_inner());
            log_info!(
                "gui:   RGB render polls: {} rows applied: {} frames: {} errors: {}",
                p.polls.load(Ordering::Relaxed),
                p.rows_applied.load(Ordering::Relaxed),
                p.frames.load(Ordering::Relaxed),
                p.errors.load(Ordering::Relaxed)
            );
            log_info!(
                "gui:   RGB mode: 0 DSI frames is expected (no LcdEvent emitter in the core yet)"
            );
        }
    }
    log_info!("gui:   config: {}", settings::config_path().display());
    // Window size + zoom are remembered on exit: the live size
    // from the run, the live zoom from the chrome's snapshot.
    // Only those fields are touched — everything else keeps its
    // explicit-save semantics.
    let packed = window_size_packed.load(Ordering::Relaxed);
    if packed != 0 {
        let w = (packed >> 32) as u32;
        let h = (packed & 0xffffffff) as u32;
        let snap = settings_snapshot
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        // Audit M5 + B v2 session restore: merge session
        // fields from the snapshot, explicit-save fields from
        // disk; refuse to overwrite an unparsable config.
        match settings::exit_save_session_to(&settings::config_path(), w, h, &snap) {
            Ok(s) => log_info!(
                "gui: window size {w}x{h} (zoom {}) saved to {}",
                s.window_scale,
                settings::config_path().display()
            ),
            Err(e) => log_warn!("gui: {e}"),
        }
    }
    if recv == 0 && !is_rgb && launched.load(Ordering::SeqCst) {
        log_error!("gui: no DSI frames arrived — check the emulator log {log_path}");
        std::process::exit(2);
    }
}
