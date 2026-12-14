//! Firmware library + board cards (GUI B v2 slice 1): chip
//! auto-detect from the ESP image header, SHA-256, size, and
//! the launcher's board presets. Pure/file-reading helpers —
//! the chrome renders, app.rs launches.

use crate::settings::Settings;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

/// A launcher board card: a known board + the firmware naming
/// pattern that belongs on it, with the measured speed from
/// the core-speed phases (docs/core-speed-*-report.md).
#[derive(Debug, Clone)]
pub struct BoardCard {
    pub name: &'static str,
    pub chip: &'static str,
    pub board: &'static str,
    pub geometry: &'static str,
    pub touch: &'static str,
    /// Measured core speed label (Dell, Phase 4 / Phase 0).
    pub measured: &'static str,
    /// Firmware filename substring that matches this board.
    pub firmware_hint: &'static str,
}

pub const BOARD_CARDS: &[BoardCard] = &[
    BoardCard {
        name: "Muse (DSI panel)",
        chip: "esp32p4",
        board: "examples/boards/dsi-touch/board.json",
        geometry: "1280×800 MIPI-DSI",
        touch: "GT911",
        measured: "1.53× real-time (Dell, JIT)",
        firmware_hint: "muse",
    },
    BoardCard {
        name: "AGC (DSI panel)",
        chip: "esp32p4",
        board: "examples/boards/dsi-touch/board.json",
        geometry: "1280×800 MIPI-DSI",
        touch: "GT911",
        measured: "13.8× unpaced (Dell, JIT)",
        firmware_hint: "agc",
    },
    BoardCard {
        name: "CrowPanel (RGB)",
        chip: "esp32s3",
        board: "examples/boards/crowpanel/board.json",
        geometry: "800×480 RGB",
        touch: "GT911",
        measured: "1.21× real-time (S3 interpreter)",
        firmware_hint: "crowpanel",
    },
];

/// Chip from an ESP image header: magic 0xE9, chip_id u16 LE
/// at +12 (0x0009 = ESP32-S3, 0x0012 = ESP32-P4). Merged
/// images carry the bootloader at flash offset 0x0 (S3) or
/// 0x2000 (P4) and the app at 0x10000; a bare app image starts
/// at 0. First recognised header wins.
pub fn detect_chip_bytes(data: &[u8]) -> Option<&'static str> {
    for off in [0usize, 0x2000, 0x10000] {
        let Some(h) = data.get(off..off + 14) else {
            continue;
        };
        if h[0] != 0xE9 {
            continue;
        }
        match u16::from_le_bytes([h[12], h[13]]) {
            0x0009 => return Some("esp32s3"),
            0x0012 => return Some("esp32p4"),
            _ => {}
        }
    }
    None
}

/// Chip detect from a file (reads only the header regions).
pub fn detect_chip(path: &Path) -> Option<&'static str> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 0x10000 + 14];
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    buf.truncate(n);
    detect_chip_bytes(&buf)
}

/// Streaming SHA-256 hex of a file.
pub fn sha256_file(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(k) => h.update(&buf[..k]),
            Err(_) => return None,
        }
    }
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// One firmware-library row.
#[derive(Debug, Clone)]
pub struct FirmwareInfo {
    pub path: String,
    pub name: String,
    pub chip: String,
    pub size: u64,
    pub sha256: String,
    pub last_run_unix: u64,
    pub measured_speed_pct: f64,
    pub profile: String,
}

/// Profile guess from the filename (library "profile" column);
/// persisted metadata overrides it when set.
pub fn profile_for(name: &str) -> &'static str {
    let n = name.to_lowercase();
    if n.contains("crowpanel") {
        "CrowPanel S3"
    } else if n.contains("muse") {
        "Muse P4"
    } else if n.contains("agc") {
        "AGC P4"
    } else {
        "—"
    }
}

/// Board preset for a firmware path: chip detect first, then
/// the filename hint. Returns (chip, board.json).
pub fn preset_for(path: &str) -> (String, String) {
    let chip = detect_chip(Path::new(path)).unwrap_or("");
    let name = Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    for card in BOARD_CARDS {
        if name.contains(card.firmware_hint) {
            return (card.chip.to_string(), card.board.to_string());
        }
    }
    match chip {
        "esp32s3" => (
            "esp32s3".into(),
            "examples/boards/crowpanel/board.json".into(),
        ),
        "esp32p4" => (
            "esp32p4".into(),
            "examples/boards/dsi-touch/board.json".into(),
        ),
        _ => (String::new(), String::new()),
    }
}

/// Build the library rows: discovered .bin files + recents +
/// saved firmware, deduped, metadata merged from settings.
/// Hashing is done here (callers cache the result; a 32 MiB
/// image hashes in well under a second).
pub fn scan_library(discovered: &[String], settings: &Settings) -> Vec<FirmwareInfo> {
    let mut paths: Vec<String> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut push = |p: &str| {
        if p.is_empty() {
            return;
        }
        // Dedupe by canonical path: the same .bin discovered
        // in cwd and recorded by absolute path is one row.
        let canon = std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
        if !seen.contains(&canon) {
            seen.push(canon);
            paths.push(p.to_string());
        }
    };
    if !settings.firmware.is_empty() {
        push(&settings.firmware.clone());
    }
    for r in &settings.recents {
        push(&r.firmware.clone());
    }
    for d in discovered {
        push(d);
    }
    let mut out: Vec<FirmwareInfo> = paths
        .iter()
        .filter_map(|p| {
            let path = PathBuf::from(p);
            let meta = std::fs::metadata(&path).ok()?;
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.clone());
            let saved = settings.library.iter().find(|m| &m.path == p);
            Some(FirmwareInfo {
                path: p.clone(),
                chip: detect_chip(&path).unwrap_or("unknown").to_string(),
                size: meta.len(),
                sha256: sha256_file(&path).unwrap_or_default(),
                last_run_unix: saved.map(|m| m.last_run_unix).unwrap_or(0),
                measured_speed_pct: saved
                    .map(|m| m.measured_speed_pct)
                    .filter(|v| *v > 0.0)
                    .or_else(|| {
                        settings
                            .recents
                            .iter()
                            .find(|r| {
                                std::fs::canonicalize(&r.firmware).ok()
                                    == std::fs::canonicalize(p).ok()
                            })
                            .map(|r| r.measured_speed_pct)
                    })
                    .unwrap_or(0.0),
                profile: saved
                    .map(|m| m.profile.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| profile_for(&name).to_string()),
                name,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.last_run_unix
            .cmp(&a.last_run_unix)
            .then(a.name.cmp(&b.name))
    });
    out
}

pub fn fmt_size(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MiB", bytes as f64 / (1 << 20) as f64)
    } else if bytes >= 1 << 10 {
        format!("{:.1} KiB", bytes as f64 / (1 << 10) as f64)
    } else {
        format!("{bytes} B")
    }
}

/// "2026-12-14 01:45" from unix seconds (UTC; no chrono dep —
/// civil-from-days algorithm), or "never".
pub fn fmt_unix(unix: u64) -> String {
    if unix == 0 {
        return "never".to_string();
    }
    let days = (unix / 86400) as i64;
    let secs = unix % 86400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60
    )
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(chip_id: u16, off: usize) -> Vec<u8> {
        let mut v = vec![0xFFu8; off + 64];
        v[off] = 0xE9;
        v[off + 12..off + 14].copy_from_slice(&chip_id.to_le_bytes());
        v
    }

    #[test]
    fn chip_detect_offsets() {
        assert_eq!(detect_chip_bytes(&image(0x12, 0x2000)), Some("esp32p4"));
        assert_eq!(detect_chip_bytes(&image(0x09, 0)), Some("esp32s3"));
        assert_eq!(detect_chip_bytes(&image(0x12, 0x10000)), Some("esp32p4"));
        assert_eq!(detect_chip_bytes(&[0xFF; 128]), None);
        assert_eq!(detect_chip_bytes(&image(0x0000, 0)), None);
    }

    #[test]
    fn sha256_known_vector() {
        let dir = std::env::temp_dir().join(format!("esp-emu-lib-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("abc.bin");
        std::fs::write(&p, b"abc").unwrap();
        assert_eq!(
            sha256_file(&p).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fmt_helpers() {
        assert_eq!(fmt_size(33_554_432), "32.0 MiB");
        assert_eq!(fmt_size(512), "512 B");
        assert_eq!(fmt_unix(0), "never");
        assert_eq!(fmt_unix(1_767_225_600), "2026-01-01 00:00 UTC");
        assert_eq!(
            profile_for("open-solar-esp32-crowpanel.bin"),
            "CrowPanel S3"
        );
    }
}
