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
//!   panel-part render path; slice 3 routes I2S, DVP camera
//!   (S3) and Time, and patch 0010 un-gates P4 UART/SPI/I2S-TX
//!   (parts.rs channels module states which chips expose which
//!   esp32sim callback; CSI routes on P4 since patch 0016,
//!   DVP since patch 0019, analog and I2S on both chips since
//!   patch 0018).
//!   TWAI routes on both chips (patch 0015, the shared
//!   esp-periph classic-CAN model): claims resolve by routed
//!   pads, TwaiBus/TwaiTx go to the part, TwaiRx injects at
//!   its scheduled start-of-frame plus the wire time. USB host
//!   routes on both chips (patch 0017, the async transfer queue
//!   in esp-soc): the claiming part is the host, the chip the
//!   device; UsbLink/UsbResult go to the part, its UsbTransfers
//!   run on the DWC2 cable, one per endpoint, side by side.
//!   Only port 0 is modelled (S3 full-speed, P4 high-speed).

mod control;
mod cosim;
mod frame;
mod lock;
mod parts;
mod shim;
mod state;

use lock::LockPoison;
use shim::{Chip, ShimArgs};
use state::{BridgeState, DsiQueued, TouchEvent};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// DVP wiring from a claim, pads checked (audit medium 20):
/// a pad at/past GPIO64 refuses the wiring, never truncates
/// onto a real pad. Load-time validation already refuses
/// such claims; this is the second gate at the narrowing.
fn dvp_pins(d: &esp_parts_host::proto::DvpClaim) -> Option<[u8; 11]> {
    if d.data_pins.len() != 8 {
        return None;
    }
    let pad = |p: u32| (p < esp_parts_host::MAX_GPIO_PIN).then_some(p as u8);
    let mut pins = [0u8; 11];
    for (i, pin) in d.data_pins.iter().enumerate() {
        pins[i] = pad(*pin)?;
    }
    pins[8] = pad(d.pclk_pin)?;
    pins[9] = pad(d.de_pin.unwrap_or(0))?;
    pins[10] = pad(d.vsync_pin)?;
    Some(pins)
}

/// Guest-sized SPI receive cap (audit medium 20): rx_len is
/// guest-programmed DMA length; an undriven reply is that
/// many 0xFF bytes of host allocation. 4 MiB is far past a
/// panel frame push over SPI; past it the reply truncates.
const MAX_SPI_RX_BYTES: usize = 4 << 20;
fn undriven_spi(rx_len: usize) -> Vec<u8> {
    vec![0xFF; rx_len.min(MAX_SPI_RX_BYTES)]
}

/// Display-frame gate shared by LCD/DSI board callbacks:
/// guest geometry validated before tap, part feed, or the
/// cosim queue see it (audit medium 20).
fn valid_display_frame(w: u32, h: u32, raw_type: u32, pixels_len: usize) -> bool {
    let bpp = match raw_type {
        2 => 2,           // RGB565
        0 => 3,           // RGB888
        12 => 1,          // GRAY8
        _ => return true, // unknown format: existing paths drop it
    };
    crate::frame::valid_frame_geometry(w, h, bpp, pixels_len)
}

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
        if !valid_display_frame(w, h, 2, rgb565.len()) {
            return;
        }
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
            None => undriven_spi(rx_len),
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
    fn camera_frame(&mut self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
        // The DVP sensor part's assembled frames (parts.rs).
        self.channels.as_ref().and_then(|c| c.camera_frame())
    }
    fn csi_frame(&mut self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
        // The CSI sensor part's assembled frames (parts.rs).
        self.channels.as_ref().and_then(|c| c.csi_frame())
    }
    fn camera_dvp_pins(&self) -> Option<[u8; 11]> {
        // D0..D7, PCLK, HREF, VSYNC from the DVP claim, so the
        // receiver model knows the wiring the board declared.
        let router = self.router.as_ref()?;
        let r = router.lock_poison();
        let idx = r.dvp_part()?;
        r.parts[idx].claims.iter().find_map(|c| match &c.what {
            Some(esp_parts_host::proto::claim::What::Dvp(d)) => dvp_pins(d),
            _ => None,
        })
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
        self.touch.lock_poison().update(x, y, down);
    }
    fn sdio_devices(&mut self) -> Vec<Box<dyn esp_periph::sdmmc::SdDevice>> {
        // Patch 0021: the sdio claimant as a function on the slot
        // whose clock the firmware routes (named slot 0).
        self.channels
            .as_ref()
            .and_then(|c| c.sdio_device(0))
            .into_iter()
            .collect()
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
        self.dsi_frame_shared(w, h, raw_type, Arc::from(pixels));
    }
    fn dsi_frame_shared(&mut self, w: u32, h: u32, raw_type: u32, pixels: Arc<[u8]>) {
        if !valid_display_frame(w, h, raw_type, pixels.len()) {
            return;
        }
        // The scanout cache's own allocation, shared between cosim
        // queue and the control-tcp render tap with no copy;
        // conversion is lazy (frame.rs). Dropping it promptly
        // matters: while held, the bus clones on the next change.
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
        // Patch 0010: P4 GPSPI2 pin decode (CS signals 62..67).
        match &self.channels {
            Some(c) => c.spi_transfer_pins(host, pins, tx, rx_len),
            None => undriven_spi(rx_len),
        }
    }
    fn uses_uart_pins(&self) -> bool {
        self.channels.as_ref().is_some_and(|c| c.uses_uart_pins())
    }
    fn uart_tx(&mut self, cycle: u64, route: esp_soc::uart::UartRoute, byte: u8) {
        // Patch 0010: P4 UART board callback with pin decode.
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
        self.dsi_feed.reset();
    }
    fn csi_frame(&mut self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
        // The CSI sensor part's assembled frames (parts.rs).
        self.channels.as_ref().and_then(|c| c.csi_frame())
    }
    fn camera_frame(&mut self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
        // The DVP sensor part's assembled frames (parts.rs);
        // the P4 LCD_CAM receiver pulls them since patch 0019.
        self.channels.as_ref().and_then(|c| c.camera_frame())
    }
    fn camera_dvp_pins(&self) -> Option<[u8; 11]> {
        // D0..D7, PCLK, HREF, VSYNC from the DVP claim, as on S3.
        let router = self.router.as_ref()?;
        let r = router.lock_poison();
        let idx = r.dvp_part()?;
        r.parts[idx].claims.iter().find_map(|c| match &c.what {
            Some(esp_parts_host::proto::claim::What::Dvp(d)) => dvp_pins(d),
            _ => None,
        })
    }
    fn display_frames(&self) -> u64 {
        self.state.dsi.frames.load(Ordering::SeqCst)
    }
    fn sdio_devices(&mut self) -> Vec<Box<dyn esp_periph::sdmmc::SdDevice>> {
        // Patch 0021: the sdio claimant at the ESP-Hosted slot-1
        // pins (CLK 18, CMD 19, D0-D3 14-17).
        self.channels
            .as_ref()
            .and_then(|c| c.sdio_device(1))
            .into_iter()
            .collect()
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
        self.touch.lock_poison().update(x, y, down);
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
    let mut r = router.lock_poison();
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
    let mut r = router.lock_poison();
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
    if cfg.net.is_some() && matches!(cfg.chip, Chip::Esp32s3) {
        eprintln!(
            "[bridge] --net {} accepted for contract compatibility; S3 Wi-Fi networking is not bridged (P4 EMAC is, Phase 1c)",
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
        // (parts.rs gate_reason): the part loads, its routed
        // claims work, the gated kind is named here and its
        // messages are dropped-and-said, never silent.
        {
            let r = router.lock_poison();
            for part in &r.parts {
                for claim in &part.claims {
                    let kind = esp_parts_host::claim_kind(claim);
                    if kind == "usb-host" {
                        if let Some(esp_parts_host::proto::claim::What::UsbHost(u)) = &claim.what {
                            if u.port != 0 {
                                eprintln!(
                                    "[bridge] part {} usb-host claim gated on {}: only USB port 0 is modelled ({}), port {} has no controller model",
                                    part.board_name,
                                    cfg.chip.name(),
                                    match cfg.chip {
                                        Chip::Esp32s3 => "full-speed",
                                        Chip::Esp32p4 => "high-speed",
                                    },
                                    u.port
                                );
                            }
                        }
                    }
                    if let Some(why) = parts::channels::gate_reason(cfg.chip.name(), kind) {
                        eprintln!(
                            "[bridge] part {} {kind} claim gated on {}: {why}",
                            part.board_name,
                            cfg.chip.name()
                        );
                    }
                }
            }
        }
    }
    state.parts = router;
    let state = Arc::new(state);
    {
        let state = state.clone();
        let addr = cfg.control_addr.clone();
        // Token: flag wins, else ESP_CONTROL_TOKEN (the GUI
        // passes it via env, not argv). Empty env = unset.
        let token = cfg.control_token.clone().or_else(|| {
            std::env::var("ESP_CONTROL_TOKEN")
                .ok()
                .filter(|t| !t.is_empty())
        });
        std::thread::spawn(move || {
            if let Err(e) = control::serve(&addr, state, token) {
                eprintln!("[bridge] control-tcp failed: {e}");
                std::process::exit(1);
            }
        });
    }
    {
        let state = state.clone();
        let addr = cfg.cosim_addr.clone();
        // Token: flag wins, else ESP_COSIM_TOKEN. Empty env =
        // unset. Separate from the control token (cosim.rs).
        let token = cfg.cosim_token.clone().or_else(|| {
            std::env::var("ESP_COSIM_TOKEN")
                .ok()
                .filter(|t| !t.is_empty())
        });
        std::thread::spawn(move || {
            if let Err(e) = cosim::serve(&addr, state, token) {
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

/// Phase 1c: `--net user` (or `nat`) attaches esp32sim's virtual
/// network (DHCP/ARP/ICMP/DNS on 10.0.2.0/24, station 10.0.2.15,
/// gateway 10.0.2.2) plus user-mode NAT to the host network behind
/// the P4 EMAC model; `--net none` (or no flag) leaves the MAC
/// answering MDIO with TX dropped. The stub PHY always reports
/// link up 100 Mb/s full-duplex — no RMII signalling is modelled.
fn attach_emac_net(bus: &mut esp32p4::bus::SocBus, cfg: &ShimArgs) {
    let Some(mode) = cfg.net.as_deref() else {
        return;
    };
    let mode = mode.split(',').next().unwrap_or("");
    match mode {
        "user" | "nat" => {
            let mut net = esp_soc::net::VirtualNet::new(true);
            net.nat = Some(esp_soc::nat::Nat::new(false));
            eprintln!(
                "[bridge] --net {mode}: EMAC virtual network attached (station 10.0.2.15, gateway 10.0.2.2, DHCP/ARP/ICMP/DNS + NAT to host)"
            );
            bus.attach_ethernet(net);
        }
        "none" => eprintln!("[bridge] --net none: EMAC present, no network attached"),
        other => eprintln!(
            "[bridge] --net {other}: unknown mode, EMAC left without a network (user|nat|none)"
        ),
    }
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
        attach_emac_net(&mut m.bus, cfg);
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
        attach_emac_net(&mut m.bus, cfg);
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
/// the part clock stay live between chunks. Real-time pacing is the bridge
/// speed limit in run_machine, not esp32sim rt pacing: rt mode
/// Slice 2 part runtime state for the run loop: scheduled
/// GPIO/analog/EN drives in part time (guest ns since the last
/// chip reset, plus wall time while EN holds the guest — the
/// board's clock goes on while the chip is held, PART_ABI.md).
/// Part-fed queue caps (audit high 7). A part polls at most
/// 256 messages per drain, but nothing stopped it refilling
/// every host queue faster than the guest drains them, or
/// stamping messages at sim_time_ns = u64::MAX so they sit
/// queued forever. Caps are generous against legit parts
/// (a 512-width pulse is 513 edges; a poll drain is 256
/// messages); past a cap the message drops whole and is
/// named once per queue. Due times clamp to
/// MAX_DUE_AHEAD_NS past now instead of dropping, so a part
/// scheduling far ahead still lands, just sooner.
const MAX_DUE_AHEAD_NS: u64 = 60_000_000_000; // 60 s of guest time
const MAX_EDGES: usize = 65_536;
const MAX_ANALOG: usize = 4_096;
const MAX_EN_QUEUE: usize = 4_096;
const MAX_I2S_PIECES: usize = 1_024;
const MAX_I2S_BYTES: usize = 4 << 20;
const MAX_TWAI_RX: usize = 4_096;
const MAX_PENDING_TRANSFERS: usize = 256;
/// Per-transfer payload cap for queued USB/SPI/SDIO-host
/// transfers (proto cuts SPI at 32,767 B and USB IN at
/// 128 KiB; 1 MiB leaves bulk-OUT headroom).
const MAX_TRANSFER_BYTES: usize = 1 << 20;
/// Stored TimeGrant credit cap, same horizon as due times.
const MAX_TIME_GRANT_NS: u64 = MAX_DUE_AHEAD_NS;

/// A poll message's due time: never in the past (the old
/// behaviour), never more than MAX_DUE_AHEAD_NS ahead.
fn clamp_due(now_ns: u64, sim_time_ns: u64) -> u64 {
    sim_time_ns.clamp(now_ns, now_ns.saturating_add(MAX_DUE_AHEAD_NS))
}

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
    /// I2sIn pieces waiting for the machine (poll has no bus).
    i2s_in: Vec<(usize, Vec<u8>)>,
    /// Last I2sFormat sent per (part, receive), so a format is
    /// sent on change only (proto I2sFormat).
    i2s_format_sent: std::collections::HashMap<(usize, bool), esp_parts_host::proto::I2sFormat>,
    /// Which I2S port/format a part's I2sIn belongs to, from
    /// the receive format it was last sent.
    i2s_rx_route: std::collections::HashMap<usize, (usize, u32, u32)>,
    /// DVP capturing state last told to the sensor part, and
    /// the session counter (increments per capture start).
    dvp_capturing: Option<bool>,
    dvp_session: u32,
    /// CSI (capturing, lanes) last told to the sensor part, and
    /// its session counter (increments per capture start).
    csi_state: Option<(bool, u32)>,
    csi_session: u32,
    /// TimeClaim grants left per part, ns of guest time. The
    /// chip runs as far as the holder that granted least.
    time_grants: std::collections::HashMap<usize, u64>,
    /// Holders already told TimeWaiting for this stop.
    time_waiting_sent: std::collections::HashSet<usize>,
    /// TwaiRx frames waiting for their start-of-frame:
    /// (due ns, part index, message).
    twai_rx: Vec<(u64, usize, esp_parts_host::proto::TwaiRx, bool)>,
    /// Last TwaiBus sent per (part, claim rx_pin), sent on change.
    twai_bus_sent: std::collections::HashMap<(usize, u32), esp_parts_host::proto::TwaiBus>,
    /// A TWAI claim is unresolved or its controller off the
    /// bus: run small chunks so claim resolution and the bus
    /// acknowledgement land between chunks before the guest
    /// transmits (a 2M-insn chunk can carry a whole transmit
    /// timeout of ACK-error retries past the service point).
    twai_fast_chunks: bool,
    /// The USB-host queue and the part that holds the claim
    /// (patch 0017), once the cable is attached.
    usb: Option<(usize, esp_soc::usb_host::queue::UsbQueue)>,
    /// UsbTransfers waiting for their stamped start:
    /// (due part ns, part index, transfer).
    usb_pending: Vec<(u64, usize, esp_parts_host::proto::UsbTransfer)>,
    /// SpiMasterTransfers waiting for their stamped start:
    /// (due part ns, part index, transfer).
    spi_pending: Vec<(u64, usize, esp_parts_host::proto::SpiMasterTransfer)>,
    /// Slave completions waiting for CS rise wire time:
    /// (due part ns, controller port).
    spi_finish: Vec<(u64, usize)>,
    /// When each master's last transfer ends (serialised, proto).
    spi_busy_until: std::collections::HashMap<usize, u64>,
    /// An SPI-master claim/transfer is in flight: small chunks
    /// so resolution and completion land promptly.
    spi_fast_chunks: bool,
    /// SdioHostTransfers waiting for their stamped start:
    /// (due part ns, part index, transfer).
    sdio_pending: Vec<(u64, usize, esp_parts_host::proto::SdioHostTransfer)>,
    /// DAT1 level last sent to the sdio-host claimant; None
    /// until the claim's first service (the level as the claim
    /// is accepted, proto SdioInterrupt) and after a chip reset.
    sdio_irq_sent: Option<bool>,
    /// An SDIO-host claim is on the board: small chunks so a
    /// DAT1 assertion and a queued command land promptly
    /// between firmware runs.
    sdio_fast_chunks: bool,
}

impl PartRuntime {
    fn log_once(&mut self, key: &'static str, msg: String) {
        if self.logged.insert(key) {
            eprintln!("[bridge] {msg}");
        }
    }

    /// Queue admission under a cap (audit high 7): false =
    /// drop the message whole, named once per queue.
    fn admit(&mut self, len: usize, cap: usize, key: &'static str, what: &str, name: &str) -> bool {
        if len < cap {
            return true;
        }
        self.log_once(
            key,
            format!(
                "{what} queue full ({cap}) — message from part {name} dropped                  (further drops not logged)"
            ),
        );
        false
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
            let mut r = router.lock_poison();
            if levels != self.last_pin_levels {
                self.last_pin_levels = levels;
                r.on_pins_all(levels, now_ns);
            }
            r.poll_all(now_ns)
        };
        // Worklist: forwarding a net drive polls the recipients,
        // whose answers are captured pending and processed in
        // this same pass, bounded so parts answering each other
        // cannot loop the run loop forever.
        let mut msgs: std::collections::VecDeque<_> = msgs.into();
        let mut processed = 0usize;
        let cpu_hz: u64 = match cfg.chip {
            Chip::Esp32s3 => 240_000_000,
            Chip::Esp32p4 => 360_000_000,
        };
        while let Some((name, msg)) = msgs.pop_front() {
            processed += 1;
            if processed > 16_384 {
                self.log_once(
                    "poll-cascade-cap",
                    "part message cascade over 16384 in one pass; rest dropped".into(),
                );
                break;
            }
            use esp_parts_host::proto::emulator_message::Payload;
            let idx = {
                let r = router.lock_poison();
                r.parts.iter().position(|p| p.board_name == name)
            };
            let Some(idx) = idx else { continue };
            let due = clamp_due(now_ns, msg.sim_time_ns);
            // The whole message, for net forwarding inside arms
            // that move the payload out.
            let net_msg = match &msg.payload {
                Some(Payload::GpioDrive(_))
                | Some(Payload::PulseDrive(_))
                | Some(Payload::AnalogDrive(_))
                | Some(Payload::AnalogWave(_))
                | Some(Payload::PwmDrive(_)) => Some(msg.clone()),
                _ => None,
            };
            match msg.payload {
                Some(Payload::GpioDrive(d)) => {
                    if d.pin >= esp_parts_host::MAX_GPIO_PIN {
                        // A net only parts are on: no claim, the
                        // chip never sees it (proto GpioDrive).
                        if !router
                            .lock_poison()
                            .forward_net(idx, net_msg.as_ref().unwrap())
                        {
                            self.log_once(
                                "gpio-net-unwired",
                                format!("GpioDrive on net {} from part {name} with no net wire joining it dropped", d.pin),
                            );
                        }
                    } else if !router.lock_poison().gpio_claimed(idx, d.pin) {
                        // Claim-checked like analog/EN/time
                        // (audit medium 20): only drive_pins pads.
                        self.log_once(
                            "gpio-unclaimed",
                            format!("GpioDrive on GPIO{} from part {name} without that pad in GpioClaim.drive_pins dropped", d.pin),
                        );
                    } else {
                        // Shared pad: the chip reads the AND of
                        // every holder; net members hear the AND
                        // of the others (forward_net notes it).
                        let and = {
                            let mut r = router.lock_poison();
                            r.forward_net(idx, &msg);
                            r.note_gpio_drive(idx, d.pin, d.level);
                            r.gpio_and(d.pin).unwrap_or(d.level)
                        };
                        if self.admit(
                            self.edges.len(),
                            MAX_EDGES,
                            "edges-full",
                            "GPIO edge",
                            &name,
                        ) {
                            self.edges.push((due, d.pin as u8, and));
                        }
                    }
                }
                Some(Payload::PulseDrive(p)) => {
                    // Whole pulse or nothing; edge times clamp
                    // like due times, so a width run cannot
                    // schedule past the horizon or overflow.
                    let edges = 1 + p.widths_ns.len().min(512);
                    if p.pin >= esp_parts_host::MAX_GPIO_PIN {
                        if !router
                            .lock_poison()
                            .forward_net(idx, net_msg.as_ref().unwrap())
                        {
                            self.log_once(
                                "pulse-net-unwired",
                                format!("PulseDrive on net {} from part {name} with no net wire joining it dropped", p.pin),
                            );
                        }
                    } else if !router.lock_poison().gpio_claimed(idx, p.pin) {
                        self.log_once(
                            "gpio-unclaimed",
                            format!("PulseDrive on GPIO{} from part {name} without that pad in GpioClaim.drive_pins dropped", p.pin),
                        );
                    } else if self.edges.len() + edges <= MAX_EDGES {
                        router
                            .lock_poison()
                            .forward_net(idx, net_msg.as_ref().unwrap());
                        let mut at = due;
                        let mut level = p.first_level;
                        self.edges.push((at, p.pin as u8, level));
                        for width in p.widths_ns.iter().take(512) {
                            at = clamp_due(now_ns, at.saturating_add(*width as u64));
                            level = !level;
                            self.edges.push((at, p.pin as u8, level));
                        }
                    } else {
                        self.admit(MAX_EDGES, MAX_EDGES, "edges-full", "GPIO edge", &name);
                    }
                }
                Some(Payload::UartRx(_)) => {
                    if let Some(ch) = &state.channels {
                        ch.queue_poll_message(idx, msg);
                    }
                }
                Some(Payload::AnalogDrive(a)) => {
                    if router.lock_poison().analog_claimed(idx, a.pin)
                        && a.pin >= esp_parts_host::MAX_GPIO_PIN
                    {
                        router
                            .lock_poison()
                            .forward_net(idx, net_msg.as_ref().unwrap());
                    } else if router.lock_poison().analog_claimed(idx, a.pin) {
                        router
                            .lock_poison()
                            .forward_net(idx, net_msg.as_ref().unwrap());
                        if self.admit(
                            self.analog.len(),
                            MAX_ANALOG,
                            "analog-full",
                            "analog drive",
                            &name,
                        ) {
                            let volts = parts::channels::analog_volts(a.millivolts);
                            // analog_claimed matched a validated
                            // claim pad (<64), so this cannot
                            // truncate; checked anyway.
                            let pin = u8::try_from(a.pin).unwrap_or(0);
                            self.last_analog.insert(pin, volts);
                            self.analog
                                .push((due, pin, esp_periph::AnalogSource::Const(volts)));
                        }
                    } else {
                        self.log_once(
                            "analog-unclaimed",
                            format!("AnalogDrive on GPIO{} from part {name} without an AnalogClaim dropped", a.pin),
                        );
                    }
                }
                Some(Payload::AnalogWave(w)) => {
                    let claimed = router.lock_poison().analog_claimed(idx, w.pin);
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
                    } else if w.pin >= esp_parts_host::MAX_GPIO_PIN {
                        router
                            .lock_poison()
                            .forward_net(idx, net_msg.as_ref().unwrap());
                    } else if !w.millivolts.is_empty()
                        && self.admit(
                            self.analog.len(),
                            MAX_ANALOG,
                            "analog-full",
                            "analog drive",
                            &name,
                        )
                    {
                        router
                            .lock_poison()
                            .forward_net(idx, net_msg.as_ref().unwrap());
                        let samples: Vec<f32> = w
                            .millivolts
                            .iter()
                            .map(|mv| parts::channels::analog_volts(*mv))
                            .collect();
                        let pin = u8::try_from(w.pin).unwrap_or(0);
                        if let Some(last) = samples.last() {
                            self.last_analog.insert(pin, *last);
                        }
                        self.analog.push((
                            due,
                            pin,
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
                    if router.lock_poison().en_claimed(idx) {
                        if self.admit(
                            self.en_queue.len(),
                            MAX_EN_QUEUE,
                            "en-full",
                            "EN drive",
                            &name,
                        ) {
                            self.en_queue.push((due, idx, e.level));
                        }
                    } else {
                        self.log_once(
                            "en-unclaimed",
                            format!("EnDrive from part {name} without an EnClaim ignored"),
                        );
                    }
                }
                Some(Payload::I2sIn(i)) => {
                    if !router.lock_poison().i2s_in_claimed(idx) {
                        self.log_once(
                            "i2s-in-unclaimed",
                            format!(
                                "I2sIn from part {name} without an I2sClaim data-in pad dropped"
                            ),
                        );
                        continue;
                    }
                    let queued: usize = self.i2s_in.iter().map(|(_, pcm)| pcm.len()).sum();
                    if self.admit(
                        self.i2s_in.len(),
                        MAX_I2S_PIECES,
                        "i2s-full",
                        "I2sIn",
                        &name,
                    ) && queued.saturating_add(i.pcm.len()) <= MAX_I2S_BYTES
                    {
                        self.i2s_in.push((idx, i.pcm));
                    } else if queued.saturating_add(i.pcm.len()) > MAX_I2S_BYTES {
                        self.log_once(
                            "i2s-full",
                            format!(
                                "I2sIn backlog over {MAX_I2S_BYTES} bytes — piece from                                  part {name} dropped (further drops not logged)"
                            ),
                        );
                    }
                }
                Some(Payload::CamFrame(f)) => {
                    if let Some(ch) = &state.channels {
                        ch.queue_cam_frame(idx, &f);
                    }
                }
                Some(Payload::TimeGrant(g)) => {
                    let holds = router.lock_poison().parts_with("time").contains(&idx);
                    if holds {
                        // Saturating and capped: an advance_ns
                        // of u64::MAX used to overflow here.
                        let grant = self.time_grants.entry(idx).or_insert(0);
                        *grant = grant.saturating_add(g.advance_ns).min(MAX_TIME_GRANT_NS);
                        self.time_waiting_sent.remove(&idx);
                    } else {
                        self.log_once(
                            "time-grant-unclaimed",
                            format!("TimeGrant from part {name} without a TimeClaim dropped"),
                        );
                    }
                }
                Some(Payload::TwaiRx(rx)) => {
                    // Claim-checked at admission like the other
                    // one-way channels (audit medium 20);
                    // service_twai still resolves the controller
                    // and drops unresolved claims there.
                    if router.lock_poison().twai_claim(idx, rx.rx_pin).is_none() {
                        self.log_once(
                            "twai-rx-unclaimed",
                            format!("TwaiRx from part {name} without a matching TwaiClaim dropped"),
                        );
                    } else if self.admit(
                        self.twai_rx.len(),
                        MAX_TWAI_RX,
                        "twai-full",
                        "TwaiRx",
                        &name,
                    ) {
                        self.twai_rx.push((due, idx, rx, false));
                    }
                }
                // SPI-master/USB/SDIO-host transfers are queued
                // even unclaimed on purpose: the proto answers
                // every admitted transfer (Refused), unlike the
                // one-way drives above which drop unclaimed.
                Some(Payload::SpiMasterTransfer(t)) => {
                    // Scheduled at its stamped start (proto
                    // SpiMasterTransfer); service_spi_master
                    // clocks it into the resolved slave and
                    // answers every one admitted.
                    if t.tx.len() > MAX_TRANSFER_BYTES {
                        self.log_once(
                            "spi-oversize",
                            format!(
                                "SpiMasterTransfer from part {name} is {} bytes, over                                  the {MAX_TRANSFER_BYTES}-byte cap: dropped",
                                t.tx.len()
                            ),
                        );
                    } else if self.admit(
                        self.spi_pending.len(),
                        MAX_PENDING_TRANSFERS,
                        "spi-full",
                        "SpiMasterTransfer",
                        &name,
                    ) {
                        self.spi_pending.push((due, idx, t));
                    }
                }
                Some(Payload::UsbTransfer(t)) => {
                    // Scheduled at its stamped start (proto
                    // UsbTransfer); service_usb submits it to
                    // the async queue and answers every one
                    // admitted.
                    if t.data.len() > MAX_TRANSFER_BYTES {
                        self.log_once(
                            "usb-oversize",
                            format!(
                                "UsbTransfer from part {name} is {} bytes, over                                  the {MAX_TRANSFER_BYTES}-byte cap: dropped",
                                t.data.len()
                            ),
                        );
                    } else if self.admit(
                        self.usb_pending.len(),
                        MAX_PENDING_TRANSFERS,
                        "usb-full",
                        "UsbTransfer",
                        &name,
                    ) {
                        self.usb_pending.push((due, idx, t));
                    }
                }
                Some(Payload::SdioHostTransfer(t)) => {
                    // Scheduled at its stamped start (proto
                    // SdioHostTransfer); service_sdio_host runs
                    // it against the chip's SDIO slave and
                    // answers every one admitted.
                    let bytes = t.transfer.as_ref().map_or(0, |x| x.data.len());
                    if bytes > MAX_TRANSFER_BYTES {
                        self.log_once(
                            "sdio-oversize",
                            format!(
                                "SdioHostTransfer from part {name} is {bytes} bytes,                                  over the {MAX_TRANSFER_BYTES}-byte cap: dropped"
                            ),
                        );
                    } else if self.admit(
                        self.sdio_pending.len(),
                        MAX_PENDING_TRANSFERS,
                        "sdio-full",
                        "SdioHostTransfer",
                        &name,
                    ) {
                        self.sdio_pending.push((due, idx, t));
                    }
                }
                Some(Payload::SdioInterrupt(i)) => {
                    // DAT1 from the sdio claimant (patch 0021).
                    let routed = state
                        .channels
                        .as_ref()
                        .is_some_and(|c| c.set_sdio_irq(idx, i.asserted));
                    if !routed {
                        self.log_once(
                            "sdio-int-unclaimed",
                            format!("SdioInterrupt from part {name} without an SdioClaim dropped"),
                        );
                    }
                }
                Some(Payload::PwmDrive(_)) => {
                    // Net-only, never the chip (proto PwmDrive);
                    // forward_net names a drive on no net once.
                    router
                        .lock_poison()
                        .forward_net(idx, net_msg.as_ref().unwrap());
                }
                Some(Payload::I2cSwitchState(st)) => {
                    router.lock_poison().apply_switch_state(idx, st.open);
                }
                Some(other) => self.log_once(
                    "poll-unhandled",
                    format!("unhandled poll message from part {name} dropped: {other:?}"),
                ),
                None => {}
            }
            // Answers captured while forwarding/delivering.
            let pending = router.lock_poison().take_pending();
            for (pidx, pmsg) in pending {
                if let Some(part) = router.lock_poison().parts.get(pidx) {
                    msgs.push_back((part.board_name.clone(), pmsg));
                }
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
            // `pads` wires: joined pads read as one at chunk
            // granularity (UART bytes cross in parts.rs; edge
            // timing across the wire is not modelled). A part
            // holding any pad low, or firmware driving any low,
            // reads low on all; firmware driving one high reads
            // high on the undriven ones.
            if let Some(router) = &state.parts {
                let groups = router.lock_poison().pad_groups();
                if !groups.is_empty() {
                    use std::sync::atomic::Ordering;
                    let enable = state.pin_enable.load(Ordering::SeqCst);
                    let output = state.pin_output.load(Ordering::SeqCst);
                    for group in groups {
                        let part_low = group
                            .iter()
                            .any(|pin| self.last_gpio.get(&(*pin as u8)) == Some(&false));
                        let fw_low = group
                            .iter()
                            .any(|pin| enable & (1u64 << pin) != 0 && output & (1u64 << pin) == 0);
                        let fw_high = group
                            .iter()
                            .any(|pin| enable & (1u64 << pin) != 0 && output & (1u64 << pin) != 0);
                        if part_low || fw_low {
                            for pin in &group {
                                m.bus.gpio_set_input(*pin as u8, false);
                            }
                        } else if fw_high {
                            for pin in &group {
                                if enable & (1u64 << pin) == 0 {
                                    m.bus.gpio_set_input(*pin as u8, true);
                                }
                            }
                        }
                    }
                }
            }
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
                    router.lock_poison().broadcast_en(line, at);
                }
                transition = Some(line);
            }
            i += 1;
        }
        self.en_queue.drain(..i);
        transition
    }

    /// Slice 3 channel service between run chunks: I2S formats
    /// and transmit bytes to the claiming parts, queued I2sIn
    /// into the receiver, DVP capturing state to the sensor.
    /// Routing is by claimed pad against the decoded port pads
    /// (`SocBus::i2s_ports`); a running port whose pads nobody
    /// claimed reaches no part, as on a board.
    fn service_channels<S: esp_soc::Soc>(
        &mut self,
        m: &mut esp_soc::Machine<S>,
        state: &BridgeState,
        now_ns: u64,
    ) {
        use esp_parts_host::proto::*;
        use esp_soc::SocBus;
        let Some(router) = &state.parts else { return };
        self.service_usb(m, state, now_ns);
        self.service_twai(m, state, now_ns);
        self.service_spi_master(m, state, now_ns);
        self.service_sdio_host(m, state, now_ns);
        // I2S: format on change, then the raw frames clocked out.
        for port in m.bus.i2s_ports() {
            let tx_part = (0..64u32).find_map(|pin| {
                (port.dout_pins & (1u64 << pin) != 0)
                    .then(|| router.lock_poison().i2s_out_part(pin))
                    .flatten()
            });
            if let Some(idx) = tx_part {
                if port.tx_running {
                    if let Some(rate) = port.tx_rate {
                        let format = I2sFormat {
                            receive: false,
                            sample_rate_hz: rate,
                            channels: port.tx_channels,
                            bits: port.tx_bits,
                        };
                        if self.i2s_format_sent.get(&(idx, false)) != Some(&format) {
                            self.i2s_format_sent.insert((idx, false), format);
                            self.log_once(
                                "i2s-tx-format",
                                format!(
                                    "I2S{} TX format to part {}: {rate} Hz {}ch {}bit",
                                    port.port,
                                    router.lock_poison().parts[idx].board_name,
                                    port.tx_channels,
                                    port.tx_bits
                                ),
                            );
                            router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                                sim_time_ns: now_ns,
                                payload: Some(emulator_message::Payload::I2sFormat(format)),
                            });
                        }
                    }
                }
            }
            let bytes = m.bus.i2s_tx_take(port.port);
            if !bytes.is_empty() {
                if let Some(idx) = tx_part {
                    self.log_once(
                        "i2s-tx-bytes",
                        format!(
                            "I2S{} TX PCM to part {} ({} bytes in first delivery)",
                            port.port,
                            router.lock_poison().parts[idx].board_name,
                            bytes.len()
                        ),
                    );
                    // At most 4096 bytes a message, cut after a
                    // whole frame (proto I2sOut).
                    let frame = ((port.tx_channels * port.tx_bits) / 8).max(1) as usize;
                    let piece = (4096 / frame).max(1) * frame;
                    for chunk in bytes.chunks(piece) {
                        router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                            sim_time_ns: now_ns,
                            payload: Some(emulator_message::Payload::I2sOut(I2sOut {
                                pcm: chunk.to_vec(),
                            })),
                        });
                    }
                }
            }
            // Receive format: only once the receiver runs at a
            // decoded rate (proto: a guessed rate is not sent).
            if port.rx_running {
                if let (Some(din), Some(rate)) = (port.din_pin, port.rx_rate) {
                    // Bind first: a lock guard in the `if let`
                    // scrutinee would live through the block and
                    // deadlock the board_name lookup below.
                    let rx_part = router.lock_poison().i2s_in_part(din as u32);
                    if let Some(idx) = rx_part {
                        let format = I2sFormat {
                            receive: true,
                            sample_rate_hz: rate,
                            channels: port.rx_channels,
                            bits: port.rx_bits,
                        };
                        if self.i2s_format_sent.get(&(idx, true)) != Some(&format) {
                            self.i2s_format_sent.insert((idx, true), format);
                            self.i2s_rx_route
                                .insert(idx, (port.port, port.rx_channels, port.rx_bits));
                            self.log_once(
                                "i2s-rx-format",
                                format!(
                                    "I2S{} RX format to part {}: {rate} Hz {}ch {}bit",
                                    port.port,
                                    router.lock_poison().parts[idx].board_name,
                                    port.rx_channels,
                                    port.rx_bits
                                ),
                            );
                            router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                                sim_time_ns: now_ns,
                                payload: Some(emulator_message::Payload::I2sFormat(format)),
                            });
                        }
                    }
                }
            }
        }
        // Queued I2sIn into the receiver it was formatted for:
        // containers to [i16; 2] frames, sample in the top bits.
        for (idx, pcm) in std::mem::take(&mut self.i2s_in) {
            let Some(&(port, channels, bits)) = self.i2s_rx_route.get(&idx) else {
                self.log_once(
                    "i2s-in-no-format",
                    "I2sIn before any receive format was sent dropped".into(),
                );
                continue;
            };
            let container = (bits / 8).max(1) as usize;
            let frame_bytes = container * channels.max(1) as usize;
            let sample = |at: usize| -> i16 {
                let mut v = 0i32;
                for i in 0..container.min(4) {
                    v |= (pcm.get(at + i).copied().unwrap_or(0) as i32) << (8 * i);
                }
                // Sign-extend from the container, take the top 16.
                let shift = 32 - (container.min(4) as u32 * 8);
                ((v << shift) >> 16) as i16
            };
            let frames: Vec<[i16; 2]> = (0..pcm.len() / frame_bytes)
                .map(|f| {
                    let base = f * frame_bytes;
                    let left = sample(base);
                    let right = if channels >= 2 {
                        sample(base + container)
                    } else {
                        left
                    };
                    [left, right]
                })
                .collect();
            match m.bus.i2s_input(port) {
                Some(input) => {
                    input.push(&frames);
                }
                None => self.log_once(
                    "i2s-in-gated",
                    "I2sIn dropped: this chip's I2S receiver has no host input".into(),
                ),
            }
        }
        // DVP capturing state to the sensor part, on change.
        if let Some(capturing) = m.bus.camera_capturing() {
            if self.dvp_capturing != Some(capturing) {
                self.dvp_capturing = Some(capturing);
                if capturing {
                    self.dvp_session += 1;
                }
                let dvp_idx = router.lock_poison().dvp_part();
                if let Some(idx) = dvp_idx {
                    self.log_once(
                        "dvp-format",
                        format!(
                            "DVP capturing={capturing} session {} to part {}",
                            self.dvp_session,
                            router.lock_poison().parts[idx].board_name
                        ),
                    );
                    router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                        sim_time_ns: now_ns,
                        payload: Some(emulator_message::Payload::DvpFormat(DvpFormat {
                            capturing,
                            data_width: 8,
                            // The receiver's XCLK rate is not decoded
                            // by esp32sim; 0 says the chip gives none
                            // the part can rely on (proto DvpFormat).
                            xclk_hz: 0,
                            pclk_invert: false,
                            vsync_invert: false,
                            de_invert: false,
                            session: self.dvp_session,
                        })),
                    });
                }
            }
        }
        // CSI capturing state to the sensor part, on change
        // (patch 0016 host model; lanes from n_lanes).
        if let Some((capturing, lanes)) = m.bus.csi_capturing() {
            if self.csi_state != Some((capturing, lanes)) {
                let was_capturing = self.csi_state.is_some_and(|(c, _)| c);
                self.csi_state = Some((capturing, lanes));
                if capturing && !was_capturing {
                    self.csi_session += 1;
                }
                let csi_idx = router.lock_poison().csi_part();
                if let Some(idx) = csi_idx {
                    self.log_once(
                        "csi-format",
                        format!(
                            "CSI capturing={capturing} lanes={lanes} session {} to part {}",
                            self.csi_session,
                            router.lock_poison().parts[idx].board_name
                        ),
                    );
                    router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                        sim_time_ns: now_ns,
                        payload: Some(emulator_message::Payload::CsiFormat(CsiFormat {
                            capturing,
                            lanes,
                            session: self.csi_session,
                        })),
                    });
                }
            }
        }
    }

    /// USB-host service between run chunks (patch 0017): attach
    /// the cable on first use, submit due UsbTransfers to the
    /// async queue, and deliver its UsbLink/UsbResult events to
    /// the claiming part. A transfer from a part without the
    /// claim, or on an unmodelled port, is answered Refused —
    /// every transfer is answered, never dropped silently.
    fn service_usb<S: esp_soc::Soc>(
        &mut self,
        m: &mut esp_soc::Machine<S>,
        state: &BridgeState,
        now_ns: u64,
    ) {
        use esp_parts_host::proto::*;
        use esp_soc::usb_host::queue::{QueueEvent, QueueStatus, QueuedTransfer, UsbQueue};
        use esp_soc::SocBus;
        let Some(router) = &state.parts else { return };
        let claim = router.lock_poison().usb_host_claim();
        let Some((idx, port)) = claim else {
            // No claim: refuse whatever arrived.
            for (_, from, t) in std::mem::take(&mut self.usb_pending) {
                router.lock_poison().parts[from].on_message(&EmulatorMessage {
                    sim_time_ns: now_ns,
                    payload: Some(emulator_message::Payload::UsbResult(UsbResult {
                        id: t.id,
                        status: UsbStatus::Refused as i32,
                        data: Vec::new(),
                        sent: 0,
                    })),
                });
            }
            return;
        };
        if self.usb.is_none() {
            if port != 0 {
                self.log_once(
                    "usb-port-gated",
                    format!(
                        "usb-host port {port} gated: only port 0 is modelled; transfers refused"
                    ),
                );
                for (_, from, t) in std::mem::take(&mut self.usb_pending) {
                    router.lock_poison().parts[from].on_message(&EmulatorMessage {
                        sim_time_ns: now_ns,
                        payload: Some(emulator_message::Payload::UsbResult(UsbResult {
                            id: t.id,
                            status: UsbStatus::Refused as i32,
                            data: Vec::new(),
                            sent: 0,
                        })),
                    });
                }
                return;
            }
            match m.bus.attach_usb_host(Default::default()) {
                Ok(()) => {
                    eprintln!(
                        "[bridge] usb-host claim by part {}: cable attached on port 0, part enumerates the device",
                        router.lock_poison().parts[idx].board_name
                    );
                    self.usb = Some((idx, UsbQueue::new()));
                }
                Err(e) => {
                    self.log_once("usb-attach-failed", format!("usb-host attach failed: {e}"));
                    return;
                }
            }
        }
        let guest_now_ns = (m.seconds() * 1e9) as u64;
        let mut events: Vec<QueueEvent> = Vec::new();
        // Due transfers from the claimant; others refused.
        let mut i = 0;
        while i < self.usb_pending.len() {
            if self.usb_pending[i].0 > now_ns {
                i += 1;
                continue;
            }
            let (_, from, t) = self.usb_pending.remove(i);
            if from != idx {
                events.push(QueueEvent::Result {
                    id: t.id,
                    status: QueueStatus::Refused,
                    data: Vec::new(),
                    sent: 0,
                });
                continue;
            }
            let (_, queue) = self.usb.as_mut().unwrap();
            if let Some(ev) = queue.submit(
                QueuedTransfer {
                    id: t.id,
                    endpoint: t.endpoint,
                    setup: t.setup,
                    data: t.data,
                    length: t.length,
                    timeout_us: t.timeout_us,
                },
                guest_now_ns,
            ) {
                events.push(ev);
            }
        }
        if let Some(link) = m.bus.usb_link() {
            let (_, queue) = self.usb.as_mut().unwrap();
            events.extend(queue.service(link));
        }
        for ev in events {
            let payload = match ev {
                QueueEvent::Link { attached, speed } => {
                    eprintln!(
                        "[bridge] usb-host link {} ({speed:?}) to part {}",
                        if attached { "attached" } else { "detached" },
                        router.lock_poison().parts[idx].board_name
                    );
                    emulator_message::Payload::UsbLink(UsbLink {
                        attached,
                        speed: match speed {
                            Some(esp_periph::usb_otg::Speed::High) => UsbSpeed::High as i32,
                            Some(esp_periph::usb_otg::Speed::Full) => UsbSpeed::Full as i32,
                            None => UsbSpeed::Unspecified as i32,
                        },
                    })
                }
                QueueEvent::Result {
                    id,
                    status,
                    data,
                    sent,
                } => {
                    eprintln!(
                        "[bridge] usb-host transfer {id} {status:?}: {} bytes in, {sent} sent",
                        data.len()
                    );
                    emulator_message::Payload::UsbResult(UsbResult {
                        id,
                        status: match status {
                            QueueStatus::Ok => UsbStatus::Ok as i32,
                            QueueStatus::Stall => UsbStatus::Stall as i32,
                            QueueStatus::Timeout => UsbStatus::Timeout as i32,
                            QueueStatus::NoDevice => UsbStatus::NoDevice as i32,
                            QueueStatus::Overflow => UsbStatus::Overflow as i32,
                            QueueStatus::Refused => UsbStatus::Refused as i32,
                        },
                        data,
                        sent,
                    })
                }
            };
            router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                sim_time_ns: now_ns,
                payload: Some(payload),
            });
        }
    }

    /// SPI-master service between run chunks (patch 0020): the
    /// part is the master, the chip its slave. A claim resolves
    /// to the controller in full-duplex slave mode whose CS input
    /// the firmware routed from the claimed pad; unresolved (not
    /// started, freed, half-duplex) answers selected=false.
    /// Transfers of one master serialise; MISO is known at CS
    /// fall so the result is sent at once stamped with CS rise,
    /// while the firmware completion (TRANS_DONE) lands at rise.
    fn service_spi_master<S: esp_soc::Soc>(
        &mut self,
        m: &mut esp_soc::Machine<S>,
        state: &BridgeState,
        now_ns: u64,
    ) {
        use esp_parts_host::proto::*;
        use esp_soc::SocBus;
        let Some(router) = &state.parts else { return };
        // Due slave completions first.
        self.spi_finish.sort_by_key(|(due, _)| *due);
        let mut waiting = Vec::new();
        for (due, port) in std::mem::take(&mut self.spi_finish) {
            if due <= now_ns {
                m.bus.spi_slave_finish(port);
            } else {
                waiting.push((due, port));
            }
        }
        self.spi_finish = waiting;
        let claims = router.lock_poison().spi_master_claims();
        if claims.is_empty() && self.spi_pending.is_empty() {
            self.spi_fast_chunks = false;
            return;
        }
        let ports = m.bus.spi_slave_ports();
        self.spi_pending.sort_by_key(|(due, _, _)| *due);
        let mut pending = Vec::new();
        for (due, idx, t) in std::mem::take(&mut self.spi_pending) {
            let start = due.max(self.spi_busy_until.get(&idx).copied().unwrap_or(0));
            if start > now_ns {
                pending.push((due, idx, t));
                continue;
            }
            let wire_ns = if t.sck_hz > 0 {
                (t.tx.len() as u128 * 8 * 1_000_000_000 / t.sck_hz as u128) as u64
            } else {
                0
            };
            let end = start.saturating_add(wire_ns);
            self.spi_busy_until.insert(idx, end);
            let claim = claims.iter().find(|(i, _)| *i == idx).map(|(_, c)| *c);
            let port = claim.and_then(|c| {
                ports
                    .iter()
                    .find(|p| p.slave_mode && p.cs_pin.map(u32::from) == c.cs_pin)
                    .map(|p| p.port)
            });
            let (selected, rx) = match port {
                Some(port) => match m.bus.spi_slave_clock(port, &t.tx, t.hold_cs) {
                    Some((miso, rose)) => {
                        if rose {
                            if wire_ns == 0 {
                                m.bus.spi_slave_finish(port);
                            } else {
                                self.spi_finish.push((end, port));
                            }
                        }
                        eprintln!(
                            "[bridge] SPI{port} slave transfer id={} {} bytes clocked, {} back, hold_cs={}",
                            t.id,
                            t.tx.len(),
                            miso.len(),
                            t.hold_cs
                        );
                        (true, miso)
                    }
                    None => (false, Vec::new()),
                },
                None => {
                    self.log_once(
                        "spi-master-unselected",
                        format!(
                            "SpiMasterTransfer id={} selected no slave (driver not started, CS unrouted, or half-duplex)",
                            t.id
                        ),
                    );
                    (false, Vec::new())
                }
            };
            router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                sim_time_ns: end,
                payload: Some(emulator_message::Payload::SpiMasterResult(
                    SpiMasterResult {
                        id: t.id,
                        selected,
                        rx,
                    },
                )),
            });
        }
        self.spi_pending = pending;
        self.spi_fast_chunks = !claims.is_empty();
    }

    /// Answer due SDIO-host transfers without running them
    /// (EN low, chip reset): responded=false, proto
    /// SdioHostResult. `all` answers the whole queue (reset);
    /// otherwise only those due by `now_ns`.
    fn fail_sdio_pending(&mut self, state: &BridgeState, now_ns: u64, all: bool) {
        use esp_parts_host::proto::*;
        let Some(router) = &state.parts else {
            self.sdio_pending.clear();
            return;
        };
        let mut waiting = Vec::new();
        for (due, idx, t) in std::mem::take(&mut self.sdio_pending) {
            if all || due <= now_ns {
                router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                    sim_time_ns: now_ns,
                    payload: Some(emulator_message::Payload::SdioHostResult(SdioHostResult {
                        id: t.id,
                        responded: false,
                        data: Vec::new(),
                    })),
                });
            } else {
                waiting.push((due, idx, t));
            }
        }
        self.sdio_pending = waiting;
    }

    /// SDIO-host service between run chunks (patch 0022): the
    /// part is the host, the chip's SDIO slave the card. Due
    /// commands run in the order sent against
    /// `SocBus::sdio_slave_transfer` (identification is the
    /// model's), every one answered; a transfer from a part
    /// without the claim, or on a chip with no slave (P4,
    /// gated at board load), answers responded=false. DAT1
    /// changes go to the claimant as SdioInterrupt, the level
    /// first as the claim is accepted (proto).
    fn service_sdio_host<S: esp_soc::Soc>(
        &mut self,
        m: &mut esp_soc::Machine<S>,
        state: &BridgeState,
        now_ns: u64,
    ) {
        use esp_parts_host::proto::*;
        use esp_soc::SocBus;
        let Some(router) = &state.parts else { return };
        let claimant = router.lock_poison().sdio_host_claim();
        self.sdio_fast_chunks = claimant.is_some();
        if claimant.is_none() && self.sdio_pending.is_empty() {
            return;
        }
        let level = m.bus.sdio_slave_interrupt();
        if let (Some(idx), Some(asserted)) = (claimant, level) {
            if self.sdio_irq_sent != Some(asserted) {
                self.sdio_irq_sent = Some(asserted);
                eprintln!(
                    "[bridge] SDIO DAT1 {}",
                    if asserted { "asserted" } else { "released" }
                );
                router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                    sim_time_ns: now_ns,
                    payload: Some(emulator_message::Payload::SdioInterrupt(SdioInterrupt {
                        asserted,
                    })),
                });
            }
        }
        self.sdio_pending.sort_by_key(|(due, _, _)| *due);
        let mut waiting = Vec::new();
        for (due, idx, t) in std::mem::take(&mut self.sdio_pending) {
            if due > now_ns {
                waiting.push((due, idx, t));
                continue;
            }
            let Some(x) = t.transfer else {
                waiting.push((due, idx, t));
                continue;
            };
            let (responded, data) = if claimant != Some(idx) {
                self.log_once(
                    "sdio-host-unclaimed",
                    format!("SdioHostTransfer id={} from a part without the sdio-host claim answered responded=false", t.id),
                );
                (false, Vec::new())
            } else {
                let xfer = esp_soc::SdioHostTransfer {
                    function: x.function,
                    address: x.address,
                    extended: x.extended,
                    write: x.write,
                    data: x.data.clone(),
                    read_len: x.read_len,
                    block_mode: x.block_mode,
                    block_size: x.block_size,
                    incrementing: x.incrementing,
                    read_after_write: x.read_after_write,
                };
                match m.bus.sdio_slave_transfer(&xfer) {
                    Some(Ok(data)) => {
                        eprintln!(
                            "[bridge] SDIO {} id={} fn{} addr={:#x} {} {} bytes",
                            if x.extended { "CMD53" } else { "CMD52" },
                            t.id,
                            x.function,
                            x.address,
                            if x.write { "write" } else { "read" },
                            if x.write { x.data.len() } else { data.len() },
                        );
                        (true, data)
                    }
                    Some(Err(())) => {
                        eprintln!(
                            "[bridge] SDIO {} id={} fn{} addr={:#x}: no response",
                            if x.extended { "CMD53" } else { "CMD52" },
                            t.id,
                            x.function,
                            x.address
                        );
                        (false, Vec::new())
                    }
                    None => {
                        self.log_once(
                            "sdio-host-no-slave",
                            format!("SdioHostTransfer id={} answered responded=false: this chip has no SDIO slave controller", t.id),
                        );
                        (false, Vec::new())
                    }
                }
            };
            router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                sim_time_ns: now_ns,
                payload: Some(emulator_message::Payload::SdioHostResult(SdioHostResult {
                    id: t.id,
                    responded,
                    data,
                })),
            });
        }
        self.sdio_pending = waiting;
        // A command can raise or clear DAT1 (INT_CLR): tell the
        // claimant in the same service, in order after results.
        if let (Some(idx), Some(asserted)) = (claimant, m.bus.sdio_slave_interrupt()) {
            if self.sdio_irq_sent != Some(asserted) {
                self.sdio_irq_sent = Some(asserted);
                eprintln!(
                    "[bridge] SDIO DAT1 {}",
                    if asserted { "asserted" } else { "released" }
                );
                router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                    sim_time_ns: now_ns,
                    payload: Some(emulator_message::Payload::SdioInterrupt(SdioInterrupt {
                        asserted,
                    })),
                });
            }
        }
    }

    /// TWAI service between run chunks (patch 0015): resolve
    /// each claim to a controller by its routed pads, tell the
    /// part the bus state on change (TwaiBus), hand completed
    /// transmissions to the claiming part (TwaiTx), set each
    /// controller's acknowledgement from its consumer (a claim
    /// that is not silent acknowledges; none or silent leaves
    /// the controller alone on the bus), and inject due TwaiRx
    /// frames at start-of-frame plus their wire time. A frame
    /// for a claim that resolves to no controller, or while
    /// the controller is off the bus, is dropped and said once
    /// (proto TwaiRx). Arbitration between simultaneous frames
    /// is not modelled: frames inject in scheduled order.
    fn service_twai<S: esp_soc::Soc>(
        &mut self,
        m: &mut esp_soc::Machine<S>,
        state: &BridgeState,
        now_ns: u64,
    ) {
        use esp_parts_host::proto::*;
        use esp_soc::SocBus;
        let Some(router) = &state.parts else { return };
        let claims = router.lock_poison().twai_claims();
        if claims.is_empty() {
            return;
        }
        let ports = m.bus.twai_ports();
        // (part, claim, resolved port)
        let resolved: Vec<(usize, TwaiClaim, Option<usize>)> = claims
            .iter()
            .map(|(idx, claim)| (*idx, *claim, parts::channels::twai_route(&ports, claim)))
            .collect();
        for port in &ports {
            let ack = resolved
                .iter()
                .any(|(_, claim, p)| *p == Some(port.port) && !claim.silent);
            m.bus.twai_set_bus_ack(port.port, ack);
        }
        // Bus state to each claimant, on change.
        for (idx, claim, port) in &resolved {
            let Some(rx_pin) = claim.rx_pin else { continue };
            if rx_pin >= esp_parts_host::MAX_GPIO_PIN {
                // A bus only parts are on: no controller, no
                // TwaiBus, said once (proto TwaiClaim).
                self.log_once(
                    "twai-net-only",
                    format!(
                        "TWAI bus on net {rx_pin} has no controller; nodes hear each other, no TwaiBus is sent"
                    ),
                );
                continue;
            }
            let bus = match port.and_then(|p| ports.iter().find(|s| s.port == p)) {
                Some(s) => TwaiBus {
                    rx_pin,
                    controller: s.port as u32,
                    online: s.online,
                    listen_only: s.listen_only,
                    bitrate: s.bitrate,
                    data_bitrate: s.bitrate,
                    fd: false,
                },
                None => TwaiBus {
                    rx_pin,
                    controller: 0,
                    online: false,
                    listen_only: false,
                    bitrate: 0,
                    data_bitrate: 0,
                    fd: false,
                },
            };
            if self.twai_bus_sent.get(&(*idx, rx_pin)) != Some(&bus) {
                self.twai_bus_sent.insert((*idx, rx_pin), bus);
                eprintln!(
                    "[bridge] TWAI bus to part {}: controller {} online={} listen_only={} bitrate={}",
                    router.lock_poison().parts[*idx].board_name,
                    bus.controller,
                    bus.online,
                    bus.listen_only,
                    bus.bitrate
                );
                router.lock_poison().parts[*idx].on_message(&EmulatorMessage {
                    sim_time_ns: now_ns,
                    payload: Some(emulator_message::Payload::TwaiBus(bus)),
                });
            }
        }
        // Completed transmissions to every node on the bus.
        for port in &ports {
            for (frame, acked) in m.bus.twai_tx_take(port.port) {
                let nodes: Vec<(usize, TwaiClaim)> = resolved
                    .iter()
                    .filter(|(_, _, p)| *p == Some(port.port))
                    .map(|(idx, claim, _)| (*idx, *claim))
                    .collect();
                if nodes.is_empty() {
                    self.log_once(
                        "twai-tx-unclaimed",
                        format!(
                            "TWAI{} TX id {:#x} reached no part: no claim resolves to it",
                            port.port, frame.id
                        ),
                    );
                    continue;
                }
                for (idx, claim) in nodes {
                    router.lock_poison().deliver(
                        idx,
                        EmulatorMessage {
                            sim_time_ns: now_ns,
                            payload: Some(emulator_message::Payload::TwaiTx(TwaiTx {
                                frame: Some(parts::channels::can_frame_to_proto(&frame)),
                                acked,
                                rx_pin: claim.rx_pin.unwrap_or(0),
                            })),
                        },
                    );
                }
            }
        }
        // Due received frames into their controllers.
        self.twai_rx.sort_by_key(|(due, _, _, _)| *due);
        let mut waiting = Vec::new();
        for (due, idx, rx, mut peer_sent) in std::mem::take(&mut self.twai_rx) {
            let claim = router.lock_poison().twai_claim(idx, rx.rx_pin);
            let Some(claim) = claim else {
                self.log_once(
                    "twai-rx-unclaimed",
                    "TwaiRx from a part with no matching TwaiClaim dropped".into(),
                );
                continue;
            };
            // Other nodes hear the frame at its start, whether
            // or not a controller is on the bus (proto
            // TwaiClaim); a destroyed frame is not sent.
            if due <= now_ns && !peer_sent {
                peer_sent = true;
                if !rx.error {
                    let nodes = router.lock_poison().twai_nodes(idx, &claim);
                    if !nodes.is_empty() {
                        let acked = {
                            let r = router.lock_poison();
                            r.twai_claims()
                                .iter()
                                .any(|(i, t)| nodes.contains(i) && !t.silent)
                        };
                        let mut r = router.lock_poison();
                        for node in nodes {
                            r.deliver(
                                node,
                                EmulatorMessage {
                                    sim_time_ns: due,
                                    payload: Some(emulator_message::Payload::TwaiTx(TwaiTx {
                                        frame: rx.frame.clone(),
                                        acked,
                                        rx_pin: claim.rx_pin.unwrap_or(0),
                                    })),
                                },
                            );
                        }
                    }
                }
            }
            let Some(port) = parts::channels::twai_route(&ports, &claim) else {
                if due <= now_ns {
                    if claim
                        .rx_pin
                        .is_some_and(|pin| pin < esp_parts_host::MAX_GPIO_PIN)
                    {
                        self.log_once(
                            "twai-rx-unresolved",
                            "TwaiRx dropped: its claim resolves to no controller (pads unrouted)"
                                .into(),
                        );
                    }
                } else {
                    waiting.push((due, idx, rx, peer_sent));
                }
                continue;
            };
            let state = ports.iter().find(|s| s.port == port).copied();
            let Some(state) = state else { continue };
            if !state.online {
                if due <= now_ns {
                    self.log_once(
                        "twai-rx-offline",
                        "TwaiRx dropped: controller off the bus (reset mode or bus-off)".into(),
                    );
                } else {
                    waiting.push((due, idx, rx, peer_sent));
                }
                continue;
            }
            // Inject at the end of the frame's wire time.
            let frame = rx.frame.clone().unwrap_or_default();
            let wire_ns = match parts::channels::proto_to_can_frame(&frame) {
                Ok(f) if state.bitrate > 0 => {
                    f.wire_bits() * 1_000_000_000 / u64::from(state.bitrate)
                }
                _ => 0,
            };
            if due + wire_ns > now_ns {
                waiting.push((due, idx, rx, peer_sent));
                continue;
            }
            if rx.error {
                m.bus.twai_receive_error(port);
                eprintln!("[bridge] TWAI{port} RX error frame injected (bus error)");
                continue;
            }
            match parts::channels::proto_to_can_frame(&frame) {
                Ok(f) => {
                    let got = m.bus.twai_receive(port, &f);
                    eprintln!(
                        "[bridge] TWAI{port} RX id={:#x} ext={} rtr={} dlc={} data={:02x?} -> {}",
                        f.id,
                        f.extended,
                        f.remote,
                        f.dlc,
                        f.data,
                        if got {
                            "FIFO"
                        } else {
                            "dropped (filter/overrun)"
                        }
                    );
                }
                Err(why) => {
                    m.bus.twai_receive_error(port);
                    self.log_once("twai-rx-fd", format!("TwaiRx injected as bus error: {why}"));
                }
            }
        }
        self.twai_rx = waiting;
        self.twai_fast_chunks = resolved.iter().any(|(_, claim, port)| {
            claim
                .rx_pin
                .is_some_and(|pin| pin < esp_parts_host::MAX_GPIO_PIN)
                && port
                    .and_then(|p| ports.iter().find(|s| s.port == p))
                    .is_none_or(|s| !s.online)
        });
    }

    /// Guest ns the chip may still run under TimeClaim grants:
    /// the least a holder has left, None with no holder. A
    /// holder that has granted nothing stops the chip.
    fn time_budget_ns(&self, state: &BridgeState) -> Option<u64> {
        let router = state.parts.as_ref()?;
        let holders = router.lock_poison().parts_with("time");
        if holders.is_empty() {
            return None;
        }
        Some(
            holders
                .iter()
                .map(|idx| self.time_grants.get(idx).copied().unwrap_or(0))
                .min()
                .unwrap_or(0),
        )
    }

    /// Tell every holder whose grant is used up, once per stop.
    fn time_waiting(&mut self, state: &BridgeState, now_ns: u64) {
        use esp_parts_host::proto::*;
        let Some(router) = &state.parts else { return };
        let holders = router.lock_poison().parts_with("time");
        for idx in holders {
            if self.time_grants.get(&idx).copied().unwrap_or(0) == 0
                && self.time_waiting_sent.insert(idx)
            {
                router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                    sim_time_ns: now_ns,
                    payload: Some(emulator_message::Payload::TimeWaiting(TimeWaiting {})),
                });
            }
        }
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
        state.panel_render_queue.lock_poison().clear();
        self.i2s_format_sent.clear();
        self.i2s_rx_route.clear();
        self.i2s_in.clear();
        self.dvp_capturing = None;
        self.csi_state = None;
        // Scheduled TwaiRx drop on reset (proto); bus state is
        // re-told from the fresh controllers.
        // Scheduled SdioHostTransfers answer responded=false
        // on chip reset (proto); DAT1 is re-told from the fresh
        // slave at the next service.
        self.fail_sdio_pending(state, (m.seconds() * 1e9) as u64, true);
        self.sdio_irq_sent = None;
        self.twai_rx.clear();
        self.twai_bus_sent.clear();
        // USB: the device goes away with the chip; the queue
        // answers its transfers NoDevice, cycles VBUS and
        // re-enumerates when the firmware pulls D+ up again.
        self.usb_pending.clear();
        // SPI-master: scheduled/underway transfers end with the
        // chip, each answered selected=false (proto).
        self.spi_finish.clear();
        self.spi_busy_until.clear();
        if let Some(router) = &state.parts {
            use esp_parts_host::proto::*;
            for (_, idx, t) in std::mem::take(&mut self.spi_pending) {
                router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                    sim_time_ns: 0,
                    payload: Some(emulator_message::Payload::SpiMasterResult(
                        SpiMasterResult {
                            id: t.id,
                            selected: false,
                            rx: Vec::new(),
                        },
                    )),
                });
            }
        } else {
            self.spi_pending.clear();
        }
        if let Some((idx, queue)) = &mut self.usb {
            let idx = *idx;
            if let Some(link) = m.bus.usb_link() {
                let events = queue.reset(link);
                if let Some(router) = &state.parts {
                    use esp_parts_host::proto::*;
                    use esp_soc::usb_host::queue::{QueueEvent, QueueStatus};
                    for ev in events {
                        let payload = match ev {
                            QueueEvent::Link { attached, .. } => {
                                emulator_message::Payload::UsbLink(UsbLink {
                                    attached,
                                    speed: UsbSpeed::Unspecified as i32,
                                })
                            }
                            QueueEvent::Result {
                                id,
                                status,
                                data,
                                sent,
                            } => emulator_message::Payload::UsbResult(UsbResult {
                                id,
                                status: match status {
                                    QueueStatus::Ok => UsbStatus::Ok as i32,
                                    QueueStatus::Stall => UsbStatus::Stall as i32,
                                    QueueStatus::Timeout => UsbStatus::Timeout as i32,
                                    QueueStatus::NoDevice => UsbStatus::NoDevice as i32,
                                    QueueStatus::Overflow => UsbStatus::Overflow as i32,
                                    QueueStatus::Refused => UsbStatus::Refused as i32,
                                },
                                data,
                                sent,
                            }),
                        };
                        router.lock_poison().parts[idx].on_message(&EmulatorMessage {
                            sim_time_ns: 0,
                            payload: Some(payload),
                        });
                    }
                }
            }
        }
        self.twai_fast_chunks = state
            .parts
            .as_ref()
            .is_some_and(|r| r.lock_poison().has_kind("twai"));
        if let Some(router) = &state.parts {
            let levels = m.bus.gpio_input();
            self.last_pin_levels = levels;
            router.lock_poison().on_pins_all(levels, 0);
        }
    }
}

fn run_machine<S: esp_soc::Soc>(
    mut m: esp_soc::Machine<S>,
    cfg: &ShimArgs,
    state: Arc<BridgeState>,
) -> Result<(), String> {
    use esp_soc::SocBus;
    // Never rt pacing (see above): it turns off the fast paths.
    m.rt.enabled = false;
    let speed_limit = if cfg.unpaced { None } else { Some(cfg.speed_limit.unwrap_or(1.0)) };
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
        router.lock_poison().on_pins_all(m.bus.gpio_input(), 0);
        if router.lock_poison().has_kind("i2s") {
            // Keep raw TX frames for the claiming part (patch 0010).
            m.bus.i2s_capture(true);
        }
        runtime.twai_fast_chunks = router.lock_poison().has_kind("twai");
        runtime.spi_fast_chunks = router.lock_poison().has_kind("spi-master");
        runtime.sdio_fast_chunks = router.lock_poison().has_kind("sdio-host");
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
                let mut r = router.lock_poison();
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
                        let (_, x, y) = *state.touch_state.lock_poison();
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
                let (_, x, y) = *state.touch_state.lock_poison();
                m.bus.touch_input(x, y, false);
                state.touch_state.lock_poison().0 = false;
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
            // EN low: due SDIO-host commands answer
            // responded=false (proto SdioHostResult).
            runtime.fail_sdio_pending(&state, now_ns, false);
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

        // TimeClaim: guest time advances only through grants.
        // The chunk is bounded by the least grant left (and the
        // usual 2M-insn chunk for control responsiveness);
        // run_until_cycle stops at the grant's end cycle.
        let stop = match runtime.time_budget_ns(&state) {
            Some(0) => {
                let now_ns = runtime.part_now_ns(&m);
                runtime.poll(cfg, &state, now_ns, state.pin_levels(m.bus.gpio_input()));
                runtime.time_waiting(&state, now_ns);
                if runtime.time_budget_ns(&state) == Some(0) {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                esp_soc::Stop::MaxInsns
            }
            Some(budget_ns) => {
                let cpu_hz: u64 = match cfg.chip {
                    Chip::Esp32s3 => 240_000_000,
                    Chip::Esp32p4 => 360_000_000,
                };
                let grant_cycles =
                    ((budget_ns.min(8_000_000) as u128 * cpu_hz as u128) / 1_000_000_000) as u64;
                let before = m.bus.cycles();
                let stop = match m.run_until_cycle(before + grant_cycles.max(1)) {
                    // Requested: a board/BLE callback asked the run to end
                    // (upstream StopRequest); grants are debited by elapsed
                    // below and the outer loop runs again, as upstream intends.
                    esp_soc::RunUntil::Reached | esp_soc::RunUntil::Yield | esp_soc::RunUntil::Requested => {
                        esp_soc::Stop::MaxInsns
                    }
                    esp_soc::RunUntil::Stop(stop) => stop,
                };
                let elapsed_ns =
                    ((m.bus.cycles() - before) as u128 * 1_000_000_000 / cpu_hz as u128) as u64;
                for left in runtime.time_grants.values_mut() {
                    *left = left.saturating_sub(elapsed_ns);
                }
                stop
            }
            None => {
                if runtime.twai_fast_chunks || runtime.spi_fast_chunks || runtime.sdio_fast_chunks {
                    m.run(10_000)
                } else {
                    m.run(2_000_000)
                }
            }
        };
        if let Some(limit) = speed_limit {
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
            runtime.service_channels(&mut m, &state, now_ns);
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
    fn dvp_pins_checked_and_spi_reply_capped() {
        // Audit medium 20: pin truncation + guest-sized alloc.
        let good = esp_parts_host::proto::DvpClaim {
            pclk_pin: 12,
            vsync_pin: 13,
            de_pin: Some(14),
            data_pins: (4..12).collect(),
            ..Default::default()
        };
        assert_eq!(
            dvp_pins(&good),
            Some([4, 5, 6, 7, 8, 9, 10, 11, 12, 14, 13])
        );
        let mut bad = good.clone();
        bad.data_pins[0] = 256;
        assert_eq!(dvp_pins(&bad), None, "256 must not truncate to GPIO0");
        let mut bad = good.clone();
        bad.pclk_pin = 64;
        assert_eq!(dvp_pins(&bad), None);
        assert_eq!(undriven_spi(4), [0xFF; 4]);
        assert_eq!(undriven_spi(usize::MAX).len(), MAX_SPI_RX_BYTES);
        assert!(valid_display_frame(1280, 800, 2, 1280 * 800 * 2));
        assert!(!valid_display_frame(u32::MAX, u32::MAX, 2, 16));
        assert!(
            !valid_display_frame(1280, 800, 0, 1280 * 800 * 2),
            "RGB888 needs 3bpp"
        );
    }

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

    /// Audit high 7: far-future due times clamp to the
    /// horizon instead of queueing forever; past times land
    /// now, as before.
    #[test]
    fn due_times_clamped() {
        assert_eq!(clamp_due(1_000, 500), 1_000);
        assert_eq!(clamp_due(1_000, 2_000), 2_000);
        assert_eq!(clamp_due(1_000, u64::MAX), 1_000 + MAX_DUE_AHEAD_NS);
        assert_eq!(clamp_due(u64::MAX - 10, u64::MAX), u64::MAX);
    }

    /// Audit high 7: queue admission stops at the cap.
    #[test]
    fn queue_admission_caps() {
        let mut rt = PartRuntime::default();
        assert!(rt.admit(0, 4, "t-full", "test", "part"));
        assert!(rt.admit(3, 4, "t-full", "test", "part"));
        assert!(!rt.admit(4, 4, "t-full", "test", "part"));
        assert!(!rt.admit(100, 4, "t-full", "test", "part"));
    }

    #[test]
    fn geometry_source_by_chip() {
        // Audit L4.
        assert_eq!(geometry_source(Chip::Esp32s3), "LCD_CAM");
        assert_eq!(geometry_source(Chip::Esp32p4), "DSI");
    }
}
