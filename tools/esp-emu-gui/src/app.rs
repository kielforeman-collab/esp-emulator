//! The GUI application state and event handling (audit M8).
//!
//! Everything the winit event loop touches lives in [`App`]:
//! `main.rs` does setup (settings, child spawn, IO threads,
//! window) and shutdown reporting, and the loop itself just
//! delegates each event to [`App::handle_event`]. The redraw
//! path is [`App::on_redraw`], with one shared
//! [`App::resolve_pending_press`] and one shared
//! [`App::present`] for the chrome-visible and chrome-hidden
//! arms — those two copies had already diverged once (see
//! `present`).

use crate::chrome::{Chrome, ConsoleLog, HudData, Screen, TouchPoint};
use crate::control::{send_input, ControlQuery, ControlStats, GuiInput, PartInfo};
use crate::cosim::CosimStats;
use crate::emu::{poll_core_died, restart_emu, set_paused, stop_emu, EmuConfig, EmuPid, EmuProc};
use crate::frame::{Frame, SharedFrame};
use crate::input::window_to_guest;
use crate::library;
use crate::settings::{self, BindingAction};
use crate::surface::Pixels;
use std::collections::VecDeque;
use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use winit::dpi::LogicalSize;
use winit::event::{
    DeviceEvent, ElementState, Event, KeyEvent, Modifiers, MouseButton, Touch, TouchPhase,
    WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::CursorGrabMode;
use winit::window::Window;

fn write_png(frame: &Frame, path: &str) -> std::io::Result<()> {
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
pub(crate) fn screenshot(shared: &SharedFrame, path: &str, context: &str) {
    let (f, _) = shared.get();
    match write_png(&f, path) {
        Ok(()) => log_info!(
            "gui: {context} screenshot {path} ({}x{})",
            f.width,
            f.height
        ),
        Err(e) => log_error!("gui: screenshot failed: {e}"),
    }
}

/// This process's user + system CPU time, in clock ticks
/// (Linux `/proc/self/stat` fields 14–15). Used for the GUI-CPU
/// HUD / summary: (ticks / CLK_TCK) / wall-seconds * 100 is the
/// percent of one core. None on other platforms.
#[cfg(target_os = "linux")]
pub(crate) fn proc_cpu_ticks() -> Option<u64> {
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
pub(crate) fn proc_cpu_ticks() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
pub(crate) fn clk_tck() -> f64 {
    let t = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if t > 0 {
        t as f64
    } else {
        100.0
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn clk_tck() -> f64 {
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
pub(crate) struct PendingPress {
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

/// Send one control query, logging a drop instead of swallowing
/// it (audit L9): a full query channel used to drop PartList /
/// Clock silently, so the HUD could go stale with no sign why.
pub(crate) fn send_query(
    tx: &std::sync::mpsc::SyncSender<ControlQuery>,
    query: ControlQuery,
    what: &str,
) {
    use std::sync::mpsc::TrySendError;
    match tx.try_send(query) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            log_warn!("gui: query channel full, dropping {what} query");
        }
        Err(TrySendError::Disconnected(_)) => {
            log_error!("gui: control thread gone, dropping {what} query");
        }
    }
}

/// Present accounting for one rendered frame: how much each
/// summary counter moves. Pure, so the accounting the summary
/// checks (`presents + coalesced == received`) is unit-testable
/// without a window.
#[derive(Debug, Default, PartialEq, Eq)]
struct PresentAccounting {
    presents: u64,
    blanks: u64,
    coalesced: u64,
}

/// Accounting for presenting generation `gen` after
/// `last_presented_gen` (`u64::MAX` before the first present).
/// Only content frames count as presents; blank
/// (startup/geometry) frames are rendered but not counted, and
/// a blank generation skipped between presents is not a lost
/// content frame (see `coalesced_delta`). Re-presenting the
/// generation already presented counts nothing: a redraw that
/// only resolves a deferred press must not inflate `presents`
/// past `received`.
fn present_accounting(
    last_presented_gen: u64,
    gen: u64,
    blank_gen: u64,
    content: bool,
) -> PresentAccounting {
    if gen == last_presented_gen {
        return PresentAccounting::default();
    }
    let mut acc = PresentAccounting::default();
    if content {
        acc.presents = 1;
    } else {
        acc.blanks = 1;
    }
    if last_presented_gen != u64::MAX {
        let delta = gen.saturating_sub(last_presented_gen);
        acc.coalesced = coalesced_delta(delta, last_presented_gen, gen, blank_gen);
    }
    acc
}

/// All state the event loop owns. `main.rs` constructs it after
/// setup; the `Arc` counters are shared with `main.rs`, which
/// prints the run summary from them after the loop returns —
/// a plain `u64` field would be invisible to that summary
/// (the trap the first Phase 1 build shipped: 0 presents
/// reported while actually presenting).
pub(crate) struct App {
    pub(crate) window: Arc<Window>,
    pub(crate) pixels: Pixels,
    pub(crate) pixels_width: u32,
    pub(crate) pixels_height: u32,
    pub(crate) chrome: Chrome,
    pub(crate) shared: Arc<SharedFrame>,
    pub(crate) stats: Arc<CosimStats>,
    pub(crate) console: Arc<ConsoleLog>,
    pub(crate) input_tx: Option<SyncSender<(GuiInput, Instant)>>,
    pub(crate) query_tx: Option<SyncSender<ControlQuery>>,
    pub(crate) control_stats: Arc<ControlStats>,
    pub(crate) part_info: Arc<PartInfo>,
    pub(crate) emu: Arc<Mutex<EmuProc>>,
    pub(crate) emu_pid: EmuPid,
    /// Shared with the control thread (audit L9): set while
    /// the child is SIGSTOP-paused, so input is held there
    /// instead of transacted against a stopped process.
    /// `chrome.paused` is the UI mirror; this flag is the
    /// cross-thread truth and is only changed through
    /// `toggle_pause` / the restart path, which keep the two
    /// in agreement (including on signal failure).
    pub(crate) paused_flag: Arc<AtomicBool>,
    /// Bumped on every full-restart attempt; the control
    /// thread discards held input from the old session when
    /// it changes (audit L9).
    pub(crate) session_gen: Arc<AtomicU64>,
    pub(crate) cfg: EmuConfig,
    pub(crate) log_sink: Arc<Mutex<File>>,
    pub(crate) screenshot_path: String,
    pub(crate) firmware: String,
    pub(crate) is_rgb: bool,
    pub(crate) rgb_part: String,
    pub(crate) scripted: VecDeque<(Duration, GuiInput)>,
    pub(crate) start: Instant,
    pub(crate) run_deadline: Option<Instant>,
    // Summary counters, shared with main.rs (see struct doc).
    pub(crate) presents: Arc<AtomicU64>,
    /// Blank (content=false) frames presented. Blank frames are
    /// published only on geometry change and are NOT counted in
    /// `received`, so a shortfall with blanks == 0 and
    /// coalesced == received - presents is winit coalescing two
    /// `request_redraw`s into one RedrawRequested, not loss.
    pub(crate) blanks: Arc<AtomicU64>,
    /// Generations skipped between presents (see
    /// `coalesced_delta` for the blank-generation exclusion).
    pub(crate) coalesced: Arc<AtomicU64>,
    pub(crate) restarts: Arc<AtomicU64>,
    /// Core speed, percent of real time x100 (HUD).
    pub(crate) core_speed_x100: Arc<AtomicU64>,
    /// GUI process CPU, percent of one core x100 (1 s samples).
    pub(crate) gui_cpu_x100: Arc<AtomicU64>,
    /// Window size, packed (w << 32 | h), for the exit save.
    pub(crate) window_size_packed: Arc<AtomicU64>,
    pub(crate) user_events: Arc<AtomicU64>,
    pub(crate) redraws: Arc<AtomicU64>,
    /// Chrome (egui) passes run, for the spin instrument: a
    /// chrome-only pass is throttled to ~60/s, so this should
    /// stay in the same order of magnitude as elapsed seconds,
    /// not 10k+/s.
    pub(crate) chrome_passes: Arc<AtomicU64>,
    pub(crate) upload_bytes: Arc<AtomicU64>,
    pub(crate) upload_bands: Arc<AtomicU64>,
    // Event-loop state.
    pub(crate) last_presented_gen: u64,
    pub(crate) last_title_update: Instant,
    pub(crate) last_query: Instant,
    pub(crate) last_rgb_poll: Instant,
    pub(crate) last_clock_ms: u64,
    pub(crate) last_clock_wall: Instant,
    pub(crate) last_cpu_sample: Option<(u64, Instant)>,
    pub(crate) restart_pending: Option<(String, String)>,
    /// Launcher launch pending (firmware, board, chip).
    pub(crate) launch_pending: Option<(String, String, String)>,
    pub(crate) board: String,
    pub(crate) launched: Arc<AtomicBool>,
    pub(crate) fps_instant: f64,
    pub(crate) last_fps_sample: (u64, Instant),
    pub(crate) pause_at: Option<Duration>,
    /// Set when an input event egui may need to evaluate arrives
    /// (mouse, key, focus … — anything egui-winit reports as
    /// repaint-worthy). The redraw guard treats it as
    /// chrome-dirty: without it a click while the child is
    /// paused (no frames, no console lines) is dropped by the
    /// guard and never evaluated — Phase 4 bug 2, chrome dead
    /// while paused. Cleared when a pass runs; input arriving
    /// mid-pass sets it again for the next redraw.
    pub(crate) input_dirty: bool,
    /// Earliest deadline from egui's repaint callback (cursor
    /// blink, animations). AboutToWait wakes for it instead of
    /// redrawing immediately.
    pub(crate) repaint_deadline: Option<Instant>,
    /// Last known cursor position (physical pixels).
    /// `cursor_known` is false until the first
    /// CursorMoved/Touch: before that, `cursor` is just the
    /// window centre and a press must not silently resolve
    /// there (audit M12). `cursor_seq` counts CursorMoved
    /// events so a deferred press can tell whether motion
    /// arrived after it.
    pub(crate) cursor: (f64, f64),
    pub(crate) cursor_known: bool,
    pub(crate) cursor_seq: u64,
    pub(crate) pressed: bool,
    /// Deferred mouse press: a press egui did not consume at
    /// press time (no prior hover — a synthetic click jumping
    /// straight onto a chrome button, or a real first click)
    /// is held here until the next egui pass, which recomputes
    /// hover from the press position; `pointer_over_egui()`
    /// then decides: over chrome -> swallow, over guest ->
    /// send TouchDown. Sending it at press time was the 0/6
    /// chrome-click bug: egui's `consumed` for a press is based
    /// on the *previous* frame's hover, so a button click with
    /// no prior hover went to the guest as touch before egui
    /// ever saw it.
    pub(crate) pending_press: Option<PendingPress>,
    pub(crate) pending_release: bool,
    /// Last chrome (egui) pass time, for the chrome-only
    /// pass throttle (spin fix, see `on_redraw`).
    pub(crate) last_chrome_pass: Instant,
    // --- B v2 slice 2 ---
    pub(crate) modifiers: Modifiers,
    /// Mouse/keyboard capture grabbed (Esc releases).
    pub(crate) capture_active: bool,
    /// Virtual finger for mouse/keyboard capture (guest px).
    pub(crate) finger: (u16, u16),
    /// Active touch points by source id (0 = mouse/scripted,
    /// winit touch ids otherwise) for visualization. Only the
    /// first drives the guest (GT911 model is single-point);
    /// extras are indicators, labelled as such.
    pub(crate) active_touches: std::collections::HashMap<u64, (u16, u16)>,
    /// Last tap flash (pos, when) for touch visualization.
    pub(crate) recent_tap: Option<(u16, u16, Instant)>,
}

/// Minimum interval between chrome-only (no new guest frame,
/// no unevaluated input) egui passes. Each such pass re-uploads
/// the whole guest texture (4 MiB at
/// 1280x800) and re-renders/presents the full surface, so at
/// the old 16 ms cap a static guest still cost ~59 full
/// uploads/s plus an egui pass each (HP muse profile
/// 2026-12-25: 59.2 chrome passes/s, GUI 10.6-14.2% of a core,
/// guest frames received 3 in 35 s). 50 ms keeps HUD/sparkline
/// and cursor-blink updates at 20/s; guest-frame passes and
/// input passes are exempt, so touch/hover latency is unchanged.
pub(crate) const CHROME_ONLY_PASS_INTERVAL: Duration = Duration::from_millis(50);

/// Periodic chrome refresh even with no guest frame, console
/// line or egui repaint request: HUD core-speed/fps and the
/// 4/s sparkline sampling (chrome.rs) must stay live on a
/// static guest screen. Without this the spin fix above left
/// the HUD frozen until input arrived (14 chrome passes in a
/// 35 s muse run). 4 passes/s is ~1/15 the old upload rate.
pub(crate) const CHROME_PERIODIC_INTERVAL: Duration = Duration::from_millis(250);

/// Whether a chrome-only pass may run now.
pub(crate) fn chrome_only_pass_due(since_last: Duration) -> bool {
    since_last >= CHROME_ONLY_PASS_INTERVAL
}

impl App {
    fn send_touch(&mut self, ev: GuiInput) {
        match ev {
            GuiInput::TouchDown(x, y) | GuiInput::TouchMove(x, y) => {
                self.active_touches.insert(0, (x, y));
                self.finger = (x, y);
            }
            GuiInput::TouchTap(x, y) => {
                self.recent_tap = Some((x, y, Instant::now()));
                self.finger = (x, y);
            }
            GuiInput::TouchUp => {
                if let Some((x, y)) = self.active_touches.remove(&0) {
                    self.recent_tap = Some((x, y, Instant::now()));
                }
            }
            GuiInput::Reset => {}
        }
        if let Some(tx) = self.input_tx.as_ref() {
            send_input(tx, &self.control_stats, ev);
        }
    }

    fn touch_points(&self) -> Vec<TouchPoint> {
        let mut pts: Vec<TouchPoint> = self
            .active_touches
            .iter()
            .map(|(id, (x, y))| TouchPoint {
                gx: *x,
                gy: *y,
                active: true,
                label: if *id == 0 {
                    "touch".into()
                } else {
                    format!("touch#{id}")
                },
            })
            .collect();
        if pts.is_empty() {
            if let Some((x, y, at)) = self.recent_tap {
                if at.elapsed() < Duration::from_secs(3) {
                    pts.push(TouchPoint {
                        gx: x,
                        gy: y,
                        active: false,
                        label: "tap".into(),
                    });
                }
            }
        }
        pts
    }

    fn apply_zoom(&self) {
        let (f, _) = self.shared.get();
        let zoom = self
            .chrome
            .settings
            .zoom_mode
            .factor(self.chrome.settings.window_scale);
        let _ = self.window.request_inner_size(LogicalSize::new(
            f.width as f64 * zoom as f64,
            f.height as f64 * zoom as f64,
        ));
    }

    fn set_capture(&mut self, grab: bool) {
        use crate::settings::CaptureMode;
        if grab && self.chrome.settings.capture_mode == CaptureMode::Touch {
            self.chrome.status = "touch capture is direct — nothing to grab".into();
            return;
        }
        if grab && self.chrome.settings.capture_mode == CaptureMode::Mouse {
            let locked = self.window.set_cursor_grab(CursorGrabMode::Locked);
            if locked.is_err() {
                let _ = self.window.set_cursor_grab(CursorGrabMode::Confined);
            }
            self.window.set_cursor_visible(false);
        }
        if !grab {
            let _ = self.window.set_cursor_grab(CursorGrabMode::None);
            self.window.set_cursor_visible(true);
            if self.pressed {
                self.pressed = false;
                self.send_touch(GuiInput::TouchUp);
            }
        }
        self.capture_active = grab;
        self.chrome.status = if grab {
            format!(
                "{} grabbed — Esc releases",
                self.chrome.settings.capture_mode.label()
            )
        } else {
            "capture released".into()
        };
        self.window.request_redraw();
    }

    /// Pause/resume toggle (button and key share this).
    /// Ordering matters for audit L9: pausing sets the shared
    /// flag *before* SIGSTOP so the control thread holds new
    /// input instead of racing a transact into the stop;
    /// resuming sends SIGCONT *before* clearing the flag so
    /// held input is only released against a running child.
    /// On signal failure both the UI state and the flag revert
    /// to the truth (still running / still stopped).
    fn toggle_pause(&mut self) {
        let target = !self.chrome.paused;
        if target {
            self.paused_flag.store(true, Ordering::SeqCst);
        }
        match set_paused(target, &self.emu_pid) {
            Ok(msg) => {
                self.chrome.paused = target;
                if !target {
                    self.paused_flag.store(false, Ordering::SeqCst);
                }
                self.chrome.status = msg;
            }
            Err(msg) => {
                self.chrome.paused = !target;
                self.paused_flag.store(!target, Ordering::SeqCst);
                self.chrome.status = msg;
            }
        }
    }

    pub(crate) fn handle_event(&mut self, event: Event<()>, elwt: &ActiveEventLoop) {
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
            if self.chrome.capturing.is_some() {
                if *code == KeyCode::Escape {
                    self.chrome.cancel_capture();
                } else {
                    self.chrome.capture_key(*code);
                }
                captured_key = true;
            }
        }
        if !captured_key {
            if let Event::WindowEvent { event: we, .. } = &event {
                if self.chrome.visible {
                    let resp = self.chrome.on_window_event(&self.window, we);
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
        // input to evaluate (see `self.input_dirty`): the guard below
        // must run a pass for it even with no new guest frame.
        //
        // The Phase 4 fix only set `self.input_dirty` when egui asked
        // for a repaint, but a pass can be needed even then: a
        // button click while paused flips state via the pass
        // itself, and AboutToWait only wakes on `self.input_dirty`.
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
                self.input_dirty = true;
                self.window.request_redraw();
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
                self.input_dirty = true;
            }
        }

        match event {
            Event::UserEvent(()) => {
                self.user_events.fetch_add(1, Ordering::Relaxed);
                self.window.request_redraw();
            }
            Event::WindowEvent {
                event: WindowEvent::RedrawRequested,
                ..
            } => self.on_redraw(),
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                if let Err(e) = self.pixels.resize_surface(size.width, size.height) {
                    log_warn!("gui: resize surface error: {e}");
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CursorMoved { position, .. },
                ..
            } => {
                self.cursor = (position.x, position.y);
                self.cursor_known = true;
                self.cursor_seq = self.cursor_seq.wrapping_add(1);
                if self.pressed && !egui_consumed {
                    let (gx, gy) = map_to_guest(
                        &self.shared,
                        &self.window,
                        position.x,
                        position.y,
                        self.chrome.settings.scaling,
                    );
                    self.send_touch(GuiInput::TouchMove(gx, gy));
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
                    if self.capture_active
                        && self.chrome.settings.capture_mode == crate::settings::CaptureMode::Mouse
                    {
                        if !self.pressed {
                            self.pressed = true;
                            self.send_touch(GuiInput::TouchDown(self.finger.0, self.finger.1));
                        }
                        return;
                    }
                    if egui_consumed {
                        // egui already knows this press is over a
                        // panel (prior hover): it will evaluate the
                        // click in the next pass. Never send it to
                        // the guest as well.
                        return;
                    }
                    if !self.chrome.visible && self.cursor_known {
                        // No chrome to hit: straight to the guest.
                        self.pressed = true;
                        let (gx, gy) = map_to_guest(
                            &self.shared,
                            &self.window,
                            self.cursor.0,
                            self.cursor.1,
                            self.chrome.settings.scaling,
                        );
                        self.send_touch(GuiInput::TouchDown(gx, gy));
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
                    if self.pending_press.is_none() {
                        self.pending_press = Some(PendingPress {
                            pos: self.cursor,
                            known: self.cursor_known,
                            cursor_seq: self.cursor_seq,
                        });
                        self.pending_release = false;
                    }
                }
                ElementState::Released => {
                    // Always release, even if egui consumed the
                    // release (press on the guest, release over a
                    // panel) — otherwise the guest stays pressed.
                    if self.pending_press.is_some() {
                        // Press never reached the guest yet: a
                        // click-and-release faster than one pass.
                        // Remember it so the resolution sends a
                        // matched Down+Up pair (or swallows both
                        // if the press was over chrome).
                        self.pending_release = true;
                    } else if self.pressed {
                        self.pressed = false;
                        self.send_touch(GuiInput::TouchUp);
                    }
                }
            },
            Event::WindowEvent {
                event:
                    WindowEvent::Touch(Touch {
                        phase,
                        location,
                        id,
                        ..
                    }),
                ..
            } => {
                let (gx, gy) = map_to_guest(
                    &self.shared,
                    &self.window,
                    location.x,
                    location.y,
                    self.chrome.settings.scaling,
                );
                match phase {
                    TouchPhase::Started => {
                        if egui_consumed {
                            return;
                        }
                        // Multi-touch: extra fingers are
                        // indicators only (GT911 model is
                        // single-point); first finger drives.
                        if !self.active_touches.is_empty() && id != 0 {
                            self.active_touches.insert(id, (gx, gy));
                            self.window.request_redraw();
                            return;
                        }
                        self.active_touches.insert(id, (gx, gy));
                        self.cursor = (location.x, location.y);
                        self.cursor_known = true;
                        if !self.chrome.visible {
                            self.pressed = true;
                            self.send_touch(GuiInput::TouchDown(gx, gy));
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
                        if self.pending_press.is_none() {
                            self.pending_press = Some(PendingPress {
                                pos: self.cursor,
                                known: true,
                                cursor_seq: self.cursor_seq,
                            });
                            self.pending_release = false;
                        }
                    }
                    TouchPhase::Moved => {
                        if self.active_touches.contains_key(&id) && id != 0 {
                            self.active_touches.insert(id, (gx, gy));
                            self.window.request_redraw();
                        }
                        self.cursor = (location.x, location.y);
                        if self.pressed && !egui_consumed {
                            self.send_touch(GuiInput::TouchMove(gx, gy));
                        }
                    }
                    TouchPhase::Ended | TouchPhase::Cancelled => {
                        self.active_touches.remove(&id);
                        if self.pending_press.is_some() {
                            self.pending_release = true;
                        } else if self.pressed {
                            self.pressed = false;
                            self.send_touch(GuiInput::TouchUp);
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
                if self.pending_press.take().is_some() {
                    self.pending_release = false;
                }
                if self.pressed {
                    self.pressed = false;
                    self.send_touch(GuiInput::TouchUp);
                }
                self.active_touches.clear();
                if self.capture_active {
                    self.set_capture(false);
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
                // Slice 2 chords, before bindings/text fields:
                // Ctrl/Cmd-K palette, Esc releases capture.
                let mods = self.modifiers.state();
                if code == KeyCode::KeyK && (mods.control_key() || mods.super_key()) {
                    self.chrome.visible = true;
                    self.chrome.palette_open = !self.chrome.palette_open;
                    self.window.request_redraw();
                    return;
                }
                if code == KeyCode::Escape && self.capture_active {
                    self.set_capture(false);
                    return;
                }
                if self.capture_active
                    && self.chrome.settings.capture_mode == crate::settings::CaptureMode::Keyboard
                {
                    let step: i32 = if mods.shift_key() { 1 } else { 10 };
                    let (f, _) = self.shared.get();
                    let (mut x, mut y) = (self.finger.0 as i32, self.finger.1 as i32);
                    match code {
                        KeyCode::ArrowLeft => x -= step,
                        KeyCode::ArrowRight => x += step,
                        KeyCode::ArrowUp => y -= step,
                        KeyCode::ArrowDown => y += step,
                        KeyCode::Space => {
                            if !self.pressed {
                                self.pressed = true;
                                self.send_touch(GuiInput::TouchDown(self.finger.0, self.finger.1));
                            }
                            return;
                        }
                        KeyCode::Enter => {
                            self.send_touch(GuiInput::TouchTap(self.finger.0, self.finger.1));
                            return;
                        }
                        _ => return, // bindings suspended while captured
                    }
                    self.finger = (
                        x.clamp(0, (f.width.max(1) - 1) as i32) as u16,
                        y.clamp(0, (f.height.max(1) - 1) as i32) as u16,
                    );
                    self.active_touches.insert(0, self.finger);
                    if self.pressed {
                        self.send_touch(GuiInput::TouchMove(self.finger.0, self.finger.1));
                    }
                    self.window.request_redraw();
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
                if self.chrome.text_edit_focused() {
                    return;
                }
                // Key bindings come from Settings (defaults: Q quit,
                // S screenshot, H hide chrome, R guest reset,
                // P pause). Rebinding in the settings panel changes
                // these live — no restart needed.
                let keys = &self.chrome.settings.keys;
                if code == keys.get(BindingAction::Quit) {
                    elwt.exit();
                } else if code == keys.get(BindingAction::GuestReset) {
                    if let Some(tx) = self.input_tx.as_ref() {
                        send_input(tx, &self.control_stats, GuiInput::Reset);
                    } else {
                        log_warn!("gui: reset unavailable (no control-tcp input thread)");
                    }
                } else if code == keys.get(BindingAction::Screenshot) {
                    let path = if self.screenshot_path.is_empty() {
                        "esp-emu-gui-screenshot.png".to_string()
                    } else {
                        self.screenshot_path.clone()
                    };
                    screenshot(&self.shared, &path, "live");
                } else if code == keys.get(BindingAction::HideChrome) {
                    self.chrome.visible = !self.chrome.visible;
                    self.window.request_redraw();
                } else if code == keys.get(BindingAction::Pause) {
                    self.toggle_pause();
                } else if code == keys.get(BindingAction::FullReset) {
                    self.restart_pending = Some((
                        self.chrome.settings.firmware.clone(),
                        self.chrome.settings.board.clone(),
                    ));
                } else if code == keys.get(BindingAction::FitWindow) {
                    let (f, _) = self.shared.get();
                    let zoom = self.chrome.settings.window_scale.clamp(0.25, 4.0);
                    let _ = self.window.request_inner_size(LogicalSize::new(
                        f.width as f64 * zoom as f64,
                        f.height as f64 * zoom as f64,
                    ));
                }
            }
            Event::WindowEvent {
                event: WindowEvent::DroppedFile(path),
                ..
            } => {
                let p = path.to_string_lossy().into_owned();
                if p.to_lowercase().ends_with(".bin") {
                    let chip = library::detect_chip(&path).unwrap_or("unknown");
                    self.chrome.settings.firmware = p.clone();
                    if !self.chrome.firmware_files.contains(&p) {
                        self.chrome.firmware_files.push(p.clone());
                    }
                    self.chrome.invalidate_library();
                    self.chrome.screen = Screen::Launcher;
                    self.chrome.status = format!("added {p} (detected chip: {chip})");
                    self.window.request_redraw();
                } else {
                    self.chrome.error_banner = Some(format!("dropped file is not a .bin: {p}"));
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => elwt.exit(),
            Event::WindowEvent {
                event: WindowEvent::ModifiersChanged(m),
                ..
            } => {
                self.modifiers = m;
            }
            Event::DeviceEvent {
                event: DeviceEvent::MouseMotion { delta },
                ..
            } => {
                // Mouse capture: relative motion moves the
                // virtual finger; button state is touch down/up.
                if self.capture_active
                    && self.chrome.settings.capture_mode == crate::settings::CaptureMode::Mouse
                {
                    let (f, _) = self.shared.get();
                    let nx = (self.finger.0 as f64 + delta.0)
                        .clamp(0.0, (f.width.max(1) - 1) as f64)
                        as u16;
                    let ny = (self.finger.1 as f64 + delta.1)
                        .clamp(0.0, (f.height.max(1) - 1) as f64)
                        as u16;
                    self.finger = (nx, ny);
                    self.active_touches.insert(0, (nx, ny));
                    if self.pressed {
                        self.send_touch(GuiInput::TouchMove(nx, ny));
                    }
                    self.window.request_redraw();
                }
            }
            Event::WindowEvent {
                event:
                    WindowEvent::KeyboardInput {
                        event:
                            KeyEvent {
                                physical_key: PhysicalKey::Code(code),
                                state: ElementState::Released,
                                ..
                            },
                        ..
                    },
                ..
            } => {
                if self.capture_active
                    && self.chrome.settings.capture_mode == crate::settings::CaptureMode::Keyboard
                    && code == KeyCode::Space
                    && self.pressed
                {
                    self.pressed = false;
                    self.send_touch(GuiInput::TouchUp);
                }
            }
            Event::AboutToWait => self.on_about_to_wait(elwt),
            _ => {}
        }
    }

    fn on_redraw(&mut self) {
        self.redraws.fetch_add(1, Ordering::Relaxed);
        let (f, gen) = self.shared.get();
        let guest_dirty = gen != self.last_presented_gen;
        // Chrome-only redraws: new console lines, egui
        // asked for another repaint (hover, cursor blink),
        // or input arrived that egui has not evaluated yet
        // (`self.input_dirty` — a click while paused, with no
        // guest frame to drive a pass, still needs one).
        // `dirty()` peeks without consuming: the chrome
        // itself consumes the flag when it refreshes its
        // cached console lines (see chrome.rs).
        let chrome_dirty = self.chrome.visible
            && (self.console.dirty()
                || self.chrome.needs_repaint()
                || self.input_dirty
                // Periodic HUD refresh (see
                // CHROME_PERIODIC_INTERVAL): AboutToWait wakes
                // for it, so on_redraw must treat it as dirty
                // or the wake/redraw cycle spins with no pass
                // ever running to reset the timer.
                || self.last_chrome_pass.elapsed() >= CHROME_PERIODIC_INTERVAL);
        // A deferred press must resolve even when nothing
        // else is dirty (chrome hidden + unknown cursor
        // position, audit M12).
        if !guest_dirty && !chrome_dirty && self.pending_press.is_none() {
            return;
        }
        // Chrome-only pass throttle (spin fix): with no new
        // guest frame, a pass is only for the chrome itself
        // (console, hover, blink). egui can ask for a
        // repaint every pass, so an unthrottled loop here
        // spins at 10k+/s burning a core — the Phase 4
        // runs showed 11.7k-116k redraws/s. Cap chrome-only
        // passes (see CHROME_ONLY_PASS_INTERVAL: each one
        // re-uploads the guest texture whole); guest-frame
        // passes and passes with unevaluated input are exempt
        // (input latency matters more than the throttle).
        if self.chrome.visible
            && !guest_dirty
            && !self.input_dirty
            && !chrome_only_pass_due(self.last_chrome_pass.elapsed())
        {
            return;
        }
        // The pass below evaluates any pending input.
        self.input_dirty = false;
        if guest_dirty {
            if f.width != self.pixels_width || f.height != self.pixels_height {
                // Audit M11: a failed resize used to be
                // discarded and the copy below then
                // panicked on the length mismatch. Only
                // adopt the new geometry when the resize
                // actually happened.
                match self.pixels.resize_buffer(f.width, f.height) {
                    Ok(()) => {
                        let zoom = self.chrome.settings.window_scale.clamp(0.25, 4.0);
                        let _ = self.window.request_inner_size(LogicalSize::new(
                            f.width as f64 * zoom as f64,
                            f.height as f64 * zoom as f64,
                        ));
                        self.pixels_width = f.width;
                        self.pixels_height = f.height;
                    }
                    Err(e) => {
                        log_warn!(
                            "gui: resize_buffer {}x{} failed: {e}; skipping frame copy",
                            f.width,
                            f.height
                        );
                    }
                }
            }
            // Belt and braces for the same panic path:
            // never copy into a buffer of a different
            // size than the frame.
            if self.pixels.frame().len() == f.rgba.len() {
                // Dirty-band path: diff rows, copy + queue
                // only changed bands for upload.
                self.pixels.update_frame(&f.rgba);
            } else {
                log_warn!(
                    "gui: frame buffer {} bytes != guest frame {} bytes; skipping copy",
                    self.pixels.frame().len(),
                    f.rgba.len()
                );
            }
        }
        if self.chrome.visible {
            self.last_chrome_pass = Instant::now();
            self.chrome_passes.fetch_add(1, Ordering::Relaxed);
            let el = self.start.elapsed().as_secs_f64();
            let recv = self.stats.frames.load(Ordering::Relaxed);
            let hud = HudData {
                fps: if el > 0.0 {
                    self.presents.load(Ordering::Relaxed) as f64 / el
                } else {
                    0.0
                },
                fps_instant: self.fps_instant,
                frames_received: recv,
                frames_presented: self.presents.load(Ordering::Relaxed),
                frames_coalesced: self.coalesced.load(Ordering::Relaxed),
                geometry: (f.width, f.height),
                format: match self.stats.format.load(Ordering::Relaxed) {
                    1 => "RGB565".to_string(),
                    2 => "BGR888".to_string(),
                    _ => "?".to_string(),
                },
                core_speed_pct: self.core_speed_x100.load(Ordering::Relaxed) as f64 / 100.0,
                gui_cpu_pct: self.gui_cpu_x100.load(Ordering::Relaxed) as f64 / 100.0,
                parts: self.part_info.snapshot(),
                held_now: self.control_stats.held_now.load(Ordering::Relaxed),
                input_acked: self.control_stats.acked.load(Ordering::Relaxed),
                input_errors: self.control_stats.errors.load(Ordering::Relaxed),
                latency_last_ms: self.control_stats.latency_last_us.load(Ordering::Relaxed) as f64
                    / 1000.0,
                latency_avg_ms: self.control_stats.latency_avg_us.load(Ordering::Relaxed) as f64
                    / 1000.0,
                latency_max_ms: self.control_stats.latency_max_us.load(Ordering::Relaxed) as f64
                    / 1000.0,
                latency_samples: self.control_stats.latency_samples.load(Ordering::Relaxed),
                touch_points: self.touch_points(),
                board: self.board.clone(),
                chip: self.cfg.chip.clone(),
                capture_active: self.capture_active,
                state: if self.chrome.core_died.is_some() {
                    "core died".to_string()
                } else if self.chrome.paused {
                    "paused".to_string()
                } else if self.chrome.screen == Screen::Launcher {
                    "launcher".to_string()
                } else {
                    "running".to_string()
                },
            };
            let Some(cf) = self
                .chrome
                .frame(&self.window, &self.pixels, &hud, &self.console)
            else {
                return;
            };
            self.resolve_pending_press(true);
            // The scaling choice changed in the settings
            // panel: apply it now (mode + surface resize,
            // which recomputes the scaling matrix).
            if self.chrome.take_scaling_dirty() {
                self.pixels
                    .set_scaling_mode(self.chrome.settings.scaling.pixels_mode());
                let s = self.window.inner_size();
                let _ = self.pixels.resize_surface(s.width, s.height);
            }
            // Act on the chrome's buttons after the pass.
            if cf.actions.hide {
                self.chrome.visible = false;
            }
            if cf.actions.fit_window {
                self.apply_zoom();
            }
            if cf.actions.screenshot {
                let path = if self.screenshot_path.is_empty() {
                    "esp-emu-gui-screenshot.png".to_string()
                } else {
                    self.screenshot_path.clone()
                };
                screenshot(&self.shared, &path, "live");
            }
            if cf.actions.guest_reset {
                if let Some(tx) = self.input_tx.as_ref() {
                    send_input(tx, &self.control_stats, GuiInput::Reset);
                }
            }
            if cf.actions.pause_toggle {
                self.toggle_pause();
            }
            if cf.actions.save_settings {
                match self.chrome.settings.save() {
                    Ok(path) => {
                        self.chrome.settings_dirty = false;
                        self.chrome.status = format!("settings saved to {}", path.display());
                    }
                    Err(e) => {
                        self.chrome.status = format!("save failed: {e}");
                    }
                }
            }
            if cf.actions.reset || cf.actions.apply_session {
                self.restart_pending = Some((
                    self.chrome.settings.firmware.clone(),
                    self.chrome.settings.board.clone(),
                ));
            }
            if let Some(launch) = cf.actions.launch {
                self.launch_pending = Some(launch);
            }
            if cf.actions.home {
                self.chrome.screen = Screen::Launcher;
                self.chrome.invalidate_library();
            }
            if cf.actions.back_to_session {
                self.chrome.screen = Screen::Running;
            }
            if cf.actions.stop_session {
                stop_emu(&self.emu, &self.emu_pid);
                self.chrome.paused = false;
                self.paused_flag.store(false, Ordering::SeqCst);
                self.chrome.core_died = None;
                self.chrome.has_session = false;
                self.chrome.screen = Screen::Launcher;
                self.chrome.invalidate_library();
                self.chrome.status = "core stopped".to_string();
            }
            if cf.actions.apply_core_controls {
                self.cfg.jit = self.chrome.settings.jit;
                self.cfg.pacing = self.chrome.settings.pacing;
                self.cfg.speed_limit = self.chrome.settings.speed_limit;
                self.restart_pending = Some((
                    self.chrome.settings.firmware.clone(),
                    self.chrome.settings.board.clone(),
                ));
            }
            if let Some(level) = cf.actions.log_level {
                crate::log::set_level(level);
                self.chrome.status = format!("log level {}", level.name());
            }
            if let Some(path) = cf.actions.export_console {
                let lines = self.console.snapshot();
                match std::fs::write(&path, lines.join("\n") + "\n") {
                    Ok(()) => {
                        self.chrome.status =
                            format!("console exported to {path} ({} lines)", lines.len())
                    }
                    Err(e) => {
                        self.chrome.error_banner = Some(format!("console export failed: {e}"))
                    }
                }
            }
            if cf.actions.zoom_changed {
                self.apply_zoom();
            }
            if cf.actions.capture_toggle {
                let grab = !self.capture_active;
                self.set_capture(grab);
            }
            if cf.actions.open_file {
                // rfd native dialog (slice 2; deferred from
                // slice 1 when the crate was unavailable).
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Firmware", &["bin"])
                    .set_title("Open firmware .bin")
                    .pick_file()
                {
                    let p = path.to_string_lossy().into_owned();
                    let chip = library::detect_chip(&path).unwrap_or("unknown");
                    self.chrome.settings.firmware = p.clone();
                    if !self.chrome.firmware_files.contains(&p) {
                        self.chrome.firmware_files.push(p.clone());
                    }
                    self.chrome.invalidate_library();
                    self.chrome.screen = Screen::Launcher;
                    self.chrome.status = format!("added {p} (detected chip: {chip})");
                }
            }
            if let Some(profile) = cf.actions.apply_profile {
                let core_changed = self.chrome.settings.apply_profile(&profile);
                self.pixels
                    .set_scaling_mode(self.chrome.settings.scaling.pixels_mode());
                let sz = self.window.inner_size();
                let _ = self.pixels.resize_surface(sz.width, sz.height);
                self.cfg.jit = self.chrome.settings.jit;
                self.cfg.pacing = self.chrome.settings.pacing;
                self.cfg.speed_limit = self.chrome.settings.speed_limit;
                if profile.hide_chrome {
                    self.chrome.visible = false;
                }
                self.chrome.status = format!("profile applied: {}", profile.name);
                if !profile.firmware.is_empty() {
                    let chip = library::detect_chip(std::path::Path::new(&profile.firmware))
                        .unwrap_or("")
                        .to_string();
                    self.launch_pending = Some((
                        profile.firmware.clone(),
                        self.chrome.settings.board.clone(),
                        chip,
                    ));
                } else if core_changed && self.chrome.has_session {
                    self.restart_pending = Some((
                        self.chrome.settings.firmware.clone(),
                        self.chrome.settings.board.clone(),
                    ));
                }
                self.apply_zoom();
            }
            // Render: guest texture first, chrome panels over
            // it, one present. A chrome-only redraw still
            // presents the current guest frame — that is not
            // a new guest present and is not counted.
            let render_result = self.pixels.render_with(|encoder, view| {
                let pass = encoder.begin_render_pass(&crate::surface::wgpu::RenderPassDescriptor {
                    label: Some("egui"),
                    color_attachments: &[Some(crate::surface::wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: crate::surface::wgpu::Operations {
                            load: crate::surface::wgpu::LoadOp::Load,
                            store: crate::surface::wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    ..Default::default()
                });
                self.chrome.render(
                    &mut pass.forget_lifetime(),
                    &cf.paint_jobs,
                    &cf.screen_descriptor,
                );
                Ok(())
            });
            self.present(render_result, guest_dirty, f.content, gen);
        } else {
            self.resolve_pending_press(false);
            let render_result = self.pixels.render();
            self.present(render_result, guest_dirty, f.content, gen);
        }
    }

    /// Resolve a deferred mouse press once a pass has recomputed
    /// hover from the press position. With the chrome visible
    /// (`swallow_if_over_chrome`), a press over chrome is
    /// swallowed — egui evaluated the click, and it must never
    /// reach the guest as touch (the 0/6 chrome-click bug).
    /// Otherwise (over the guest, or chrome hidden so there is
    /// nothing to hit) the TouchDown is sent now, at the
    /// position it happened, with a matched TouchUp if the
    /// release already arrived.
    fn resolve_pending_press(&mut self, swallow_if_over_chrome: bool) {
        let Some(press) = self.pending_press.take() else {
            return;
        };
        let (px, py) = resolve_press_position(
            &press,
            self.cursor,
            self.cursor_seq,
            self.chrome.pointer_latest_pos(self.window.scale_factor()),
        );
        if swallow_if_over_chrome && self.chrome.pointer_over_egui() {
            self.pending_release = false;
            return;
        }
        let (gx, gy) = map_to_guest(
            &self.shared,
            &self.window,
            px,
            py,
            self.chrome.settings.scaling,
        );
        self.cursor = (px, py);
        self.pressed = true;
        self.send_touch(GuiInput::TouchDown(gx, gy));
        if self.pending_release {
            self.pending_release = false;
            self.pressed = false;
            self.send_touch(GuiInput::TouchUp);
        }
    }

    /// Account for one render attempt, shared by the
    /// chrome-visible and chrome-hidden arms (audit M8). The
    /// two copies had diverged: the hidden arm's coalesced
    /// guard had an extra `delta > 1` (redundant —
    /// `coalesced_delta` already returns 0 for `delta <= 1`, so
    /// that part was equivalent), but it also counted a present
    /// on *every* hidden redraw, including one that only
    /// resolved a deferred press with no new guest frame —
    /// inflating `presents` past `received`. The visible arm
    /// counted only on a new generation; that is the correct
    /// semantics, and it is what both arms do now.
    fn present(
        &mut self,
        render_result: Result<(), crate::surface::Error>,
        guest_dirty: bool,
        content: bool,
        gen: u64,
    ) {
        self.upload_bytes
            .store(self.pixels.upload_bytes(), Ordering::Relaxed);
        self.upload_bands
            .store(self.pixels.upload_bands(), Ordering::Relaxed);
        match render_result {
            Ok(()) => {
                if guest_dirty {
                    let acc = present_accounting(
                        self.last_presented_gen,
                        gen,
                        self.shared.blank_gen(),
                        content,
                    );
                    if acc.presents > 0 {
                        self.presents.fetch_add(acc.presents, Ordering::Relaxed);
                    }
                    if acc.blanks > 0 {
                        // Blank frame (startup, or a geometry
                        // change): expected, rare, and NOT in
                        // `received`.
                        self.blanks.fetch_add(acc.blanks, Ordering::Relaxed);
                        log_debug!("gui: blank frame presented (gen {gen})");
                    }
                    if acc.coalesced > 0 {
                        self.coalesced.fetch_add(acc.coalesced, Ordering::Relaxed);
                    }
                    self.last_presented_gen = gen;
                }
            }
            Err(e) => {
                log_warn!("gui: render error: {e} (resizing surface)");
                let s = self.window.inner_size();
                let _ = self.pixels.resize_surface(s.width, s.height);
            }
        }
    }

    fn on_about_to_wait(&mut self, elwt: &ActiveEventLoop) {
        if let Some(at) = self.pause_at {
            if self.start.elapsed() >= at {
                self.pause_at = None;
                if !self.chrome.paused {
                    self.toggle_pause();
                }
            }
        }
        // Fire due scripted taps/drags through the same input
        // path a real pointer event uses.
        while let Some((at, _)) = self.scripted.front() {
            if self.start.elapsed() >= *at {
                let (_, ev) = self.scripted.pop_front().unwrap();
                self.send_touch(ev);
            } else {
                break;
            }
        }
        // A Reset / Apply & restart from the chrome runs
        // here, not in the render arm: killing + respawning
        // the child blocks briefly and must not stall a
        // present.
        // Core-died detection (B v2 banner): poll the child;
        // a frozen frame must never look like a pause.
        if self.chrome.has_session && self.chrome.core_died.is_none() {
            if let Some(status) = poll_core_died(&self.emu, &self.emu_pid) {
                self.chrome.core_died = Some(status.clone());
                self.chrome.error_banner = None;
                log_error!("gui: emulator core died: {status}");
                self.window.request_redraw();
            }
        }
        if let Some((fw, bd, chip)) = self.launch_pending.take() {
            if !chip.is_empty() {
                self.cfg.chip = chip.clone();
            }
            self.cfg.jit = self.chrome.settings.jit;
            self.cfg.pacing = self.chrome.settings.pacing;
            self.cfg.speed_limit = self.chrome.settings.speed_limit;
            self.chrome.settings.firmware = fw.clone();
            self.chrome.settings.board = bd.clone();
            self.restart_pending = Some((fw, bd));
            self.chrome.screen = Screen::Running;
        }
        if let Some((fw, bd)) = self.restart_pending.take() {
            // Session boundary (audit L9): held input was
            // aimed at the old guest session; the control
            // thread discards it when the generation changes.
            // Bumped before the attempt, success or failure —
            // the attempt itself is the boundary.
            self.session_gen.fetch_add(1, Ordering::SeqCst);
            match restart_emu(
                &self.emu,
                &self.emu_pid,
                &self.cfg,
                &fw,
                &bd,
                &self.console,
                &self.log_sink,
            ) {
                Ok(()) => {
                    self.restarts.fetch_add(1, Ordering::Relaxed);
                    self.firmware = fw.clone();
                    self.board = bd.clone();
                    self.chrome.has_session = true;
                    self.chrome.core_died = None;
                    self.launched.store(true, Ordering::SeqCst);
                    // RGB vs DSI follows the launched board.
                    let disp = if bd.is_empty() {
                        crate::rgb::BoardDisplay::default()
                    } else {
                        crate::rgb::parse_board(&bd).unwrap_or_default()
                    };
                    self.is_rgb = disp.kind == crate::rgb::DisplayKind::Rgb;
                    self.rgb_part = disp.part_name.clone();
                    self.chrome.settings.record_launch(
                        &fw,
                        &bd,
                        &self.cfg.chip.clone(),
                        library::now_unix(),
                    );
                    self.chrome.invalidate_library();
                    self.chrome.status = format!("restarted with {fw}");
                    // The replacement child is running even if
                    // the old one was paused.
                    self.chrome.paused = false;
                    self.paused_flag.store(false, Ordering::SeqCst);
                }
                Err(e) => {
                    self.chrome.status = format!("restart failed: {e}");
                    self.chrome.error_banner = Some(format!("restart failed: {e}"));
                }
            }
        }
        if let Some(d) = self.run_deadline {
            if Instant::now() >= d {
                elwt.exit();
                return;
            }
        }
        // Part queries, ~2 s cadence, skipped while paused
        // (a stopped child cannot answer; the reply would
        // time out and spam the control thread's errors).
        if !self.chrome.paused && self.last_query.elapsed() >= Duration::from_secs(2) {
            self.last_query = Instant::now();
            if let Some(tx) = self.query_tx.as_ref() {
                send_query(tx, ControlQuery::PartList, "part list");
                for (name, _) in self.part_info.snapshot() {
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
        if self.is_rgb
            && !self.chrome.paused
            && self.last_rgb_poll.elapsed() >= Duration::from_millis(500)
        {
            self.last_rgb_poll = Instant::now();
            if let Some(tx) = self.query_tx.as_ref() {
                send_query(
                    tx,
                    ControlQuery::DisplayRender {
                        part: self.rgb_part.clone(),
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
        let clock_ms = self.part_info.clock_ms.load(Ordering::Relaxed);
        if clock_ms > 0 && clock_ms != self.last_clock_ms {
            let wall_dt = self.last_clock_wall.elapsed().as_secs_f64() * 1000.0;
            if let Some(pct) = core_speed_pct(self.last_clock_ms, clock_ms, wall_dt) {
                self.core_speed_x100
                    .store((pct * 100.0).round() as u64, Ordering::Relaxed);
            }
            self.last_clock_ms = clock_ms;
            self.last_clock_wall = Instant::now();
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
        if let Some(d) = self.chrome.take_repaint_deadline() {
            self.repaint_deadline = Some(match self.repaint_deadline {
                Some(prev) => prev.min(d),
                None => d,
            });
        }
        let repaint_due = self.repaint_deadline.is_some_and(|d| d <= Instant::now());
        if repaint_due {
            self.repaint_deadline = None;
        }
        // Chrome-only wakeups (console lines, egui repaint
        // deadline) must respect the same throttle on_redraw
        // enforces: requesting a redraw that on_redraw then
        // drops as throttled re-enters AboutToWait at once and
        // spins (HP muse 2026-12-25: 45k-239k redraws per
        // 35 s run for ~2.1k actual chrome passes). The
        // WaitUntil below wakes at throttle expiry instead.
        // Guest frames, deferred presses and unevaluated
        // input are exempt and wake immediately.
        let chrome_only_due = self.chrome.visible
            && chrome_only_pass_due(self.last_chrome_pass.elapsed())
            && (self.console.dirty()
                || repaint_due
                || self.last_chrome_pass.elapsed() >= CHROME_PERIODIC_INTERVAL);
        if self.shared.generation() != self.last_presented_gen
            // A deferred press (incl. chrome-hidden with an
            // unknown cursor position, audit M12) needs a
            // pass to resolve even with no new frame.
            || self.pending_press.is_some()
            || chrome_only_due
            || (self.chrome.visible && self.input_dirty)
        {
            self.window.request_redraw();
        }
        if self.last_title_update.elapsed() >= Duration::from_secs(1) {
            let el = self.start.elapsed().as_secs_f64();
            let recv = self.stats.frames.load(Ordering::Relaxed);
            let fps = if el > 0.0 {
                self.presents.load(Ordering::Relaxed) as f64 / el
            } else {
                0.0
            };
            // GUI CPU sample (Linux) + window size tracking
            // for the exit save.
            if let Some(ticks) = proc_cpu_ticks() {
                if let Some((last_ticks, last_wall)) = self.last_cpu_sample {
                    let dt = last_wall.elapsed().as_secs_f64();
                    if dt > 0.1 {
                        let cpu =
                            (ticks.saturating_sub(last_ticks)) as f64 / clk_tck() / dt * 100.0;
                        self.gui_cpu_x100
                            .store((cpu * 100.0).round() as u64, Ordering::Relaxed);
                    }
                }
                self.last_cpu_sample = Some((ticks, Instant::now()));
            }
            // Save the LOGICAL size, not the physical one:
            // `inner_size` is physical pixels, but the
            // setting is reloaded as logical (see
            // `settings::logical_size`) — saving physical
            // grew the window every launch on HiDPI.
            let ws = self.window.inner_size();
            let (lw, lh) = settings::logical_size(ws.width, ws.height, self.window.scale_factor());
            self.window_size_packed
                .store(((lw as u64) << 32) | lh as u64, Ordering::Relaxed);
            let _ = (fps, recv);
            let short = std::path::Path::new(&self.firmware)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.firmware.clone());
            self.window.set_title(&format!(
                "esp-emu-gui — {short}{}",
                if self.chrome.paused {
                    " — PAUSED"
                } else {
                    ""
                }
            ));
            // Instant fps (1 s window) + measured-speed record.
            let presents_now = self.presents.load(Ordering::Relaxed);
            let (last_p, last_t) = self.last_fps_sample;
            let dt = last_t.elapsed().as_secs_f64();
            if dt >= 1.0 {
                self.fps_instant = (presents_now - last_p) as f64 / dt;
                self.last_fps_sample = (presents_now, Instant::now());
                let core_pct = self.core_speed_x100.load(Ordering::Relaxed) as f64 / 100.0;
                if core_pct > 0.0 && !self.firmware.is_empty() {
                    self.chrome
                        .settings
                        .record_speed(&self.firmware.clone(), core_pct);
                }
            }
            self.last_title_update = Instant::now();
        }
        // Idle wait: 250 ms, or sooner if egui asked for a
        // repaint by then (cursor blink / animation). With
        // no pending repaint the loop sleeps here instead of
        // spinning on RedrawRequested.
        let mut wait_until = match self.repaint_deadline {
            Some(d) => d.min(Instant::now() + Duration::from_millis(250)),
            None => Instant::now() + Duration::from_millis(250),
        };
        // A pending chrome-only pass held by the throttle
        // must wake when the throttle expires, not at the
        // 250 ms cadence — otherwise console/repaint updates
        // lag up to 250 ms. (Input passes are exempt from
        // the throttle and already requested a redraw above.)
        if self.chrome.visible && (self.console.dirty() || repaint_due) {
            wait_until = wait_until.min(self.last_chrome_pass + CHROME_ONLY_PASS_INTERVAL);
        }
        if self.chrome.visible {
            wait_until = wait_until.min(self.last_chrome_pass + CHROME_PERIODIC_INTERVAL);
        }
        elwt.set_control_flow(ControlFlow::WaitUntil(wait_until));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_only_pass_throttle_interval() {
        assert!(!chrome_only_pass_due(Duration::from_millis(0)));
        assert!(!chrome_only_pass_due(Duration::from_millis(49)));
        assert!(chrome_only_pass_due(Duration::from_millis(50)));
        assert!(chrome_only_pass_due(Duration::from_secs(1)));
    }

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
    #[test]
    fn present_accounting_counts_each_generation_once() {
        // First present (last = u64::MAX): the initial blank
        // frame counts as a blank, not a present, with nothing
        // coalesced.
        assert_eq!(
            present_accounting(u64::MAX, 0, 0, false),
            PresentAccounting {
                presents: 0,
                blanks: 1,
                coalesced: 0
            }
        );
        // Next content frame, no jump: one present.
        assert_eq!(
            present_accounting(0, 1, 0, true),
            PresentAccounting {
                presents: 1,
                blanks: 0,
                coalesced: 0
            }
        );
        // Jump of 3: two content generations coalesced away.
        assert_eq!(
            present_accounting(1, 4, 0, true),
            PresentAccounting {
                presents: 1,
                blanks: 0,
                coalesced: 2
            }
        );
        // Same jump straddling a blank generation: the blank is
        // not a lost content frame.
        assert_eq!(
            present_accounting(1, 4, 3, true),
            PresentAccounting {
                presents: 1,
                blanks: 0,
                coalesced: 1
            }
        );
        // Re-presenting the generation already presented (a
        // chrome-hidden redraw that only resolved a deferred
        // press) counts nothing — the pre-M8 hidden arm counted
        // it again, inflating presents past received.
        assert_eq!(
            present_accounting(4, 4, 0, true),
            PresentAccounting::default()
        );
        assert_eq!(
            present_accounting(4, 4, 4, false),
            PresentAccounting::default()
        );
    }
}
