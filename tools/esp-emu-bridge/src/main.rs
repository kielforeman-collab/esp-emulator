//! esp-emu-bridge — Phase 1a bridge + DSI slices (docs/core-speed-plan.md).
//!
//! A drop-in replacement core process for esp-emu-gui: the GUI
//! spawns it with the closed core's CLI (`--chip --firmware
//! --cosim-tcp --control-tcp --net user [--cosim-board]`, see
//! shim.rs) and it runs the firmware on esp32sim (Track A, pinned
//! revision + patches/esp32sim/) behind the frozen cosim/control contract
//! (docs/protocol-freeze.md).
//!
//! Real:
//! - S3/CrowPanel: full boot on esp32sim, LCD_CAM RGB frames tapped
//!   by the board model and served to the GUI over control-tcp
//!   `part display render` (dirty band, `ok <hex>`), GT911 touch
//!   model on I2C fed by `part touch input ...`, `part clock`,
//!   `part list/state`, guest `reset`, HEX->raw firmware conversion,
//!   flash/PSRAM sizing, real-time pacing.
//! - P4/muse + AGC: boot past DSI init on the patched esp32sim
//!   MIPI-DSI model (patches/esp32sim/); DW-GDMA scanout frames
//!   stream as cosim DsiEvent format/changed-rows, host generic
//!   packets as command events. GT911 touch model on I2C fed by
//!   `part touch input ...` (muse firmware build has touch
//!   disabled; AGC probes and reads it).
//!
//! Stubbed, honestly (not faked here):
//! - No LcdEvent over cosim-tcp; RGB uses control-tcp. DSI PHY is
//!   status-bits only, panel replies are zeros, DPI timing paces
//!   at an assumed 80 MHz pixel clock (see patches/esp32sim/).
//! - No EMAC/networking (`--net user` accepted, logged
//!   as not bridged), no wasm parts host (Phase 1b; `--cosim-board`
//!   accepted and logged, board geometry comes from the frames).

mod control;
mod cosim;
mod frame;
mod shim;
mod state;

use shim::{Chip, ShimArgs};
use state::{BridgeState, DsiQueued, TouchEvent};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// CrowPanel board model: LCD_CAM frame tap + GT911 touch.
/// Geometry is whatever the firmware scans out (800x480 on the
/// real panel); the tap records it per frame.
struct CrowPanelBoard {
    state: Arc<BridgeState>,
    touch: Arc<Mutex<esp32s3::i2c::TouchState>>,
}

impl esp_soc::BoardModel for CrowPanelBoard {
    fn name(&self) -> &'static str {
        "crowpanel-bridge"
    }

    fn lcd_frame(&mut self, w: u32, h: u32, rgb565: &[u8]) {
        self.state.tap.push_rgb565(w, h, rgb565);
    }

    fn display_frames(&self) -> u64 {
        self.state.tap.frames.load(Ordering::SeqCst)
    }

    fn i2c_devices(&mut self) -> Vec<(u8, u8, Box<dyn esp_periph::i2c::I2cDevice>)> {
        // GT911 answers at 0x5D or 0x14 depending on its INT strap;
        // the CrowPanel board.json wires SCL=20/SDA=19. Offer the
        // model on both buses at both addresses, sharing one touch
        // state, so whichever the firmware probes answers. (Pin
        // routing is not modelled by esp32sim's I2C attach; bus
        // index is what the peripheral sees.)
        let mut out: Vec<(u8, u8, Box<dyn esp_periph::i2c::I2cDevice>)> = Vec::new();
        for bus in [0u8, 1] {
            for addr in [0x5Du8, 0x14] {
                out.push((
                    bus,
                    addr,
                    Box::new(esp32s3::i2c::Gt911::new(self.touch.clone(), 800, 480)),
                ));
            }
        }
        out
    }

    fn touch(&mut self, x: u16, y: u16, down: bool) {
        self.touch.lock().unwrap().update(x, y, down);
    }
}

/// P4 board model: DSI frames from the esp32sim MIPI-DSI model
/// (DW-GDMA scanout of the guest framebuffer) into the cosim queue,
/// plus a GT911 touch controller on I2C (1280x800 panel geometry).
struct DsiPanelBoard {
    state: Arc<BridgeState>,
    touch: Arc<Mutex<esp_soc::devices::TouchState>>,
}

impl esp_soc::BoardModel for DsiPanelBoard {
    fn name(&self) -> &'static str {
        "dsi-panel-bridge"
    }
    fn uses_gpio_edges(&self) -> bool {
        // No GPIO edge consumers: lets tick deferral lift the quiet
        // cap (audit M3) instead of staying cadence-active.
        false
    }
    fn dsi_frame(&mut self, w: u32, h: u32, raw_type: u32, pixels: &[u8]) {
        let _ = self.dsi_frame_owned(w, h, raw_type, pixels.to_vec());
    }
    fn dsi_frame_owned(
        &mut self,
        w: u32,
        h: u32,
        raw_type: u32,
        pixels: Vec<u8>,
    ) -> Option<Vec<u8>> {
        // One allocation, shared between cosim queue and the
        // control-tcp render tap; conversion is lazy (frame.rs).
        let pixels: Arc<[u8]> = Arc::from(pixels);
        if raw_type == 2 {
            self.state.tap.push_rgb565_shared(w, h, pixels.clone());
        }
        self.state.dsi.push(DsiQueued::Frame {
            width: w,
            height: h,
            raw_type,
            pixels,
        });
        // Pixels live on in the Arc queue/tap; no buffer to recycle
        // into the DMA pool (audit M2).
        None
    }
    fn display_frames(&self) -> u64 {
        self.state.dsi.frames.load(Ordering::SeqCst)
    }
    fn i2c_devices(&mut self) -> Vec<(u8, u8, Box<dyn esp_periph::i2c::I2cDevice>)> {
        // GT911 answers at 0x5D or 0x14 depending on its INT strap;
        // offer both addresses sharing one touch state, as on S3.
        // esp32sim's P4 bus attaches bus 0 to I2C1 (the bus the
        // Waveshare BSP wires touch to); bus 1 is offered for when
        // an I2C0 model lands and is ignored until then.
        let mut out: Vec<(u8, u8, Box<dyn esp_periph::i2c::I2cDevice>)> = Vec::new();
        for bus in [0u8, 1] {
            for addr in [
                esp_soc::devices::GT911_ADDRESS_A,
                esp_soc::devices::GT911_ADDRESS_B,
            ] {
                out.push((
                    bus,
                    addr,
                    Box::new(esp_soc::devices::Gt911::new(self.touch.clone(), 1280, 800)),
                ));
            }
        }
        out
    }
    fn touch(&mut self, x: u16, y: u16, down: bool) {
        self.touch.lock().unwrap().update(x, y, down);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = match shim::parse_args(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[bridge] {e}");
            std::process::exit(2);
        }
    };
    if let Err(e) = run(cfg) {
        eprintln!("[bridge] fatal: {e}");
        std::process::exit(1);
    }
}

/// Where display geometry comes from, per chip (audit L4):
/// S3 scans out over LCD_CAM, P4 over MIPI-DSI.
fn geometry_source(chip: Chip) -> &'static str {
    match chip {
        Chip::Esp32s3 => "LCD_CAM",
        Chip::Esp32p4 => "DSI",
    }
}

/// Tap auto-release deadline after a touch event (audit H7):
/// `Tap` arms it; any later `Down`/`Move`/`Up` cancels it, so a
/// press or drag starting within the tap window is not released
/// early by the stale timer.
fn pending_up_after(ev: &TouchEvent, now: Instant) -> Option<Instant> {
    match ev {
        TouchEvent::Tap(..) => Some(now + Duration::from_millis(150)),
        TouchEvent::Down(..) | TouchEvent::Move(..) | TouchEvent::Up => None,
    }
}

fn run(cfg: ShimArgs) -> Result<(), String> {
    let (image, was_hex) = shim::load_firmware(&cfg.firmware)?;
    let flash_mb = cfg
        .flash_mb
        .unwrap_or_else(|| shim::flash_mb_for(cfg.chip, image.len()));
    let psram_mb = cfg.psram_mb.unwrap_or_else(|| cfg.chip.default_psram_mb());
    if flash_mb << 20 < image.len() {
        return Err(format!(
            "--flash-mb {flash_mb} is smaller than the {}-byte firmware image",
            image.len()
        ));
    }
    eprintln!(
        "[bridge] chip={} firmware={} ({} bytes{}) flash={}MiB psram={}MiB paced={}",
        cfg.chip.name(),
        cfg.firmware,
        image.len(),
        if was_hex {
            ", HEX converted to raw"
        } else {
            ""
        },
        flash_mb,
        psram_mb,
        !cfg.unpaced,
    );
    if cfg.net.is_some() {
        eprintln!(
            "[bridge] --net {} accepted for contract compatibility; networking is not bridged in this slice (EMAC is Phase 1c)",
            cfg.net.as_deref().unwrap_or("")
        );
    }
    if let Some(board) = &cfg.board {
        eprintln!(
            "[bridge] --cosim-board {board} accepted; wasm parts host is Phase 1b, display geometry comes from {} frames",
            geometry_source(cfg.chip)
        );
    }

    let state = Arc::new(BridgeState::new(cfg.chip.name()));
    {
        let state = state.clone();
        let addr = cfg.control_addr.clone();
        std::thread::spawn(move || {
            if let Err(e) = control::serve(&addr, state) {
                eprintln!("[bridge] control-tcp failed: {e}");
                std::process::exit(1);
            }
        });
    }
    {
        let state = state.clone();
        let addr = cfg.cosim_addr.clone();
        std::thread::spawn(move || {
            if let Err(e) = cosim::serve(&addr, state) {
                eprintln!("[bridge] cosim-tcp failed: {e}");
                std::process::exit(1);
            }
        });
    }

    match cfg.chip {
        Chip::Esp32s3 => run_s3(&cfg, &image, flash_mb, psram_mb, state),
        Chip::Esp32p4 => run_p4(&cfg, &image, flash_mb, psram_mb, state),
    }
}

fn run_s3(
    cfg: &ShimArgs,
    image: &[u8],
    flash_mb: usize,
    psram_mb: usize,
    state: Arc<BridgeState>,
) -> Result<(), String> {
    let mut m = esp32s3::machine([0x44, 0x1b, 0xf6, 0x75, 0xdc, 0xe0]);
    m.bus.board = Box::new(CrowPanelBoard {
        state: state.clone(),
        touch: Arc::new(Mutex::new(esp32s3::i2c::TouchState::default())),
    });
    m.bus.attach_board_devices();
    prepare(&mut m, image, flash_mb, psram_mb)?;
    run_machine(m, cfg, state)
}

fn run_p4(
    cfg: &ShimArgs,
    image: &[u8],
    flash_mb: usize,
    psram_mb: usize,
    state: Arc<BridgeState>,
) -> Result<(), String> {
    // Revision from the image header, as the esp32sim CLI does:
    // muse/AGC are rev >= 3.1 builds.
    if shim::p4_built_for_rev3(image) {
        let mut m = esp32p4::machine_rev::<esp32p4::RevGe3>(
            [0x30, 0xed, 0xa0, 0x00, 0x11, 0x22],
            flash_mb << 20,
        );
        m.bus.board = Box::new(DsiPanelBoard {
            state: state.clone(),
            touch: Arc::new(Mutex::new(esp_soc::devices::TouchState::default())),
        });
        m.bus.attach_board_devices();
        prepare(&mut m, image, flash_mb, psram_mb)?;
        run_machine(m, cfg, state)
    } else {
        let mut m = esp32p4::machine_rev::<esp32p4::RevLt3>(
            [0x30, 0xed, 0xa0, 0x00, 0x11, 0x22],
            flash_mb << 20,
        );
        m.bus.board = Box::new(DsiPanelBoard {
            state: state.clone(),
            touch: Arc::new(Mutex::new(esp_soc::devices::TouchState::default())),
        });
        m.bus.attach_board_devices();
        prepare(&mut m, image, flash_mb, psram_mb)?;
        run_machine(m, cfg, state)
    }
}

/// Size memory, load ROM + flash image, boot from the reset vector.
fn prepare<S: esp_soc::Soc>(
    m: &mut esp_soc::Machine<S>,
    image: &[u8],
    flash_mb: usize,
    psram_mb: usize,
) -> Result<(), String> {
    use esp_soc::SocBus;
    m.bus.set_flash_size(flash_mb << 20);
    m.bus.set_psram_size(psram_mb << 20)?;
    let rom_path = shim::find_rom(S::ROM_ELF).ok_or_else(|| {
        format!(
            "mask ROM {} not found (set ESP32SIM_ROM_DIR; fetch with esp32sim tools/fetch-rom-elfs.sh)",
            S::ROM_ELF
        )
    })?;
    let rom = std::fs::read(&rom_path)
        .map_err(|e| format!("cannot read ROM {}: {e}", rom_path.display()))?;
    m.load_rom(&rom)?;
    eprintln!("[bridge] ROM loaded from {}", rom_path.display());
    esp_soc::load::check_flash_image::<S>(image).map_err(|e| format!("firmware image {e}"))?;
    m.write_flash(0, image)?;
    m.boot_rom();
    Ok(())
}

/// The run loop: chunked execution so control-tcp touch/reset and
/// the part clock stay live between chunks. Real-time pacing is
/// esp32sim's own (`rt.enabled`) unless `--unpaced`.
fn run_machine<S: esp_soc::Soc>(
    mut m: esp_soc::Machine<S>,
    cfg: &ShimArgs,
    state: Arc<BridgeState>,
) -> Result<(), String> {
    use esp_soc::SocBus;
    m.rt.enabled = !cfg.unpaced;
    let t0 = Instant::now();
    // Speed limit (GUI B v2): guest seconds may not run more
    // than `limit`x wall seconds. Checked after each chunk;
    // sleep is capped so control-tcp stays responsive.
    let guest_t0 = m.seconds();
    let mut last_log = Instant::now();
    let mut pending_up: Option<Instant> = None;
    eprintln!(
        "[bridge] running {} (guest console follows)",
        cfg.chip.name()
    );
    loop {
        // Touch input queued by the control thread.
        for ev in state.take_touch() {
            // Audit H7: Down/Move/Up cancel a tap's pending
            // auto-release; Tap (re)arms it.
            pending_up = pending_up_after(&ev, Instant::now());
            match ev {
                TouchEvent::Down(x, y) | TouchEvent::Move(x, y) => {
                    m.bus.touch_input(x, y, true);
                }
                TouchEvent::Up => {
                    let (_, x, y) = *state.touch_state.lock().unwrap();
                    m.bus.touch_input(x, y, false);
                }
                TouchEvent::Tap(x, y) => {
                    m.bus.touch_input(x, y, true);
                }
            }
        }
        if let Some(at) = pending_up {
            if Instant::now() >= at {
                let (_, x, y) = *state.touch_state.lock().unwrap();
                m.bus.touch_input(x, y, false);
                state.touch_state.lock().unwrap().0 = false;
                pending_up = None;
            }
        }
        if state.reset_requested.swap(false, Ordering::SeqCst) {
            eprintln!("[bridge] guest reset requested over control-tcp");
            m.reboot();
            state.tap.reset();
            state.dsi.reset();
        }

        let stop = m.run(2_000_000);
        if let Some(limit) = cfg.speed_limit {
            let guest_elapsed = m.seconds() - guest_t0;
            let target_wall = guest_elapsed / limit;
            let wall = t0.elapsed().as_secs_f64();
            if target_wall > wall {
                std::thread::sleep(Duration::from_secs_f64((target_wall - wall).min(0.05)));
            }
        }
        for (dt, data) in m.bus.dsi_commands() {
            state.dsi.push(DsiQueued::Command { dt, data });
        }
        state
            .clock_ms
            .store((m.seconds() * 1000.0) as u64, Ordering::SeqCst);
        match stop {
            esp_soc::Stop::MaxInsns => {}
            esp_soc::Stop::SwReset => {
                eprintln!(
                    "[bridge] chip reset at guest t={:.3}s; rebooting",
                    m.seconds()
                );
                m.reboot();
                state.tap.reset();
                state.dsi.reset();
            }
            other => {
                eprintln!(
                    "[bridge] core stopped: {other:?} at guest t={:.3}s; holding (control/cosim stay up)",
                    m.seconds()
                );
                // Hold the process: the GUI keeps its child, clock
                // and last frame stay queryable. A control reset
                // revives the guest.
                loop {
                    if state.reset_requested.swap(false, Ordering::SeqCst) {
                        eprintln!("[bridge] guest reset after stop; rebooting");
                        m.reboot();
                        state.tap.reset();
                        state.dsi.reset();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }

        if last_log.elapsed() >= Duration::from_secs(10) {
            last_log = Instant::now();
            let wall = t0.elapsed().as_secs_f64();
            eprintln!(
                "[bridge] guest {:.3}s / wall {:.1}s = {:.3}x, lcd frames {}, dsi frames {}, dsi cmds {}, insns {}",
                m.seconds(),
                wall,
                m.seconds() / wall,
                state.tap.frames.load(Ordering::SeqCst),
                state.dsi.frames.load(Ordering::SeqCst),
                state.dsi.commands.load(Ordering::SeqCst),
                m.insns(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_timer_cancelled_by_down_move_up() {
        // Audit H7.
        let now = Instant::now();
        let armed = pending_up_after(&TouchEvent::Tap(10, 20), now);
        assert_eq!(armed, Some(now + Duration::from_millis(150)));
        for ev in [
            TouchEvent::Down(10, 20),
            TouchEvent::Move(11, 20),
            TouchEvent::Up,
        ] {
            assert_eq!(pending_up_after(&ev, now), None, "{ev:?}");
        }
        // A second tap re-arms from its own instant.
        let later = now + Duration::from_millis(100);
        assert_eq!(
            pending_up_after(&TouchEvent::Tap(1, 2), later),
            Some(later + Duration::from_millis(150))
        );
    }

    #[test]
    fn geometry_source_by_chip() {
        // Audit L4.
        assert_eq!(geometry_source(Chip::Esp32s3), "LCD_CAM");
        assert_eq!(geometry_source(Chip::Esp32p4), "DSI");
    }
}
