//! Persistent settings (Phase 4): the defaults the user would
//! otherwise have to pass on the command line every launch —
//! firmware `.bin`, board, display scaling, key bindings.
//!
//! Location (conventional XDG location, no `dirs` dependency):
//! `$XDG_CONFIG_HOME/esp-emu-gui/config.toml`, falling back to
//! `~/.config/esp-emu-gui/config.toml`. CLI flags override saved
//! values when given. Saving is explicit (the chrome's "Save
//! settings" button), so a half-edited field can never clobber
//! the saved file by accident — except the window size and zoom,
//! which the GUI saves on exit automatically (they are live
//! window state, not half-edited text).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use winit::keyboard::KeyCode;

/// Display scaling. surface.rs ties the texture filter to the scaling
/// mode (surface.rs): PixelPerfect uses the
/// nearest-neighbour sampler with integer scaling and a letterbox
/// border; Fill uses the linear sampler and scales (aspect
/// preserved) to fit the window. Nearest is the default — it is
/// the behaviour Phases 1–3 shipped, and the one that keeps the
/// firmware's text crisp. Fill is the smooth option: the guest
/// stretches to fill the window (aspect preserved) and scales down
/// cleanly when the window is smaller than the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scaling {
    Nearest,
    Linear,
}

impl Default for Scaling {
    fn default() -> Self {
        Scaling::Nearest
    }
}

impl Scaling {
    pub fn pixels_mode(self) -> crate::surface::ScalingMode {
        match self {
            Scaling::Nearest => crate::surface::ScalingMode::PixelPerfect,
            Scaling::Linear => crate::surface::ScalingMode::Fill,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Scaling::Nearest => "Nearest — integer scale, crisp text",
            Scaling::Linear => "Linear — fit to window, smooth",
        }
    }
}

/// One rebindable action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BindingAction {
    Screenshot,
    Quit,
    HideChrome,
    GuestReset,
    Pause,
    /// Full child-process restart (the Reset button's action).
    FullReset,
    /// Resize the window to the guest size times the saved zoom.
    FitWindow,
}

impl BindingAction {
    pub fn label(self) -> &'static str {
        match self {
            BindingAction::Screenshot => "Screenshot",
            BindingAction::Quit => "Quit",
            BindingAction::HideChrome => "Hide chrome",
            BindingAction::GuestReset => "Guest reset",
            BindingAction::Pause => "Pause / resume",
            BindingAction::FullReset => "Full reset (restart emulator)",
            BindingAction::FitWindow => "Fit window to guest",
        }
    }

    pub fn all() -> [BindingAction; 7] {
        [
            BindingAction::Screenshot,
            BindingAction::Quit,
            BindingAction::HideChrome,
            BindingAction::GuestReset,
            BindingAction::Pause,
            BindingAction::FullReset,
            BindingAction::FitWindow,
        ]
    }
}

/// Key bindings, stored as winit `KeyCode` debug names ("KeyS",
/// "KeyQ", ...) so the file stays human-readable and editable.
/// New actions carry a serde default, so a config file saved
/// before they existed still parses (the action just gets its
/// built-in default key).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyBindings {
    pub screenshot: String,
    pub quit: String,
    pub hide_chrome: String,
    pub guest_reset: String,
    pub pause: String,
    #[serde(default = "default_full_reset")]
    pub full_reset: String,
    #[serde(default = "default_fit_window")]
    pub fit_window: String,
}

fn default_full_reset() -> String {
    "F5".to_string()
}

fn default_fit_window() -> String {
    "KeyF".to_string()
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            screenshot: "KeyS".to_string(),
            quit: "KeyQ".to_string(),
            hide_chrome: "KeyH".to_string(),
            guest_reset: "KeyR".to_string(),
            pause: "KeyP".to_string(),
            full_reset: default_full_reset(),
            fit_window: default_fit_window(),
        }
    }
}

/// Keys the settings file may name. Letters, digits, F-keys and
/// the common control keys — anything else in the file falls back
/// to that action's default.
const KEY_TABLE: &[(&str, KeyCode)] = &[
    ("KeyA", KeyCode::KeyA),
    ("KeyB", KeyCode::KeyB),
    ("KeyC", KeyCode::KeyC),
    ("KeyD", KeyCode::KeyD),
    ("KeyE", KeyCode::KeyE),
    ("KeyF", KeyCode::KeyF),
    ("KeyG", KeyCode::KeyG),
    ("KeyH", KeyCode::KeyH),
    ("KeyI", KeyCode::KeyI),
    ("KeyJ", KeyCode::KeyJ),
    ("KeyK", KeyCode::KeyK),
    ("KeyL", KeyCode::KeyL),
    ("KeyM", KeyCode::KeyM),
    ("KeyN", KeyCode::KeyN),
    ("KeyO", KeyCode::KeyO),
    ("KeyP", KeyCode::KeyP),
    ("KeyQ", KeyCode::KeyQ),
    ("KeyR", KeyCode::KeyR),
    ("KeyS", KeyCode::KeyS),
    ("KeyT", KeyCode::KeyT),
    ("KeyU", KeyCode::KeyU),
    ("KeyV", KeyCode::KeyV),
    ("KeyW", KeyCode::KeyW),
    ("KeyX", KeyCode::KeyX),
    ("KeyY", KeyCode::KeyY),
    ("KeyZ", KeyCode::KeyZ),
    ("Digit0", KeyCode::Digit0),
    ("Digit1", KeyCode::Digit1),
    ("Digit2", KeyCode::Digit2),
    ("Digit3", KeyCode::Digit3),
    ("Digit4", KeyCode::Digit4),
    ("Digit5", KeyCode::Digit5),
    ("Digit6", KeyCode::Digit6),
    ("Digit7", KeyCode::Digit7),
    ("Digit8", KeyCode::Digit8),
    ("Digit9", KeyCode::Digit9),
    ("F1", KeyCode::F1),
    ("F2", KeyCode::F2),
    ("F3", KeyCode::F3),
    ("F4", KeyCode::F4),
    ("F5", KeyCode::F5),
    ("F6", KeyCode::F6),
    ("F7", KeyCode::F7),
    ("F8", KeyCode::F8),
    ("F9", KeyCode::F9),
    ("F10", KeyCode::F10),
    ("F11", KeyCode::F11),
    ("F12", KeyCode::F12),
    ("Space", KeyCode::Space),
    ("Escape", KeyCode::Escape),
    ("Enter", KeyCode::Enter),
    ("Tab", KeyCode::Tab),
    ("Backspace", KeyCode::Backspace),
    ("Delete", KeyCode::Delete),
    ("ArrowUp", KeyCode::ArrowUp),
    ("ArrowDown", KeyCode::ArrowDown),
    ("ArrowLeft", KeyCode::ArrowLeft),
    ("ArrowRight", KeyCode::ArrowRight),
    ("Home", KeyCode::Home),
    ("End", KeyCode::End),
    ("PageUp", KeyCode::PageUp),
    ("PageDown", KeyCode::PageDown),
];

pub fn parse_keycode(name: &str) -> Option<KeyCode> {
    KEY_TABLE.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

impl KeyBindings {
    /// The physical key for an action, falling back to the
    /// built-in default when the saved name is unknown.
    pub fn get(&self, action: BindingAction) -> KeyCode {
        let (name, fallback) = match action {
            BindingAction::Screenshot => (&self.screenshot, KeyCode::KeyS),
            BindingAction::Quit => (&self.quit, KeyCode::KeyQ),
            BindingAction::HideChrome => (&self.hide_chrome, KeyCode::KeyH),
            BindingAction::GuestReset => (&self.guest_reset, KeyCode::KeyR),
            BindingAction::Pause => (&self.pause, KeyCode::KeyP),
            BindingAction::FullReset => (&self.full_reset, KeyCode::F5),
            BindingAction::FitWindow => (&self.fit_window, KeyCode::KeyF),
        };
        parse_keycode(name).unwrap_or(fallback)
    }

    /// The saved name for an action (for display in the UI).
    pub fn name(&self, action: BindingAction) -> &str {
        match action {
            BindingAction::Screenshot => &self.screenshot,
            BindingAction::Quit => &self.quit,
            BindingAction::HideChrome => &self.hide_chrome,
            BindingAction::GuestReset => &self.guest_reset,
            BindingAction::Pause => &self.pause,
            BindingAction::FullReset => &self.full_reset,
            BindingAction::FitWindow => &self.fit_window,
        }
    }

    /// Short display form of an action's binding ("H", "F5", "1"):
    /// what button labels and help text should show.
    pub fn short_name(&self, action: BindingAction) -> &str {
        short_key_name(self.name(action))
    }

    /// Bind `action` to `code`. Returns false — leaving the
    /// binding unchanged — when `code` is not in `KEY_TABLE`
    /// (audit M3: the old code stored any key's name, `get`
    /// then silently fell back to the default, and the panel
    /// showed a binding that did nothing).
    pub fn set(&mut self, action: BindingAction, code: KeyCode) -> bool {
        let name = format!("{code:?}");
        if parse_keycode(&name).is_none() {
            return false;
        }
        match action {
            BindingAction::Screenshot => self.screenshot = name,
            BindingAction::Quit => self.quit = name,
            BindingAction::HideChrome => self.hide_chrome = name,
            BindingAction::GuestReset => self.guest_reset = name,
            BindingAction::Pause => self.pause = name,
            BindingAction::FullReset => self.full_reset = name,
            BindingAction::FitWindow => self.fit_window = name,
        }
        true
    }

    /// Actions sharing a key with another action (audit M3:
    /// dispatch is in fixed order, so the later action is
    /// unreachable — that must at least be visible, not silent).
    pub fn conflicts(&self) -> Vec<(BindingAction, BindingAction)> {
        let mut out = Vec::new();
        let actions = BindingAction::all();
        for (i, a) in actions.iter().enumerate() {
            for b in &actions[i + 1..] {
                if self.get(*a) == self.get(*b) {
                    out.push((*a, *b));
                }
            }
        }
        out
    }
}

/// Short display form of a saved key name: "KeyH" -> "H",
/// "Digit1" -> "1", "F5" -> "F5", "Space" -> "Space". Used for
/// button labels and the startup help line, so the label always
/// matches the actual binding — a hardcoded "(H)" lies as soon as
/// the binding is rebound (the Dell config had hide_chrome=KeyK
/// while the button still said "(H)").
pub fn short_key_name(name: &str) -> &str {
    name.strip_prefix("Key")
        .or_else(|| name.strip_prefix("Digit"))
        .unwrap_or(name)
}

/// Logical window size from a physical (inner_size) size and the
/// window's scale factor. winit's `inner_size` is physical pixels
/// and `with_inner_size(LogicalSize)` is logical points: saving the
/// physical size as if it were logical grows the window every
/// launch on a HiDPI display (2560x1600 physical at scale 2
/// reloaded as 2560x1600 logical -> 3840x2026 physical, and so on
/// until the compositor clamps it). All saved window sizes are
/// logical; all surface resizes still use physical sizes.
pub fn logical_size(physical_w: u32, physical_h: u32, scale_factor: f64) -> (u32, u32) {
    if scale_factor <= 0.0 || !scale_factor.is_finite() {
        return (physical_w, physical_h);
    }
    (
        ((physical_w as f64) / scale_factor).round().max(1.0) as u32,
        ((physical_h as f64) / scale_factor).round().max(1.0) as u32,
    )
}

/// GUI colour theme (B v2 slice 1). Dark is the default —
/// the guest panels are dark LCARS, chrome should not glare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    Dark,
    Light,
}
impl Default for Theme {
    fn default() -> Self {
        Theme::Dark
    }
}
impl Theme {
    pub fn label(self) -> &'static str {
        match self {
            Theme::Dark => "Dark",
            Theme::Light => "Light",
        }
    }
}

/// One recent session for the launcher (B v2 slice 1).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecentSession {
    pub firmware: String,
    #[serde(default)]
    pub board: String,
    #[serde(default)]
    pub chip: String,
    /// Unix seconds of the last launch (0 = unknown).
    #[serde(default)]
    pub last_run_unix: u64,
    /// Last measured core speed, percent of real time (0 = unknown).
    #[serde(default)]
    pub measured_speed_pct: f64,
}

/// Persisted firmware-library metadata for one .bin path: what
/// the scan cannot derive from the file itself.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LibraryMeta {
    pub path: String,
    #[serde(default)]
    pub last_run_unix: u64,
    #[serde(default)]
    pub measured_speed_pct: f64,
    #[serde(default)]
    pub profile: String,
}

/// Pointer/keyboard capture mode (B v2 slice 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CaptureMode {
    /// Direct touch: pointer position is the finger (default).
    #[default]
    Touch,
    /// Mouse capture: click the guest to grab the cursor;
    /// relative motion moves the finger, left button is
    /// down/up, Esc releases.
    Mouse,
    /// Keyboard capture: arrows move the finger, Space/Enter
    /// tap, Esc releases; key bindings are suspended while
    /// captured.
    Keyboard,
}
impl CaptureMode {
    pub fn label(self) -> &'static str {
        match self {
            CaptureMode::Touch => "Touch",
            CaptureMode::Mouse => "Mouse capture",
            CaptureMode::Keyboard => "Keyboard capture",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "touch" => Some(Self::Touch),
            "mouse" => Some(Self::Mouse),
            "keyboard" => Some(Self::Keyboard),
            _ => None,
        }
    }
}

/// Guest zoom mode (B v2 slice 2): fit uses window_scale,
/// 1:1 / 2:1 size the window to exact guest multiples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ZoomMode {
    #[default]
    Fit,
    OneToOne,
    TwoToOne,
}
impl ZoomMode {
    pub fn label(self) -> &'static str {
        match self {
            ZoomMode::Fit => "Fit",
            ZoomMode::OneToOne => "1:1",
            ZoomMode::TwoToOne => "2:1",
        }
    }
    pub fn factor(self, window_scale: f32) -> f32 {
        match self {
            ZoomMode::Fit => window_scale.clamp(0.25, 4.0),
            ZoomMode::OneToOne => 1.0,
            ZoomMode::TwoToOne => 2.0,
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "fit" => Some(Self::Fit),
            "1:1" | "1" => Some(Self::OneToOne),
            "2:1" | "2" => Some(Self::TwoToOne),
            _ => None,
        }
    }
}

/// One session profile/preset (B v2 slice 2). Empty
/// firmware/board = keep the current session's.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionProfile {
    pub name: String,
    #[serde(default)]
    pub firmware: String,
    #[serde(default)]
    pub board: String,
    #[serde(default)]
    pub scaling: Scaling,
    #[serde(default)]
    pub theme: Theme,
    #[serde(default = "default_true")]
    pub jit: bool,
    #[serde(default = "default_true")]
    pub pacing: bool,
    #[serde(default = "default_speed_limit")]
    pub speed_limit: f32,
    #[serde(default)]
    pub drawer_open: bool,
    #[serde(default)]
    pub console_open: bool,
    #[serde(default)]
    pub stats_open: bool,
    #[serde(default)]
    pub peripherals_open: bool,
    #[serde(default)]
    pub capture_mode: CaptureMode,
    #[serde(default)]
    pub zoom_mode: ZoomMode,
    #[serde(default)]
    pub pixel_grid: bool,
    #[serde(default = "default_true")]
    pub touch_viz: bool,
    /// Hide the chrome on apply (Headless preset).
    #[serde(default)]
    pub hide_chrome: bool,
}
impl SessionProfile {
    pub fn builtin(name: &str) -> Self {
        let mut p = Self {
            name: name.to_string(),
            firmware: String::new(),
            board: String::new(),
            scaling: Scaling::Nearest,
            theme: Theme::Dark,
            jit: true,
            pacing: true,
            speed_limit: 1.0,
            drawer_open: false,
            console_open: false,
            stats_open: false,
            peripherals_open: false,
            capture_mode: CaptureMode::Touch,
            zoom_mode: ZoomMode::Fit,
            pixel_grid: false,
            touch_viz: true,
            hide_chrome: false,
        };
        match name {
            "Desk demo" => {
                p.stats_open = true;
            }
            "Touch test" => {
                p.console_open = true;
                p.peripherals_open = true;
                p.stats_open = true;
            }
            "Perf" => {
                p.stats_open = true;
                p.peripherals_open = true;
                p.pacing = false;
                p.speed_limit = 4.0;
            }
            "Headless" => {
                p.hide_chrome = true;
                p.touch_viz = false;
            }
            _ => {}
        }
        p
    }
    pub fn builtins() -> Vec<Self> {
        ["Desk demo", "Touch test", "Perf", "Headless"]
            .iter()
            .map(|n| Self::builtin(n))
            .collect()
    }
    /// Capture the live settings as a named profile.
    pub fn from_settings(name: &str, s: &Settings) -> Self {
        Self {
            name: name.to_string(),
            firmware: s.firmware.clone(),
            board: s.board.clone(),
            scaling: s.scaling,
            theme: s.theme,
            jit: s.jit,
            pacing: s.pacing,
            speed_limit: s.speed_limit,
            drawer_open: s.drawer_open,
            console_open: s.console_open,
            stats_open: s.stats_open,
            peripherals_open: s.peripherals_open,
            capture_mode: s.capture_mode,
            zoom_mode: s.zoom_mode,
            pixel_grid: s.pixel_grid,
            touch_viz: s.touch_viz,
            hide_chrome: false,
        }
    }
}

fn default_true() -> bool {
    true
}
fn default_speed_limit() -> f32 {
    1.0
}

fn default_board() -> String {
    "examples/boards/dsi-touch/board.json".to_string()
}

fn default_window_width() -> u32 {
    1280
}

fn default_window_height() -> u32 {
    800
}

fn default_window_scale() -> f32 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// Default firmware `.bin` (empty = none; the GUI refuses to
    /// start without one, CLI or saved).
    #[serde(default)]
    pub firmware: String,
    #[serde(default = "default_board")]
    pub board: String,
    #[serde(default)]
    pub scaling: Scaling,
    #[serde(default)]
    pub keys: KeyBindings,
    /// Window size (logical points) the GUI opens at. Saved on
    /// exit automatically, so the window comes back where it was.
    /// Logical, not physical: see `logical_size`.
    #[serde(default = "default_window_width")]
    pub window_width: u32,
    #[serde(default = "default_window_height")]
    pub window_height: u32,
    /// Zoom for "Fit window to guest": the window is sized to the
    /// guest size times this factor (1.0 = 1:1). Saved on exit
    /// automatically, like the window size.
    #[serde(default = "default_window_scale")]
    pub window_scale: f32,
    // --- B v2 slice 1 session state (auto-saved on exit/launch,
    // see exit_save_session_to; not half-edited text fields) ---
    #[serde(default)]
    pub theme: Theme,
    /// Session drawer open in the running view (closed = guest full-bleed).
    #[serde(default)]
    pub drawer_open: bool,
    /// Console drawer open in the running view.
    #[serde(default)]
    pub console_open: bool,
    #[serde(default)]
    pub stats_open: bool,
    /// Core controls: JIT on/off (RV32_JIT + XTENSA_JIT env on bridge spawn).
    #[serde(default = "default_true")]
    pub jit: bool,
    /// Real-time pacing on/off (bridge --unpaced when off).
    #[serde(default = "default_true")]
    pub pacing: bool,
    /// Speed limit in multiples of real time (bridge
    /// --speed-limit; ignored when pacing is off).
    #[serde(default = "default_speed_limit")]
    pub speed_limit: f32,
    /// Launcher recents, most recent first (capped at 8).
    #[serde(default)]
    pub recents: Vec<RecentSession>,
    /// Firmware library metadata by path.
    #[serde(default)]
    pub library: Vec<LibraryMeta>,
    // --- B v2 slice 2 ---
    #[serde(default)]
    pub capture_mode: CaptureMode,
    #[serde(default)]
    pub zoom_mode: ZoomMode,
    #[serde(default)]
    pub pixel_grid: bool,
    #[serde(default = "default_true")]
    pub touch_viz: bool,
    #[serde(default)]
    pub peripherals_open: bool,
    /// User session profiles (builtins are computed, not stored).
    #[serde(default)]
    pub profiles: Vec<SessionProfile>,
    #[serde(default)]
    pub active_profile: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            firmware: String::new(),
            board: default_board(),
            scaling: Scaling::Nearest,
            keys: KeyBindings::default(),
            window_width: default_window_width(),
            window_height: default_window_height(),
            window_scale: default_window_scale(),
            theme: Theme::Dark,
            drawer_open: false,
            console_open: false,
            stats_open: false,
            jit: true,
            pacing: true,
            speed_limit: 1.0,
            recents: Vec::new(),
            library: Vec::new(),
            capture_mode: CaptureMode::Touch,
            zoom_mode: ZoomMode::Fit,
            pixel_grid: false,
            touch_viz: true,
            peripherals_open: false,
            profiles: Vec::new(),
            active_profile: String::new(),
        }
    }
}

/// `$XDG_CONFIG_HOME/esp-emu-gui/config.toml`, else
/// `~/.config/esp-emu-gui/config.toml`. With neither variable set
/// (audit L10) the config goes next to the executable rather than
/// into whatever directory the GUI happened to be launched from;
/// `"."` is only the last resort when even the executable path is
/// unknown.
pub fn config_path() -> PathBuf {
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    config_path_from(xdg.as_deref(), home.as_deref(), exe_dir.as_deref())
}

/// Pure form of `config_path` (testable without touching the
/// process environment).
fn config_path_from(
    xdg: Option<&str>,
    home: Option<&str>,
    exe_dir: Option<&std::path::Path>,
) -> PathBuf {
    if let Some(x) = xdg.filter(|x| !x.is_empty()) {
        return PathBuf::from(x).join("esp-emu-gui").join("config.toml");
    }
    if let Some(h) = home.filter(|h| !h.is_empty()) {
        return PathBuf::from(h)
            .join(".config")
            .join("esp-emu-gui")
            .join("config.toml");
    }
    let base = exe_dir
        .map(|d| d.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(".config").join("esp-emu-gui").join("config.toml")
}

/// Load the saved settings. Returns defaults plus a warning string
/// when the file is missing (no warning) or unparsable (warning).
pub fn load() -> (Settings, Option<String>) {
    load_from(&config_path())
}

/// Load settings from an explicit path (testable without touching
/// the real config file; `load` delegates to this).
pub fn load_from(path: &std::path::Path) -> (Settings, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(text) => match toml::from_str::<Settings>(&text) {
            Ok(s) => (s, None),
            Err(e) => (
                Settings::default(),
                Some(format!("config {path:?} unparsable ({e}), using defaults")),
            ),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Settings::default(), None),
        Err(e) => (
            Settings::default(),
            Some(format!("cannot read config {path:?} ({e}), using defaults")),
        ),
    }
}

impl Settings {
    /// Write the settings to the config file, creating the
    /// directory if needed. Returns the path written.
    pub fn save(&self) -> std::io::Result<PathBuf> {
        self.save_to(&config_path())
    }

    /// Write the settings to an explicit path, creating the
    /// directory if needed (testable without touching the real
    /// config file; `save` delegates to this).
    ///
    /// Atomic (audit L6): the text goes to a temp file in the
    /// same directory and is renamed over the target, so a crash
    /// mid-write can never leave a truncated config behind for
    /// `load_from` to treat as unparsable.
    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<PathBuf> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "config.toml".to_string());
        let tmp = path.with_file_name(format!(".{file_name}.tmp-{}", std::process::id()));
        let write_tmp = || -> std::io::Result<()> {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp)?;
            // Keep the replaced file's permissions, if it had any.
            if let Ok(meta) = std::fs::metadata(path) {
                let _ = f.set_permissions(meta.permissions());
            }
            f.write_all(text.as_bytes())?;
            f.sync_all()
        };
        if let Err(e) = write_tmp().and_then(|()| std::fs::rename(&tmp, path)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(path.to_path_buf())
    }
}

/// The automatic exit save (audit M5): remember only the window
/// size (and zoom, when known) in the config at `path`, leaving
/// every other saved field exactly as it was on disk.
///
/// If the file exists but cannot be read or parsed, this refuses
/// to overwrite it and returns an error naming the path — the
/// old behaviour loaded defaults for an unparsable file and then
/// wrote those defaults back, silently destroying the saved
/// firmware, board, scaling, and key bindings. A missing file is
/// fine: defaults plus the window fields are written. Returns
/// the settings that were written.
#[allow(dead_code)] // kept for tests + API stability; main uses exit_save_session_to
pub fn exit_save_to(
    path: &std::path::Path,
    window_width: u32,
    window_height: u32,
    window_scale: Option<f32>,
) -> Result<Settings, String> {
    let mut s = match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str::<Settings>(&text).map_err(|e| {
            format!("config {path:?} unparsable ({e}); refusing to overwrite it on exit")
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => {
            return Err(format!(
                "cannot read config {path:?} ({e}); refusing to overwrite it on exit"
            ));
        }
    };
    if let Some(scale) = window_scale {
        s.window_scale = scale;
    }
    s.window_width = window_width;
    s.window_height = window_height;
    s.save_to(path)
        .map_err(|e| format!("window size save to {path:?} failed: {e}"))?;
    Ok(s)
}

impl Settings {
    /// Record a launch in recents + library metadata (B v2
    /// slice 1). Most-recent-first, deduped by firmware+board,
    /// capped at 8 recents.
    /// Apply a session profile to these settings. Firmware/
    /// board only change when the profile names them. Returns
    /// true when core controls changed (restart to apply).
    pub fn apply_profile(&mut self, p: &SessionProfile) -> bool {
        let core_changed = self.jit != p.jit
            || self.pacing != p.pacing
            || (self.speed_limit - p.speed_limit).abs() > f32::EPSILON;
        if !p.firmware.is_empty() {
            self.firmware = p.firmware.clone();
        }
        if !p.board.is_empty() {
            self.board = p.board.clone();
        }
        self.scaling = p.scaling;
        self.theme = p.theme;
        self.jit = p.jit;
        self.pacing = p.pacing;
        self.speed_limit = p.speed_limit;
        self.drawer_open = p.drawer_open;
        self.console_open = p.console_open;
        self.stats_open = p.stats_open;
        self.peripherals_open = p.peripherals_open;
        self.capture_mode = p.capture_mode;
        self.zoom_mode = p.zoom_mode;
        self.pixel_grid = p.pixel_grid;
        self.touch_viz = p.touch_viz;
        self.active_profile = p.name.clone();
        core_changed
    }
    pub fn record_launch(&mut self, firmware: &str, board: &str, chip: &str, now_unix: u64) {
        self.recents
            .retain(|r| !(r.firmware == firmware && r.board == board));
        self.recents.insert(
            0,
            RecentSession {
                firmware: firmware.to_string(),
                board: board.to_string(),
                chip: chip.to_string(),
                last_run_unix: now_unix,
                measured_speed_pct: 0.0,
            },
        );
        self.recents.truncate(8);
        if let Some(m) = self.library.iter_mut().find(|m| m.path == firmware) {
            m.last_run_unix = now_unix;
        } else {
            self.library.push(LibraryMeta {
                path: firmware.to_string(),
                last_run_unix: now_unix,
                measured_speed_pct: 0.0,
                profile: String::new(),
            });
        }
    }
    /// Record a measured core speed for a firmware (launcher /
    /// library "measured speed" column).
    pub fn record_speed(&mut self, firmware: &str, pct: f64) {
        if pct <= 0.0 {
            return;
        }
        for r in self.recents.iter_mut().filter(|r| r.firmware == firmware) {
            r.measured_speed_pct = pct;
        }
        if let Some(m) = self.library.iter_mut().find(|m| m.path == firmware) {
            m.measured_speed_pct = pct;
        }
    }
}

/// Session-state exit save (B v2 slice 1): like `exit_save_to`
/// but also merges the auto-saved session fields (theme,
/// drawers, core controls, recents, library) from the live
/// snapshot. Firmware/board/scaling/keys keep explicit-save
/// semantics: they come from disk, never from a half-edited
/// snapshot. Refuses to overwrite an unparsable config (M5).
pub fn exit_save_session_to(
    path: &std::path::Path,
    window_width: u32,
    window_height: u32,
    snapshot: &Settings,
) -> Result<Settings, String> {
    let mut s = match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str::<Settings>(&text).map_err(|e| {
            format!("config {path:?} unparsable ({e}); refusing to overwrite it on exit")
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => {
            return Err(format!(
                "cannot read config {path:?} ({e}); refusing to overwrite it on exit"
            ))
        }
    };
    s.window_width = window_width;
    s.window_height = window_height;
    s.window_scale = snapshot.window_scale;
    s.theme = snapshot.theme;
    s.drawer_open = snapshot.drawer_open;
    s.console_open = snapshot.console_open;
    s.stats_open = snapshot.stats_open;
    s.jit = snapshot.jit;
    s.pacing = snapshot.pacing;
    s.speed_limit = snapshot.speed_limit;
    s.recents = snapshot.recents.clone();
    s.library = snapshot.library.clone();
    s.capture_mode = snapshot.capture_mode;
    s.zoom_mode = snapshot.zoom_mode;
    s.pixel_grid = snapshot.pixel_grid;
    s.touch_viz = snapshot.touch_viz;
    s.peripherals_open = snapshot.peripherals_open;
    s.profiles = snapshot.profiles.clone();
    s.active_profile = snapshot.active_profile.clone();
    s.save_to(path)
        .map_err(|e| format!("session save to {path:?} failed: {e}"))?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_round_trip() {
        for action in BindingAction::all() {
            let keys = KeyBindings::default();
            let code = keys.get(action);
            assert_eq!(parse_keycode(keys.name(action)), Some(code));
        }
    }

    #[test]
    fn set_rejects_keys_outside_table() {
        // Audit M3: Shift/CapsLock/F13 used to store a name `get`
        // could not resolve, silently keeping the default.
        let mut keys = KeyBindings::default();
        for code in [KeyCode::ShiftLeft, KeyCode::CapsLock, KeyCode::F13] {
            assert!(!keys.set(BindingAction::Quit, code));
            assert_eq!(keys.get(BindingAction::Quit), KeyCode::KeyQ);
            assert_eq!(keys.name(BindingAction::Quit), "KeyQ");
        }
        assert!(keys.set(BindingAction::Quit, KeyCode::F12));
        assert_eq!(keys.get(BindingAction::Quit), KeyCode::F12);
    }

    #[test]
    fn conflicts_reports_shared_keys() {
        let mut keys = KeyBindings::default();
        assert!(keys.conflicts().is_empty());
        assert!(keys.set(BindingAction::Pause, KeyCode::KeyQ));
        assert_eq!(
            keys.conflicts(),
            vec![(BindingAction::Quit, BindingAction::Pause)]
        );
    }

    #[test]
    fn unknown_key_name_falls_back() {
        let mut keys = KeyBindings::default();
        keys.screenshot = "NoSuchKey".to_string();
        assert_eq!(keys.get(BindingAction::Screenshot), KeyCode::KeyS);
    }

    #[test]
    fn settings_toml_round_trip() {
        let mut s = Settings::default();
        s.firmware = "open-solar-esp32-muse-opt.bin".to_string();
        s.scaling = Scaling::Linear;
        s.keys.set(BindingAction::Quit, KeyCode::F12);
        let text = toml::to_string_pretty(&s).unwrap();
        let back: Settings = toml::from_str(&text).unwrap();
        assert_eq!(back.firmware, s.firmware);
        assert_eq!(back.scaling, Scaling::Linear);
        assert_eq!(back.keys.get(BindingAction::Quit), KeyCode::F12);
        assert_eq!(back.board, s.board);
    }

    #[test]
    fn empty_config_means_defaults() {
        let s: Settings = toml::from_str("").unwrap();
        assert_eq!(s.scaling, Scaling::Nearest);
        assert_eq!(s.keys.get(BindingAction::Quit), KeyCode::KeyQ);
        assert_eq!(s.board, default_board());
        assert_eq!(s.window_width, 1280);
        assert_eq!(s.window_height, 800);
        assert_eq!(s.window_scale, 1.0);
    }

    #[test]
    fn old_config_without_new_fields_parses() {
        // A config saved before FullReset / FitWindow / window
        // size existed must still load, with defaults filled in.
        let s: Settings = toml::from_str(
            "firmware = \"x.bin\"\nboard = \"b.json\"\nscaling = \"Linear\"\n\
             [keys]\nscreenshot = \"KeyS\"\nquit = \"KeyQ\"\nhide_chrome = \"KeyH\"\n\
             guest_reset = \"KeyR\"\npause = \"KeyP\"\n",
        )
        .unwrap();
        assert_eq!(s.keys.get(BindingAction::FullReset), KeyCode::F5);
        assert_eq!(s.keys.get(BindingAction::FitWindow), KeyCode::KeyF);
        assert_eq!(s.window_width, 1280);
        assert_eq!(s.window_scale, 1.0);
    }

    #[test]
    fn window_fields_round_trip() {
        let mut s = Settings::default();
        s.window_width = 1920;
        s.window_height = 1200;
        s.window_scale = 1.5;
        let text = toml::to_string_pretty(&s).unwrap();
        let back: Settings = toml::from_str(&text).unwrap();
        assert_eq!(back.window_width, 1920);
        assert_eq!(back.window_height, 1200);
        assert_eq!(back.window_scale, 1.5);
    }

    #[test]
    fn short_key_names() {
        assert_eq!(short_key_name("KeyH"), "H");
        assert_eq!(short_key_name("KeyK"), "K");
        assert_eq!(short_key_name("Digit1"), "1");
        assert_eq!(short_key_name("F5"), "F5");
        assert_eq!(short_key_name("Space"), "Space");
        assert_eq!(short_key_name("Escape"), "Escape");
        let mut keys = KeyBindings::default();
        keys.hide_chrome = "KeyK".to_string();
        assert_eq!(keys.short_name(BindingAction::HideChrome), "K");
        assert_eq!(
            KeyBindings::default().short_name(BindingAction::HideChrome),
            "H"
        );
    }

    #[test]
    fn logical_size_conversion() {
        // HiDPI scale 2: the Dell window-size round-trip bug —
        // 2560x1600 physical is 1280x800 logical, not 2560x1600.
        assert_eq!(logical_size(2560, 1600, 2.0), (1280, 800));
        assert_eq!(logical_size(3840, 2026, 2.0), (1920, 1013));
        assert_eq!(logical_size(1280, 800, 1.0), (1280, 800));
        assert_eq!(logical_size(1920, 800, 1.0), (1920, 800));
        // Degenerate scale factors fall back to the physical size.
        assert_eq!(logical_size(800, 600, 0.0), (800, 600));
        assert_eq!(logical_size(800, 600, f64::NAN), (800, 600));
    }

    #[test]
    fn save_to_load_from_round_trip() {
        // File round-trip, including a rebound key and the window
        // fields — the save path the Settings panel uses, without
        // touching the real config file.
        let dir = std::env::temp_dir().join("esp-emu-gui-settings-test");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("config.toml");
        let mut s = Settings::default();
        s.firmware = "open-solar-esp32-muse-opt.bin".to_string();
        s.scaling = Scaling::Linear;
        s.window_width = 1920;
        s.window_height = 1013;
        s.window_scale = 1.5;
        s.keys.set(BindingAction::HideChrome, KeyCode::KeyJ);
        s.keys.set(BindingAction::Screenshot, KeyCode::KeyX);
        s.save_to(&path).unwrap();
        let (back, warn) = load_from(&path);
        assert!(warn.is_none());
        assert_eq!(back.firmware, s.firmware);
        assert_eq!(back.scaling, Scaling::Linear);
        assert_eq!(back.window_width, 1920);
        assert_eq!(back.window_height, 1013);
        assert_eq!(back.window_scale, 1.5);
        assert_eq!(back.keys.get(BindingAction::HideChrome), KeyCode::KeyJ);
        assert_eq!(back.keys.get(BindingAction::Screenshot), KeyCode::KeyX);
        assert_eq!(back.keys.short_name(BindingAction::HideChrome), "J");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("esp-emu-gui-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn exit_save_preserves_unparsable_config() {
        // Audit M5: a corrupt config must survive the exit save
        // byte for byte — never be replaced with defaults.
        let dir = test_dir("exit-save-corrupt");
        let path = dir.join("config.toml");
        let corrupt = "firmware = \"saved.bin\"\nthis is not toml [[[";
        std::fs::write(&path, corrupt).unwrap();
        let err = exit_save_to(&path, 1920, 800, Some(1.5)).unwrap_err();
        assert!(err.contains("refusing to overwrite"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), corrupt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exit_save_keeps_other_fields_and_creates_missing() {
        let dir = test_dir("exit-save-valid");
        let path = dir.join("config.toml");
        // Missing file: defaults plus the window fields.
        let s = exit_save_to(&path, 1280, 800, None).unwrap();
        assert_eq!((s.window_width, s.window_height), (1280, 800));
        // Existing valid file: only window fields change.
        let saved = Settings {
            firmware: "saved.bin".to_string(),
            scaling: Scaling::Linear,
            ..Default::default()
        };
        saved.save_to(&path).unwrap();
        let s = exit_save_to(&path, 1920, 1013, Some(1.5)).unwrap();
        assert_eq!(s.firmware, "saved.bin");
        assert_eq!(s.scaling, Scaling::Linear);
        assert_eq!((s.window_width, s.window_height), (1920, 1013));
        assert_eq!(s.window_scale, 1.5);
        let (back, warn) = load_from(&path);
        assert!(warn.is_none());
        assert_eq!(back.firmware, "saved.bin");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_to_is_atomic_and_leaves_no_temp() {
        // Audit L6: after a save the directory holds only the
        // config — the temp file was renamed, not left behind —
        // and a second save replaces the first cleanly.
        let dir = test_dir("atomic-save");
        let path = dir.join("config.toml");
        let mut s = Settings {
            firmware: "one.bin".to_string(),
            ..Default::default()
        };
        s.save_to(&path).unwrap();
        s.firmware = "two.bin".to_string();
        s.save_to(&path).unwrap();
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["config.toml".to_string()]);
        let (back, warn) = load_from(&path);
        assert!(warn.is_none());
        assert_eq!(back.firmware, "two.bin");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profiles_builtin_and_apply() {
        let names: Vec<_> = SessionProfile::builtins()
            .iter()
            .map(|p| p.name.clone())
            .collect();
        assert_eq!(names, vec!["Desk demo", "Touch test", "Perf", "Headless"]);
        let mut s = Settings::default();
        s.firmware = "keep.bin".to_string();
        let perf = SessionProfile::builtin("Perf");
        assert!(s.apply_profile(&perf));
        assert_eq!(s.firmware, "keep.bin"); // empty = keep current
        assert!(!s.pacing && s.stats_open && s.peripherals_open);
        assert_eq!(s.active_profile, "Perf");
        // Round-trip through TOML incl. user profile.
        s.profiles.push(SessionProfile::from_settings("Mine", &s));
        s.capture_mode = CaptureMode::Keyboard;
        s.zoom_mode = ZoomMode::TwoToOne;
        s.pixel_grid = true;
        let back: Settings = toml::from_str(&toml::to_string_pretty(&s).unwrap()).unwrap();
        assert_eq!(back.profiles.len(), 1);
        assert_eq!(back.capture_mode, CaptureMode::Keyboard);
        assert_eq!(back.zoom_mode.factor(1.5), 2.0);
        assert_eq!(ZoomMode::Fit.factor(1.5), 1.5);
        assert!(back.pixel_grid && back.touch_viz);
    }

    #[test]
    fn config_path_fallbacks() {
        // Audit L10: no XDG and no HOME must not mean "./.config"
        // in the launch directory when the exe dir is known.
        let exe = std::path::Path::new("/opt/esp-emu-gui");
        assert_eq!(
            config_path_from(Some("/xdg"), Some("/home/u"), Some(exe)),
            PathBuf::from("/xdg/esp-emu-gui/config.toml")
        );
        assert_eq!(
            config_path_from(Some(""), Some("/home/u"), Some(exe)),
            PathBuf::from("/home/u/.config/esp-emu-gui/config.toml")
        );
        assert_eq!(
            config_path_from(None, None, Some(exe)),
            PathBuf::from("/opt/esp-emu-gui/.config/esp-emu-gui/config.toml")
        );
        assert_eq!(
            config_path_from(None, Some(""), None),
            PathBuf::from("./.config/esp-emu-gui/config.toml")
        );
    }
}
