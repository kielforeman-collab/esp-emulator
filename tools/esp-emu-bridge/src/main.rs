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
//!   as not bridged). Phase 1b: `--cosim-board` loads wasm
//!   parts through esp-parts-host. Slice 1 routed
//!   I2C/GPIO/DSI/LCD; slice 2 adds UART, analog, EN and SPI
//!   transfer routing plus panel dirty-row diffing and the
//!   panel-part render path (parts.rs channels module states
//!   which chips expose which esp32sim callback; P4
//!   UART/SPI/analog are gated there, with the reason logged).

mod control;
mod cosim;
mod frame;
mod parts;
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
    router: Option<parts::SharedRouter>,
    channels: Option<parts::channels::PartBoard>,
    lcd_feed: esp_parts_host::PanelFeed,
    lcd_frame_no: u64,
}

impl esp_soc::BoardModel for CrowPanelBoard {
    fn name(&self) -> &'static str {
        "crowpanel-bridge"
    }
    fn gpio_output_at(&mut self, _cycle: u64, _changes: &[(u8, bool)], enabled: u64, output: u64) {
        self.state.pin_enable.store(enabled, Ordering::SeqCst);
        self.state.pin_output.store(output, Ordering::SeqCst);
    }

    fn lcd_frame(&mut self, w: u32, h: u32, rgb565: &[u8]) {
        self.state.tap.push_rgb565(w, h, rgb565);
        if let Some(router) = &self.router {
            self.lcd_frame_no += 1;
            feed_lcd_part(router, &mut self.lcd_feed, self.lcd_frame_no, w, h, rgb565);
        }
    }
    fn uses_spi_pins(&self) -> bool {
        self.channels.as_ref().is_some_and(|c| c.uses_spi_pins())
    }
    fn spi_transfer_pins(
        &mut self,
        host: u8,
        pins: esp_soc::board::SpiPins,
        tx: &[u8],
        rx_len: usize,
    ) -> Vec<u8> {
        match &self.channels {
            Some(c) => c.spi_transfer_pins(host, pins, tx, rx_len),
            None => vec![0xFF; rx_len],
        }
    }
    fn uses_uart_pins(&self) -> bool {
        self.channels.as_ref().is_some_and(|c| c.uses_uart_pins())
    }
    fn uart_tx(&mut self, cycle: u64, route: esp_soc::uart::UartRoute, byte: u8) {
        if let Some(c) = &self.channels {
            c.uart_tx(cycle, route, byte);
        }
    }
    fn uart_rx(&mut self, _cycle: u64) -> Vec<esp_soc::uart::UartInput> {
        match &self.channels {
            Some(c) => c.uart_rx(),
            None => Vec::new(),
        }
    }
    fn guest_reset(&mut self, _cycle: u64, _cause: u32) {
        // Panel part sees the next frame whole (PART_ABI reset).
        self.lcd_feed.reset();
    }

    fn display_frames(&self) -> u64 {
        self.state.tap.frames.load(Ordering::SeqCst)
    }

    fn i2c_devices(&mut self) -> Vec<(u8, u8, Box<dyn esp_periph::i2c::I2cDevice>)> {
        if let Some(router) = &self.router {
            let devs = parts::i2c_devices(router);
            if !devs.is_empty() {
                return devs;
            }
        }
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
    router: Option<parts::SharedRouter>,
    channels: Option<parts::channels::PartBoard>,
    dsi_feed: esp_parts_host::PanelFeed,
    dsi_frame_no: u64,
}

impl esp_soc::BoardModel for DsiPanelBoard {
    fn name(&self) -> &'static str {
        "dsi-panel-bridge"
    }
    fn gpio_output_at(&mut self, _cycle: u64, _changes: &[(u8, bool)], enabled: u64, output: u64) {
        self.state.pin_enable.store(enabled, Ordering::SeqCst);
        self.state.pin_output.store(output, Ordering::SeqCst);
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
        if let Some(router) = &self.router {
            self.dsi_frame_no += 1;
            feed_dsi_part(
                router,
                &mut self.dsi_feed,
                self.dsi_frame_no,
                w,
                h,
                raw_type,
                &pixels,
            );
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
    fn spi_transfer(&mut self, _host: u8, _tx: &[u8], rx_len: usize) -> Vec<u8> {
        // P4 has no SPI pin decode in esp32sim: gated (parts.rs).
        match &self.channels {
            Some(c) if c.uses_spi_pins() => c.spi_transfer_unrouted(rx_len),
            _ => vec![0xFF; rx_len],
        }
    }
    fn guest_reset(&mut self, _cycle: u64, _cause: u32) {
        self.dsi_feed.reset();
    }
    fn display_frames(&self) -> u64 {
        self.state.dsi.frames.load(Ordering::SeqCst)
    }
    fn i2c_devices(&mut self) -> Vec<(u8, u8, Box<dyn esp_periph::i2c::I2cDevice>)> {
        if let Some(router) = &self.router {
            let devs = parts::i2c_devices(router);
            if !devs.is_empty() {
                return devs;
            }
        }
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

/// Feed a DSI frame to a board dsi_panel part, if one claimed
/// the virtual channel. Slice 2: dirty-row diffing (PanelFeed)
/// — only changed rows cross, still screen is no call, first
/// frame whole; format sent on change. The cosim GUI path
/// keeps its own native diffing (slice 1 verdict: native
/// display is the panel fast path); the part's render bands
/// reach the GUI over control-tcp `part display render`,
/// whose band layout is the panel parts' own (control.rs).
fn feed_dsi_part(
    router: &parts::SharedRouter,
    feed: &mut esp_parts_host::PanelFeed,
    frame_no: u64,
    w: u32,
    h: u32,
    raw_type: u32,
    pixels: &[u8],
) {
    use esp_parts_host::proto::*;
    let mut r = router.lock().unwrap();
    let Some(idx) = r.dsi_part(0) else { return };
    let format = match raw_type {
        2 => DpiPixelFormat::Rgb565Le,
        0 => DpiPixelFormat::Bgr888,
        _ => return,
    };
    if feed.format_changed(w, h, format as i32) {
        r.parts[idx].on_message(&EmulatorMessage {
            sim_time_ns: 0,
            payload: Some(emulator_message::Payload::DsiEvent(DsiEvent {
                what: Some(dsi_event::What::Format(DpiFormat {
                    streaming: true,
                    width: w,
                    height: h,
                    format: format as i32,
                })),
            })),
        });
    }
    let bpp = if raw_type == 2 { 2 } else { 3 } as usize;
    for rows in feed.feed(frame_no, w, h, format as i32, bpp, pixels) {
        r.parts[idx].on_message(&EmulatorMessage {
            sim_time_ns: 0,
            payload: Some(emulator_message::Payload::DsiEvent(DsiEvent {
                what: Some(dsi_event::What::Rows(rows)),
            })),
        });
    }
}

/// Feed an RGB frame to a board rgb_panel part, if one claimed
/// LCD. Same dirty-row diffing as the DSI path.
fn feed_lcd_part(
    router: &parts::SharedRouter,
    feed: &mut esp_parts_host::PanelFeed,
    frame_no: u64,
    w: u32,
    h: u32,
    rgb565: &[u8],
) {
    use esp_parts_host::proto::*;
    let mut r = router.lock().unwrap();
    let Some(idx) = r.lcd_part() else { return };
    let format = DpiPixelFormat::Rgb565Le as i32;
    if feed.format_changed(w, h, format) {
        r.parts[idx].on_message(&EmulatorMessage {
            sim_time_ns: 0,
            payload: Some(emulator_message::Payload::LcdEvent(LcdEvent {
                what: Some(lcd_event::What::Format(DpiFormat {
                    streaming: true,
                    width: w,
                    height: h,
                    format,
                })),
            })),
        });
    }
    for rows in feed.feed(frame_no, w, h, format, 2, rgb565) {
        r.parts[idx].on_message(&EmulatorMessage {
            sim_time_ns: 0,
            payload: Some(emulator_message::Payload::LcdEvent(LcdEvent {
                what: Some(lcd_event::What::Rows(rows)),
            })),
        });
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
    let router = match &cfg.board {
        Some(board) => {
            let r = esp_parts_host::board::load_board(std::path::Path::new(board))?;
            eprintln!(
                "[bridge] --cosim-board {board}: {} part(s) loaded via esp-parts-host; display geometry from {} frames",
                r.parts.len(),
                geometry_source(cfg.chip)
            );
            Some(Arc::new(Mutex::new(r)))
        }
        None => None,
    };

    let mut state = BridgeState::new(cfg.chip.name());
    if let Some(router) = &router {
        let cpu_hz = match cfg.chip {
            Chip::Esp32s3 => 240_000_000,
            Chip::Esp32p4 => 360_000_000,
        };
        state.channels = Some(parts::channels::PartBoard::new(router.clone(), cpu_hz));
        // Gated channels, stated at load with the evidence
        // (parts.rs channels module): P4 esp32sim has no UART
        // board callback, no SPI pin decode, no ADC model.
        if matches!(cfg.chip, Chip::Esp32p4) {
            let r = router.lock().unwrap();
            if r.has_uart_claims() {
                eprintln!("[bridge] UART claim(s) gated on ESP32-P4: esp32sim P4 has no UART board callback/pin route decode");
            }
            if r.has_spi_claims() {
                eprintln!("[bridge] SPI claim(s) gated on ESP32-P4: esp32sim P4 spi_transfer carries no CS pads to route by");
            }
            if r.has_analog_claims() {
                eprintln!("[bridge] analog claim(s) gated on ESP32-P4: esp32sim P4 has no ADC model (analog_set is a no-op)");
            }
        }
    }
    state.parts = router;
    let state = Arc::new(state);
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
        router: state.parts.clone(),
        channels: state.channels.clone(),
        lcd_feed: esp_parts_host::PanelFeed::default(),
        lcd_frame_no: 0,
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
            router: state.parts.clone(),
            channels: state.channels.clone(),
            dsi_feed: esp_parts_host::PanelFeed::default(),
            dsi_frame_no: 0,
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
            router: state.parts.clone(),
            channels: state.channels.clone(),
            dsi_feed: esp_parts_host::PanelFeed::default(),
            dsi_frame_no: 0,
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
/// Slice 2 part runtime state for the run loop: scheduled
/// GPIO/analog/EN drives in part time (guest ns since the last
/// chip reset, plus wall time while EN holds the guest — the
/// board's clock goes on while the chip is held, PART_ABI.md).
#[derive(Default)]
struct PartRuntime {
    edges: Vec<(u64, u8, bool)>,
    analog: Vec<(u64, u8, esp_periph::AnalogSource)>,
    en_queue: Vec<(u64, usize, bool)>,
    en: parts::channels::EnLine,
    last_gpio: std::collections::HashMap<u8, bool>,
    last_analog: std::collections::HashMap<u8, f32>,
    logged: std::collections::HashSet<&'static str>,
    last_pin_levels: u64,
    /// Guest ns at the last chip reset; part time counts from it.
    epoch_base_ns: u64,
    /// Wall ns accumulated while EN held the guest.
    en_offset_ns: u64,
}

impl PartRuntime {
    fn log_once(&mut self, key: &'static str, msg: String) {
        if self.logged.insert(key) {
            eprintln!("[bridge] {msg}");
        }
    }

    fn part_now_ns<S: esp_soc::Soc>(&self, m: &esp_soc::Machine<S>) -> u64 {
        let guest_ns = (m.seconds() * 1e9) as u64;
        guest_ns
            .saturating_sub(self.epoch_base_ns)
            .saturating_add(self.en_offset_ns)
    }

    /// Poll every part and schedule what they said. Analog/EN
    /// drives from a part that did not claim the pad/line are
    /// dropped and said once (PART_ABI.md).
    fn poll(&mut self, cfg: &ShimArgs, state: &BridgeState, now_ns: u64, levels: u64) {
        let Some(router) = &state.parts else { return };
        let msgs = {
            let mut r = router.lock().unwrap();
            if levels != self.last_pin_levels {
                self.last_pin_levels = levels;
                r.on_pins_all(levels, now_ns);
            }
            r.poll_all(now_ns)
        };
        let cpu_hz: u64 = match cfg.chip {
            Chip::Esp32s3 => 240_000_000,
            Chip::Esp32p4 => 360_000_000,
        };
        for (name, msg) in msgs {
            use esp_parts_host::proto::emulator_message::Payload;
            let idx = {
                let r = router.lock().unwrap();
                r.parts.iter().position(|p| p.board_name == name)
            };
            let Some(idx) = idx else { continue };
            let due = msg.sim_time_ns.max(now_ns);
            match msg.payload {
                Some(Payload::GpioDrive(d)) => {
                    self.edges.push((due, d.pin as u8, d.level));
                }
                Some(Payload::PulseDrive(p)) => {
                    let mut at = due;
                    let mut level = p.first_level;
                    self.edges.push((at, p.pin as u8, level));
                    for width in p.widths_ns.iter().take(512) {
                        at += *width as u64;
                        level = !level;
                        self.edges.push((at, p.pin as u8, level));
                    }
                }
                Some(Payload::UartRx(_)) => {
                    if let Some(ch) = &state.channels {
                        ch.queue_poll_message(idx, msg);
                    }
                }
                Some(Payload::AnalogDrive(a)) => {
                    if router.lock().unwrap().analog_claimed(idx, a.pin) {
                        let volts = parts::channels::analog_volts(a.millivolts);
                        self.last_analog.insert(a.pin as u8, volts);
                        self.analog.push((
                            due,
                            a.pin as u8,
                            esp_periph::AnalogSource::Const(volts),
                        ));
                    } else {
                        self.log_once(
                            "analog-unclaimed",
                            format!("AnalogDrive on GPIO{} from part {name} without an AnalogClaim dropped", a.pin),
                        );
                    }
                }
                Some(Payload::AnalogWave(w)) => {
                    let claimed = router.lock().unwrap().analog_claimed(idx, w.pin);
                    if !claimed {
                        self.log_once(
                            "analog-unclaimed",
                            format!("AnalogWave on GPIO{} from part {name} without an AnalogClaim dropped", w.pin),
                        );
                    } else if w.millivolts.len() > 4096
                        || (w.millivolts.len() > 1 && w.period_ns == 0)
                    {
                        self.log_once(
                            "analog-wave-refused",
                            format!("AnalogWave from part {name} refused whole ({} voltages, period {} ns)", w.millivolts.len(), w.period_ns),
                        );
                    } else if !w.millivolts.is_empty() {
                        let samples: Vec<f32> = w
                            .millivolts
                            .iter()
                            .map(|mv| parts::channels::analog_volts(*mv))
                            .collect();
                        if let Some(last) = samples.last() {
                            self.last_analog.insert(w.pin as u8, *last);
                        }
                        self.analog.push((
                            due,
                            w.pin as u8,
                            esp_periph::AnalogSource::Wave {
                                samples: Arc::new(samples),
                                rate_hz: if w.period_ns == 0 {
                                    0.0
                                } else {
                                    1e9 / w.period_ns as f64
                                },
                                start_cycles: ((due as u128 * cpu_hz as u128) / 1_000_000_000)
                                    as u64,
                            },
                        ));
                    }
                }
                Some(Payload::EnDrive(e)) => {
                    if router.lock().unwrap().en_claimed(idx) {
                        self.en_queue.push((due, idx, e.level));
                    } else {
                        self.log_once(
                            "en-unclaimed",
                            format!("EnDrive from part {name} without an EnClaim ignored"),
                        );
                    }
                }
                _ => {}
            }
        }
    }

    /// Apply due GPIO/analog drives; process due EN drives and
    /// broadcast transitions. Returns Some(true) when EN was
    /// just released (caller reboots as from power-on),
    /// Some(false) when just pulled low.
    fn apply_due<S: esp_soc::Soc>(
        &mut self,
        m: &mut esp_soc::Machine<S>,
        state: &BridgeState,
        now_ns: u64,
    ) -> Option<bool> {
        use esp_soc::SocBus;
        if !self.en.held() {
            self.edges.sort_by_key(|e| e.0);
            let mut i = 0;
            while i < self.edges.len() && self.edges[i].0 <= now_ns {
                let (_, pin, level) = self.edges[i];
                self.last_gpio.insert(pin, level);
                m.bus.gpio_set_input(pin, level);
                i += 1;
            }
            self.edges.drain(..i);
            self.analog.sort_by_key(|a| a.0);
            let mut i = 0;
            while i < self.analog.len() && self.analog[i].0 <= now_ns {
                let (_, pin, src) = self.analog[i].clone();
                self.log_once(
                    "analog-applied",
                    format!("analog drive applied on GPIO{pin}: {src:?}"),
                );
                m.bus.analog_set(pin, src);
                i += 1;
            }
            self.analog.drain(..i);
        }
        self.en_queue.sort_by_key(|e| e.0);
        let mut transition = None;
        let mut i = 0;
        while i < self.en_queue.len() && self.en_queue[i].0 <= now_ns {
            let (at, idx, level) = self.en_queue[i];
            if let Some(line) = self.en.apply(idx, level) {
                eprintln!(
                    "[bridge] EN {} at part t={:.3}s{}",
                    if line { "released" } else { "low" },
                    at as f64 / 1e9,
                    if line {
                        "; chip restarts as from power-on"
                    } else {
                        "; chip held in reset"
                    }
                );
                if let Some(router) = &state.parts {
                    router.lock().unwrap().broadcast_en(line, at);
                }
                transition = Some(line);
            }
            i += 1;
        }
        self.en_queue.drain(..i);
        transition
    }

    /// After any chip reset: future-stamped drives are dropped
    /// (PART_ABI.md), held GPIO/analog levels are re-applied,
    /// parts are told the pin levels the reset left, and part
    /// time starts again. EN holders/queue survive: the line
    /// is the board's.
    fn after_reboot<S: esp_soc::Soc>(&mut self, m: &mut esp_soc::Machine<S>, state: &BridgeState) {
        use esp_soc::SocBus;
        self.edges.clear();
        self.analog.clear();
        self.epoch_base_ns = (m.seconds() * 1e9) as u64;
        self.en_offset_ns = 0;
        for (pin, level) in self.last_gpio.clone() {
            m.bus.gpio_set_input(pin, level);
        }
        for (pin, volts) in self.last_analog.clone() {
            m.bus
                .analog_set(pin, esp_periph::AnalogSource::Const(volts));
        }
        state.panel_render_queue.lock().unwrap().clear();
        if let Some(router) = &state.parts {
            let levels = m.bus.gpio_input();
            self.last_pin_levels = levels;
            router.lock().unwrap().on_pins_all(levels, 0);
        }
    }
}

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
    let mut runtime = PartRuntime {
        last_pin_levels: u64::MAX,
        ..Default::default()
    };
    if let Some(router) = &state.parts {
        router.lock().unwrap().on_pins_all(m.bus.gpio_input(), 0);
    }
    eprintln!(
        "[bridge] running {} (guest console follows)",
        cfg.chip.name()
    );
    let mut last_wall = Instant::now();
    loop {
        // Board time goes on while EN holds the chip.
        let wall_dt = last_wall.elapsed();
        last_wall = Instant::now();
        if runtime.en.held() {
            runtime.en_offset_ns += wall_dt.as_nanos() as u64;
        }
        // Touch input queued by the control thread.
        for ev in state.take_touch() {
            // Audit H7: Down/Move/Up cancel a tap's pending
            // auto-release; Tap (re)arms it.
            pending_up = pending_up_after(&ev, Instant::now());
            // Board touch part (gt911.wasm) takes the input via
            // part_on_input; otherwise the native model does.
            let part_input = match ev {
                TouchEvent::Down(x, y) => format!("down:{x},{y}"),
                TouchEvent::Move(x, y) => format!("move:{x},{y}"),
                TouchEvent::Up => "up".to_string(),
                TouchEvent::Tap(x, y) => format!("tap:{x},{y}"),
            };
            let routed = state.parts.as_ref().is_some_and(|router| {
                let mut r = router.lock().unwrap();
                match r.part_named("touch") {
                    Some(p) => {
                        p.on_input(&part_input);
                        true
                    }
                    None => false,
                }
            });
            if !routed {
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
            if runtime.en.held() {
                eprintln!("[bridge] guest reset requested while EN low; chip stays held");
            } else {
                eprintln!("[bridge] guest reset requested over control-tcp");
                m.reboot();
                state.tap.reset();
                state.dsi.reset();
                runtime.after_reboot(&mut m, &state);
            }
        }

        // EN held: the guest runs nothing; parts still poll so
        // the release they queued can land.
        if runtime.en.held() {
            let now_ns = runtime.part_now_ns(&m);
            runtime.poll(cfg, &state, now_ns, state.pin_levels(m.bus.gpio_input()));
            if runtime.apply_due(&mut m, &state, now_ns) == Some(true) {
                m.reboot();
                state.tap.reset();
                state.dsi.reset();
                runtime.after_reboot(&mut m, &state);
            }
            state
                .clock_ms
                .store(runtime.part_now_ns(&m) / 1_000_000, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(5));
            continue;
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
        // Poll board parts, apply their drives (GPIO/analog/EN/UART).
        if state.parts.is_some() {
            let now_ns = runtime.part_now_ns(&m);
            runtime.poll(cfg, &state, now_ns, state.pin_levels(m.bus.gpio_input()));
            if runtime.apply_due(&mut m, &state, now_ns) == Some(true) {
                // Released in the same chunk it was pulled low
                // (a queued pulse): reboot as from power-on.
                m.reboot();
                state.tap.reset();
                state.dsi.reset();
                runtime.after_reboot(&mut m, &state);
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
                runtime.after_reboot(&mut m, &state);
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
                        runtime.after_reboot(&mut m, &state);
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
