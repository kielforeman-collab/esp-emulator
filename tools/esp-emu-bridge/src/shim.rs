//! CLI shim: the GUI spawns the core with the closed core's CLI
//! (`--chip --firmware --cosim-tcp --control-tcp --net user
//! [--cosim-board]`); this module parses that contract and derives
//! the esp32sim-side sizing the plan §2 calls out:
//!
//! - `--firmware` is a merged whole-flash image (raw, or Intel HEX
//!   which the shim converts to raw — esp32sim refuses HEX).
//! - flash must be at least the image size: our images are longer
//!   than esp32sim's defaults (32 MB muse/AGC vs 16 MB P4 default),
//!   and an undersized flash panics in `write_flash`.
//! - PSRAM must match the board (P4 default is 0 MB in esp32sim,
//!   muse framebuffers live in PSRAM).
//! - `--net user` is accepted for contract compatibility; networking
//!   is NOT bridged in this slice (esp32sim NAT sits behind its
//!   Wi-Fi AP model and does nothing for the P4 EMAC path, which is
//!   Phase 1c). The bridge logs that plainly at startup.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chip {
    Esp32s3,
    Esp32p4,
}

impl Chip {
    pub fn parse(s: &str) -> Result<Chip, String> {
        match s {
            "esp32s3" | "s3" => Ok(Chip::Esp32s3),
            "esp32p4" | "p4" => Ok(Chip::Esp32p4),
            other => Err(format!(
                "unsupported --chip {other:?} (bridge slice covers esp32s3 and esp32p4)"
            )),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Chip::Esp32s3 => "esp32s3",
            Chip::Esp32p4 => "esp32p4",
        }
    }
    /// Board PSRAM the firmware expects, MiB. CrowPanel S3 carries
    /// 8 MB (Phase 0 measured "8 MB PSRAM found and tested OK");
    /// muse/AGC P4 boards carry 32 MB (Phase 0 `--psram-mb 32`).
    pub fn default_psram_mb(self) -> usize {
        match self {
            Chip::Esp32s3 => 8,
            Chip::Esp32p4 => 32,
        }
    }
    /// Smallest flash worth configuring even for a small image:
    /// the board's real flash never shrinks below this.
    pub fn min_flash_mb(self) -> usize {
        match self {
            Chip::Esp32s3 => 4,
            Chip::Esp32p4 => 16,
        }
    }
}

/// Largest flash / PSRAM the bridge will configure (audit
/// high 9). Real boards top out at 32 MiB flash and 32 MiB
/// PSRAM (muse/AGC); 64 MiB leaves headroom without letting a
/// crafted HEX record or a `--flash-mb 100000` ask the host
/// for gigabytes.
pub const MAX_FLASH_MB: usize = 64;
pub const MAX_PSRAM_MB: usize = 64;
/// Largest raw firmware image accepted, and largest firmware
/// file read at all (HEX text for a 64 MiB image is under
/// 3x the raw size; the file cap is checked before reading).
pub const MAX_IMAGE_BYTES: usize = MAX_FLASH_MB << 20;
const MAX_FIRMWARE_FILE_BYTES: u64 = 256 << 20;

/// Flash size for an image: image length rounded up to MiB, never
/// below the board minimum, never above the cap. This is the
/// sizing that keeps `write_flash` from panicking on our
/// longer-than-default images.
pub fn flash_mb_for(chip: Chip, image_len: usize) -> usize {
    let need = image_len.div_ceil(1 << 20);
    need.max(chip.min_flash_mb()).min(MAX_FLASH_MB)
}

#[derive(Debug, Clone)]
pub struct ShimArgs {
    pub chip: Chip,
    pub firmware: String,
    pub cosim_addr: String,
    pub control_addr: String,
    /// control-tcp auth token (`--control-token`; the
    /// `ESP_CONTROL_TOKEN` env fallback is read in main so the
    /// GUI can pass it without argv exposure). Required for a
    /// non-loopback control bind (audit blocker 4).
    pub control_token: Option<String>,
    /// cosim-tcp auth token (`--cosim-token`; the
    /// `ESP_COSIM_TOKEN` env fallback is read in main).
    /// Required for a non-loopback cosim bind; when set, the
    /// consumer must send an `auth <token>` frame before its
    /// Register (audit high 10). Separate from the control
    /// token: the GUI sets that one per session and its cosim
    /// client does not auth, so reusing it would break the
    /// GUI-spawned bridge.
    pub cosim_token: Option<String>,
    pub board: Option<String>,
    pub net: Option<String>,
    /// Explicit overrides (bridge-only flags, for bring-up/tests).
    pub flash_mb: Option<usize>,
    pub psram_mb: Option<usize>,
    /// Run unpaced (as fast as the host allows) instead of the
    /// default real-time pacing the GUI expects.
    pub unpaced: bool,
    /// Speed limit in multiples of real time (GUI B v2 core
    /// controls); None = no limit beyond pacing.
    pub speed_limit: Option<f64>,
}

pub const USAGE: &str =
    "usage: esp-emu-bridge --chip esp32s3|esp32p4 --firmware <merged.bin|.hex> \
--cosim-tcp 127.0.0.1:5597 --control-tcp 127.0.0.1:5556 [--net user] [--cosim-board <board.json>] \
[--flash-mb N] [--psram-mb N] [--unpaced] [--speed-limit X] [--control-token TOKEN] [--cosim-token TOKEN]";

pub fn parse_args(args: &[String]) -> Result<ShimArgs, String> {
    let mut chip = None;
    let mut firmware = None;
    let mut cosim_addr = "127.0.0.1:5597".to_string();
    let mut control_addr = "127.0.0.1:5556".to_string();
    let mut board = None;
    let mut net = None;
    let mut flash_mb = None;
    let mut psram_mb = None;
    let mut unpaced = false;
    let mut speed_limit = None;
    let mut control_token = None;
    let mut cosim_token = None;
    let mut i = 0;
    let value = |args: &[String], i: &mut usize, flag: &str| -> Result<String, String> {
        *i += 1;
        args.get(*i)
            .cloned()
            .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))
    };
    while i < args.len() {
        match args[i].as_str() {
            "--chip" => chip = Some(Chip::parse(&value(args, &mut i, "--chip")?)?),
            "--firmware" => firmware = Some(value(args, &mut i, "--firmware")?),
            "--cosim-tcp" => cosim_addr = value(args, &mut i, "--cosim-tcp")?,
            "--control-tcp" => control_addr = value(args, &mut i, "--control-tcp")?,
            "--cosim-board" => board = Some(value(args, &mut i, "--cosim-board")?),
            "--net" => net = Some(value(args, &mut i, "--net")?),
            "--flash-mb" => {
                let v: usize = value(args, &mut i, "--flash-mb")?
                    .parse()
                    .map_err(|_| "--flash-mb needs a number".to_string())?;
                if !(1..=MAX_FLASH_MB).contains(&v) {
                    return Err(format!("--flash-mb must be 1..={MAX_FLASH_MB}"));
                }
                flash_mb = Some(v);
            }
            "--psram-mb" => {
                let v: usize = value(args, &mut i, "--psram-mb")?
                    .parse()
                    .map_err(|_| "--psram-mb needs a number".to_string())?;
                if v > MAX_PSRAM_MB {
                    return Err(format!("--psram-mb must be 0..={MAX_PSRAM_MB}"));
                }
                psram_mb = Some(v);
            }
            "--cosim-token" => {
                let v = value(args, &mut i, "--cosim-token")?;
                if v.is_empty() {
                    return Err("--cosim-token must not be empty".to_string());
                }
                cosim_token = Some(v);
            }
            "--control-token" => {
                let v = value(args, &mut i, "--control-token")?;
                if v.is_empty() {
                    return Err("--control-token must not be empty".to_string());
                }
                control_token = Some(v);
            }
            "--unpaced" => unpaced = true,
            "--speed-limit" => {
                let v: f64 = value(args, &mut i, "--speed-limit")?
                    .parse()
                    .map_err(|_| "--speed-limit needs a number".to_string())?;
                if !(v > 0.0) || !v.is_finite() {
                    return Err("--speed-limit must be > 0".to_string());
                }
                speed_limit = Some(v);
            }
            other => return Err(format!("unknown argument {other:?}\n{USAGE}")),
        }
        i += 1;
    }
    Ok(ShimArgs {
        chip: chip.ok_or_else(|| format!("--chip is required\n{USAGE}"))?,
        firmware: firmware.ok_or_else(|| format!("--firmware is required\n{USAGE}"))?,
        cosim_addr,
        control_addr,
        control_token,
        cosim_token,
        board,
        net,
        flash_mb,
        psram_mb,
        unpaced,
        speed_limit,
    })
}

/// True when the bytes look like Intel HEX text rather than a raw
/// merged image. The closed core accepts both for `--firmware`;
/// esp32sim's `check_flash_image` refuses HEX, so the shim converts.
pub fn looks_like_hex(data: &[u8]) -> bool {
    let head: Vec<u8> = data
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .take(9)
        .collect();
    head.len() == 9 && head[0] == b':' && head[1..].iter().all(|b| b.is_ascii_hexdigit())
}

/// Convert Intel HEX to a raw flash image: data records placed at
/// their absolute addresses, gaps filled with 0xFF (erased flash),
/// checksums verified. Supports record types 00 (data), 01 (EOF),
/// 02 (extended segment address), 04 (extended linear address).
pub fn hex_to_raw(text: &[u8]) -> Result<Vec<u8>, String> {
    let text =
        std::str::from_utf8(text).map_err(|_| "firmware is not valid UTF-8 HEX".to_string())?;
    let mut image: Vec<u8> = Vec::new();
    let mut base: usize = 0;
    let mut saw_eof = false;
    for (ln, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let bad = |why: &str| format!("HEX line {}: {why}", ln + 1);
        let hex = line.strip_prefix(':').ok_or_else(|| bad("missing ':'"))?;
        if hex.len() % 2 != 0 || hex.len() < 10 {
            return Err(bad("record too short"));
        }
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| bad("bad hex digit")))
            .collect::<Result<_, _>>()?;
        if bytes.iter().fold(0u8, |a, b| a.wrapping_add(*b)) != 0 {
            return Err(bad("checksum mismatch"));
        }
        let count = bytes[0] as usize;
        if bytes.len() != count + 5 {
            return Err(bad("byte count does not match record length"));
        }
        let addr = u16::from_be_bytes([bytes[1], bytes[2]]) as usize;
        let data = &bytes[4..4 + count];
        match bytes[3] {
            0x00 => {
                // Cap before allocating (audit high 9): one
                // record at a far extended-linear address used
                // to resize the image to ~4 GiB.
                let at = base
                    .checked_add(addr)
                    .ok_or_else(|| bad("data address overflows"))?;
                let end = at
                    .checked_add(count)
                    .ok_or_else(|| bad("data address overflows"))?;
                if end > MAX_IMAGE_BYTES {
                    return Err(bad(&format!(
                        "data ends at {end} bytes, over the {MAX_IMAGE_BYTES}-byte image cap"
                    )));
                }
                if image.len() < end {
                    image.resize(end, 0xFF);
                }
                image[at..end].copy_from_slice(data);
            }
            0x01 => saw_eof = true,
            0x02 => {
                if count != 2 {
                    return Err(bad("extended segment record needs 2 bytes"));
                }
                base = (u16::from_be_bytes([data[0], data[1]]) as usize) << 4;
            }
            0x04 => {
                if count != 2 {
                    return Err(bad("extended linear record needs 2 bytes"));
                }
                base = (u16::from_be_bytes([data[0], data[1]]) as usize) << 16;
            }
            other => return Err(bad(&format!("unsupported record type {other:#04x}"))),
        }
    }
    if image.is_empty() {
        return Err("HEX image contains no data records".to_string());
    }
    let _ = saw_eof; // a missing EOF is tolerated; data is what matters
    Ok(image)
}

/// Load the firmware image, converting HEX to raw when needed.
/// Returns (raw image, was_hex).
pub fn load_firmware(path: &str) -> Result<(Vec<u8>, bool), String> {
    // Size first, so a huge file is refused before it is read
    // into memory (audit high 9).
    let len = std::fs::metadata(path)
        .map_err(|e| format!("cannot read firmware {path}: {e}"))?
        .len();
    if len > MAX_FIRMWARE_FILE_BYTES {
        return Err(format!(
            "firmware {path} is {len} bytes, over the {MAX_FIRMWARE_FILE_BYTES}-byte cap"
        ));
    }
    let data = std::fs::read(path).map_err(|e| format!("cannot read firmware {path}: {e}"))?;
    if looks_like_hex(&data) {
        Ok((hex_to_raw(&data)?, true))
    } else if data.len() > MAX_IMAGE_BYTES {
        Err(format!(
            "firmware image is {} bytes, over the {MAX_IMAGE_BYTES}-byte cap",
            data.len()
        ))
    } else {
        Ok((data, false))
    }
}

/// P4 silicon revision from the merged image: the bootloader
/// header sits at flash offset 0x2000 on P4 (0x0 on S3), chip_id
/// 0x0012, min_chip_rev_full at +15. muse/AGC are rev >= 3.1
/// builds and need the rev>=3 model + ROM; checking only offset 0
/// (esp32sim's `built_for_rev3`) misses merged images.
pub fn p4_built_for_rev3(image: &[u8]) -> bool {
    [0usize, 0x2000].iter().any(|&off| {
        image.get(off..off + 24).is_some_and(|h| {
            h[0] == 0xE9 && h[12..14] == [0x12, 0x00] && u16::from_le_bytes([h[15], h[16]]) >= 300
        })
    })
}

/// Locate a mask ROM ELF: `$ESP_EMU_BRIDGE_ROM_DIR`, then
/// `$ESP32SIM_ROM_DIR`, then esp32sim's own search
/// (`~/.espressif/tools/esp-rom-elfs/*/`). ROM ELFs are Espressif's
/// (Apache-2.0, esp-rom-elfs) and are never vendored here.
pub fn find_rom(name: &str) -> Option<std::path::PathBuf> {
    for var in ["ESP_EMU_BRIDGE_ROM_DIR", "ESP32SIM_ROM_DIR"] {
        if let Ok(dir) = std::env::var(var) {
            let p = std::path::Path::new(&dir).join(name);
            if p.exists() {
                return Some(p);
            }
        }
    }
    esp_soc::rom::find(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_gui_spawn_contract() {
        // Exactly what esp-emu-gui's emu.rs passes.
        let a = parse_args(&args(&[
            "--chip",
            "esp32s3",
            "--firmware",
            "crow.bin",
            "--cosim-tcp",
            "127.0.0.1:5597",
            "--control-tcp",
            "127.0.0.1:5556",
            "--net",
            "user",
            "--cosim-board",
            "examples/boards/crowpanel/board.json",
        ]))
        .unwrap();
        assert_eq!(a.chip, Chip::Esp32s3);
        assert_eq!(a.firmware, "crow.bin");
        assert_eq!(a.net.as_deref(), Some("user"));
        assert!(a.board.is_some());
    }

    #[test]
    fn rejects_unknown_and_missing() {
        assert!(parse_args(&args(&["--chip", "esp32s3"])).is_err());
        assert!(parse_args(&args(&["--firmware", "x", "--bogus"])).is_err());
        assert!(parse_args(&args(&["--chip", "esp32c3", "--firmware", "x"])).is_err());
        assert!(parse_args(&args(&["--chip"])).is_err());
    }

    #[test]
    fn flash_sizing_covers_our_images() {
        // Phase 0 image sizes: crowpanel 4 MiB, muse/AGC 32 MiB.
        assert_eq!(flash_mb_for(Chip::Esp32s3, 4_194_304), 4);
        assert_eq!(flash_mb_for(Chip::Esp32p4, 33_554_432), 32);
        // Small images still get the board minimum.
        assert_eq!(flash_mb_for(Chip::Esp32s3, 100_000), 4);
        assert_eq!(flash_mb_for(Chip::Esp32p4, 100_000), 16);
        // One byte over a MiB boundary rounds up.
        assert_eq!(flash_mb_for(Chip::Esp32s3, (4 << 20) + 1), 5);
    }

    #[test]
    fn psram_defaults_match_boards() {
        assert_eq!(Chip::Esp32s3.default_psram_mb(), 8);
        assert_eq!(Chip::Esp32p4.default_psram_mb(), 32);
    }

    #[test]
    fn p4_rev3_detected_at_bootloader_offset() {
        // muse/AGC merged layout: 0xFF padding, bootloader header
        // at 0x2000 with chip_id 0x0012, min_chip_rev_full 301.
        let mut img = vec![0xFFu8; 0x2100];
        img[0x2000] = 0xE9;
        img[0x2000 + 12..0x2000 + 14].copy_from_slice(&[0x12, 0x00]);
        img[0x2000 + 15..0x2000 + 17].copy_from_slice(&301u16.to_le_bytes());
        assert!(p4_built_for_rev3(&img));
        img[0x2000 + 15..0x2000 + 17].copy_from_slice(&100u16.to_le_bytes());
        assert!(!p4_built_for_rev3(&img));
        assert!(!p4_built_for_rev3(&[0xE9; 64]));
    }

    #[test]
    fn hex_detection() {
        assert!(looks_like_hex(b":1000000001020304"));
        assert!(looks_like_hex(b"\n  :020000040000FA\n"));
        assert!(!looks_like_hex(&[0xE9, 0x00, 0x02, 0x20]));
        assert!(!looks_like_hex(b":xyz"));
    }

    fn hex_record(addr: u16, ty: u8, data: &[u8]) -> String {
        let mut b = vec![data.len() as u8, (addr >> 8) as u8, addr as u8, ty];
        b.extend_from_slice(data);
        let sum = b.iter().fold(0u8, |a, x| a.wrapping_add(*x));
        b.push(0u8.wrapping_sub(sum));
        format!(
            ":{}",
            b.iter().map(|x| format!("{x:02X}")).collect::<String>()
        )
    }

    #[test]
    fn hex_to_raw_places_data_and_fills_gaps() {
        let text = format!(
            "{}\n{}\n{}\n",
            hex_record(0, 4, &[0x00, 0x01]),      // base 0x10000
            hex_record(0x0010, 0, &[1, 2, 3, 4]), // at 0x10010
            hex_record(0, 1, &[]),
        );
        let raw = hex_to_raw(text.as_bytes()).unwrap();
        assert_eq!(raw.len(), 0x10014);
        assert_eq!(&raw[..4], &[0xFF; 4]);
        assert_eq!(&raw[0x10010..], &[1, 2, 3, 4]);
    }

    /// Audit high 9: a tiny HEX naming a far address must be
    /// refused, not resize the image to ~4 GiB.
    #[test]
    fn hex_to_raw_refuses_far_address() {
        // Extended linear base 0xFFFF0000 + 16 data bytes.
        let text = format!(
            "{}\n{}\n",
            hex_record(0, 4, &[0xFF, 0xFF]),
            hex_record(0xFFF0, 0, &[0u8; 16]),
        );
        let err = hex_to_raw(text.as_bytes()).unwrap_err();
        assert!(err.contains("cap"), "{err}");
        // Just past the cap is refused too; exactly at it is
        // the largest image the bridge configures flash for.
        let base = ((MAX_IMAGE_BYTES >> 16) - 1) as u16;
        let text = format!(
            "{}\n{}\n",
            hex_record(0, 4, &base.to_be_bytes()),
            hex_record(0xFFF0, 0, &[0u8; 16]),
        );
        assert_eq!(hex_to_raw(text.as_bytes()).unwrap().len(), MAX_IMAGE_BYTES);
    }

    /// Audit high 9: flash/PSRAM overrides are capped at parse
    /// time, so `flash_mb << 20` downstream cannot overflow or
    /// ask for gigabytes.
    #[test]
    fn flash_psram_overrides_capped() {
        let base = ["--chip", "esp32p4", "--firmware", "x.bin"];
        let ok = parse_args(&args(
            &[&base[..], &["--flash-mb", "64", "--psram-mb", "64"]].concat(),
        ))
        .unwrap();
        assert_eq!((ok.flash_mb, ok.psram_mb), (Some(64), Some(64)));
        for bad in [
            vec!["--flash-mb", "0"],
            vec!["--flash-mb", "65"],
            vec!["--flash-mb", "100000"],
            vec!["--psram-mb", "65"],
            vec!["--psram-mb", "100000"],
        ] {
            let argv: Vec<&str> = base.iter().chain(bad.iter()).copied().collect();
            assert!(parse_args(&args(&argv)).is_err(), "{bad:?}");
        }
        // PSRAM 0 stays legal (a board with none fitted).
        let ok = parse_args(&args(&[&base[..], &["--psram-mb", "0"]].concat())).unwrap();
        assert_eq!(ok.psram_mb, Some(0));
        // flash_mb_for itself never exceeds the cap.
        assert_eq!(flash_mb_for(Chip::Esp32p4, usize::MAX / 2), MAX_FLASH_MB);
    }

    #[test]
    fn hex_to_raw_rejects_bad_checksum_and_types() {
        assert!(hex_to_raw(b":100000000102030405060708090A0B0C0D0E0F00\n").is_err());
        let bad_type = hex_record(0, 0x03, &[0, 0]);
        assert!(hex_to_raw(bad_type.as_bytes()).is_err());
        assert!(hex_to_raw(b"not hex at all").is_err());
        assert!(hex_to_raw(b":00000001FF\n").is_err()); // EOF only, no data
    }
}
