//! egui chrome (GUI B v2 slice 1): launcher + firmware
//! library, running view with grouped toolbar / status bar /
//! collapsible drawers, error + paused + core-died banners,
//! live stats sparklines, core controls, console
//! filter/search/export, dark/light theme.
//!
//! The chrome is an overlay drawn *around* the `pixels`
//! texture, not through it: the guest framebuffer still goes
//! through `pixels`' scaling renderer untouched, and egui
//! draws its panels in a second render pass on the same
//! surface (via `Pixels::render_with`, sharing surface.rs wgpu
//! 29 device — which is why this crate pins egui 0.35).
//! Hiding the chrome skips the egui pass entirely. With the
//! drawers closed (the default) the guest is full-bleed
//! between the toolbar and the status bar.
//!
//! The launcher is the home screen: board cards, resume /
//! recents, and the firmware library table. It shows at
//! startup when no firmware is configured, and via the Home
//! button while running (the session keeps running behind
//! it; launching another firmware restarts the core).

use crate::input::{guest_rect, guest_to_window};
use crate::library::{self, FirmwareInfo, BOARD_CARDS};
use crate::log::Level;
use crate::settings::{
    BindingAction, CaptureMode, Scaling, SessionProfile, Settings, Theme, ZoomMode,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The emulator child's stdout/stderr, teed live from the
/// reader threads in main.rs. Capped at 1000 lines.
pub struct ConsoleLog {
    lines: Mutex<VecDeque<String>>,
    dirty: AtomicBool,
    cap: usize,
}

impl ConsoleLog {
    pub fn new(cap: usize) -> Self {
        Self {
            lines: Mutex::new(VecDeque::new()),
            dirty: AtomicBool::new(false),
            cap,
        }
    }
    pub fn push(&self, line: String) {
        let mut lines = self.lines.lock().unwrap_or_else(|e| e.into_inner());
        if lines.len() >= self.cap {
            lines.pop_front();
        }
        lines.push_back(line);
        self.dirty.store(true, Ordering::SeqCst);
    }
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::SeqCst)
    }
    pub fn dirty(&self) -> bool {
        self.dirty.load(Ordering::SeqCst)
    }
    pub fn snapshot(&self) -> Vec<String> {
        self.lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }
    pub fn len(&self) -> usize {
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
    pub fn clear(&self) {
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.dirty.store(true, Ordering::SeqCst);
    }
}

/// What the status bar / stats show, assembled in app.rs each
/// frame from the shared stats. Plain data, no locks.
pub struct HudData {
    pub fps: f64,
    /// Instantaneous presented fps (1 s window).
    pub fps_instant: f64,
    pub frames_received: u64,
    pub frames_presented: u64,
    pub frames_coalesced: u64,
    pub geometry: (u32, u32),
    pub format: String,
    pub core_speed_pct: f64,
    pub gui_cpu_pct: f64,
    pub parts: Vec<(String, String)>,
    /// Input events currently held while paused.
    pub held_now: u64,
    pub input_acked: u64,
    pub input_errors: u64,
    /// "running" / "paused" / "core died" / "launcher".
    pub state: String,
    // --- B v2 slice 2 ---
    /// Input ack latency ms (queue -> control-tcp ok).
    pub latency_last_ms: f64,
    pub latency_avg_ms: f64,
    pub latency_max_ms: f64,
    pub latency_samples: u64,
    /// Active/recent touch points for visualization.
    pub touch_points: Vec<TouchPoint>,
    pub board: String,
    pub chip: String,
    /// Mouse/keyboard capture currently grabbed.
    pub capture_active: bool,
}

/// One touch-visualization marker (guest coordinates).
#[derive(Clone)]
pub struct TouchPoint {
    pub gx: u16,
    pub gy: u16,
    /// Finger currently down (vs recent-tap flash).
    pub active: bool,
    pub label: String,
}

/// Actions the chrome requests. app.rs acts after the pass.
#[derive(Default)]
pub struct ChromeActions {
    pub reset: bool,
    pub screenshot: bool,
    pub pause_toggle: bool,
    pub hide: bool,
    pub apply_session: bool,
    pub guest_reset: bool,
    pub fit_window: bool,
    pub save_settings: bool,
    /// Launch (firmware, board, chip) from the launcher.
    pub launch: Option<(String, String, String)>,
    /// Show the launcher (session keeps running behind it).
    pub home: bool,
    /// Back to the running view from the launcher.
    pub back_to_session: bool,
    /// Stop the core and return to the launcher.
    pub stop_session: bool,
    /// Core controls changed: restart core to apply.
    pub apply_core_controls: bool,
    /// Log level changed in the GUI.
    pub log_level: Option<Level>,
    /// Export console lines to this path.
    pub export_console: Option<String>,
    // --- B v2 slice 2 ---
    pub apply_profile: Option<SessionProfile>,
    pub open_file: bool,
    /// Zoom mode changed: resize window to guest x factor.
    pub zoom_changed: bool,
    /// Toggle mouse/keyboard capture grab.
    pub capture_toggle: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Launcher,
    Running,
}

/// One stats sample for the sparklines.
#[derive(Clone, Copy)]
struct Sample {
    fps: f64,
    frame_ms: f64,
    core_pct: f64,
    latency_ms: f64,
}

pub struct Chrome {
    ctx: egui::Context,
    state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    pub visible: bool,
    pub filter: String,
    pub paused: bool,
    pub settings: Settings,
    pub boards: Vec<String>,
    pub firmware_files: Vec<String>,
    pub snapshot: Arc<Mutex<Settings>>,
    console_cache: Vec<String>,
    console_cache_lower: Vec<String>,
    pub status: String,
    pub capturing: Option<BindingAction>,
    pub settings_dirty: bool,
    scaling_dirty: bool,
    repaint_deadline: Arc<Mutex<Option<Instant>>>,
    // --- B v2 slice 1 ---
    pub screen: Screen,
    /// True once a session has been launched this run (the
    /// launcher's "back to session" affordance).
    pub has_session: bool,
    /// Core-died banner text (exit status), set by app.rs.
    pub core_died: Option<String>,
    /// Dismissible error banner, set by app.rs / actions.
    pub error_banner: Option<String>,
    library_cache: Vec<FirmwareInfo>,
    library_dirty: bool,
    stats: VecDeque<Sample>,
    last_sample: Instant,
    console_level: Option<Level>,
    applied_theme: Option<Theme>,
    // --- B v2 slice 2 ---
    pub palette_open: bool,
    palette_filter: String,
    palette_sel: usize,
    pub shortcuts_open: bool,
    profile_name_input: String,
}

pub struct ChromeFrame {
    pub actions: ChromeActions,
    pub paint_jobs: Vec<egui::ClippedPrimitive>,
    pub screen_descriptor: egui_wgpu::ScreenDescriptor,
}

impl Chrome {
    pub fn new(
        window: &winit::window::Window,
        pixels: &crate::surface::Pixels,
        settings: Settings,
        boards: Vec<String>,
        firmware_files: Vec<String>,
        snapshot: Arc<Mutex<Settings>>,
    ) -> Self {
        let ctx = egui::Context::default();
        let state = egui_winit::State::new(
            ctx.clone(),
            egui::ViewportId::ROOT,
            window,
            Some(window.scale_factor() as f32),
            None,
            Some(8192),
        );
        let renderer = egui_wgpu::Renderer::new(
            pixels.device(),
            pixels.surface_texture_format(),
            egui_wgpu::RendererOptions::default(),
        );
        let repaint_deadline = Arc::new(Mutex::new(None::<Instant>));
        let deadline_in = repaint_deadline.clone();
        ctx.set_request_repaint_callback(move |info| {
            if let Ok(mut d) = deadline_in.lock() {
                *d = Some(Instant::now() + info.delay);
            }
        });
        Self {
            ctx,
            state,
            renderer,
            visible: true,
            filter: String::new(),
            paused: false,
            settings,
            boards,
            firmware_files,
            snapshot,
            console_cache: Vec::new(),
            console_cache_lower: Vec::new(),
            status: String::new(),
            capturing: None,
            settings_dirty: false,
            scaling_dirty: false,
            repaint_deadline,
            screen: Screen::Running,
            has_session: false,
            core_died: None,
            error_banner: None,
            library_cache: Vec::new(),
            library_dirty: true,
            stats: VecDeque::new(),
            last_sample: Instant::now(),
            console_level: None,
            applied_theme: None,
            palette_open: false,
            palette_filter: String::new(),
            palette_sel: 0,
            shortcuts_open: false,
            profile_name_input: String::new(),
        }
    }

    pub fn on_window_event(
        &mut self,
        window: &winit::window::Window,
        event: &winit::event::WindowEvent,
    ) -> egui_winit::EventResponse {
        self.state.on_window_event(window, event)
    }
    pub fn needs_repaint(&self) -> bool {
        self.ctx.has_requested_repaint()
    }
    pub fn pointer_over_egui(&self) -> bool {
        self.ctx.is_pointer_over_egui()
    }
    pub fn pointer_latest_pos(&self, scale_factor: f64) -> Option<(f64, f64)> {
        self.ctx
            .pointer_latest_pos()
            .map(|p| (p.x as f64 * scale_factor, p.y as f64 * scale_factor))
    }
    pub fn text_edit_focused(&self) -> bool {
        self.ctx.text_edit_focused()
    }
    pub fn take_repaint_deadline(&self) -> Option<Instant> {
        self.repaint_deadline.lock().ok().and_then(|mut d| d.take())
    }
    pub fn take_scaling_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.scaling_dirty, false)
    }
    pub fn invalidate_library(&mut self) {
        self.library_dirty = true;
    }

    pub fn capture_key(&mut self, code: winit::keyboard::KeyCode) -> bool {
        match self.capturing.take() {
            Some(action) => {
                if self.settings.keys.set(action, code) {
                    self.settings_dirty = true;
                    let conflicts = self.settings.keys.conflicts();
                    if let Some((a, b)) = conflicts.first() {
                        self.status = format!(
                            "warning: {} and {} share key {} — only the first will fire",
                            a.label(),
                            b.label(),
                            self.settings.keys.short_name(*a)
                        );
                    }
                } else {
                    self.status = format!(
                        "{code:?} cannot be bound (letters, digits, F1-F12 and common control keys only); {} unchanged",
                        action.label()
                    );
                }
                true
            }
            None => false,
        }
    }
    pub fn cancel_capture(&mut self) {
        self.capturing = None;
    }

    fn apply_theme(&mut self) {
        if self.applied_theme == Some(self.settings.theme) {
            return;
        }
        self.applied_theme = Some(self.settings.theme);
        let mut visuals = match self.settings.theme {
            Theme::Dark => egui::Visuals::dark(),
            Theme::Light => egui::Visuals::light(),
        };
        // Polish pass: rounder corners, clearer selection.
        visuals.window_corner_radius = 8.0.into();
        visuals.widgets.noninteractive.corner_radius = 6.0.into();
        visuals.widgets.inactive.corner_radius = 6.0.into();
        visuals.widgets.hovered.corner_radius = 6.0.into();
        visuals.widgets.active.corner_radius = 6.0.into();
        let egui_theme = match self.settings.theme {
            Theme::Dark => egui::Theme::Dark,
            Theme::Light => egui::Theme::Light,
        };
        self.ctx.set_theme(egui_theme);
        self.ctx.set_visuals_of(egui_theme, visuals);
        let mut style = (*self.ctx.style_of(egui_theme)).clone();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        use egui::{FontFamily, FontId, TextStyle};
        style.text_styles = [
            (
                TextStyle::Heading,
                FontId::new(20.0, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(14.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(14.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Small,
                FontId::new(12.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(12.5, FontFamily::Monospace),
            ),
        ]
        .into();
        self.ctx.set_style_of(egui_theme, style);
    }

    fn refresh_library(&mut self) {
        if self.library_dirty {
            self.library_cache = library::scan_library(&self.firmware_files, &self.settings);
            self.library_dirty = false;
        }
    }

    /// Refresh the cached console lines if new ones arrived.
    /// Called on every chrome pass, console drawer open or
    /// not: the dirty flag is also the event loop's wakeup
    /// signal (app.rs AboutToWait/on_redraw), and when this
    /// only ran inside `console_ui` a closed drawer left the
    /// flag set forever after the first line — AboutToWait
    /// requested a redraw every loop iteration, on_redraw
    /// dropped it as throttled, and the loop spun at
    /// thousands of redraws/s for ~59 actual passes/s
    /// (HP muse profile 2026-12-25).
    fn refresh_console_cache(&mut self, console: &ConsoleLog) {
        if console.take_dirty() || self.console_cache.is_empty() {
            self.console_cache = console.snapshot();
            self.console_cache_lower = self
                .console_cache
                .iter()
                .map(|l| l.to_lowercase())
                .collect();
        }
    }

    pub fn frame(
        &mut self,
        window: &winit::window::Window,
        pixels: &crate::surface::Pixels,
        hud: &HudData,
        console: &ConsoleLog,
    ) -> Option<ChromeFrame> {
        if !self.visible {
            return None;
        }
        self.apply_theme();
        self.refresh_console_cache(console);
        // Stats sampling ~4/s for sparklines.
        if self.last_sample.elapsed() >= std::time::Duration::from_millis(250) {
            self.last_sample = Instant::now();
            let frame_ms = if hud.fps_instant > 0.0 {
                1000.0 / hud.fps_instant
            } else {
                0.0
            };
            self.stats.push_back(Sample {
                fps: hud.fps_instant,
                frame_ms,
                core_pct: hud.core_speed_pct,
                latency_ms: hud.latency_last_ms,
            });
            while self.stats.len() > 240 {
                self.stats.pop_front();
            }
        }
        let raw_input = self.state.take_egui_input(window);
        let mut actions = ChromeActions::default();
        let ctx = self.ctx.clone();
        // Ctrl/Cmd-K opens the command palette (egui sees the
        // chord; app.rs handles it too when chrome is hidden).
        if ctx.input(|i| i.key_pressed(egui::Key::K) && (i.modifiers.command || i.modifiers.ctrl)) {
            self.palette_open = !self.palette_open;
            self.palette_filter.clear();
            self.palette_sel = 0;
        }
        let full_output = ctx.run_ui(raw_input, |ui| {
            match self.screen {
                Screen::Launcher => self.launcher_ui(ui, &mut actions),
                Screen::Running => self.running_ui(ui, window, hud, console, &mut actions),
            }
            if self.palette_open {
                self.palette_ui(ui, &mut actions);
            }
            if self.shortcuts_open {
                self.shortcuts_ui(ui);
            }
        });
        if let Ok(mut snap) = self.snapshot.lock() {
            *snap = self.settings.clone();
        }
        self.state
            .handle_platform_output(window, full_output.platform_output);
        let pixels_per_point = full_output.pixels_per_point;
        for (id, delta) in &full_output.textures_delta.set {
            self.renderer
                .update_texture(pixels.device(), pixels.queue(), *id, delta);
        }
        for id in &full_output.textures_delta.free {
            self.renderer.free_texture(id);
        }
        let paint_jobs = self.ctx.tessellate(full_output.shapes, pixels_per_point);
        let size = window.inner_size();
        let screen_descriptor = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [size.width, size.height],
            pixels_per_point,
        };
        let mut encoder = pixels.device().create_command_encoder(
            &crate::surface::wgpu::CommandEncoderDescriptor {
                label: Some("egui_upload"),
            },
        );
        let cbs = self.renderer.update_buffers(
            pixels.device(),
            pixels.queue(),
            &mut encoder,
            &paint_jobs,
            &screen_descriptor,
        );
        if !cbs.is_empty() {
            log_warn!(
                "gui: egui update_buffers returned {} command buffer(s); submitting them",
                cbs.len()
            );
        }
        pixels
            .queue()
            .submit(cbs.into_iter().chain(std::iter::once(encoder.finish())));
        Some(ChromeFrame {
            actions,
            paint_jobs,
            screen_descriptor,
        })
    }

    fn launcher_ui(&mut self, ui: &mut egui::Ui, actions: &mut ChromeActions) {
        self.refresh_library();
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("esp-emu");
                    ui.label("launcher");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        theme_toggle(ui, &mut self.settings.theme);
                        if self.has_session && ui.button("← Back to session").clicked() {
                            actions.back_to_session = true;
                        }
                    });
                });
                if let Some(err) = self.error_banner.clone() {
                    banner(ui, egui::Color32::from_rgb(140, 40, 40), &err, |ui| {
                        if ui.button("Dismiss").clicked() {
                            self.error_banner = None;
                        }
                    });
                }
                ui.add_space(6.0);
                // Resume last session.
                if let Some(r) = self.settings.recents.first().cloned() {
                    ui.horizontal(|ui| {
                        if ui
                            .button(format!("▶ Resume {}", short_name(&r.firmware)))
                            .clicked()
                        {
                            actions.launch =
                                Some((r.firmware.clone(), r.board.clone(), r.chip.clone()));
                        }
                        ui.label(format!(
                            "last run {} · {}",
                            library::fmt_unix(r.last_run_unix),
                            speed_label(r.measured_speed_pct)
                        ));
                    });
                    ui.add_space(4.0);
                }
                // Board cards.
                ui.label(egui::RichText::new("Boards").strong());
                ui.horizontal_wrapped(|ui| {
                    for card in BOARD_CARDS {
                        let fw = self
                            .library_cache
                            .iter()
                            .find(|f| f.name.to_lowercase().contains(card.firmware_hint))
                            .map(|f| f.path.clone());
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.set_width(330.0);
                            ui.vertical(|ui| {
                                ui.label(egui::RichText::new(card.name).strong());
                                ui.label(format!("{} · {}", card.chip, card.geometry));
                                ui.label(format!("touch {} · {}", card.touch, card.measured));
                                match &fw {
                                    Some(path) => {
                                        ui.label(short_name(path));
                                        if ui.button("Launch").clicked() {
                                            actions.launch = Some((
                                                path.clone(),
                                                card.board.to_string(),
                                                card.chip.to_string(),
                                            ));
                                        }
                                    }
                                    None => {
                                        ui.label("no matching .bin found — drop one in");
                                    }
                                }
                            });
                        });
                    }
                });
                ui.add_space(8.0);
                ui.label("Drop a .bin anywhere in the window to add it (chip auto-detected).");
                ui.add_space(8.0);
                // Recents.
                if !self.settings.recents.is_empty() {
                    ui.label(egui::RichText::new("Recent sessions").strong());
                    for r in self.settings.recents.clone() {
                        ui.horizontal(|ui| {
                            if ui.button("Launch").clicked() {
                                actions.launch =
                                    Some((r.firmware.clone(), r.board.clone(), r.chip.clone()));
                            }
                            ui.label(short_name(&r.firmware));
                            ui.label(format!(
                                "{} · {} · {}",
                                r.chip,
                                library::fmt_unix(r.last_run_unix),
                                speed_label(r.measured_speed_pct)
                            ));
                        });
                    }
                    ui.add_space(8.0);
                }
                // Firmware library table.
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Firmware library").strong());
                    if ui.button("Rescan").clicked() {
                        self.boards = discover_boards();
                        self.firmware_files = discover_firmware();
                        self.library_dirty = true;
                    }
                });
                egui::Grid::new("fw-library")
                    .striped(true)
                    .num_columns(8)
                    .show(ui, |ui| {
                        for h in [
                            "", "Firmware", "Chip", "Size", "SHA-256", "Last run", "Speed",
                            "Profile",
                        ] {
                            ui.label(egui::RichText::new(h).strong());
                        }
                        ui.end_row();
                        for f in self.library_cache.clone() {
                            if ui.button("Launch").clicked() {
                                let (chip, board) = library::preset_for(&f.path);
                                actions.launch = Some((f.path.clone(), board, chip));
                            }
                            ui.label(&f.name).on_hover_text(&f.path);
                            ui.label(&f.chip);
                            ui.label(library::fmt_size(f.size));
                            ui.monospace(&f.sha256[..12.min(f.sha256.len())])
                                .on_hover_text(&f.sha256);
                            ui.label(library::fmt_unix(f.last_run_unix));
                            ui.label(speed_label(f.measured_speed_pct));
                            ui.label(&f.profile);
                            ui.end_row();
                        }
                    });
                if self.library_cache.is_empty() {
                    ui.label("No .bin files discovered in the launch directory.");
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Open .bin file…").clicked() {
                        actions.open_file = true;
                    }
                    if ui.button("Command palette (Ctrl-K)").clicked() {
                        self.palette_open = true;
                    }
                    if ui.button("Shortcuts").clicked() {
                        self.shortcuts_open = true;
                    }
                });
                ui.add_space(8.0);
                self.profiles_ui(ui, actions);
                ui.add_space(8.0);
                self.core_controls_ui(ui, actions);
                if !self.status.is_empty() {
                    ui.label(&self.status);
                }
            });
        });
    }

    fn core_controls_ui(&mut self, ui: &mut egui::Ui, actions: &mut ChromeActions) {
        ui.label(egui::RichText::new("Core controls").strong());
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.settings.jit, "JIT");
            ui.checkbox(&mut self.settings.pacing, "Real-time pacing");
            ui.label("Speed limit ×");
            ui.add(
                egui::DragValue::new(&mut self.settings.speed_limit)
                    .range(0.1..=8.0)
                    .speed(0.05),
            );
            if ui.button("Apply (restart core)").clicked() {
                actions.apply_core_controls = true;
            }
        });
        ui.label("JIT off = interpreter oracle (RV32_JIT=0 / XTENSA_JIT=0 via the bridge). Pacing/speed apply via the bridge; closed core ignores them.");
    }

    fn running_ui(
        &mut self,
        ui: &mut egui::Ui,
        window: &winit::window::Window,
        hud: &HudData,
        console: &ConsoleLog,
        actions: &mut ChromeActions,
    ) {
        // Toolbar.
        egui::Panel::top("chrome-top").show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("⌂ Home").clicked() {
                    actions.home = true;
                }
                ui.separator();
                if ui
                    .button("Reset")
                    .on_hover_text("Full core restart")
                    .clicked()
                {
                    actions.reset = true;
                }
                if ui.button("Guest reset").clicked() {
                    actions.guest_reset = true;
                }
                let pause_label = if self.paused {
                    "▶ Resume"
                } else {
                    "⏸ Pause"
                };
                if ui.button(pause_label).clicked() {
                    actions.pause_toggle = true;
                }
                if ui.button("Screenshot").clicked() {
                    actions.screenshot = true;
                }
                ui.separator();
                ui.toggle_value(&mut self.settings.drawer_open, "Session");
                ui.toggle_value(&mut self.settings.console_open, "Console");
                ui.toggle_value(&mut self.settings.stats_open, "Stats");
                ui.toggle_value(&mut self.settings.peripherals_open, "Peripherals");
                if ui
                    .button("⌘K")
                    .on_hover_text("Command palette (Ctrl/Cmd-K)")
                    .clicked()
                {
                    self.palette_open = true;
                }
                ui.separator();
                theme_toggle(ui, &mut self.settings.theme);
                if ui
                    .button(format!(
                        "Hide ({})",
                        self.settings.keys.short_name(BindingAction::HideChrome)
                    ))
                    .clicked()
                {
                    actions.hide = true;
                }
                if ui
                    .button("Stop")
                    .on_hover_text("Stop core, back to launcher")
                    .clicked()
                {
                    actions.stop_session = true;
                }
            });
            // Banners.
            if let Some(died) = self.core_died.clone() {
                banner(
                    ui,
                    egui::Color32::from_rgb(140, 40, 40),
                    &format!("Core died: {died}"),
                    |ui| {
                        if ui.button("Restart core").clicked() {
                            actions.reset = true;
                        }
                        if ui.button("Export log").clicked() {
                            actions.export_console = Some("esp-emu-console-export.log".into());
                        }
                        if ui.button("Home").clicked() {
                            actions.home = true;
                        }
                    },
                );
            } else if self.paused {
                banner(
                    ui,
                    egui::Color32::from_rgb(140, 110, 30),
                    &format!(
                        "Paused — {} input event(s) held, delivered on resume",
                        hud.held_now
                    ),
                    |ui| {
                        if ui.button("Resume").clicked() {
                            actions.pause_toggle = true;
                        }
                    },
                );
            }
            if let Some(err) = self.error_banner.clone() {
                banner(ui, egui::Color32::from_rgb(140, 40, 40), &err, |ui| {
                    if ui.button("Dismiss").clicked() {
                        self.error_banner = None;
                    }
                });
            }
        });
        // Status bar.
        egui::Panel::bottom("chrome-status").show(ui, |ui| {
            ui.horizontal(|ui| {
                let (dot, label) = match hud.state.as_str() {
                    "running" => (egui::Color32::from_rgb(60, 180, 80), "running"),
                    "paused" => (egui::Color32::from_rgb(220, 170, 40), "paused"),
                    "core died" => (egui::Color32::from_rgb(220, 60, 60), "core died"),
                    _ => (egui::Color32::GRAY, hud.state.as_str()),
                };
                ui.colored_label(dot, "●");
                ui.label(label);
                ui.separator();
                ui.label(format!(
                    "{:.1} fps · recv {} · pres {} · coal {}",
                    hud.fps_instant,
                    hud.frames_received,
                    hud.frames_presented,
                    hud.frames_coalesced
                ));
                ui.separator();
                ui.label(format!(
                    "{}×{} {}",
                    hud.geometry.0, hud.geometry.1, hud.format
                ));
                ui.separator();
                ui.label(format!(
                    "core ~{:.0}% · gui ~{:.1}% · input ack {} err {}",
                    hud.core_speed_pct, hud.gui_cpu_pct, hud.input_acked, hud.input_errors
                ));
                if hud.latency_samples > 0 {
                    ui.separator();
                    ui.label(format!("ack {:.1} ms", hud.latency_avg_ms));
                }
                ui.separator();
                ui.label(format!(
                    "{}{}",
                    self.settings.capture_mode.label(),
                    if hud.capture_active { " ●" } else { "" }
                ));
                if !hud.parts.is_empty() {
                    let names: Vec<&str> = hud.parts.iter().map(|(n, _)| n.as_str()).collect();
                    ui.separator();
                    ui.label(format!("parts: {}", names.join(", ")));
                }
            });
        });
        // Session drawer (left, closed by default = full-bleed).
        if self.settings.drawer_open {
            egui::Panel::left("chrome-session")
                .resizable(true)
                .default_size(320.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        self.session_ui(ui, window, hud, actions);
                    });
                });
        }
        // Stats drawer (right).
        if self.settings.stats_open {
            egui::Panel::right("chrome-stats")
                .resizable(true)
                .default_size(260.0)
                .show(ui, |ui| {
                    ui.heading("Live stats");
                    sparkline(
                        ui,
                        "fps",
                        &self.stats.iter().map(|s| s.fps).collect::<Vec<_>>(),
                        hud.fps_instant,
                    );
                    sparkline(
                        ui,
                        "frame ms",
                        &self.stats.iter().map(|s| s.frame_ms).collect::<Vec<_>>(),
                        self.stats.back().map(|s| s.frame_ms).unwrap_or(0.0),
                    );
                    sparkline(
                        ui,
                        "core %",
                        &self.stats.iter().map(|s| s.core_pct).collect::<Vec<_>>(),
                        hud.core_speed_pct,
                    );
                    ui.label(format!("avg fps {:.2}", hud.fps));
                    ui.label(format!(
                        "identity: pres {} + coal {} vs recv {}",
                        hud.frames_presented, hud.frames_coalesced, hud.frames_received
                    ));
                    sparkline(
                        ui,
                        "ack ms",
                        &self.stats.iter().map(|s| s.latency_ms).collect::<Vec<_>>(),
                        hud.latency_last_ms,
                    );
                    ui.label(format!(
                        "ack latency avg {:.2} ms · max {:.2} · {} samples",
                        hud.latency_avg_ms, hud.latency_max_ms, hud.latency_samples
                    ));
                    ui.label(format!("held input now: {}", hud.held_now));
                });
        }
        // Peripherals panel (right, slice 2).
        if self.settings.peripherals_open {
            egui::Panel::right("chrome-peripherals")
                .resizable(true)
                .default_size(300.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        self.peripherals_ui(ui, hud);
                    });
                });
        }
        self.overlay_ui(ui, window, hud);
        // Console drawer (bottom, above status bar).
        if self.settings.console_open {
            egui::Panel::bottom("chrome-console")
                .resizable(true)
                .default_size(200.0)
                .show(ui, |ui| {
                    self.console_ui(ui, console, actions);
                });
        }
    }

    fn session_ui(
        &mut self,
        ui: &mut egui::Ui,
        window: &winit::window::Window,
        hud: &HudData,
        actions: &mut ChromeActions,
    ) {
        ui.heading("Session");
        ui.label("Firmware (.bin):");
        if ui
            .text_edit_singleline(&mut self.settings.firmware)
            .changed()
        {
            self.settings_dirty = true;
        }
        let fw_before = self.settings.firmware.clone();
        if !self.firmware_files.is_empty() {
            egui::ComboBox::from_id_salt("firmware-picker")
                .selected_text("Pick a discovered .bin…")
                .show_ui(ui, |ui| {
                    for f in self.firmware_files.clone() {
                        ui.selectable_value(&mut self.settings.firmware, f.clone(), f.as_str());
                    }
                });
        }
        if let Some(chip) = library::detect_chip(std::path::Path::new(&self.settings.firmware)) {
            ui.label(format!("detected chip: {chip}"));
        }
        let bd_before = self.settings.board.clone();
        ui.label("Board (board.json):");
        egui::ComboBox::from_id_salt("board-picker")
            .selected_text(self.settings.board.as_str())
            .show_ui(ui, |ui| {
                for b in self.boards.clone() {
                    ui.selectable_value(&mut self.settings.board, b.clone(), b.as_str());
                }
            });
        if self.settings.firmware != fw_before || self.settings.board != bd_before {
            self.settings_dirty = true;
        }
        ui.horizontal(|ui| {
            if ui.button("Apply & restart").clicked() {
                actions.apply_session = true;
            }
            if ui.button("Rescan").clicked() {
                self.boards = discover_boards();
                self.firmware_files = discover_firmware();
                self.library_dirty = true;
            }
        });
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
        ui.separator();
        self.profiles_ui(ui, actions);
        ui.separator();
        ui.label(egui::RichText::new("Capture / zoom / overlay").strong());
        ui.horizontal(|ui| {
            for mode in [
                CaptureMode::Touch,
                CaptureMode::Mouse,
                CaptureMode::Keyboard,
            ] {
                if ui
                    .selectable_label(self.settings.capture_mode == mode, mode.label())
                    .clicked()
                {
                    self.settings.capture_mode = mode;
                }
            }
            if self.settings.capture_mode != CaptureMode::Touch
                && ui.button("Grab / release (Esc)").clicked()
            {
                actions.capture_toggle = true;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Zoom:");
            for zm in [ZoomMode::Fit, ZoomMode::OneToOne, ZoomMode::TwoToOne] {
                if ui
                    .selectable_label(self.settings.zoom_mode == zm, zm.label())
                    .clicked()
                {
                    self.settings.zoom_mode = zm;
                    actions.zoom_changed = true;
                }
            }
            ui.toggle_value(&mut self.settings.pixel_grid, "Pixel grid");
            ui.toggle_value(&mut self.settings.touch_viz, "Touch viz");
        });
        ui.horizontal(|ui| {
            if ui.button("Open .bin file…").clicked() {
                actions.open_file = true;
            }
            if ui.button("Shortcuts").clicked() {
                self.shortcuts_open = true;
            }
        });
        ui.separator();
        self.core_controls_ui(ui, actions);
        ui.separator();
        egui::CollapsingHeader::new("Settings")
            .default_open(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Theme:");
                    theme_toggle(ui, &mut self.settings.theme);
                });
                ui.label("Display scaling:");
                let before = self.settings.scaling;
                egui::ComboBox::from_id_salt("scaling-picker")
                    .selected_text(self.settings.scaling.label())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.settings.scaling,
                            Scaling::Nearest,
                            Scaling::Nearest.label(),
                        );
                        ui.selectable_value(
                            &mut self.settings.scaling,
                            Scaling::Linear,
                            Scaling::Linear.label(),
                        );
                    });
                if self.settings.scaling != before {
                    self.scaling_dirty = true;
                    self.settings_dirty = true;
                }
                let ws = window.inner_size();
                let (lw, lh) =
                    crate::settings::logical_size(ws.width, ws.height, window.scale_factor());
                ui.label(format!("Window now: {lw}×{lh} logical px (saved on exit)"));
                ui.horizontal(|ui| {
                    ui.label("Zoom:");
                    if ui
                        .add(
                            egui::DragValue::new(&mut self.settings.window_scale)
                                .range(0.25..=4.0)
                                .speed(0.05),
                        )
                        .changed()
                    {
                        self.settings.window_scale = self.settings.window_scale.clamp(0.25, 4.0);
                        self.settings_dirty = true;
                    }
                    if ui.button("Fit window to guest").clicked() {
                        actions.fit_window = true;
                    }
                });
                ui.label("Key bindings (click to rebind; Esc cancels):");
                for action in BindingAction::all() {
                    ui.horizontal(|ui| {
                        ui.label(action.label());
                        let capturing_this = self.capturing == Some(action);
                        let btn_label = if capturing_this {
                            "press a key…".to_string()
                        } else {
                            self.settings.keys.name(action).to_string()
                        };
                        if ui.button(btn_label).clicked() {
                            self.capturing = Some(action);
                        }
                    });
                }
                ui.horizontal(|ui| {
                    if ui.button("Save settings").clicked() {
                        actions.save_settings = true;
                    }
                    if ui.button("Reset to defaults").clicked() {
                        let firmware = std::mem::take(&mut self.settings.firmware);
                        let board = std::mem::take(&mut self.settings.board);
                        let recents = std::mem::take(&mut self.settings.recents);
                        let lib = std::mem::take(&mut self.settings.library);
                        self.settings = Settings::default();
                        self.settings.firmware = firmware;
                        self.settings.board = board;
                        self.settings.recents = recents;
                        self.settings.library = lib;
                        self.scaling_dirty = true;
                        self.settings_dirty = true;
                    }
                });
                if self.settings_dirty {
                    ui.label("Unsaved changes — press Save settings.");
                } else {
                    ui.label(format!(
                        "Saved to {}",
                        crate::settings::config_path().display()
                    ));
                }
            });
        ui.separator();
        ui.heading("Parts");
        if hud.parts.is_empty() {
            ui.label("(no part states yet — queried every 2 s)");
        } else {
            for (name, state) in &hud.parts {
                ui.label(format!("{name}: {state}"));
            }
        }
    }

    /// Command palette (Ctrl/Cmd-K): filter + arrow/enter/click.
    fn palette_ui(&mut self, ui: &mut egui::Ui, actions: &mut ChromeActions) {
        let cmds = self.palette_commands();
        let filter = self.palette_filter.to_lowercase();
        let shown: Vec<usize> = cmds
            .iter()
            .enumerate()
            .filter(|(_, (name, _))| filter.is_empty() || name.to_lowercase().contains(&filter))
            .map(|(i, _)| i)
            .collect();
        if self.palette_sel >= shown.len() {
            self.palette_sel = shown.len().saturating_sub(1);
        }
        let mut run: Option<usize> = None;
        let (down, up, enter, esc) = ui.ctx().input(|i| {
            (
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if esc {
            self.palette_open = false;
            return;
        }
        if down && !shown.is_empty() {
            self.palette_sel = (self.palette_sel + 1) % shown.len();
        }
        if up && !shown.is_empty() {
            self.palette_sel = (self.palette_sel + shown.len() - 1) % shown.len();
        }
        if enter {
            run = shown.get(self.palette_sel).copied();
        }
        egui::Window::new("Command palette")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 60.0])
            .show(ui.ctx(), |ui| {
                ui.set_width(460.0);
                let resp = ui.text_edit_singleline(&mut self.palette_filter);
                resp.request_focus();
                if resp.changed() {
                    self.palette_sel = 0;
                }
                egui::ScrollArea::vertical()
                    .max_height(360.0)
                    .show(ui, |ui| {
                        for (row, &ci) in shown.iter().enumerate() {
                            let (name, hint) = &cmds[ci];
                            let label = if hint.is_empty() {
                                name.clone()
                            } else {
                                format!("{name}    {hint}")
                            };
                            if ui
                                .selectable_label(row == self.palette_sel, label)
                                .clicked()
                            {
                                run = Some(ci);
                            }
                        }
                        if shown.is_empty() {
                            ui.label("No matching command");
                        }
                    });
                ui.label("↑↓ select · Enter run · Esc close");
            });
        if let Some(ci) = run {
            self.palette_open = false;
            self.run_palette_command(ci, actions);
        }
    }

    fn palette_commands(&self) -> Vec<(String, String)> {
        let k = &self.settings.keys;
        let mut v: Vec<(String, String)> = vec![
            ("Home (launcher)".into(), "".into()),
            ("Back to session".into(), "".into()),
            ("Stop core".into(), "".into()),
            (
                "Reset (full restart)".into(),
                k.short_name(BindingAction::FullReset).into(),
            ),
            (
                "Guest reset".into(),
                k.short_name(BindingAction::GuestReset).into(),
            ),
            (
                "Pause / resume".into(),
                k.short_name(BindingAction::Pause).into(),
            ),
            (
                "Screenshot".into(),
                k.short_name(BindingAction::Screenshot).into(),
            ),
            (
                "Hide chrome".into(),
                k.short_name(BindingAction::HideChrome).into(),
            ),
            (
                "Fit window to guest".into(),
                k.short_name(BindingAction::FitWindow).into(),
            ),
            ("Zoom fit".into(), "".into()),
            ("Zoom 1:1".into(), "".into()),
            ("Zoom 2:1".into(), "".into()),
            ("Toggle pixel grid".into(), "".into()),
            ("Toggle touch visualization".into(), "".into()),
            ("Toggle session drawer".into(), "".into()),
            ("Toggle console drawer".into(), "".into()),
            ("Toggle stats drawer".into(), "".into()),
            ("Toggle peripherals panel".into(), "".into()),
            ("Toggle theme".into(), "".into()),
            ("Capture: touch".into(), "".into()),
            ("Capture: mouse".into(), "Esc releases".into()),
            ("Capture: keyboard".into(), "Esc releases".into()),
            ("Open .bin file…".into(), "".into()),
            ("Export console".into(), "".into()),
            ("Keyboard shortcuts".into(), "".into()),
        ];
        for p in SessionProfile::builtins()
            .iter()
            .chain(self.settings.profiles.iter())
        {
            v.push((format!("Profile: {}", p.name), "".into()));
        }
        v
    }

    fn run_palette_command(&mut self, idx: usize, actions: &mut ChromeActions) {
        match idx {
            0 => actions.home = true,
            1 => actions.back_to_session = true,
            2 => actions.stop_session = true,
            3 => actions.reset = true,
            4 => actions.guest_reset = true,
            5 => actions.pause_toggle = true,
            6 => actions.screenshot = true,
            7 => actions.hide = true,
            8 => actions.fit_window = true,
            9 => {
                self.settings.zoom_mode = ZoomMode::Fit;
                actions.zoom_changed = true;
            }
            10 => {
                self.settings.zoom_mode = ZoomMode::OneToOne;
                actions.zoom_changed = true;
            }
            11 => {
                self.settings.zoom_mode = ZoomMode::TwoToOne;
                actions.zoom_changed = true;
            }
            12 => self.settings.pixel_grid = !self.settings.pixel_grid,
            13 => self.settings.touch_viz = !self.settings.touch_viz,
            14 => self.settings.drawer_open = !self.settings.drawer_open,
            15 => self.settings.console_open = !self.settings.console_open,
            16 => self.settings.stats_open = !self.settings.stats_open,
            17 => self.settings.peripherals_open = !self.settings.peripherals_open,
            18 => {
                self.settings.theme = match self.settings.theme {
                    Theme::Dark => Theme::Light,
                    Theme::Light => Theme::Dark,
                }
            }
            19 => self.settings.capture_mode = CaptureMode::Touch,
            20 => {
                self.settings.capture_mode = CaptureMode::Mouse;
                actions.capture_toggle = true;
            }
            21 => {
                self.settings.capture_mode = CaptureMode::Keyboard;
                actions.capture_toggle = true;
            }
            22 => actions.open_file = true,
            23 => actions.export_console = Some("esp-emu-console-export.log".into()),
            24 => self.shortcuts_open = true,
            _ => {
                let profiles: Vec<SessionProfile> = SessionProfile::builtins()
                    .into_iter()
                    .chain(self.settings.profiles.iter().cloned())
                    .collect();
                if let Some(p) = profiles.get(idx - 25) {
                    actions.apply_profile = Some(p.clone());
                }
            }
        }
    }

    fn shortcuts_ui(&mut self, ui: &mut egui::Ui) {
        let mut open = self.shortcuts_open;
        egui::Window::new("Keyboard shortcuts")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ui.ctx(), |ui| {
                ui.set_width(420.0);
                egui::Grid::new("shortcuts")
                    .striped(true)
                    .num_columns(2)
                    .show(ui, |ui| {
                        for action in BindingAction::all() {
                            ui.label(action.label());
                            ui.monospace(self.settings.keys.name(action));
                            ui.end_row();
                        }
                        for (label, key) in [
                            ("Command palette", "Ctrl/Cmd-K"),
                            ("Release mouse/keyboard capture", "Esc"),
                            ("Keyboard capture: move finger", "Arrow keys"),
                            ("Keyboard capture: tap", "Space / Enter"),
                            ("Palette: select / run / close", "↑↓ / Enter / Esc"),
                        ] {
                            ui.label(label);
                            ui.monospace(key);
                            ui.end_row();
                        }
                    });
                ui.label("Bindings are rebindable in Session → Settings.");
            });
        self.shortcuts_open = open;
    }

    /// Session profiles: builtins + user, apply/save/delete.
    fn profiles_ui(&mut self, ui: &mut egui::Ui, actions: &mut ChromeActions) {
        ui.label(egui::RichText::new("Session profiles").strong());
        if !self.settings.active_profile.is_empty() {
            ui.label(format!("active: {}", self.settings.active_profile));
        }
        ui.horizontal_wrapped(|ui| {
            for p in SessionProfile::builtins() {
                if ui.button(&p.name).clicked() {
                    actions.apply_profile = Some(p);
                }
            }
        });
        let mut delete: Option<usize> = None;
        for (i, p) in self.settings.profiles.clone().iter().enumerate() {
            ui.horizontal(|ui| {
                if ui.button(format!("▶ {}", p.name)).clicked() {
                    actions.apply_profile = Some(p.clone());
                }
                if ui
                    .small_button("✕")
                    .on_hover_text("Delete profile")
                    .clicked()
                {
                    delete = Some(i);
                }
                if !p.firmware.is_empty() {
                    ui.label(short_name(&p.firmware));
                }
            });
        }
        if let Some(i) = delete {
            self.settings.profiles.remove(i);
            self.settings_dirty = true;
        }
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.profile_name_input)
                .on_hover_text("New profile name");
            if ui.button("Save current as profile").clicked() {
                let name = self.profile_name_input.trim().to_string();
                if name.is_empty() {
                    self.status = "profile name is empty".to_string();
                } else {
                    self.settings.profiles.retain(|p| p.name != name);
                    let prof = SessionProfile::from_settings(&name, &self.settings);
                    self.settings.profiles.push(prof);
                    self.settings.active_profile = name;
                    self.profile_name_input.clear();
                    self.settings_dirty = true;
                    self.status = "profile saved (Save settings to persist)".to_string();
                }
            }
        });
    }

    /// Peripherals panel: display, GT911/touch, parts detail,
    /// input latency. Part states are the control-tcp
    /// `part NAME state` lines, refreshed every 2 s.
    fn peripherals_ui(&mut self, ui: &mut egui::Ui, hud: &HudData) {
        ui.heading("Peripherals");
        ui.label(egui::RichText::new("Display").strong());
        ui.label(format!(
            "{}×{} {} · {:.1} fps instant · avg {:.2}",
            hud.geometry.0, hud.geometry.1, hud.format, hud.fps_instant, hud.fps
        ));
        ui.label(format!(
            "identity: pres {} + coal {} vs recv {}",
            hud.frames_presented, hud.frames_coalesced, hud.frames_received
        ));
        ui.separator();
        ui.label(egui::RichText::new("Board / chip").strong());
        ui.label(format!(
            "chip: {}",
            if hud.chip.is_empty() { "?" } else { &hud.chip }
        ));
        ui.label(format!("board: {}", hud.board));
        ui.label(format!(
            "core: JIT {} · pacing {} · speed limit ×{:.2} · ~{:.0}%",
            if self.settings.jit { "on" } else { "off" },
            if self.settings.pacing { "on" } else { "off" },
            self.settings.speed_limit,
            hud.core_speed_pct
        ));
        ui.separator();
        ui.label(egui::RichText::new("Touch (GT911)").strong());
        ui.label(format!(
            "capture: {}{} · viz {}",
            self.settings.capture_mode.label(),
            if hud.capture_active {
                " (grabbed, Esc releases)"
            } else {
                ""
            },
            if self.settings.touch_viz { "on" } else { "off" }
        ));
        ui.label(format!(
            "input ack {} · err {} · held {}",
            hud.input_acked, hud.input_errors, hud.held_now
        ));
        if hud.latency_samples > 0 {
            ui.label(format!(
                "ack latency: last {:.2} ms · avg {:.2} · max {:.2} ({} samples)",
                hud.latency_last_ms, hud.latency_avg_ms, hud.latency_max_ms, hud.latency_samples
            ));
            ui.label("queue → control-tcp ok; guest poll + present add on top");
        } else {
            ui.label("ack latency: no samples yet");
        }
        for tp in &hud.touch_points {
            ui.label(format!(
                "{} touch at {},{}",
                if tp.active { "●" } else { "○" },
                tp.gx,
                tp.gy
            ));
        }
        ui.separator();
        ui.label(egui::RichText::new("Parts").strong());
        if hud.parts.is_empty() {
            ui.label("(no part states yet — queried every 2 s)");
        } else {
            for (name, state) in &hud.parts {
                ui.label(egui::RichText::new(name).strong());
                ui.monospace(state);
            }
        }
    }

    /// Touch-visualization + pixel-grid overlay over the guest
    /// rect. Coordinates go through the same letterbox math as
    /// input mapping (input::guest_rect), in egui points.
    fn overlay_ui(&self, ui: &egui::Ui, window: &winit::window::Window, hud: &HudData) {
        if !self.settings.touch_viz && !self.settings.pixel_grid {
            return;
        }
        let size = window.inner_size();
        let sf = window.scale_factor();
        let (ox, oy, sw, sh, scale) = guest_rect(
            size.width as f64,
            size.height as f64,
            hud.geometry.0,
            hud.geometry.1,
            self.settings.scaling,
        );
        if scale <= 0.0 {
            return;
        }
        let to_pt = |x: f64, y: f64| egui::pos2((x / sf) as f32, (y / sf) as f32);
        let rect = egui::Rect::from_min_max(to_pt(ox, oy), to_pt(ox + sw, oy + sh));
        let painter = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("guest-overlay"),
        ));
        let painter = painter.with_clip_rect(rect);
        if self.settings.pixel_grid {
            // Guest-pixel lines when magnified; every 10 guest
            // px at 1:1 or below (1 px grid would be solid).
            let step_guest = if scale >= 2.0 { 1.0 } else { 10.0 };
            let stroke = egui::Stroke::new(
                1.0,
                egui::Color32::from_rgba_unmultiplied(120, 200, 255, 70),
            );
            let mut gx = 0.0;
            while gx <= hud.geometry.0 as f64 {
                let x = ox + gx * scale;
                painter.line_segment([to_pt(x, oy), to_pt(x, oy + sh)], stroke);
                gx += step_guest;
            }
            let mut gy = 0.0;
            while gy <= hud.geometry.1 as f64 {
                let y = oy + gy * scale;
                painter.line_segment([to_pt(ox, y), to_pt(ox + sw, y)], stroke);
                gy += step_guest;
            }
        }
        if self.settings.touch_viz {
            for tp in &hud.touch_points {
                let (wx, wy) = guest_to_window(
                    tp.gx as f64,
                    tp.gy as f64,
                    size.width as f64,
                    size.height as f64,
                    hud.geometry.0,
                    hud.geometry.1,
                    self.settings.scaling,
                );
                let c = to_pt(wx, wy);
                let color = if tp.active {
                    egui::Color32::from_rgb(255, 170, 40)
                } else {
                    egui::Color32::from_rgba_unmultiplied(255, 170, 40, 140)
                };
                painter.circle_stroke(c, 18.0, egui::Stroke::new(2.5, color));
                painter.circle_filled(c, 3.5, color);
                painter.line_segment(
                    [egui::pos2(c.x - 26.0, c.y), egui::pos2(c.x + 26.0, c.y)],
                    egui::Stroke::new(1.5, color),
                );
                painter.line_segment(
                    [egui::pos2(c.x, c.y - 26.0), egui::pos2(c.x, c.y + 26.0)],
                    egui::Stroke::new(1.5, color),
                );
                painter.text(
                    egui::pos2(c.x + 22.0, c.y - 22.0),
                    egui::Align2::LEFT_BOTTOM,
                    format!("{} {},{}", tp.label, tp.gx, tp.gy),
                    egui::FontId::monospace(12.0),
                    color,
                );
            }
        }
    }

    fn console_ui(&mut self, ui: &mut egui::Ui, console: &ConsoleLog, actions: &mut ChromeActions) {
        ui.horizontal(|ui| {
            ui.label("Console");
            ui.text_edit_singleline(&mut self.filter)
                .on_hover_text("Search console lines (substring, case-insensitive)");
            let level_label = match self.console_level {
                None => "all levels",
                Some(Level::Error) => "errors",
                Some(Level::Warn) => "warn+",
                Some(Level::Info) => "info+",
                Some(Level::Debug) => "debug+",
            };
            egui::ComboBox::from_id_salt("console-level")
                .selected_text(level_label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.console_level, None, "all levels");
                    ui.selectable_value(&mut self.console_level, Some(Level::Error), "errors");
                    ui.selectable_value(&mut self.console_level, Some(Level::Warn), "warn+");
                    ui.selectable_value(&mut self.console_level, Some(Level::Info), "info+");
                    ui.selectable_value(&mut self.console_level, Some(Level::Debug), "debug+");
                });
            ui.label("log level:");
            for (lvl, name) in [
                (Level::Error, "error"),
                (Level::Warn, "warn"),
                (Level::Info, "info"),
                (Level::Debug, "debug"),
            ] {
                if ui.small_button(name).clicked() {
                    actions.log_level = Some(lvl);
                }
            }
            if ui.button("Export").clicked() {
                actions.export_console = Some("esp-emu-console-export.log".into());
            }
            if ui.button("Clear").clicked() {
                console.clear();
            }
        });
        let filter = self.filter.to_lowercase();
        self.refresh_console_cache(console);
        let mut shown = 0usize;
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .max_height(160.0)
            .show(ui, |ui| {
                for (line, lower) in self
                    .console_cache
                    .iter()
                    .zip(self.console_cache_lower.iter())
                {
                    if !filter.is_empty() && !lower.contains(&filter) {
                        continue;
                    }
                    if let Some(max) = self.console_level {
                        if !level_visible(line, max) {
                            continue;
                        }
                    }
                    shown += 1;
                    ui.monospace(line);
                }
            });
        ui.label(format!("{shown} / {} lines", self.console_cache.len()));
    }

    pub fn render(
        &self,
        pass: &mut crate::surface::wgpu::RenderPass<'static>,
        paint_jobs: &[egui::ClippedPrimitive],
        screen_descriptor: &egui_wgpu::ScreenDescriptor,
    ) {
        self.renderer.render(pass, paint_jobs, screen_descriptor);
    }
}

/// Console level filter: GUI log lines carry `[+t LEVEL]`;
/// guest/bridge lines have no level and always show (they are
/// the point of the console).
fn level_visible(line: &str, max: Level) -> bool {
    for (tag, lvl) in [
        (" ERROR]", Level::Error),
        (" WARN]", Level::Warn),
        (" INFO]", Level::Info),
        (" DEBUG]", Level::Debug),
    ] {
        if line.contains(tag) {
            return lvl <= max;
        }
    }
    true
}

fn banner(
    ui: &mut egui::Ui,
    color: egui::Color32,
    text: &str,
    buttons: impl FnOnce(&mut egui::Ui),
) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.35))
        .corner_radius(6.0)
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(text).strong());
                buttons(ui);
            });
        });
}

fn theme_toggle(ui: &mut egui::Ui, theme: &mut Theme) {
    let label = match theme {
        Theme::Dark => "☀ Light",
        Theme::Light => "🌙 Dark",
    };
    if ui.button(label).clicked() {
        *theme = match theme {
            Theme::Dark => Theme::Light,
            Theme::Light => Theme::Dark,
        };
    }
}

fn short_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn speed_label(pct: f64) -> String {
    if pct > 0.0 {
        format!("{:.2}×", pct / 100.0)
    } else {
        "—".to_string()
    }
}

/// Minimal sparkline with egui painter (no plot dep).
fn sparkline(ui: &mut egui::Ui, label: &str, values: &[f64], current: f64) {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.label(format!("{current:.1}"));
    });
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width().max(120.0), 48.0),
        egui::Sense::hover(),
    );
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
    if values.len() < 2 {
        return;
    }
    let max = values.iter().cloned().fold(1.0f64, f64::max);
    let pts: Vec<egui::Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = rect.left() + rect.width() * i as f32 / (values.len() - 1) as f32;
            let y = rect.bottom() - 3.0 - (rect.height() - 6.0) * (*v / max) as f32;
            egui::pos2(x, y)
        })
        .collect();
    painter.add(egui::Shape::line(
        pts,
        egui::Stroke::new(1.5, ui.visuals().selection.stroke.color),
    ));
}

pub fn discover_boards() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir("examples/boards") {
        for entry in rd.flatten() {
            let p = entry.path().join("board.json");
            if p.is_file() {
                out.push(p.to_string_lossy().to_string());
            }
        }
    }
    out.sort();
    out
}

pub fn discover_firmware() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(".") {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().map(|e| e == "bin").unwrap_or(false) && p.is_file() {
                out.push(p.to_string_lossy().to_string());
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_level_filter() {
        assert!(level_visible("[+1.0s ERROR] x", Level::Error));
        assert!(!level_visible("[+1.0s INFO] x", Level::Error));
        assert!(level_visible("[+1.0s WARN] x", Level::Info));
        assert!(level_visible("guest boot line", Level::Error));
    }

    #[test]
    fn palette_commands_cover_profiles() {
        // Command indices in run_palette_command must match
        // palette_commands order; profiles start at 25.
        let cmds_len = 25 + SessionProfile::builtins().len();
        assert_eq!(cmds_len, 29);
    }

    #[test]
    fn speed_and_short_name() {
        assert_eq!(speed_label(153.0), "1.53×");
        assert_eq!(speed_label(0.0), "—");
        assert_eq!(short_name("/a/b/fw.bin"), "fw.bin");
    }
}
