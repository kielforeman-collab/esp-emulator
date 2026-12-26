//! board.json loading: `{"parts": {"touch": {"module":
//! "gt911.wasm", "pins": {"SCL": 8, "SDA": 7}, "addr": 93}}}`.
//! A pin wired to the chip's EN is `"RESET": "EN"` (EN has no
//! GPIO number); it lands in PartConfig.en_pins, not pins.
//! Upstream 1.6 `wires`: `{"type":"net","net":64,"parts":
//! ["mux","t0"]}` joins parts on a net (a GPIO for a net the
//! chip shares, 64 up for one only parts are on) and
//! `{"type":"pads","pads":[17,16]}` joins two chip pads.
//! Other upstream wire/device kinds (regfile, sdcard, nand,
//! rmt-loopback) are refused by name here, not silently
//! ignored: this host does not model them.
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
    #[serde(default)]
    parts: BTreeMap<String, PartEntry>,
    #[serde(default)]
    wires: Vec<WireEntry>,
    #[serde(default)]
    devices: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize)]
struct WireEntry {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    net: Option<u32>,
    #[serde(default)]
    parts: Vec<String>,
    #[serde(default)]
    pads: Vec<u32>,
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
    if !board.devices.is_empty() {
        return Err(format!(
            "board {}: devices ({}) are not modelled by this host (upstream regfile/sdcard/nand); refused rather than silently dropped",
            path.display(),
            board.devices.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let mut router = Router::default();
    let mut part_pins: BTreeMap<String, Vec<u32>> = BTreeMap::new();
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
        part_pins.insert(name.clone(), pins.values().copied().collect());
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
    // Wires, validated as upstream states: a net wire names
    // placed parts each with the net's number among its pins,
    // two or more, none twice, one wire per number; a pads
    // wire joins two different chip pads.
    let mut nets: Vec<(u32, Vec<usize>)> = Vec::new();
    let mut pad_wires: Vec<(u32, u32)> = Vec::new();
    for wire in &board.wires {
        match wire.kind.as_str() {
            "net" => {
                let net = wire.net.ok_or_else(|| {
                    format!("board {}: net wire without a net number", path.display())
                })?;
                if nets.iter().any(|(n, _)| *n == net) {
                    return Err(format!("wire net {net}: two net wires have this number"));
                }
                if wire.parts.len() < 2 {
                    return Err(format!(
                        "wire net {net}: a net wire names two parts or more"
                    ));
                }
                let mut members = Vec::new();
                for name in &wire.parts {
                    let idx = router
                        .parts
                        .iter()
                        .position(|p| &p.board_name == name)
                        .ok_or_else(|| {
                            format!("wire net {net}: the board has no part named {name}")
                        })?;
                    if members.contains(&idx) {
                        return Err(format!("wire net {net}: part {name} is named twice"));
                    }
                    if !part_pins.get(name).is_some_and(|pins| pins.contains(&net)) {
                        return Err(format!(
                            "wire net {net}: part {name} has no pin wired to {net}"
                        ));
                    }
                    members.push(idx);
                }
                nets.push((net, members));
            }
            "pads" => {
                let [a, b] = wire.pads[..] else {
                    return Err(format!(
                        "board {}: pads wire names exactly two pads",
                        path.display()
                    ));
                };
                if a == b || a >= crate::MAX_GPIO_PIN || b >= crate::MAX_GPIO_PIN {
                    return Err(format!(
                        "wire pads {a}, {b}: pads are two different chip pads (a net from 64 up is a net wire)"
                    ));
                }
                pad_wires.push((a, b));
            }
            other => {
                return Err(format!(
                    "board {}: wire type {other:?} is not modelled by this host; refused rather than silently dropped",
                    path.display()
                ));
            }
        }
    }
    if !nets.is_empty() || !pad_wires.is_empty() {
        eprintln!(
            "[parts-host] board wires: {} net(s), {} pads wire(s)",
            nets.len(),
            pad_wires.len()
        );
        router.set_wires(nets, pad_wires)?;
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

    fn minimal_part_wasm() -> Vec<u8> {
        // Register{proto_version:1, name:"t"} hand-encoded.
        let register: &[u8] = &[0x08, 0x01, 0x12, 0x01, b't'];
        let esc = register
            .iter()
            .map(|x| format!("\\{x:02x}"))
            .collect::<String>();
        wat::parse_str(format!(
            r#"(module
              (memory (export "memory") 1)
              (data (i32.const 2048) "{esc}")
              (func (export "part_abi_version") (result i32) i32.const 1)
              (func (export "part_buffer") (result i32) i32.const 1024)
              (func (export "part_buffer_len") (result i32) i32.const 512)
              (func (export "part_configure") (param i32))
              (func (export "part_register") (result i32)
                (memory.copy (i32.const 1024) (i32.const 2048) (i32.const 5))
                i32.const 5)
              (func (export "part_on_pins") (param i64 i64))
              (func (export "part_poll") (param i64) (result i32) i32.const 0)
              (func (export "part_on_message") (param i32))
              (func (export "part_on_input") (param i32))
            )"#
        ))
        .unwrap()
    }

    #[test]
    fn board_wires_load_and_validate() {
        let dir = temp_dir("wires");
        write(&dir.join("a.wasm"), &minimal_part_wasm());
        let board = |wires: &str| {
            let text = format!(
                r#"{{"parts":{{"knob":{{"module":"a.wasm","pins":{{"W":1}}}},"adc":{{"module":"a.wasm","pins":{{"A0":1,"SCL":6,"SDA":5}}}}}},"wires":{wires}}}"#
            );
            write(&dir.join("board.json"), text.as_bytes());
            load_board(&dir.join("board.json"))
        };
        let router = board(
            r#"[{"type":"net","net":1,"parts":["knob","adc"]},{"type":"pads","pads":[17,16]}]"#,
        )
        .unwrap();
        assert_eq!(router.net_members(1).len(), 2);
        assert_eq!(router.pad_wires, [(17, 16)]);
        for (wires, want) in [
            (
                r#"[{"type":"net","net":1,"parts":["knob","nope"]}]"#,
                "no part named",
            ),
            (
                r#"[{"type":"net","net":2,"parts":["knob","adc"]}]"#,
                "no pin wired",
            ),
            (
                r#"[{"type":"net","net":1,"parts":["knob"]}]"#,
                "two parts or more",
            ),
            (
                r#"[{"type":"net","net":1,"parts":["knob","adc"]},{"type":"net","net":1,"parts":["knob","adc"]}]"#,
                "two net wires",
            ),
            (
                r#"[{"type":"pads","pads":[17,64]}]"#,
                "two different chip pads",
            ),
            (r#"[{"type":"rmt-loopback","tx":0,"rx":2}]"#, "not modelled"),
        ] {
            let err = board(wires).err().expect("wire must refuse");
            assert!(err.contains(want), "{err} lacks {want}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
