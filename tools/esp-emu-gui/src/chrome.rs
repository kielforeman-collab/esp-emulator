//! egui chrome (Phase 4): console pane, buttons, HUD, pickers,
//! settings.
//!
//! The chrome is an overlay drawn *around* the `pixels` texture,
//! not through it: the guest framebuffer still goes through
//! `pixels`' scaling renderer untouched, and egui draws its panels
//! in a second render pass on the same surface (via
//! `Pixels::render_with`, sharing pixels' wgpu 29 device — which is
//! why this crate pins egui 0.35: egui-wgpu 0.35 is the line that
//! uses wgpu 0.29; egui 0.36+ moved to wgpu 0.30 and cannot share
//! the device).
//!
//! Hiding the chrome (`H` key by default, or the Hide button)
//! skips the egui pass entirely, leaving a clean display — the
//! Phase 1/2 present path, unchanged. The chrome only ever *adds*
//! presents (a console refresh or a button hover), never drops a
//! guest frame: presents are still counted only when a new guest
//! content frame goes out (see main.rs).
//!
//! The settings panel lives in the left panel, so it hides with
//! the rest of the chrome. It edits the same `Settings` the
//! session panel does (firmware/board are the saved defaults);
//! nothing is written to disk until "Save settings" is pressed.

use crate::settings::{BindingAction, Scaling, Settings};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The emulator child's stdout/stderr, teed live from the reader
/// threads in main.rs. Capped at 1000 lines; old lines drop off the
/// front. The `--log` file gets the same lines — console and file
/// agree line for line on a run without a reset. (A Reset truncates
/// the log file and restarts it, while the console keeps history
/// behind a `--- reset ---` marker; the divergence is explicit.)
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

    /// True if lines arrived since the last call (consumes the flag).
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::SeqCst)
    }

    /// True if lines arrived since the last `take_dirty`, without
    /// consuming the flag (for the redraw decision in main.rs,
    /// which checks twice per cycle).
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

/// What the HUD shows, assembled in main.rs each frame from the
/// shared stats. All plain data — no locks held while rendering.
pub struct HudData {
    /// Guest frames per second over the run so far.
    pub fps: f64,
    pub frames_received: u64,
    pub frames_presented: u64,
    pub geometry: (u32, u32),
    /// Pixel format of the current DSI stream ("RGB565"/"BGR888").
    pub format: String,
    /// Emulated-time rate from `part clock` deltas, percent of
    /// real time (0 while unknown).
    pub core_speed_pct: f64,
    /// GUI process CPU, percent of one core (Linux `/proc`
    /// sampling; 0 on other platforms).
    pub gui_cpu_pct: f64,
    /// (part name, last `part NAME state` line).
    pub parts: Vec<(String, String)>,
}

/// Actions the chrome's buttons request. main.rs acts on them after
/// the egui pass — the UI code itself never touches the emulator.
#[derive(Default)]
pub struct ChromeActions {
    /// Full child-process restart (kill + respawn). This is the
    /// Phase 4 Reset; the `R` key keeps doing a guest reset over
    /// control-tcp (see PHASE2.md).
    pub reset: bool,
    pub screenshot: bool,
    pub pause_toggle: bool,
    pub hide: bool,
    /// Firmware/board fields changed: restart with the new values.
    pub apply_session: bool,
    /// Guest reset over control-tcp (same as the `R` key) — the
    /// button form lets it be tested without a keypress.
    pub guest_reset: bool,
    /// Resize the window to the guest size times the saved zoom.
    pub fit_window: bool,
    /// Write the current settings (firmware, board, scaling, keys)
    /// to the config file.
    pub save_settings: bool,
}

/// The chrome: egui context + winit integration + wgpu renderer,
/// plus the session/picker/settings state the UI edits.
pub struct Chrome {
    ctx: egui::Context,
    state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    /// False after Hide (key or button): the egui pass is skipped
    /// entirely and the display is clean.
    pub visible: bool,
    pub filter: String,
    pub paused: bool,
    /// The live settings. The session panel edits
    /// `settings.firmware` / `settings.board` directly, so saving
    /// persists exactly what the session is running; the settings
    /// section edits scaling and key bindings.
    pub settings: Settings,
    /// `board.json` paths discovered under `examples/boards/`.
    pub boards: Vec<String>,
    /// Firmware `.bin` files discovered in the current directory
    /// (the GUI is run from the fork root). The picker offers
    /// these; the text field still takes any path.
    pub firmware_files: Vec<String>,
    /// Live copy of the settings, updated every chrome frame so
    /// main.rs can save the window size / zoom on exit without
    /// waiting for an explicit "Save settings".
    pub snapshot: Arc<Mutex<Settings>>,
    /// Cached console lines for the bottom panel, refreshed only
    /// when the console reports new lines (the old code cloned up
    /// to 1000 `String`s on every chrome frame — the biggest
    /// GUI-side waste at low guest fps).
    console_cache: Vec<String>,
    /// Lowercased twin of `console_cache` for the console filter,
    /// rebuilt only when the cache refreshes (audit L7: the
    /// filter used to lowercase up to 1000 lines on every pass).
    console_cache_lower: Vec<String>,
    /// Last action result, shown in the session panel.
    pub status: String,
    /// A rebind is in progress: the next physical keypress becomes
    /// this action's binding (Escape cancels). main.rs routes the
    /// key here before egui or the guest sees it.
    pub capturing: Option<BindingAction>,
    /// True after any settings edit since the last save — the panel
    /// shows an "unsaved changes" hint.
    pub settings_dirty: bool,
    /// True after the scaling choice changed — main.rs applies it
    /// to `pixels` (mode + surface resize) after the frame.
    scaling_dirty: bool,
    /// Earliest instant egui asked for a repaint by, via the
    /// repaint callback. main.rs wakes for it in AboutToWait
    /// instead of redrawing immediately: `has_requested_repaint`
    /// stays true while a delayed repaint (cursor blink,
    /// animation) is pending, so an immediate redraw on that flag
    /// spins the loop while a text field has focus.
    repaint_deadline: Arc<Mutex<Option<Instant>>>,
}

/// What one chrome frame produces for the present path.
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
            // max_texture_side: egui's own default cap; the guest
            // frame never goes through egui textures, only the
            // chrome's font atlas does (audit L7).
            Some(8192),
        );
        let renderer = egui_wgpu::Renderer::new(
            pixels.device(),
            pixels.surface_texture_format(),
            egui_wgpu::RendererOptions::default(),
        );
        // egui's repaint requests carry a delay (0 = now, e.g.
        // the settle repaint after a pass; >0 = cursor blink,
        // tooltip, animation). Record the earliest deadline so
        // main.rs can sleep until it instead of busy-redrawing.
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
        }
    }

    /// Feed a winit event to egui first. The caller must check the
    /// returned `consumed`: when egui consumed the event (a click on
    /// a panel, typing in a text field), it must NOT also reach the
    /// guest as touch input.
    pub fn on_window_event(
        &mut self,
        window: &winit::window::Window,
        event: &winit::event::WindowEvent,
    ) -> egui_winit::EventResponse {
        self.state.on_window_event(window, event)
    }

    /// True when egui asked for a repaint since the last pass.
    pub fn needs_repaint(&self) -> bool {
        self.ctx.has_requested_repaint()
    }

    /// True when the pointer is over any egui area, judged after
    /// the most recent pass (which recomputes hover from the latest
    /// pointer position). Used to decide a deferred mouse press:
    /// a press egui did not consume at press time (no prior hover —
    /// e.g. a synthetic click jumping straight onto a button) is
    /// still over a button once the pass runs, so it must be
    /// swallowed there, not sent to the guest as touch.
    pub fn pointer_over_egui(&self) -> bool {
        self.ctx.is_pointer_over_egui()
    }

    /// egui's latest known pointer position in physical pixels,
    /// if it has one (audit M12: fallback for a mouse press that
    /// arrived with no prior `CursorMoved` for main.rs to record).
    /// egui works in logical points, hence `scale_factor`.
    pub fn pointer_latest_pos(&self, scale_factor: f64) -> Option<(f64, f64)> {
        self.ctx
            .pointer_latest_pos()
            .map(|p| (p.x as f64 * scale_factor, p.y as f64 * scale_factor))
    }

    /// True when a text field has focus and egui is listening
    /// for keyboard input there. Key bindings must yield to it —
    /// typing "s" in the firmware field must not take a
    /// screenshot — but nothing else about egui consuming a key
    /// should swallow a binding: with no text field focused, a
    /// bound key (e.g. the hide-chrome key) must act even if egui
    /// reports it consumed. (A merely focused button does NOT
    /// count: after clicking Pause, P must still resume.)
    pub fn text_edit_focused(&self) -> bool {
        self.ctx.text_edit_focused()
    }

    /// Take the earliest pending repaint deadline, if egui asked
    /// for one since the last call (consumes it). main.rs merges
    /// it into its AboutToWait wake time.
    pub fn take_repaint_deadline(&self) -> Option<Instant> {
        self.repaint_deadline.lock().ok().and_then(|mut d| d.take())
    }

    /// True when the scaling choice changed since the last call
    /// (consumes the flag). main.rs applies it to `pixels`.
    pub fn take_scaling_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.scaling_dirty, false)
    }

    /// Complete a key capture: bind `code` to the action being
    /// rebound. Returns false when no capture was in progress.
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
                    // Audit M3: never store a key `get` cannot
                    // resolve — say so instead of silently
                    // keeping the default under a new label.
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

    /// Cancel a rebind in progress (Escape while capturing).
    pub fn cancel_capture(&mut self) {
        self.capturing = None;
    }

    /// Run one egui pass and tessellate it. Call once per
    /// RedrawRequested while the chrome is visible. Applies the
    /// font-texture deltas immediately (queue writes) and uploads
    /// the vertex/index buffers through a throwaway encoder
    /// submitted before the present — the render pass itself runs
    /// later, inside `Pixels::render_with` (see
    /// [`Chrome::render`]).
    ///
    /// Returns None when the chrome is hidden.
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
        let raw_input = self.state.take_egui_input(window);
        let mut actions = ChromeActions::default();

        // egui 0.35 panels live inside the root Ui that `run_ui`
        // hands to its closure (there is no `show(ctx, …)` form any
        // more). The Context is cloned first — a cheap Arc clone —
        // so the closure can borrow `self` mutably for the panels.
        let ctx = self.ctx.clone();
        let full_output = ctx.run_ui(raw_input, |ui| {
            // Top bar: buttons + HUD on one row.
            egui::Panel::top("chrome-top").show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Reset").clicked() {
                        actions.reset = true;
                    }
                    if ui.button("Guest reset").clicked() {
                        actions.guest_reset = true;
                    }
                    if ui.button("Screenshot").clicked() {
                        actions.screenshot = true;
                    }
                    let pause_label = if self.paused { "Resume" } else { "Pause" };
                    if ui.button(pause_label).clicked() {
                        actions.pause_toggle = true;
                    }
                    if ui
                        .button(format!(
                            "Hide chrome ({})",
                            self.settings.keys.short_name(BindingAction::HideChrome)
                        ))
                        .clicked()
                    {
                        actions.hide = true;
                    }
                    ui.separator();
                    ui.label(format!(
                        "{:.2} fps · recv {} · pres {} · {}×{} {} · core ~{:.0}% · gui ~{:.1}%",
                        hud.fps,
                        hud.frames_received,
                        hud.frames_presented,
                        hud.geometry.0,
                        hud.geometry.1,
                        hud.format,
                        hud.core_speed_pct,
                        hud.gui_cpu_pct
                    ));
                    if !hud.parts.is_empty() {
                        let names: Vec<&str> = hud.parts.iter().map(|(n, _)| n.as_str()).collect();
                        ui.label(format!("parts: {}", names.join(", ")));
                    }
                });
            });

            // Left panel: session (firmware/board pickers), settings,
            // and part states.
            egui::Panel::left("chrome-session")
                .resizable(true)
                .default_size(320.0)
                .show(ui, |ui| {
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
                                    ui.selectable_value(
                                        &mut self.settings.firmware,
                                        f.clone(),
                                        f.as_str(),
                                    );
                                }
                            });
                    }
                    let bd_before = self.settings.board.clone();
                    ui.label("Board (board.json):");
                    egui::ComboBox::from_id_salt("board-picker")
                        .selected_text(self.settings.board.as_str())
                        .show_ui(ui, |ui| {
                            for b in self.boards.clone() {
                                ui.selectable_value(
                                    &mut self.settings.board,
                                    b.clone(),
                                    b.as_str(),
                                );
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
                        }
                    });
                    if !self.status.is_empty() {
                        ui.label(&self.status);
                    }
                    ui.separator();

                    // Settings: scaling + key bindings + persistence.
                    // Collapsed by default so the session stays compact.
                    egui::CollapsingHeader::new("Settings")
                        .default_open(false)
                        .show(ui, |ui| {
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
                            ui.label("Window (size is saved on exit, logical points):");
                            let ws = window.inner_size();
                            let (lw, lh) = crate::settings::logical_size(
                                ws.width,
                                ws.height,
                                window.scale_factor(),
                            );
                            ui.label(format!("Now: {lw}×{lh} logical px"));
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
                                    // Clamp to the DragValue range
                                    // (a typed value can overshoot).
                                    self.settings.window_scale =
                                        self.settings.window_scale.clamp(0.25, 4.0);
                                    self.settings_dirty = true;
                                }
                                if ui.button("Fit window to guest").clicked() {
                                    actions.fit_window = true;
                                }
                            });
                            ui.label(
                                "Zoom sizes the window to guest × zoom on Fit / geometry change.",
                            );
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
                                    self.settings = Settings::default();
                                    self.settings.firmware = firmware;
                                    self.settings.board = board;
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
                });

            // Bottom panel: live console with a filter box.
            egui::Panel::bottom("chrome-console")
                .resizable(true)
                .default_size(180.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Console");
                        ui.text_edit_singleline(&mut self.filter)
                            .on_hover_text("Filter console lines (substring, case-insensitive)");
                        if ui.button("Clear").clicked() {
                            console.clear();
                        }
                    });
                    let filter = self.filter.to_lowercase();
                    // Refresh the cached lines only when the console
                    // got new ones — not on every chrome frame.
                    if console.take_dirty() || self.console_cache.is_empty() {
                        self.console_cache = console.snapshot();
                        self.console_cache_lower = self
                            .console_cache
                            .iter()
                            .map(|l| l.to_lowercase())
                            .collect();
                    }
                    egui::ScrollArea::vertical()
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for (line, lower) in self
                                .console_cache
                                .iter()
                                .zip(self.console_cache_lower.iter())
                            {
                                if filter.is_empty() || lower.contains(&filter) {
                                    ui.monospace(line);
                                }
                            }
                        });
                });
        }); // end run_ui
            // Live copy for main.rs's exit save (window size / zoom).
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

        // Upload vertex/index buffers now, through a throwaway
        // encoder submitted before the present. No paint callbacks
        // are used, so the returned command buffers are empty.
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
        // Audit L7: if a future egui version starts returning
        // real command buffers here, dropping them silently
        // would corrupt rendering — say so loudly instead.
        if !cbs.is_empty() {
            eprintln!(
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

    /// Draw the chrome's paint jobs into the surface pass. Called
    /// from inside `Pixels::render_with`, after the scaling
    /// renderer — the egui panels composite over the guest texture.
    pub fn render(
        &self,
        pass: &mut pixels::wgpu::RenderPass<'static>,
        paint_jobs: &[egui::ClippedPrimitive],
        screen_descriptor: &egui_wgpu::ScreenDescriptor,
    ) {
        self.renderer.render(pass, paint_jobs, screen_descriptor);
    }
}

/// Board files the GUI can offer in the picker: every
/// `examples/boards/*/board.json` under the current directory
/// (the GUI is run from the fork root). Empty when run elsewhere —
/// the picker then just holds the `--board` value it started with.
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

/// Firmware `.bin` files the GUI can offer in the picker: every
/// `*.bin` in the current directory (the GUI is run from the fork
/// root, where the firmware bins live). Sorted; empty when run
/// elsewhere — the text field still takes any path.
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
