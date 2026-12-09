//! Persistent settings (Phase 4): the defaults the user would
//! otherwise have to pass on the command line every launch —
//! firmware `.bin`, board, display scaling, key bindings.
//!
//! Location (conventional XDG location, no `dirs` dependency):
//! `$XDG_CONFIG_HOME/esp-emu-gui/config.toml`, falling back to
//! `~/.config/esp-emu-gui/config.toml`. CLI flags override saved
//! values when given. A missing file means defaults; an unparsable
//! file means defaults plus a warning (never a failed launch).
//! Saving is explicit (the chrome's "Save settings" button), so a
//! half-edited field can never clobber the saved file by accident.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use winit::keyboard::KeyCode;

/// Display scaling. pixels ties the texture filter to the scaling
/// mode (pixels 0.17 `ScalingRenderer`): PixelPerfect uses the
/// nearest-neighbour sampler with integer scaling and a letterbox
/// border; Fill uses the linear sampler and stretches (aspect
/// preserved) to fill the window. Nearest is the default — it is
/// the behaviour Phases 1–3 shipped, and the one that keeps the
/// firmware's text crisp.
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
            Scaling::Nearest => "Nearest (pixel-perfect)",
            Scaling::Linear => "Linear (fill)",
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
}

impl BindingAction {
    pub fn label(self) -> &'static str {
        match self {
            BindingAction::Screenshot => "Screenshot",
            BindingAction::Quit => "Quit",
            BindingAction::HideChrome => "Hide chrome",
            BindingAction::GuestReset => "Guest reset",
            BindingAction::Pause => "Pause / resume",
        }
    }

    pub fn all() -> [BindingAction; 5] {
        [
            BindingAction::Screenshot,
            BindingAction::Quit,
            BindingAction::HideChrome,
            BindingAction::GuestReset,
            BindingAction::Pause,
        ]
    }
}

/// Key bindings, stored as winit `KeyCode` debug names ("KeyS",
/// "KeyQ", ...) so the file stays human-readable and editable.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyBindings {
    pub screenshot: String,
    pub quit: String,
    pub hide_chrome: String,
    pub guest_reset: String,
    pub pause: String,
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            screenshot: "KeyS".to_string(),
            quit: "KeyQ".to_string(),
            hide_chrome: "KeyH".to_string(),
            guest_reset: "KeyR".to_string(),
            pause: "KeyP".to_string(),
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
        }
    }

    pub fn set(&mut self, action: BindingAction, code: KeyCode) {
        let name = format!("{code:?}");
        match action {
            BindingAction::Screenshot => self.screenshot = name,
            BindingAction::Quit => self.quit = name,
            BindingAction::HideChrome => self.hide_chrome = name,
            BindingAction::GuestReset => self.guest_reset = name,
            BindingAction::Pause => self.pause = name,
        }
    }
}

fn default_board() -> String {
    "examples/boards/dsi-touch/board.json".to_string()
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
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            firmware: String::new(),
            board: default_board(),
            scaling: Scaling::Nearest,
            keys: KeyBindings::default(),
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
    let path = config_path();
    match std::fs::read_to_string(&path) {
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
        let path = config_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(&path, text)?;
        Ok(path)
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
    }
}
