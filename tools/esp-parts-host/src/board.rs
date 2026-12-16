//! board.json loading: `{"parts": {"touch": {"module":
//! "gt911.wasm", "pins": {"SCL": 8, "SDA": 7}, "addr": 93}}}`.
//! A pin wired to the chip's EN is `"RESET": "EN"` (EN has no
//! GPIO number); it lands in PartConfig.en_pins, not pins.
//!
//! Module resolution (audit high 8): a module path must be
//! relative with no `..` — a shared board.json cannot name a
//! wasm outside the places the operator chose. Candidates, in
//! order: the board file's directory, then `ESP_PARTS_DIR`
//! when the operator set it (it no longer silently wins over
//! the board dir), then the in-tree
//! `examples/parts/<stem>` build output for a bare
//! `<stem>.wasm` name. There is no cwd fallback: resolving a
//! module from wherever the process was launched is the
//! DLL-planting pattern. A candidate that is a symlink out of
//! its base directory is refused the same way.

use crate::proto::PartConfig;
use crate::{Part, Router};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// Largest board.json / part wasm read into memory. Real
/// boards are a few hundred bytes and the largest example
/// part is ~213 KiB; these caps only refuse accidents and
/// crafted files.
const MAX_BOARD_BYTES: u64 = 1 << 20;
const MAX_MODULE_BYTES: u64 = 16 << 20;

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

/// A module path is confined when it is relative and every
/// component is a plain name: no absolute path, no `..`, no
/// `.` or root/prefix components. Subdirectories under a base
/// (`sub/part.wasm`) stay legal.
fn confined_module(module: &str) -> Result<PathBuf, String> {
    let path = Path::new(module);
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => out.push(name),
            _ => {
                return Err(format!(
                    "module {module:?} is not a confined relative path \
                     (absolute and .. paths are refused; put the wasm beside \
                     the board file or set ESP_PARTS_DIR)"
                ))
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(format!("module {module:?} is empty"));
    }
    Ok(out)
}

/// `candidate` under `base`, canonicalized, or None when it is
/// not a file or a symlink leads out of the base.
fn confined_file(base: &Path, rel: &Path) -> Option<PathBuf> {
    let candidate = base.join(rel);
    if !candidate.is_file() {
        return None;
    }
    let base = base.canonicalize().ok()?;
    let candidate = candidate.canonicalize().ok()?;
    candidate.starts_with(&base).then_some(candidate)
}

/// Resolve `module` against the board dir, then the operator's
/// `ESP_PARTS_DIR` (passed in so tests do not mutate the
/// environment), then the examples/parts build output.
fn resolve_module(
    board_dir: &Path,
    parts_dir: Option<&Path>,
    module: &str,
) -> Result<Option<PathBuf>, String> {
    let rel = confined_module(module)?;
    if let Some(p) = confined_file(board_dir, &rel) {
        return Ok(Some(p));
    }
    if let Some(dir) = parts_dir {
        if let Some(p) = confined_file(dir, &rel) {
            return Ok(Some(p));
        }
    }
    // examples/boards/<board>/board.json -> examples/parts/<stem>/
    // build output, so a freshly built part is found in-tree.
    // Bare `<stem>.wasm` only, and the stem is a plain name
    // because the module path was confined above.
    if rel.components().count() == 1 {
        if let Some(stem) = module.strip_suffix(".wasm") {
            let base = board_dir.join("../../parts").join(stem);
            let rel = Path::new("target/wasm32-unknown-unknown/release").join(module);
            if let Some(p) = confined_file(&base, &rel) {
                return Ok(Some(p));
            }
        }
    }
    Ok(None)
}

fn read_capped(path: &Path, cap: u64, what: &str) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(path)
        .map_err(|e| format!("cannot read {what} {}: {e}", path.display()))?
        .len();
    if len > cap {
        return Err(format!(
            "{what} {} is {len} bytes, over the {cap}-byte cap",
            path.display()
        ));
    }
    std::fs::read(path).map_err(|e| format!("cannot read {what} {}: {e}", path.display()))
}

/// Load every part on a board into a router. One bad part fails
/// the board load with its name — a board that silently drops a
/// device is worse than one that refuses to start.
pub fn load_board(path: &Path) -> Result<Router, String> {
    let text = String::from_utf8(read_capped(path, MAX_BOARD_BYTES, "board")?)
        .map_err(|_| format!("board {} is not valid UTF-8", path.display()))?;
    let board: BoardFile =
        serde_json::from_str(&text).map_err(|e| format!("board {}: {e}", path.display()))?;
    let board_dir = path.parent().unwrap_or(Path::new("."));
    // Explicit operator override only; empty means unset.
    let parts_dir = std::env::var_os("ESP_PARTS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    // Part-count cap before any module is read or loaded
    // (audit medium 20); Router::add enforces it again.
    if board.parts.len() > crate::MAX_PARTS {
        return Err(format!(
            "board {}: {} parts, over the {}-part cap",
            path.display(),
            board.parts.len(),
            crate::MAX_PARTS
        ));
    }
    let mut router = Router::default();
    for (name, entry) in &board.parts {
        let module_path = resolve_module(board_dir, parts_dir.as_deref(), &entry.module)
            .map_err(|e| format!("part {name}: {e}"))?
            .ok_or_else(|| {
                format!(
                    "part {name}: module {} not found (board dir, ESP_PARTS_DIR, \
                     examples/parts build output; cwd is not searched)",
                    entry.module
                )
            })?;
        let wasm = read_capped(
            &module_path,
            MAX_MODULE_BYTES,
            &format!("part {name} module"),
        )?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh temp directory per test (no tempfile dependency).
    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "esp-parts-board-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// Audit high 8: absolute and `..` module paths are refused
    /// by name, however the file exists.
    #[test]
    fn traversal_and_absolute_modules_refused() {
        let board = temp_dir("trav");
        write(&board.join("outside.wasm"), b"x");
        for module in [
            "../outside.wasm",
            "sub/../../outside.wasm",
            "/etc/passwd",
            "./outside.wasm",
            "",
        ] {
            let err = resolve_module(&board, None, module).unwrap_err();
            assert!(
                err.contains("confined") || err.contains("empty"),
                "{module}: {err}"
            );
        }
        // The plain name beside the board file resolves.
        let got = resolve_module(&board, None, "outside.wasm")
            .unwrap()
            .unwrap();
        assert_eq!(got, board.join("outside.wasm").canonicalize().unwrap());
        // A subdirectory under the board dir is confined too.
        write(&board.join("sub/part.wasm"), b"x");
        assert!(resolve_module(&board, None, "sub/part.wasm")
            .unwrap()
            .is_some());
        std::fs::remove_dir_all(&board).ok();
    }

    /// Audit high 8: ESP_PARTS_DIR is an explicit fallback, not
    /// an override — the board dir wins when both have the
    /// module, and without it there is no cwd search.
    #[test]
    fn board_dir_wins_over_parts_dir_and_no_cwd_fallback() {
        let board = temp_dir("board");
        let parts = temp_dir("parts");
        write(&parts.join("gt911.wasm"), b"from parts dir");
        // Only in ESP_PARTS_DIR: found there.
        let got = resolve_module(&board, Some(&parts), "gt911.wasm")
            .unwrap()
            .unwrap();
        assert_eq!(got, parts.join("gt911.wasm").canonicalize().unwrap());
        // In both: the board dir's copy wins.
        write(&board.join("gt911.wasm"), b"from board dir");
        let got = resolve_module(&board, Some(&parts), "gt911.wasm")
            .unwrap()
            .unwrap();
        assert_eq!(got, board.join("gt911.wasm").canonicalize().unwrap());
        // Neither, and no ESP_PARTS_DIR: not found — the cwd
        // (the package root under cargo test) is never a
        // candidate, even for a name that exists there.
        assert!(resolve_module(&board, None, "Cargo.toml")
            .unwrap()
            .is_none());
        std::fs::remove_dir_all(&board).ok();
        std::fs::remove_dir_all(&parts).ok();
    }

    /// Audit high 8: examples/boards/<board> still finds the
    /// in-tree examples/parts/<stem> build output.
    #[test]
    fn examples_parts_build_output_still_resolves() {
        let root = temp_dir("examples");
        let board_dir = root.join("examples/boards/dsi-touch");
        std::fs::create_dir_all(&board_dir).unwrap();
        let built =
            root.join("examples/parts/gt911/target/wasm32-unknown-unknown/release/gt911.wasm");
        write(&built, b"wasm");
        let got = resolve_module(&board_dir, None, "gt911.wasm")
            .unwrap()
            .unwrap();
        assert_eq!(got, built.canonicalize().unwrap());
        // A stem that would escape is refused before this path
        // is ever built.
        assert!(resolve_module(&board_dir, None, "../gt911.wasm").is_err());
        std::fs::remove_dir_all(&root).ok();
    }

    /// Audit high 8: a symlink inside the board dir pointing
    /// out of it does not smuggle a module in.
    #[cfg(unix)]
    #[test]
    fn symlink_escape_refused() {
        let board = temp_dir("link-board");
        let elsewhere = temp_dir("link-else");
        write(&elsewhere.join("evil.wasm"), b"x");
        std::os::unix::fs::symlink(elsewhere.join("evil.wasm"), board.join("evil.wasm")).unwrap();
        assert!(resolve_module(&board, None, "evil.wasm").unwrap().is_none());
        // A symlink that stays inside the board dir is fine.
        write(&board.join("real.wasm"), b"x");
        std::os::unix::fs::symlink(board.join("real.wasm"), board.join("alias.wasm")).unwrap();
        assert!(resolve_module(&board, None, "alias.wasm")
            .unwrap()
            .is_some());
        std::fs::remove_dir_all(&board).ok();
        std::fs::remove_dir_all(&elsewhere).ok();
    }
}
