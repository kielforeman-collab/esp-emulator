//! Pointer → guest-coordinate mapping and scripted-input parsing.
//!
//! Pure functions, unit-tested on host: the winit event handlers in
//! `main.rs` are thin wrappers over `window_to_guest`, and the
//! `--tap` / `--drag` scripted inputs go through the same `GuiInput`
//! values a real pointer event produces.

/// Map a window position (physical pixels) to guest panel
/// coordinates. The `pixels` surface stretches the guest framebuffer
/// to fill the window, so the mapping is a plain scale + clamp to the
/// panel (`guest_w` × `guest_h`, e.g. 1280×800 for the DSI panel).
pub fn window_to_guest(
    px: f64,
    py: f64,
    win_w: f64,
    win_h: f64,
    guest_w: u32,
    guest_h: u32,
) -> (u16, u16) {
    if win_w <= 0.0 || win_h <= 0.0 || guest_w == 0 || guest_h == 0 {
        return (0, 0);
    }
    let x = (px * guest_w as f64 / win_w).round() as i64;
    let y = (py * guest_h as f64 / win_h).round() as i64;
    (
        x.clamp(0, guest_w as i64 - 1) as u16,
        y.clamp(0, guest_h as i64 - 1) as u16,
    )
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
        assert_eq!(
            window_to_guest(1195.0, 32.0, 1280.0, 800.0, 1280, 800),
            (1195, 32)
        );
        assert_eq!(window_to_guest(0.0, 0.0, 1280.0, 800.0, 1280, 800), (0, 0));
        assert_eq!(
            window_to_guest(1279.0, 799.0, 1280.0, 800.0, 1280, 800),
            (1279, 799)
        );
    }

    #[test]
    fn mapping_scales_with_window() {
        // Half-size window: the SOUND pill at guest (1195,32) sits at
        // window (597.5,16).
        assert_eq!(
            window_to_guest(597.5, 16.0, 640.0, 400.0, 1280, 800),
            (1195, 32)
        );
        // Double-size window.
        assert_eq!(
            window_to_guest(2390.0, 64.0, 2560.0, 1600.0, 1280, 800),
            (1195, 32)
        );
    }

    #[test]
    fn mapping_clamps_outside() {
        assert_eq!(
            window_to_guest(-5.0, 900.0, 1280.0, 800.0, 1280, 800),
            (0, 799)
        );
        assert_eq!(
            window_to_guest(2000.0, 32.0, 1280.0, 800.0, 1280, 800),
            (1279, 32)
        );
        assert_eq!(window_to_guest(10.0, 10.0, 0.0, 0.0, 1280, 800), (0, 0));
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
