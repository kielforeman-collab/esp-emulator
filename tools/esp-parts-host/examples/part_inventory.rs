//! Phase 1b exit inventory: load every example board through
//! the host and print each part's claim kinds, so the report's
//! parts table is generated from the real wasm, not by hand.
//! Boards are the `examples/boards/*/board.json` set plus
//! `analog/thermistor.json`; sc101iot has no board file (its
//! README shows the wiring), so it loads through a temporary
//! board written here with the camera board's pads.
//!
//! usage: part_inventory <examples-dir>

use esp_parts_host::board::load_board;
use esp_parts_host::claim_kind;
use std::path::{Path, PathBuf};

fn main() {
    let examples = PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("usage: part_inventory <examples-dir>"),
    );
    let boards_dir = examples.join("boards");
    let mut boards: Vec<PathBuf> = std::fs::read_dir(&boards_dir)
        .expect("boards dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    boards.sort();
    let mut seen: Vec<String> = Vec::new();
    for board in &boards {
        let name = board.file_name().unwrap().to_string_lossy().into_owned();
        for file in ["board.json", "thermistor.json"] {
            let path = board.join(file);
            if !path.is_file() {
                continue;
            }
            match load_board(&path) {
                Ok(router) => {
                    for part in &router.parts {
                        let kinds: Vec<&str> = part.claims.iter().map(claim_kind).collect();
                        println!(
                            "{name}/{file} {} ({}) kinds={}",
                            part.board_name,
                            part.name,
                            kinds.join(",")
                        );
                        seen.push(part.name.clone());
                    }
                }
                Err(e) => println!("{name}/{file} LOAD FAILED: {e}"),
            }
        }
    }
    // sc101iot: no board file in tree; camera pads from its README board.
    let tmp = std::env::temp_dir().join("sc101iot-board.json");
    std::fs::write(
        &tmp,
        r#"{"parts":{"camera":{"module":"sc101iot.wasm","pins":{"D0":4,"D1":5,"D2":6,"D3":7,"D4":8,"D5":9,"D6":10,"D7":11,"PCLK":12,"VSYNC":13,"HREF":14,"XCLK":15,"SIOC":16,"SIOD":17}}}}"#,
    )
    .expect("write temp board");
    // Resolve the module from the parts build output via ESP_PARTS_DIR.
    std::env::set_var(
        "ESP_PARTS_DIR",
        examples.join("parts/sc101iot/target/wasm32-unknown-unknown/release"),
    );
    match load_board(&tmp) {
        Ok(router) => {
            for part in &router.parts {
                let kinds: Vec<&str> = part.claims.iter().map(claim_kind).collect();
                println!(
                    "sc101iot(temp board) {} ({}) kinds={}",
                    part.board_name,
                    part.name,
                    kinds.join(",")
                );
                seen.push(part.name.clone());
            }
        }
        Err(e) => println!("sc101iot LOAD FAILED: {e}"),
    }
    let _ = Path::new(&tmp);
    seen.sort();
    seen.dedup();
    println!("distinct parts loaded: {} {:?}", seen.len(), seen);
}
