//! Pointer → guest-coordinate mapping and scripted-input parsing.
//!
//! Pure functions, unit-tested on host: the winit event handlers in
//! `app.rs` are thin wrappers over `window_to_guest`, and the
//! `--tap` / `--drag` scripted inputs go through the same `GuiInput`
//! values a real pointer event produces.

use crate::settings::Scaling;

/// Map a window position (physical pixels) to guest panel
/// coordinates, honouring the `pixels` scaling mode — the inverse
/// of pixels 0.17's `ScalingMatrix::new` (see
/// `pixels-0.17.2/src/renderers.rs`):
///
/// * `Nearest` (PixelPerfect): the texture is scaled by the
///   largest integer factor that fits (`floor(min(ratio))`, at
///   least 1) and centred; the rest of the window is letterbox.
///   A window smaller than the guest shows the top-left crop at
///   1:1 — a click there maps to the visible crop, not to a
///   stretched guest.
/// * `Linear` (Fill): the texture is scaled by
///   `min(width_ratio, height_ratio)` (below 1 when the window
///   is smaller) and centred, aspect preserved.
///
/// The old mapping assumed the texture stretched to fill the
/// window; that is only true for Fill. Under Nearest with a
/// letterboxed window it sent taps to the wrong guest pixel —
/// e.g. a 1920×800 window showing the 1280×800 guest at 1:1
/// with 320 px borders either side mapped window x=320 to
/// guest x=213 instead of 0. This version inverts the actual
/// transform, borders included.
pub fn window_to_guest(
    px: f64,
    py: f64,
    win_w: f64,
    win_h: f64,
    guest_w: u32,
    guest_h: u32,
    scaling: Scaling,
) -> (u16, u16) {
    if win_w <= 0.0 || win_h <= 0.0 || guest_w == 0 || guest_h == 0 {
        return (0, 0);
    }
    let (ox, oy, _sw, _sh, scale) = guest_rect(win_w, win_h, guest_w, guest_h, scaling);
    if scale <= 0.0 {
        return (0, 0);
    }
    let x = ((px - ox) / scale).round() as i64;
    let y = ((py - oy) / scale).round() as i64;
    (
        x.clamp(0, guest_w as i64 - 1) as u16,
        y.clamp(0, guest_h as i64 - 1) as u16,
    )
}

/// The guest texture's rect inside the window (physical px):
/// (origin_x, origin_y, width, height, display scale). Single
/// source for the letterbox math — `window_to_guest`, the
/// touch-visualization overlay, and the pixel grid all use it,
/// so overlays can never drift from the input mapping.
pub fn guest_rect(
    win_w: f64,
    win_h: f64,
    guest_w: u32,
    guest_h: u32,
    scaling: Scaling,
) -> (f64, f64, f64, f64, f64) {
    if win_w <= 0.0 || win_h <= 0.0 || guest_w == 0 || guest_h == 0 {
        return (0.0, 0.0, 0.0, 0.0, 0.0);
    }
    let (gw, gh) = (guest_w as f64, guest_h as f64);
    let scale = match scaling {
        Scaling::Nearest => {
            let w_ratio = (win_w / gw).max(1.0);
            let h_ratio = (win_h / gh).max(1.0);
            w_ratio.min(h_ratio).floor().max(1.0)
        }
        Scaling::Linear => (win_w / gw).min(win_h / gh),
    };
    if scale <= 0.0 {
        return (0.0, 0.0, 0.0, 0.0, 0.0);
    }
    // The scaled texture, clamped to the window (the clip rect
    // pixels computes), centred; the offset is the letterbox.
    let sw = (gw * scale).min(win_w);
    let sh = (gh * scale).min(win_h);
    ((win_w - sw) / 2.0, (win_h - sh) / 2.0, sw, sh, scale)
}

/// Guest pixel -> window position (physical px), the
/// inverse of `window_to_guest` for overlays.
pub fn guest_to_window(
    gx: f64,
    gy: f64,
    win_w: f64,
    win_h: f64,
    guest_w: u32,
    guest_h: u32,
    scaling: Scaling,
) -> (f64, f64) {
    let (ox, oy, _sw, _sh, scale) = guest_rect(win_w, win_h, guest_w, guest_h, scaling);
    (ox + gx * scale, oy + gy * scale)
}

/// A scripted tap: `X,Y@SECONDS` — `tap:X,Y` at SECONDS after start.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScriptedTap {
    pub x: u16,
    pub y: u16,
    pub at_secs: f64,
}

/// A scripted drag: `X1,Y1,X2,Y2@SECONDS` — finger down at
/// (X1,Y1) at SECONDS, three interpolated moves, then up, ~150 ms
/// apart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScriptedDrag {
    pub x1: u16,
    pub y1: u16,
    pub x2: u16,
    pub y2: u16,
    pub at_secs: f64,
}

fn parse_point(s: &str) -> Option<(u16, u16)> {
    let (x, y) = s.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

pub fn parse_tap(s: &str) -> Option<ScriptedTap> {
    let (xy, secs) = s.split_once('@')?;
    let (x, y) = parse_point(xy)?;
    Some(ScriptedTap {
        x,
        y,
        at_secs: secs.trim().parse().ok()?,
    })
}

pub fn parse_drag(s: &str) -> Option<ScriptedDrag> {
    let (pts, secs) = s.split_once('@')?;
    let mut it = pts.split(',');
    let x1: u16 = it.next()?.trim().parse().ok()?;
    let y1: u16 = it.next()?.trim().parse().ok()?;
    let x2: u16 = it.next()?.trim().parse().ok()?;
    let y2: u16 = it.next()?.trim().parse().ok()?;
    if it.next().is_some() {
        return None;
    }
    Some(ScriptedDrag {
        x1,
        y1,
        x2,
        y2,
        at_secs: secs.trim().parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping_identity_at_native_size() {
        for mode in [Scaling::Nearest, Scaling::Linear] {
            assert_eq!(
                window_to_guest(1195.0, 32.0, 1280.0, 800.0, 1280, 800, mode),
                (1195, 32)
            );
            assert_eq!(
                window_to_guest(0.0, 0.0, 1280.0, 800.0, 1280, 800, mode),
                (0, 0)
            );
            assert_eq!(
                window_to_guest(1279.0, 799.0, 1280.0, 800.0, 1280, 800, mode),
                (1279, 799)
            );
        }
    }

    #[test]
    fn mapping_scales_with_window() {
        // Half-size window, Linear (Fill): the SOUND pill at guest
        // (1195,32) sits at window (597.5,16).
        assert_eq!(
            window_to_guest(597.5, 16.0, 640.0, 400.0, 1280, 800, Scaling::Linear),
            (1195, 32)
        );
        // Half-size window, Nearest: 1:1 crop of the top-left —
        // the same window point is guest (598,16), not (1195,32).
        assert_eq!(
            window_to_guest(597.5, 16.0, 640.0, 400.0, 1280, 800, Scaling::Nearest),
            (598, 16)
        );
        // Double-size window: both modes scale 2x.
        for mode in [Scaling::Nearest, Scaling::Linear] {
            assert_eq!(
                window_to_guest(2390.0, 64.0, 2560.0, 1600.0, 1280, 800, mode),
                (1195, 32)
            );
        }
    }

    #[test]
    fn mapping_accounts_for_letterbox() {
        // 1920x800 window, 1280x800 guest: Nearest is 1:1 with a
        // 320 px border either side; Fill is also 1:1 here
        // (min ratio 1.0). The left border maps to x=0, and a
        // click inside the border clamps to x=0.
        for mode in [Scaling::Nearest, Scaling::Linear] {
            assert_eq!(
                window_to_guest(320.0, 0.0, 1920.0, 800.0, 1280, 800, mode),
                (0, 0)
            );
            assert_eq!(
                window_to_guest(1599.0, 799.0, 1920.0, 800.0, 1280, 800, mode),
                (1279, 799)
            );
            assert_eq!(
                window_to_guest(100.0, 400.0, 1920.0, 800.0, 1280, 800, mode),
                (0, 400)
            );
            assert_eq!(
                window_to_guest(1800.0, 400.0, 1920.0, 800.0, 1280, 800, mode),
                (1279, 400)
            );
        }
        // 1280x1000 window: 100 px letterbox top and bottom.
        for mode in [Scaling::Nearest, Scaling::Linear] {
            assert_eq!(
                window_to_guest(640.0, 100.0, 1280.0, 1000.0, 1280, 800, mode),
                (640, 0)
            );
            assert_eq!(
                window_to_guest(640.0, 50.0, 1280.0, 1000.0, 1280, 800, mode),
                (640, 0)
            );
        }
        // 2560x1000 window: Nearest scale is floor(min(2, 1.25)) =
        // 1, so the guest sits 1:1 centred (640 px side borders,
        // 100 px top/bottom); Fill scale is min(2, 1.25) = 1.25
        // (480 px side borders, no top/bottom border).
        assert_eq!(
            window_to_guest(640.0, 100.0, 2560.0, 1000.0, 1280, 800, Scaling::Nearest),
            (0, 0)
        );
        assert_eq!(
            window_to_guest(640.0, 100.0, 2560.0, 1000.0, 1280, 800, Scaling::Linear),
            (128, 80)
        );
    }

    #[test]
    fn mapping_clamps_outside() {
        for mode in [Scaling::Nearest, Scaling::Linear] {
            assert_eq!(
                window_to_guest(-5.0, 900.0, 1280.0, 800.0, 1280, 800, mode),
                (0, 799)
            );
            assert_eq!(
                window_to_guest(2000.0, 32.0, 1280.0, 800.0, 1280, 800, mode),
                (1279, 32)
            );
            assert_eq!(
                window_to_guest(10.0, 10.0, 0.0, 0.0, 1280, 800, mode),
                (0, 0)
            );
        }
    }

    #[test]
    fn guest_rect_and_inverse_round_trip() {
        // 1920x800 window, 1280x800 guest, Nearest: 1:1 centred.
        let (ox, oy, sw, sh, scale) = guest_rect(1920.0, 800.0, 1280, 800, Scaling::Nearest);
        assert_eq!((ox, oy, sw, sh, scale), (320.0, 0.0, 1280.0, 800.0, 1.0));
        let (wx, wy) = guest_to_window(640.0, 400.0, 1920.0, 800.0, 1280, 800, Scaling::Nearest);
        assert_eq!(
            window_to_guest(wx, wy, 1920.0, 800.0, 1280, 800, Scaling::Nearest),
            (640, 400)
        );
        // Linear downscale.
        let (_, _, _, _, scale) = guest_rect(640.0, 400.0, 1280, 800, Scaling::Linear);
        assert_eq!(scale, 0.5);
    }

    #[test]
    fn tap_parses() {
        assert_eq!(
            parse_tap("1195,32@25"),
            Some(ScriptedTap {
                x: 1195,
                y: 32,
                at_secs: 25.0
            })
        );
        assert_eq!(
            parse_tap("35,30@12.5"),
            Some(ScriptedTap {
                x: 35,
                y: 30,
                at_secs: 12.5
            })
        );
        assert_eq!(parse_tap("1195,32"), None);
        assert_eq!(parse_tap("1195@25"), None);
        assert_eq!(parse_tap("x,32@25"), None);
    }

    #[test]
    fn drag_parses() {
        assert_eq!(
            parse_drag("640,400,900,400@30"),
            Some(ScriptedDrag {
                x1: 640,
                y1: 400,
                x2: 900,
                y2: 400,
                at_secs: 30.0
            })
        );
        assert_eq!(parse_drag("640,400,900@30"), None);
        assert_eq!(parse_drag("640,400,900,400,1@30"), None);
    }
}
