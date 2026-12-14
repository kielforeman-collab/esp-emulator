//! Command-line parsing (audit M8; strictness is audit M9).

use crate::input::{self, parse_drag, parse_tap};
use crate::log::Level;
use crate::settings;

pub(crate) const USAGE: &str = "usage: esp-emu-gui --firmware <bin> [--esp-emu <path>] [--chip esp32p4] [--cosim-tcp 127.0.0.1:5597] [--control-tcp 127.0.0.1:5556] [--board examples/boards/dsi-touch/board.json] [--touch-part touch] [--scaling nearest|linear] [--window-size 1920x800] [--tap \"X,Y@SECS\"] [--drag \"X1,Y1,X2,Y2@SECS\"] [--secs N] [--screenshot <png>] [--log <file>] [--verbose] [--log-level error|warn|info|debug] [--screen launcher|running] [--pause-at SECS] [--profile NAME] [--capture touch|mouse|keyboard] [--zoom fit|1:1|2:1] [--pixel-grid] [--touch-viz|--no-touch-viz] [--overlay palette|shortcuts] [--hold-touch \"X,Y@SECS\"]";

pub(crate) fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

/// Parsed command line. Empty strings mean "not given" for the
/// settings-backed fields (firmware/board/chip), so saved
/// settings supply them; the rest carry their defaults here.
#[derive(Debug, PartialEq)]
pub(crate) struct Cli {
    pub(crate) firmware: String,
    pub(crate) board: String,
    pub(crate) scaling: Option<settings::Scaling>,
    pub(crate) chip: String,
    pub(crate) window_size: Option<(u32, u32)>,
    pub(crate) esp_emu: String,
    pub(crate) cosim_addr: String,
    pub(crate) control_addr: String,
    pub(crate) touch_part: String,
    pub(crate) taps: Vec<input::ScriptedTap>,
    pub(crate) drags: Vec<input::ScriptedDrag>,
    pub(crate) secs: u64,
    pub(crate) screenshot: String,
    pub(crate) log: String,
    /// Maximum log verbosity (audit L5): `--verbose` is
    /// `--log-level debug`; if both are given the last wins.
    pub(crate) log_level: Level,
    /// Initial screen (B v2): launcher even with firmware.
    pub(crate) screen_launcher: bool,
    /// Scripted pause at N seconds (harness screenshots).
    pub(crate) pause_at: Option<f64>,
    // --- B v2 slice 2 ---
    pub(crate) profile: String,
    pub(crate) capture: Option<settings::CaptureMode>,
    pub(crate) zoom: Option<settings::ZoomMode>,
    pub(crate) pixel_grid: bool,
    pub(crate) touch_viz: Option<bool>,
    /// Open palette/shortcuts overlay at start (harness).
    pub(crate) overlay: String,
    /// Hold a touch down from SECS (touch-viz screenshots).
    pub(crate) hold_touch: Option<input::ScriptedTap>,
}

pub(crate) enum CliParse {
    Run(Box<Cli>),
    Help,
}

/// Strict CLI parsing (audit M9): an unknown flag, a flag with
/// no value, or an unparsable value is an error, never a silent
/// fallback. The old loop ignored unknown flags outright, so a
/// typo (`--firmare`, `--sclae`) ran with the saved settings and
/// no sign anything was wrong; `--secs abc` silently disabled
/// the deadline the same way. A value that itself starts with
/// `--` counts as missing (no legitimate value here does;
/// `--board ""` remains the way to run without touch).
pub(crate) fn parse_args(args: &[String]) -> Result<CliParse, String> {
    let mut cli = Cli {
        firmware: String::new(),
        board: String::new(),
        scaling: None,
        chip: String::new(),
        window_size: None,
        esp_emu: "esp-emu".to_string(),
        cosim_addr: "127.0.0.1:5597".to_string(),
        control_addr: "127.0.0.1:5556".to_string(),
        touch_part: "touch".to_string(),
        taps: Vec::new(),
        drags: Vec::new(),
        secs: 0,
        screenshot: String::new(),
        log: "esp-emu-gui-emu.log".to_string(),
        log_level: Level::Info,
        screen_launcher: false,
        pause_at: None,
        profile: String::new(),
        capture: None,
        zoom: None,
        pixel_grid: false,
        touch_viz: None,
        overlay: String::new(),
        hold_touch: None,
    };
    fn value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
        match args.get(*i + 1) {
            Some(v) if !v.starts_with("--") => {
                *i += 2;
                Ok(v.as_str())
            }
            _ => Err(format!("{flag} needs a value")),
        }
    }
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => return Ok(CliParse::Help),
            "--firmware" => cli.firmware = value(args, &mut i, "--firmware")?.to_string(),
            "--esp-emu" => cli.esp_emu = value(args, &mut i, "--esp-emu")?.to_string(),
            "--chip" => cli.chip = value(args, &mut i, "--chip")?.to_string(),
            "--window-size" => {
                let s = value(args, &mut i, "--window-size")?;
                cli.window_size =
                    Some(parse_window_size(s).ok_or_else(|| {
                        format!("bad --window-size {s:?} (want WxH, e.g. 1920x800)")
                    })?);
            }
            "--cosim-tcp" => cli.cosim_addr = value(args, &mut i, "--cosim-tcp")?.to_string(),
            "--control-tcp" => cli.control_addr = value(args, &mut i, "--control-tcp")?.to_string(),
            "--board" => cli.board = value(args, &mut i, "--board")?.to_string(),
            "--touch-part" => cli.touch_part = value(args, &mut i, "--touch-part")?.to_string(),
            "--scaling" => {
                let s = value(args, &mut i, "--scaling")?;
                cli.scaling = Some(match s {
                    "nearest" => settings::Scaling::Nearest,
                    "linear" => settings::Scaling::Linear,
                    other => return Err(format!("bad --scaling {other:?} (want nearest|linear)")),
                });
            }
            "--tap" => {
                let s = value(args, &mut i, "--tap")?;
                let tap =
                    parse_tap(s).ok_or_else(|| format!("bad --tap {s:?} (want \"X,Y@SECS\")"))?;
                cli.taps.push(tap);
            }
            "--drag" => {
                let s = value(args, &mut i, "--drag")?;
                let drag = parse_drag(s)
                    .ok_or_else(|| format!("bad --drag {s:?} (want \"X1,Y1,X2,Y2@SECS\")"))?;
                cli.drags.push(drag);
            }
            "--secs" => {
                let s = value(args, &mut i, "--secs")?;
                cli.secs = s
                    .parse()
                    .map_err(|_| format!("bad --secs {s:?} (want whole seconds, e.g. 60)"))?;
            }
            "--screenshot" => cli.screenshot = value(args, &mut i, "--screenshot")?.to_string(),
            "--log" => cli.log = value(args, &mut i, "--log")?.to_string(),
            "--verbose" => {
                cli.log_level = Level::Debug;
                i += 1;
            }
            "--log-level" => {
                let s = value(args, &mut i, "--log-level")?;
                cli.log_level = Level::parse(s)
                    .ok_or_else(|| format!("bad --log-level {s:?} (want error|warn|info|debug)"))?;
            }
            "--screen" => {
                let s = value(args, &mut i, "--screen")?;
                cli.screen_launcher = match s {
                    "launcher" => true,
                    "running" => false,
                    other => return Err(format!("bad --screen {other:?} (want launcher|running)")),
                };
            }
            "--pause-at" => {
                let s = value(args, &mut i, "--pause-at")?;
                cli.pause_at = Some(s.parse().map_err(|_| format!("bad --pause-at {s:?}"))?);
            }
            "--profile" => cli.profile = value(args, &mut i, "--profile")?.to_string(),
            "--capture" => {
                let s = value(args, &mut i, "--capture")?;
                cli.capture =
                    Some(settings::CaptureMode::parse(s).ok_or_else(|| {
                        format!("bad --capture {s:?} (want touch|mouse|keyboard)")
                    })?);
            }
            "--zoom" => {
                let s = value(args, &mut i, "--zoom")?;
                cli.zoom = Some(
                    settings::ZoomMode::parse(s)
                        .ok_or_else(|| format!("bad --zoom {s:?} (want fit|1:1|2:1)"))?,
                );
            }
            "--pixel-grid" => {
                cli.pixel_grid = true;
                i += 1;
            }
            "--touch-viz" => {
                cli.touch_viz = Some(true);
                i += 1;
            }
            "--no-touch-viz" => {
                cli.touch_viz = Some(false);
                i += 1;
            }
            "--overlay" => {
                let s = value(args, &mut i, "--overlay")?;
                cli.overlay = match s {
                    "palette" | "shortcuts" => s.to_string(),
                    other => {
                        return Err(format!("bad --overlay {other:?} (want palette|shortcuts)"))
                    }
                };
            }
            "--hold-touch" => {
                let s = value(args, &mut i, "--hold-touch")?;
                cli.hold_touch = Some(
                    parse_tap(s)
                        .ok_or_else(|| format!("bad --hold-touch {s:?} (want \"X,Y@SECS\")"))?,
                );
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(CliParse::Run(Box::new(cli)))
}

fn parse_window_size(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.split_once('x')?;
    let w: u32 = w.trim().parse().ok()?;
    let h: u32 = h.trim().parse().ok()?;
    if w > 0 && h > 0 {
        Some((w, h))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn parse_ok(v: &[&str]) -> Cli {
        match parse_args(&args(v)) {
            Ok(CliParse::Run(cli)) => *cli,
            Ok(CliParse::Help) => panic!("unexpected help for {v:?}"),
            Err(e) => panic!("unexpected parse error for {v:?}: {e}"),
        }
    }

    fn parse_err(v: &[&str]) -> String {
        match parse_args(&args(v)) {
            Err(e) => e,
            Ok(_) => panic!("expected parse error for {v:?}"),
        }
    }

    #[test]
    fn cli_defaults_and_full_parse() {
        let cli = parse_ok(&[]);
        assert_eq!(cli.esp_emu, "esp-emu");
        assert_eq!(cli.cosim_addr, "127.0.0.1:5597");
        assert_eq!(cli.secs, 0);
        assert!(cli.firmware.is_empty());

        let cli = parse_ok(&[
            "--firmware",
            "fw.bin",
            "--board",
            "",
            "--scaling",
            "linear",
            "--window-size",
            "1920x800",
            "--tap",
            "10,20@1.5",
            "--drag",
            "1,2,3,4@2",
            "--secs",
            "60",
            "--log",
            "run.log",
        ]);
        assert_eq!(cli.firmware, "fw.bin");
        assert_eq!(cli.board, "");
        assert_eq!(cli.scaling, Some(settings::Scaling::Linear));
        assert_eq!(cli.window_size, Some((1920, 800)));
        assert_eq!(cli.taps.len(), 1);
        assert_eq!(cli.drags.len(), 1);
        assert_eq!(cli.secs, 60);
        assert_eq!(cli.log, "run.log");
        assert_eq!(cli.log_level, Level::Info);
        assert!(matches!(parse_args(&args(&["--help"])), Ok(CliParse::Help)));
    }

    #[test]
    fn cli_log_level_and_verbose() {
        // Audit L5: default info, --verbose is debug, explicit
        // level parses, last of the two wins.
        assert_eq!(parse_ok(&[]).log_level, Level::Info);
        assert_eq!(parse_ok(&["--verbose"]).log_level, Level::Debug);
        assert_eq!(parse_ok(&["--log-level", "warn"]).log_level, Level::Warn);
        assert_eq!(
            parse_ok(&["--verbose", "--log-level", "error"]).log_level,
            Level::Error
        );
        assert_eq!(
            parse_ok(&["--log-level", "error", "--verbose"]).log_level,
            Level::Debug
        );
    }

    #[test]
    fn cli_rejects_unknown_missing_and_unparsable() {
        // Audit M9: every one of these used to be silently
        // ignored or defaulted.
        assert!(parse_err(&["--firmare", "fw.bin"]).contains("unknown argument"));
        assert!(parse_err(&["--sclae", "linear"]).contains("unknown argument"));
        assert!(parse_err(&["positional"]).contains("unknown argument"));
        assert!(parse_err(&["--firmware"]).contains("needs a value"));
        assert!(parse_err(&["--firmware", "--secs", "5"]).contains("needs a value"));
        assert!(parse_err(&["--secs"]).contains("needs a value"));
        assert!(parse_err(&["--secs", "abc"]).contains("bad --secs"));
        assert!(parse_err(&["--secs", "-5"]).contains("bad --secs"));
        assert!(parse_err(&["--secs", "1.5"]).contains("bad --secs"));
        assert!(parse_err(&["--window-size", "big"]).contains("bad --window-size"));
        assert!(parse_err(&["--scaling", "smooth"]).contains("bad --scaling"));
        assert!(parse_err(&["--tap", "soon"]).contains("bad --tap"));
        assert!(parse_err(&["--drag", "later"]).contains("bad --drag"));
        assert!(parse_err(&["--log-level", "verbose"]).contains("bad --log-level"));
        assert!(parse_err(&["--log-level", "INFO"]).contains("bad --log-level"));
        assert!(parse_err(&["--log-level"]).contains("needs a value"));
    }
}
