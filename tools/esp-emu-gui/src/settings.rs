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

/// Display scaling. pixels ties the texture filter to the scaling
/// mode (pixels 0.17 `ScalingRenderer`): PixelPerfect uses the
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
    pub fn pixels_mode(self) -> pixels::ScalingMode {
        match self {
            Scaling::Nearest => pixels::ScalingMode::PixelPerfect,
            Scaling::Linear => pixels::ScalingMode::Fill,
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
        }
    }
}

/// `$XDG_CONFIG_HOME/esp-emu-gui/config.toml`, else
/// `~/.config/esp-emu-gui/config.toml`.
pub fn config_path() -> PathBuf {
    if let Ok(x) = std::env::var("XDG_CONFIG_HOME") {
        if !x.is_empty() {
            return PathBuf::from(x).join("esp-emu-gui").join("config.toml");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".config")
        .join("esp-emu-gui")
        .join("config.toml")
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
    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<PathBuf> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, text)?;
        Ok(path.to_path_buf())
    }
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
}
