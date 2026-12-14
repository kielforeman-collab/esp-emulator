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
//! surface (via `Pixels::render_with`, sharing pixels' wgpu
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

use crate::library::{self, FirmwareInfo, BOARD_CARDS};
use crate::log::Level;
use crate::settings::{BindingAction, Scaling, Settings, Theme};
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
}

pub struct ChromeFrame {
    pub actions: ChromeActions,
    pub paint_jobs: Vec<egui::ClippedPrimitive>,
    pub screen_descriptor: egui_wgpu::ScreenDescriptor,
}

impl Chrome {
    pub fn new(
        window: &winit::window::Window,
        pixels: &pixels::Pixels,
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

    pub fn frame(
        &mut self,
        window: &winit::window::Window,
        pixels: &pixels::Pixels,
        hud: &HudData,
        console: &ConsoleLog,
    ) -> Option<ChromeFrame> {
        if !self.visible {
            return None;
        }
        self.apply_theme();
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
            });
            while self.stats.len() > 240 {
                self.stats.pop_front();
            }
        }
        let raw_input = self.state.take_egui_input(window);
        let mut actions = ChromeActions::default();
        let ctx = self.ctx.clone();
        let full_output = ctx.run_ui(raw_input, |ui| match self.screen {
            Screen::Launcher => self.launcher_ui(ui, &mut actions),
            Screen::Running => self.running_ui(ui, window, hud, console, &mut actions),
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
        let mut encoder =
            pixels
                .device()
                .create_command_encoder(&pixels::wgpu::CommandEncoderDescriptor {
                    label: Some("egui_upload"),
                });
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
            ui.checkbox(&mut self.settings.jit, "RV32 JIT");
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
        ui.label("JIT off = interpreter oracle (RV32_JIT=0). Pacing/speed apply via the bridge; closed core ignores them.");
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
                    ui.label(format!("held input now: {}", hud.held_now));
                });
        }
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
        if console.take_dirty() || self.console_cache.is_empty() {
            self.console_cache = console.snapshot();
            self.console_cache_lower = self
                .console_cache
                .iter()
                .map(|l| l.to_lowercase())
                .collect();
        }
        let mut shown = 0usize;
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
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
        pass: &mut pixels::wgpu::RenderPass<'static>,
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
    fn speed_and_short_name() {
        assert_eq!(speed_label(153.0), "1.53×");
        assert_eq!(speed_label(0.0), "—");
        assert_eq!(short_name("/a/b/fw.bin"), "fw.bin");
    }
}
