//! board.json loading: `{"parts": {"touch": {"module":
//! "gt911.wasm", "pins": {"SCL": 8, "SDA": 7}, "addr": 93}}}`.
//! A pin wired to the chip's EN is `"RESET": "EN"` (EN has no
//! GPIO number); it lands in PartConfig.en_pins, not pins.
//! Module paths resolve relative to the board file's directory,
//! then `ESP_PARTS_DIR`, then the current directory.

use crate::proto::PartConfig;
use crate::{Part, Router};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct BoardFile {
    parts: BTreeMap<String, PartEntry>,
}

#[derive(Deserialize)]
struct PartEntry {
    module: String,
    #[serde(default)]
    pins: BTreeMap<String, PinValue>,
    #[serde(default)]
    addr: u32,
    #[serde(default)]
    en_pins: Vec<String>,
}

/// A board pin: a GPIO number, or `"EN"` for the chip's reset
/// input (examples/boards/watchdog).
#[derive(Deserialize)]
#[serde(untagged)]
enum PinValue {
    Gpio(u32),
    Named(String),
}

fn resolve_module(board_dir: &Path, module: &str) -> Option<PathBuf> {
    let mut candidates = vec![board_dir.join(module), PathBuf::from(module)];
    if let Ok(dir) = std::env::var("ESP_PARTS_DIR") {
        candidates.insert(0, Path::new(&dir).join(module));
    }
    // examples/boards/<board>/board.json -> examples/parts/<stem>/
    // build output, so a freshly built part is found in-tree.
    if let Some(stem) = module.strip_suffix(".wasm") {
        candidates.push(
            board_dir
                .join("../../parts")
                .join(stem)
                .join("target/wasm32-unknown-unknown/release")
                .join(module),
        );
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Load every part on a board into a router. One bad part fails
/// the board load with its name — a board that silently drops a
/// device is worse than one that refuses to start.
pub fn load_board(path: &Path) -> Result<Router, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read board {}: {e}", path.display()))?;
    let board: BoardFile =
        serde_json::from_str(&text).map_err(|e| format!("board {}: {e}", path.display()))?;
    let board_dir = path.parent().unwrap_or(Path::new("."));
    let mut router = Router::default();
    for (name, entry) in &board.parts {
        let module_path = resolve_module(board_dir, &entry.module).ok_or_else(|| {
            format!(
                "part {name}: module {} not found (board dir, ESP_PARTS_DIR, cwd, examples/parts build output)",
                entry.module
            )
        })?;
        let wasm = std::fs::read(&module_path)
            .map_err(|e| format!("part {name}: cannot read {}: {e}", module_path.display()))?;
        let mut pins = BTreeMap::new();
        let mut en_pins = entry.en_pins.clone();
        for (pin_name, value) in &entry.pins {
            match value {
                PinValue::Gpio(n) => {
                    pins.insert(pin_name.clone(), *n);
                }
                PinValue::Named(name) if name == "EN" => en_pins.push(pin_name.clone()),
                PinValue::Named(name) => {
                    return Err(format!(
                        "part {name}: pin {pin_name} wired to {name:?}; only a GPIO number or \"EN\" is a board pin"
                    ));
                }
            }
        }
        let config = PartConfig {
            pins,
            addr: entry.addr,
            en_pins,
        };
        let part = Part::load(name, &wasm, &config)?;
        eprintln!(
            "[parts-host] loaded part {name} ({}) from {}: {} claim(s){}",
            part.name,
            module_path.display(),
            part.claims.len(),
            if part.claims.is_empty() {
                String::new()
            } else {
                format!(
                    ", kinds: {}",
                    part.claims
                        .iter()
                        .map(crate::claim_kind)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        );
        router.add(part)?;
    }
    Ok(router)
}
