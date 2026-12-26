//! Phase 1b bridge glue: board parts (esp-parts-host) wired to
//! esp32sim. I2C parts attach as byte-level `I2cDevice`s whose
//! transactions are assembled and handed to `part_on_bus`;
//! touch input goes to the board's `touch` part via
//! `part_on_input`; parts are polled each run chunk and their
//! GpioDrive/PulseDrive messages drive chip GPIO inputs.
//! Slice 2 channels (UART/SPI/analog/EN) live in `channels`
//! below and the run loop in main.rs.
//!
//! Byte-level I2C caveat, honestly: esp32sim's `I2cDevice` is
//! byte-at-a-time and does not reveal `read_len` up front, so
//! reads are fetched from the part in 64-byte chunks
//! (`continues` on refills, per PART_ABI.md split reads), and a
//! write-only transaction is dispatched at STOP — its ACK
//! cannot be retroactively withdrawn if the part NACKs (logged;
//! the GT911 part ACKs its address, so AGC is unaffected).

use crate::lock::LockPoison;
use esp_parts_host::proto::*;
use esp_parts_host::Router;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub type SharedRouter = Arc<Mutex<Router>>;

const READ_CHUNK: u32 = 64;
/// Guest-sized allocation caps (audit medium 20). I2C write
/// assembly: a guest clocking bytes forever must not grow
/// host memory; 64 KiB is far past any register-file write,
/// excess bytes NACK. SDIO CMD53: block size is guest-written
/// CCCR state (spec max 2048) and count is 9 bits, so an
/// uncapped total resized a reply to ~33 MiB; 1 MiB bounds
/// the transfer the bridge buffers whole.
const MAX_I2C_WRITE_BYTES: usize = 64 * 1024;
const MAX_SDIO_BLOCK_SIZE: u16 = 2048;
const MAX_SDIO_TRANSFER_BYTES: u32 = 1 << 20;
static CORRELATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Byte-level adapter: one I2C address on one upstream bus.
/// The answering part is resolved at the address phase
/// through the router (direct claim, or behind an open
/// switch channel), so a device behind a closed channel
/// NACKs as on a real bus and never sees the transaction.
pub struct PartI2cDevice {
    router: SharedRouter,
    addr: u32,
    /// Upstream bus (scl, sda) chip pads.
    upstream: (u32, u32),
    part: Option<usize>,
    write: Vec<u8>,
    read_buf: VecDeque<u8>,
    read_started: bool,
    dispatched_write: bool,
}

impl PartI2cDevice {
    pub fn new(router: SharedRouter, addr: u32, upstream: (u32, u32)) -> Self {
        PartI2cDevice {
            router,
            addr,
            upstream,
            part: None,
            write: Vec::new(),
            read_buf: VecDeque::new(),
            read_started: false,
            dispatched_write: false,
        }
    }

    fn dispatch(&mut self, read_len: u32, continues: bool) -> Option<BusReply> {
        let req = BusRequest {
            correlation_id: CORRELATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
            op: Some(bus_request::Op::I2c(I2cTransaction {
                bus: 0,
                addr: self.addr,
                write: if continues {
                    Vec::new()
                } else {
                    std::mem::take(&mut self.write)
                },
                read_len,
                continues,
            })),
        };
        let mut router = self.router.lock_poison();
        // on_bus_routed polls the part right after, so an
        // I2cSwitchState lands before this reply returns and
        // the next transaction routes by it.
        match router.on_bus_routed(self.part?, &req, true) {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("[bridge] parts-host bus error: {e}");
                None
            }
        }
    }
}

impl esp_periph::i2c::I2cDevice for PartI2cDevice {
    fn start(&mut self, read: bool) -> bool {
        if !read {
            self.write.clear();
            self.read_buf.clear();
            self.read_started = false;
            self.dispatched_write = false;
            self.part = None;
        }
        if self.part.is_none() {
            self.part = self
                .router
                .lock_poison()
                .i2c_route(self.addr, self.upstream);
        }
        self.part.is_some()
    }
    fn write(&mut self, b: u8) -> bool {
        if self.write.len() >= MAX_I2C_WRITE_BYTES {
            return false; // NACK: assembly cap (audit medium 20)
        }
        self.write.push(b);
        true
    }
    fn read(&mut self) -> u8 {
        if self.read_buf.is_empty() {
            let continues = self.read_started;
            self.read_started = true;
            self.dispatched_write = true;
            match self.dispatch(READ_CHUNK, continues) {
                // A reply longer than asked is truncated to a
                // bounded chunk, not buffered whole.
                Some(reply) if reply.ack => {
                    self.read_buf.extend(reply.data.iter().take(4096).copied())
                }
                _ => self.read_buf.extend([0xFF; READ_CHUNK as usize]),
            }
        }
        self.read_buf.pop_front().unwrap_or(0xFF)
    }
    fn stop(&mut self) {
        // Write-only / probe transaction: dispatch now.
        if !self.dispatched_write {
            if let Some(reply) = self.dispatch(0, false) {
                if !reply.ack {
                    eprintln!(
                        "[bridge] part NACKed write to {:#04x} after byte ACKs (byte-level adapter limit)",
                        self.addr
                    );
                }
            }
        }
        self.write.clear();
        self.read_buf.clear();
        self.read_started = false;
        self.dispatched_write = false;
        self.part = None;
    }
}

/// I2C devices for every address reachable from a chip bus
/// (directly or behind switches), attached on both esp32sim
/// buses (bus index is what the peripheral sees; the claim
/// pads are the board's wiring fact and select the upstream
/// the router resolves against — esp32sim does not report
/// which pads a controller routed, so the same address on
/// two different pad pairs still conflates, as before).
pub fn i2c_devices(router: &SharedRouter) -> Vec<(u8, u8, Box<dyn esp_periph::i2c::I2cDevice>)> {
    let mut out: Vec<(u8, u8, Box<dyn esp_periph::i2c::I2cDevice>)> = Vec::new();
    let upstreams = router.lock_poison().i2c_upstreams();
    for (addr, scl, sda) in upstreams {
        let Ok(addr8) = u8::try_from(addr) else {
            continue;
        };
        for bus in [0u8, 1] {
            out.push((
                bus,
                addr8,
                Box::new(PartI2cDevice::new(router.clone(), addr, (scl, sda))),
            ));
        }
    }
    out
}

/// SDIO function adapter: the card shell (identification, CCCR/FBR/CIS
/// of function 0) the bridge answers itself, with CMD52/CMD53 to
/// function 1 forwarded to the claiming part as `SdioTransfer`
/// BusRequests (proto PART_ABI.md). One function is advertised;
/// function 0 never reaches the part, so a part models only its own
/// register space. The part asserts DAT1 with an `SdioInterrupt`
/// poll message, which main.rs lands in the shared flag here; the
/// CCCR interrupt enables gate it as on a card.
pub struct PartSdioDevice {
    router: SharedRouter,
    part: usize,
    slot: u32,
    irq: Arc<std::sync::atomic::AtomicBool>,
    state: u8, // 0 inactive, 1 init, 2 standby, 3 command
    ioe: u8,
    ien: u8,
    bus_ctrl: u8,
    blksz: [u16; 2],
    xfer: Option<SdioXfer>,
}

struct SdioXfer {
    write: bool,
    address: u32,
    incrementing: bool,
    block_mode: bool,
    block_size: u32,
    total: u32,
    /// Write data accumulated until the phase ends; read data
    /// fetched from the part whole at the first read.
    data: Vec<u8>,
    served: usize,
    dispatched: bool,
    /// Function 0: served by the bridge shell, not the part.
    shell: bool,
}

const SDIO_OCR: u32 = 0x00ff_8000;
const R5_CMD: u32 = 0x10 << 8;
const R5_TRN: u32 = 0x20 << 8;
const R5_FUNCTION: u32 = 0x02 << 8;
const R5_RANGE: u32 = 0x01 << 8;
const CIS_ADDR: u32 = 0x1000;
/// CIS: CISTPL_MANFID (vendor 0x02d9, device 0x0001), CISTPL_END.
const CIS: [u8; 11] = [
    0x20, 0x04, 0xd9, 0x02, 0x01, 0x00, 0xff, 0x00, 0x00, 0x00, 0x00,
];

impl PartSdioDevice {
    pub fn new(
        router: SharedRouter,
        part: usize,
        slot: u32,
        irq: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        PartSdioDevice {
            router,
            part,
            slot,
            irq,
            state: 0,
            ioe: 0,
            ien: 0,
            bus_ctrl: 0,
            blksz: [512, 512],
            xfer: None,
        }
    }

    fn dispatch(&mut self, transfer: SdioTransfer) -> Option<BusReply> {
        let req = BusRequest {
            correlation_id: CORRELATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
            op: Some(bus_request::Op::Sdio(transfer)),
        };
        let mut router = self.router.lock_poison();
        match router.on_bus_routed(self.part, &req, true) {
            Ok(reply) => reply,
            Err(e) => {
                eprintln!("[bridge] SDIO part failed answering transfer: {e}");
                None
            }
        }
    }

    fn cccr_read(&self, addr: u32) -> u8 {
        match addr {
            0x00 => 0x22, // CCCR 2.00, SDIO 2.00
            0x01 => 0x02, // SD 2.00
            0x02 => self.ioe,
            0x03 => {
                if self.ioe & 2 != 0 {
                    2
                } else {
                    0
                }
            } // IOR: ready once enabled
            0x04 => self.ien,
            0x05 => {
                if self.irq.load(std::sync::atomic::Ordering::SeqCst) {
                    2
                } else {
                    0
                }
            }
            0x07 => self.bus_ctrl,
            0x08 => 0x17, // card capability, as the C6 slave reports
            0x09..=0x0b => (CIS_ADDR >> (8 * (addr - 0x09))) as u8,
            0x10 | 0x11 => (self.blksz[0] >> (8 * (addr - 0x10))) as u8,
            0x13 => 0,     // no high-speed mode offered
            0x100 => 0x00, // FBR1: no standard interface code
            0x109..=0x10b => (CIS_ADDR >> (8 * (addr - 0x109))) as u8,
            0x110 | 0x111 => (self.blksz[1] >> (8 * (addr - 0x110))) as u8,
            a if (CIS_ADDR..CIS_ADDR + CIS.len() as u32).contains(&a) => {
                CIS[(a - CIS_ADDR) as usize]
            }
            _ => 0,
        }
    }

    fn cccr_write(&mut self, addr: u32, v: u8) {
        match addr {
            0x02 => self.ioe = v & 2,
            0x04 => self.ien = v & 3,
            0x06 => {
                if v & 0x08 != 0 {
                    // I/O reset: back to inactive, CMD5 needed again.
                    self.state = 0;
                    self.ioe = 0;
                    self.ien = 0;
                    self.bus_ctrl &= 0x80;
                    self.blksz = [512, 512];
                    self.xfer = None;
                } else if v & 7 == 1 {
                    self.xfer = None; // abort function 1
                }
            }
            0x07 => self.bus_ctrl = v & 0xe3,
            // Block size clamps to the SDIO spec maximum: it
            // is guest-written and sizes CMD53 buffering.
            0x10 => self.blksz[0] = ((self.blksz[0] & 0xff00) | v as u16).min(MAX_SDIO_BLOCK_SIZE),
            0x11 => {
                self.blksz[0] =
                    ((self.blksz[0] & 0x00ff) | (v as u16) << 8).min(MAX_SDIO_BLOCK_SIZE)
            }
            0x110 => self.blksz[1] = ((self.blksz[1] & 0xff00) | v as u16).min(MAX_SDIO_BLOCK_SIZE),
            0x111 => {
                self.blksz[1] =
                    ((self.blksz[1] & 0x00ff) | (v as u16) << 8).min(MAX_SDIO_BLOCK_SIZE)
            }
            _ => {}
        }
    }

    fn cmd52(&mut self, arg: u32) -> Result<u32, esp_periph::sdmmc::SdCmdError> {
        let write = arg >> 31 != 0;
        let func = arg >> 28 & 7;
        let raw = arg >> 27 & 1 != 0;
        let addr = arg >> 9 & 0x1_ffff;
        let data = arg as u8;
        if func > 1 {
            return Ok(R5_CMD | R5_FUNCTION);
        }
        if func == 0 {
            let out = if write {
                self.cccr_write(addr, data);
                if raw {
                    self.cccr_read(addr)
                } else {
                    data
                }
            } else {
                self.cccr_read(addr)
            };
            return Ok(R5_CMD | out as u32);
        }
        let reply = self.dispatch(SdioTransfer {
            slot: self.slot,
            function: func,
            address: addr,
            extended: false,
            write,
            data: if write { vec![data] } else { Vec::new() },
            read_len: 0,
            block_mode: false,
            block_size: 0,
            incrementing: false,
            read_after_write: raw,
        });
        match reply {
            Some(r) if r.ack => Ok(R5_CMD | r.data.first().copied().unwrap_or(0xff) as u32),
            // ack false is a device that did not respond (proto).
            _ => Err(esp_periph::sdmmc::SdCmdError::NoResponse),
        }
    }

    fn cmd53(&mut self, arg: u32) -> u32 {
        let write = arg >> 31 != 0;
        let func = arg >> 28 & 7;
        let block = arg >> 27 & 1 != 0;
        let incr = arg >> 26 & 1 != 0;
        let addr = arg >> 9 & 0x1_ffff;
        let count = arg & 0x1ff;
        if func > 1 {
            return R5_CMD | R5_FUNCTION;
        }
        let block_size = self.blksz[func as usize] as u32;
        let total = if block {
            count * block_size
        } else if count == 0 {
            512
        } else {
            count
        };
        if total == 0 || total > MAX_SDIO_TRANSFER_BYTES {
            return R5_CMD | R5_RANGE;
        }
        self.xfer = Some(SdioXfer {
            write,
            address: addr,
            incrementing: incr,
            block_mode: block,
            block_size,
            total,
            data: Vec::new(),
            served: 0,
            dispatched: false,
            shell: func == 0,
        });
        R5_TRN
    }
}

impl esp_periph::sdmmc::SdDevice for PartSdioDevice {
    fn command(
        &mut self,
        _now: u64,
        cmd: u8,
        arg: u32,
    ) -> Result<esp_periph::sdmmc::SdResponse, esp_periph::sdmmc::SdCmdError> {
        use esp_periph::sdmmc::{SdCmdError, SdResponse};
        match (cmd, self.state) {
            (0, _) => {
                self.state = 0;
                self.xfer = None;
                Err(SdCmdError::NoResponse)
            }
            (5, 0 | 1) => {
                if arg & SDIO_OCR != 0 {
                    self.state = 1;
                }
                // R4: ready, one I/O function, OCR.
                Ok(SdResponse::Short(1 << 31 | 1 << 28 | SDIO_OCR))
            }
            (3, 1 | 2) => {
                self.state = 2;
                Ok(SdResponse::Short(1 << 16)) // RCA 1
            }
            (7, 2 | 3) => {
                if arg >> 16 == 1 {
                    let was = self.state;
                    self.state = 3;
                    Ok(SdResponse::Short(
                        if was == 2 { 3 << 9 } else { 4 << 9 } | 1 << 8,
                    ))
                } else {
                    self.state = 2;
                    Err(SdCmdError::NoResponse)
                }
            }
            (52, 3) => self.cmd52(arg).map(SdResponse::Short),
            (53, 3) => Ok(SdResponse::Short(self.cmd53(arg))),
            _ => Err(SdCmdError::NoResponse),
        }
    }

    fn read_data(
        &mut self,
        _now: u64,
        buf: &mut [u8],
    ) -> Result<(), esp_periph::sdmmc::SdDataError> {
        use esp_periph::sdmmc::SdDataError;
        let Some(x) = &self.xfer else {
            return Err(SdDataError::Timeout);
        };
        if x.write {
            return Err(SdDataError::Timeout);
        }
        if !x.dispatched && !x.shell {
            let (addr, total, incr, block, bsz) = (
                x.address,
                x.total,
                x.incrementing,
                x.block_mode,
                x.block_size,
            );
            let reply = self.dispatch(SdioTransfer {
                slot: self.slot,
                function: 1,
                address: addr,
                extended: true,
                write: false,
                data: Vec::new(),
                read_len: total,
                block_mode: block,
                block_size: bsz,
                incrementing: incr,
                read_after_write: false,
            });
            let x = self.xfer.as_mut().unwrap();
            x.dispatched = true;
            match reply {
                Some(r) if r.ack => {
                    x.data = r.data;
                    x.data.resize(total as usize, 0xff);
                    x.data.truncate(total as usize);
                }
                _ => return Err(SdDataError::Timeout),
            }
        }
        // Function 0 is served from the shell byte by byte; the
        // part's reply was fetched whole above.
        let (shell, addr, incr, served) = {
            let x = self.xfer.as_ref().unwrap();
            (x.shell, x.address, x.incrementing, x.served)
        };
        if shell {
            for (i, b) in buf.iter_mut().enumerate() {
                let a = if incr {
                    addr + (served + i) as u32
                } else {
                    addr
                };
                *b = self.cccr_read(a);
            }
        } else {
            let x = self.xfer.as_ref().unwrap();
            for (i, b) in buf.iter_mut().enumerate() {
                *b = x.data.get(served + i).copied().unwrap_or(0xff);
            }
        }
        let x = self.xfer.as_mut().unwrap();
        x.served += buf.len();
        if x.served >= x.total as usize {
            self.xfer = None;
        }
        Ok(())
    }

    fn write_data(&mut self, _now: u64, data: &[u8]) -> Result<(), esp_periph::sdmmc::SdDataError> {
        use esp_periph::sdmmc::SdDataError;
        let Some(x) = &mut self.xfer else {
            return Err(SdDataError::NoCrcStatus);
        };
        if !x.write {
            return Err(SdDataError::NoCrcStatus);
        }
        // Never buffer past the declared total (a data phase
        // chunk may overshoot it).
        let room = (x.total as usize).saturating_sub(x.data.len());
        x.data.extend_from_slice(&data[..data.len().min(room)]);
        if (x.data.len() as u32) < x.total {
            return Ok(());
        }
        let x = self.xfer.take().unwrap();
        if x.shell {
            // Function 0: land the bytes in the shell.
            for (i, b) in x.data.iter().enumerate() {
                let a = if x.incrementing {
                    x.address + i as u32
                } else {
                    x.address
                };
                self.cccr_write(a, *b);
            }
            return Ok(());
        }
        let reply = self.dispatch(SdioTransfer {
            slot: self.slot,
            function: 1,
            address: x.address,
            extended: true,
            write: true,
            data: x.data,
            read_len: 0,
            block_mode: x.block_mode,
            block_size: x.block_size,
            incrementing: x.incrementing,
            read_after_write: false,
        });
        match reply {
            Some(r) if r.ack => Ok(()),
            // The response already went out; a part that does not
            // ack the data phase is a missing CRC status.
            _ => Err(SdDataError::NoCrcStatus),
        }
    }

    fn bus_width(&self) -> Option<u8> {
        Some(if self.bus_ctrl & 3 == 2 { 4 } else { 1 })
    }
    fn interrupt(&self) -> bool {
        self.ien & 3 == 3 && self.irq.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn io(&self) -> bool {
        true
    }
    fn name(&self) -> &str {
        "part-sdio"
    }
}

/// Slice 2 + 3 channel routing between esp32sim board callbacks
/// and the claim router.
///
/// What esp32sim exposes, per chip (checked in esp32sim-neon,
/// pristine 09d6678 + patches 0001..0010; 0010 is this slice):
/// - ESP32-S3: `uses_uart_pins`/`uart_tx`/`uart_rx` with pin
///   routes, `spi_transfer_pins` with the selected-CS mask,
///   `SocBus::analog_set` into the SAR ADC model, I2S0/I2S1
///   state + raw TX capture + per-port PCM input
///   (`i2s_ports`/`i2s_tx_take`/`i2s_input`), and the LCD_CAM
///   camera receiver pulling `camera_frame` while
///   `camera_capturing`. All routed.
/// - ESP32-P4: patch 0010 adds the UART board callback with
///   GPIO-matrix pin decode (UART0 native pads included), SPI
///   pin decode for GPSPI2 (CS signals 62..67), and I2S1 state
///   plus raw TX capture. Patch 0018 adds the LP_ADC oneshot
///   model behind `analog_set` (ADC1 GPIO16-23, ADC2 GPIO49-54),
///   I2S0, and both ports' RX DMA pump, so analog and I2S route
///   there too. Patch 0019 adds the LCD_CAM DVP receiver
///   (AXI-GDMA trigger 0), so DVP routes there too — no
///   P4-specific gate remains.
/// - TWAI routes on both chips (patch 0015: S3 one controller,
///   P4 three, the shared esp-periph classic-CAN model): a claim
///   resolves to the controller whose RX pad the GPIO matrix
///   routes from the claim's rx_pin (and TX to its tx_pin when
///   named), TwaiBus/TwaiTx go to the part, TwaiRx injects.
/// - USB host routes on both chips (patch 0017: the async
///   transfer queue in esp-soc over the DWC2 device core; the
///   part is the host, the chip the device). Only port 0 is
///   modelled (S3 full-speed, P4 high-speed; the P4 full-speed
///   controller has no model), so a claim on another port is
///   gated at board load and its transfers refused, said once.
/// - SPI-master routes on both chips (patch 0020: GP-SPI slave
///   mode in the shared model; S3 SPI2/SPI3, P4 GPSPI2): the part
///   is the master, the chip its slave, a claim resolves by the
///   CS pad the firmware routed, SpiMasterTransfer clocks in and
///   SpiMasterResult answers. Half-duplex slave (spi_slave_hd)
///   selects nothing.
/// - Both chips gated, with the evidence logged at board load
///   (`gate_reason`): CSI on S3 (no CSI host there), SDIO host
///   (no SDIO slave controller model).
/// - SDIO device routes on both chips (patch 0021:
///   `BoardModel::sdio_devices`; P4 at the ESP-Hosted slot-1
///   pins, S3 on the slot whose clock the firmware routes).
///   The bridge answers identification and function 0
///   (CCCR/FBR/CIS) itself; CMD52/CMD53 to function 1 go to
///   the part as SdioTransfer, its SdioInterrupt drives DAT1.
/// - EN and Time are bridge-level on both chips (no esp32sim
///   callback): EnDrive holds the guest, EnLevel broadcasts,
///   release reboots as from power-on; TimeGrant bounds how
///   far the run loop lets guest time advance, TimeWaiting
///   tells a holder its grant is used up (see main.rs).
/// - Analog is part -> chip only in PART_ABI (AnalogDrive /
///   AnalogWave onto an ADC pad); there is no DAC channel in
///   the proto, so nothing routes chip -> part here.
pub mod channels {
    use super::*;
    use std::collections::{HashMap, HashSet};

    /// EN line state: open-drain, low while any claimant holds
    /// it. `apply` returns the new line level on a transition.
    #[derive(Default)]
    pub struct EnLine {
        holders: HashSet<usize>,
    }

    impl EnLine {
        pub fn held(&self) -> bool {
            !self.holders.is_empty()
        }
        pub fn apply(&mut self, part: usize, level: bool) -> Option<bool> {
            let was = self.held();
            if level {
                self.holders.remove(&part);
            } else {
                self.holders.insert(part);
            }
            let now = self.held();
            (was != now).then_some(!now)
        }
    }

    /// Which claimed SPI device a selected-CS mask names.
    /// `None` = nobody claimed a selected pad (undriven MISO);
    /// `Err` = several claimed pads selected at once, which
    /// PART_ABI.md also answers as an undriven bus.
    #[cfg(test)]
    pub fn spi_route(cs_mask: u64, claims: &[(usize, u32)]) -> Result<Option<usize>, Vec<usize>> {
        let hit: Vec<usize> = claims
            .iter()
            .filter(|(_, cs)| *cs < 64 && cs_mask & (1u64 << cs) != 0)
            .map(|(idx, _)| *idx)
            .collect();
        match hit.len() {
            0 => Ok(None),
            1 => Ok(Some(hit[0])),
            _ => Err(hit),
        }
    }

    /// AnalogDrive millivolts as volts, clamped to the 3.3 V
    /// rail (PART_ABI.md: above 3300 mV is taken as 3300).
    pub fn analog_volts(millivolts: u32) -> f32 {
        millivolts.min(3300) as f32 / 1000.0
    }

    /// Which controller a TwaiClaim resolves to, by the pads the
    /// firmware routed (proto TwaiClaim: the claim names pads
    /// from the chip's end, the firmware decides the controller).
    /// The RX pad must match; a named TX pad must be one the
    /// controller transmits on. None until the driver has run
    /// and routed the pads.
    pub fn twai_route(ports: &[esp_soc::TwaiPortState], claim: &TwaiClaim) -> Option<usize> {
        ports
            .iter()
            .find(|p| {
                p.rx_pin.map(u32::from) == claim.rx_pin
                    && claim
                        .tx_pin
                        .is_none_or(|tx| tx < 64 && p.tx_pins & (1u64 << tx) != 0)
            })
            .map(|p| p.port)
    }

    /// A modelled frame as the proto carries it.
    pub fn can_frame_to_proto(frame: &esp_periph::CanFrame) -> CanFrame {
        CanFrame {
            id: frame.id,
            extended: frame.extended,
            remote: frame.remote,
            fd: false,
            brs: false,
            esi: false,
            data: frame.data.clone(),
            dlc: u32::from(frame.dlc),
        }
    }

    /// A proto frame for the classic controller. An FD frame is
    /// a bus error to it (proto TwaiRx), reported as Err so the
    /// caller injects the error, not the frame. Data past 8
    /// bytes truncates to the classic buffer; dlc 0 means the
    /// data length (proto CanFrame).
    pub fn proto_to_can_frame(frame: &CanFrame) -> Result<esp_periph::CanFrame, &'static str> {
        if frame.fd {
            return Err("FD frame to a classic TWAI controller");
        }
        let dlc = if frame.dlc == 0 {
            frame.data.len().min(15) as u8
        } else {
            frame.dlc.min(15) as u8
        };
        Ok(esp_periph::CanFrame {
            id: if frame.extended {
                frame.id & 0x1fff_ffff
            } else {
                frame.id & 0x7ff
            },
            extended: frame.extended,
            remote: frame.remote,
            dlc,
            data: if frame.remote {
                Vec::new()
            } else {
                frame.data.iter().take(8).copied().collect()
            },
        })
    }

    /// Why a claim kind cannot route on this chip, or None when
    /// it routes. Logged at board load for every gated claim —
    /// a part whose channel is gated still loads and its other
    /// claims work; its gated messages are dropped and said
    /// once, never silently (main.rs poll handling).
    pub fn gate_reason(chip: &str, kind: &str) -> Option<&'static str> {
        match kind {
            "csi" if chip != "esp32p4" => {
                Some("this chip has no MIPI CSI host (the P4 host model is patch 0016)")
            }
            // The S3 carries HINF/SLCHOST/SLC (patch 0022); the
            // P4 has no SDIO slave at all (SDMMC host only), so
            // the claim is gated there as CSI is gated on the S3.
            "sdio-host" if chip != "esp32s3" => Some(
                "this chip has no SDIO slave controller (SDMMC host only; the S3 slave model is patch 0022)",
            ),
            _ => None,
        }
    }

    /// Largest assembled camera frame kept (audit high 7).
    /// Legit frames: 1280x800 RGB565 is 2 MiB, 1920x1080
    /// raw10-in-u16 is ~4 MiB. Pieces past the cap drop the
    /// whole in-progress frame (named once by the caller) and
    /// the rest of that frame's pieces are discarded until
    /// its end_of_frame, so a part that never ends a frame
    /// cannot grow host memory without bound.
    pub const MAX_CAM_FRAME_BYTES: usize = 32 << 20;
    /// Assembled frames waiting per receiver; past this the
    /// oldest drops (a camera's backlog is latency).
    const MAX_CAM_FRAMES: usize = 4;
    /// UartRx backlog cap: the proto's own number — past a
    /// 64 KiB backlog the firmware has not taken, bytes drop
    /// as a receiver nobody reads overflows.
    pub const MAX_UART_RX_BYTES: usize = 64 * 1024;

    /// One receiver's camera frame assembly (DVP or CSI).
    #[derive(Default)]
    pub struct CamAssembler {
        pieces: Vec<u8>,
        frames: VecDeque<(u32, u32, Arc<Vec<u8>>)>,
        /// Dropping the rest of an over-cap frame.
        discarding: bool,
    }

    impl CamAssembler {
        /// Feed one piece. Returns false when the piece pushed
        /// the frame over the cap and the frame was dropped
        /// whole (the caller names it once).
        pub fn push(&mut self, frame: &CamFrame) -> bool {
            if self.discarding {
                if frame.end_of_frame {
                    self.discarding = false;
                }
                return true;
            }
            if self.pieces.len().saturating_add(frame.data.len()) > MAX_CAM_FRAME_BYTES {
                self.pieces.clear();
                self.pieces.shrink_to_fit();
                self.discarding = !frame.end_of_frame;
                return false;
            }
            self.pieces.extend_from_slice(&frame.data);
            if frame.end_of_frame
                && (frame.width == 0
                    || frame.height == 0
                    || frame.width > 16_384
                    || frame.height > 16_384
                    || (frame.width as u64) * (frame.height as u64) > 64_000_000)
            {
                // Implausible sensor geometry (audit medium
                // 20): drop the assembled frame whole. Byte
                // count is not checked against geometry — a
                // JPEG frame is legitimately smaller.
                self.pieces.clear();
                return false;
            }
            if frame.end_of_frame {
                let data = Arc::new(std::mem::take(&mut self.pieces));
                if self.frames.len() >= MAX_CAM_FRAMES {
                    self.frames.pop_front();
                }
                self.frames.push_back((frame.width, frame.height, data));
            }
            true
        }

        pub fn pop(&mut self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
            self.frames.pop_front()
        }
    }

    /// Queue UartRx data in <=128-byte chunks under the
    /// backlog cap; returns the bytes dropped past the cap.
    pub fn push_uart_rx(
        queue: &mut VecDeque<(u8, u32, Vec<u8>)>,
        pin: u8,
        baud: u32,
        data: &[u8],
    ) -> usize {
        let mut queued: usize = queue.iter().map(|(_, _, d)| d.len()).sum();
        let mut dropped = 0;
        for chunk in data.chunks(128) {
            if queued + chunk.len() > MAX_UART_RX_BYTES {
                dropped += chunk.len();
            } else {
                queued += chunk.len();
                queue.push_back((pin, baud, chunk.to_vec()));
            }
        }
        dropped
    }

    #[derive(Default)]
    struct Inner {
        /// UartRx bytes waiting for the board uart_rx callback:
        /// (chip RX pad, baud, data <=128).
        uart_rx: VecDeque<(u8, u32, Vec<u8>)>,
        /// Last baud the firmware programmed on each part's
        /// line, from its UartTx route; a UartRx needs it for
        /// esp32sim's framing check.
        uart_baud: HashMap<usize, u32>,
        logged: HashSet<&'static str>,
        /// DVP / CSI camera frame assembly (capped, audit
        /// high 7).
        cam: CamAssembler,
        csi: CamAssembler,
        /// DAT1 as the SDIO part last asserted it (SdioInterrupt).
        sdio_irq: Arc<std::sync::atomic::AtomicBool>,
    }

    /// Shared channel state the board models call into. One per
    /// board; clones share the router and queues.
    #[derive(Clone)]
    pub struct PartBoard {
        pub router: SharedRouter,
        cpu_hz: u64,
        inner: Arc<Mutex<Inner>>,
    }

    impl PartBoard {
        pub fn new(router: SharedRouter, cpu_hz: u64) -> Self {
            PartBoard {
                router,
                cpu_hz,
                inner: Arc::new(Mutex::new(Inner::default())),
            }
        }

        fn log_once(&self, key: &'static str, msg: String) {
            if self.inner.lock_poison().logged.insert(key) {
                eprintln!("[bridge] {msg}");
            }
        }

        pub fn uses_uart_pins(&self) -> bool {
            let r = self.router.lock_poison();
            // A pads wire needs the TX callback for UART
            // loopback even with no part on either pad.
            r.has_uart_claims() || !r.pad_wires.is_empty()
        }

        pub fn uses_spi_pins(&self) -> bool {
            self.router.lock_poison().has_spi_claims()
        }

        fn cycle_ns(&self, cycle: u64) -> u64 {
            ((cycle as u128 * 1_000_000_000) / self.cpu_hz.max(1) as u128) as u64
        }

        /// Chip transmitted a byte: hand it to every part on
        /// that TX pad as UartTx (shared line: each node; byte
        /// at a time, which the ABI allows), then poll each so
        /// its answer queues for uart_rx at once. A `pads`
        /// wire joining the TX pad to another pad queues the
        /// byte into that pad's receiver (UART loopback).
        pub fn uart_tx(&self, cycle: u64, route: esp_soc::uart::UartRoute, byte: u8) {
            let now_ns = self.cycle_ns(cycle);
            let (idxs, pad_targets) = {
                let r = self.router.lock_poison();
                let mut idxs: Vec<usize> = Vec::new();
                for pin in 0..64u32 {
                    if route.tx_pins & (1u64 << pin) != 0 {
                        for idx in r.uart_parts_on_tx(pin) {
                            if !idxs.contains(&idx) {
                                idxs.push(idx);
                            }
                        }
                    }
                }
                let mut targets: Vec<u32> = Vec::new();
                for group in r.pad_groups() {
                    if group.iter().any(|pin| route.tx_pins & (1u64 << pin) != 0) {
                        for pin in group {
                            if route.tx_pins & (1u64 << pin) == 0 && !targets.contains(&pin) {
                                targets.push(pin);
                            }
                        }
                    }
                }
                (idxs, targets)
            };
            if let Some(baud) = route.baud {
                let mut inner = self.inner.lock_poison();
                for idx in &idxs {
                    inner.uart_baud.insert(*idx, baud);
                }
                for pin in &pad_targets {
                    if let Ok(pin8) = u8::try_from(*pin) {
                        push_uart_rx(&mut inner.uart_rx, pin8, baud, &[byte]);
                    }
                }
            } else if !pad_targets.is_empty() {
                self.log_once(
                    "pads-uart-no-baud",
                    "pads wire: UART byte dropped, baud unknown".into(),
                );
            }
            if idxs.is_empty() {
                return;
            }
            self.log_once(
                "uart-tx-routed",
                format!(
                    "UART{} TX routed to {} part(s) (baud {:?})",
                    route.port,
                    idxs.len(),
                    route.baud
                ),
            );
            for idx in idxs {
                let msgs = {
                    let mut r = self.router.lock_poison();
                    r.parts[idx].on_message(&EmulatorMessage {
                        sim_time_ns: now_ns,
                        payload: Some(emulator_message::Payload::UartTx(UartTx {
                            port: route.port as u32,
                            data: vec![byte],
                        })),
                    });
                    r.parts[idx].poll(now_ns)
                };
                for msg in msgs {
                    self.queue_poll_message(idx, msg);
                }
            }
        }

        /// Device-to-chip bytes for esp32sim's uart_rx callback.
        pub fn uart_rx(&self) -> Vec<esp_soc::uart::UartInput> {
            self.inner
                .lock_poison()
                .uart_rx
                .drain(..)
                .map(|(pin, baud, data)| esp_soc::uart::UartInput::new(pin, baud, data))
                .collect()
        }

        /// A poll message from a part that the run loop does not
        /// schedule itself (UartRx, I2cSwitchState). Returns
        /// true when consumed.
        pub fn queue_poll_message(&self, part: usize, msg: EmulatorMessage) -> bool {
            match msg.payload {
                Some(emulator_message::Payload::UartRx(rx)) => {
                    self.queue_uart_rx(part, &rx.data);
                    true
                }
                Some(emulator_message::Payload::I2cSwitchState(st)) => {
                    self.router.lock_poison().apply_switch_state(part, st.open);
                    true
                }
                _ => false,
            }
        }

        pub fn queue_uart_rx(&self, part: usize, data: &[u8]) {
            let (claim, hearers) = {
                let r = self.router.lock_poison();
                (r.uart_claim(part), r.uart_hearers(part))
            };
            let Some((_, rx_pin)) = claim else {
                self.log_once(
                    "uart-rx-unclaimed",
                    "UartRx from a part with no UartClaim dropped".into(),
                );
                return;
            };
            // Other consumers that hear this line get the bytes
            // as UartTx (<=128-byte pieces), whether or not the
            // chip side takes them (proto UartRx). Their poll
            // answers are captured pending for the run loop.
            if !hearers.is_empty() {
                let mut r = self.router.lock_poison();
                for hearer in hearers {
                    for chunk in data.chunks(128) {
                        r.deliver(
                            hearer,
                            EmulatorMessage {
                                sim_time_ns: 0,
                                payload: Some(emulator_message::Payload::UartTx(UartTx {
                                    // The port the hearer's line is
                                    // on is not tracked per hearer;
                                    // the field is for logs (proto).
                                    port: 0,
                                    data: chunk.to_vec(),
                                })),
                            },
                        );
                    }
                }
            }
            if rx_pin >= esp_parts_host::MAX_GPIO_PIN {
                return; // a line between parts: chip hears nothing
            }
            let baud = self.inner.lock_poison().uart_baud.get(&part).copied();
            let Some(baud) = baud else {
                // No TX seen on this line yet, so the firmware's
                // baud is unknown; bytes sent before the driver
                // puts a UART on the pads go nowhere (PART_ABI).
                self.log_once(
                    "uart-rx-no-baud",
                    "UartRx before any UartTx on the line dropped (baud unknown)".into(),
                );
                return;
            };
            let dropped = {
                let mut inner = self.inner.lock_poison();
                match u8::try_from(rx_pin) {
                    Ok(pin) => push_uart_rx(&mut inner.uart_rx, pin, baud, data),
                    Err(_) => data.len(),
                }
            };
            if dropped > 0 {
                self.log_once(
                    "uart-rx-backlog",
                    format!(
                        "UartRx backlog over {MAX_UART_RX_BYTES} bytes: excess dropped (further drops not logged)"
                    ),
                );
            }
        }

        /// One GP-SPI transfer with pin routes (S3). CS semantics
        /// from the selected-CS mask: several distinct claimed
        /// selects at once, or none, is an undriven bus; one
        /// select runs its chain (proto SpiClaim) in the router.
        /// Replies pad/truncate to rx_len with 0xFF; ack=false
        /// is an undriven MISO.
        pub fn spi_transfer_pins(
            &self,
            host: u8,
            pins: esp_soc::board::SpiPins,
            tx: &[u8],
            rx_len: usize,
        ) -> Vec<u8> {
            let rx_len = rx_len.min(crate::MAX_SPI_RX_BYTES);
            let undriven = vec![0xFF; rx_len];
            let mut r = self.router.lock_poison();
            let mut selected: Vec<u32> = Vec::new();
            for part in &r.parts {
                for claim in &part.claims {
                    if let Some(claim::What::Spi(spi)) = &claim.what {
                        if let Some(cs) = spi.cs_pin {
                            if cs < 64 && pins.cs & (1u64 << cs) != 0 && !selected.contains(&cs) {
                                selected.push(cs);
                            }
                        }
                    }
                }
            }
            let cs = match selected.len() {
                0 => return undriven,
                1 => selected[0],
                n => {
                    drop(r);
                    self.log_once(
                        "spi-multi-cs",
                        format!(
                            "SPI transfer selects {n} claimed chip selects at once; answered undriven"
                        ),
                    );
                    return undriven;
                }
            };
            let template = SpiTransfer {
                bus: host as u32,
                // esp32sim's SpiPins carries pads, not the CS
                // slot or pin levels; the claim already routed
                // the transfer, and parts that need D/C read
                // it from on_pins. Recorded honestly as 0.
                cs_slot: 0,
                tx: tx.to_vec(),
                rx_len: rx_len as u32,
                pin_levels: 0,
                ..Default::default()
            };
            let correlation = CORRELATION.fetch_add(64, std::sync::atomic::Ordering::SeqCst);
            match r.spi_transfer(cs, template, correlation) {
                Ok(Some(reply)) if reply.ack => {
                    let mut data = reply.data;
                    data.resize(rx_len, 0xFF);
                    data.truncate(rx_len);
                    data
                }
                Ok(_) => undriven,
                Err(e) => {
                    drop(r);
                    eprintln!("[bridge] SPI part failed answering transfer: {e}");
                    undriven
                }
            }
        }

        /// A CamFrame piece from the DVP or CSI claimant:
        /// assembled until end_of_frame, then queued for that
        /// receiver's next pull (`camera_frame` / `csi_frame`).
        /// At most four wait per receiver; past that the oldest
        /// drops (a camera's backlog is latency, per the proto).
        /// An assembled frame over the cap drops whole, said
        /// once (audit high 7). A frame from a part with
        /// neither claim is dropped and said once.
        pub fn queue_cam_frame(&self, part: usize, frame: &CamFrame) {
            let (dvp, csi) = {
                let r = self.router.lock_poison();
                (r.dvp_part() == Some(part), r.csi_part() == Some(part))
            };
            if !dvp && !csi {
                self.log_once(
                    "camframe-unclaimed",
                    "CamFrame from a part with no DvpClaim or CsiClaim dropped".into(),
                );
                return;
            }
            let kept = {
                let mut inner = self.inner.lock_poison();
                if csi {
                    inner.csi.push(frame)
                } else {
                    inner.cam.push(frame)
                }
            };
            if !kept {
                self.log_once(
                    "camframe-oversize",
                    format!(
                        "CamFrame from part {part} over {MAX_CAM_FRAME_BYTES} bytes                          assembled: frame dropped whole (further drops not logged)"
                    ),
                );
            }
        }

        /// The next assembled camera frame for the receiver, if
        /// the sensor part has sent one.
        pub fn camera_frame(&self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
            self.inner.lock_poison().cam.pop()
        }

        /// The next assembled CSI frame for the bridge's DW-GDMA
        /// pull, if the sensor part has sent one.
        pub fn csi_frame(&self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
            self.inner.lock_poison().csi.pop()
        }

        /// The SDIO function device for the board's sdio claimant
        /// (exclusive), fresh per guest reset; `slot` is the host
        /// slot it sits on, named in each SdioTransfer.
        pub fn sdio_device(&self, slot: u32) -> Option<Box<dyn esp_periph::sdmmc::SdDevice>> {
            let idx = self
                .router
                .lock_poison()
                .parts_with("sdio")
                .into_iter()
                .next()?;
            let irq = self.inner.lock_poison().sdio_irq.clone();
            Some(Box::new(PartSdioDevice::new(
                self.router.clone(),
                idx,
                slot,
                irq,
            )))
        }

        /// An SdioInterrupt poll message from the sdio claimant:
        /// DAT1 asserted or released. Returns false when the part
        /// holds no SdioClaim.
        pub fn set_sdio_irq(&self, part: usize, asserted: bool) -> bool {
            let holds = self.router.lock_poison().parts_with("sdio").contains(&part);
            if holds {
                self.inner
                    .lock_poison()
                    .sdio_irq
                    .store(asserted, std::sync::atomic::Ordering::SeqCst);
            }
            holds
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn en_line_is_open_drain() {
            let mut en = EnLine::default();
            assert_eq!(en.apply(0, false), Some(false), "first holder pulls low");
            assert_eq!(en.apply(1, false), None, "second holder: still low");
            assert_eq!(en.apply(0, true), None, "one lets go, other holds");
            assert!(en.held());
            assert_eq!(en.apply(1, true), Some(true), "last holder releases");
            assert_eq!(en.apply(1, true), None, "letting go again is nothing");
        }

        #[test]
        fn spi_route_by_selected_cs() {
            let claims = [(0usize, 7u32), (1, 15)];
            assert_eq!(spi_route(1 << 7, &claims), Ok(Some(0)));
            assert_eq!(spi_route(1 << 15, &claims), Ok(Some(1)));
            assert_eq!(spi_route(1 << 9, &claims), Ok(None), "unclaimed CS");
            assert_eq!(spi_route(0, &claims), Ok(None), "no CS selected");
            assert!(spi_route((1 << 7) | (1 << 15), &claims).is_err());
        }

        #[test]
        fn gate_table_routes_and_gates_by_chip() {
            // Routed on both chips after patches 0010 + 0015 (TWAI)
            // + 0017 (USB host queue, port 0).
            for kind in [
                "uart",
                "spi",
                "i2s",
                "time",
                "en",
                "i2c",
                "gpio",
                "twai",
                "usb-host",
                "spi-master",
                "sdio",
            ] {
                assert_eq!(gate_reason("esp32s3", kind), None, "{kind} s3");
                assert_eq!(gate_reason("esp32p4", kind), None, "{kind} p4");
            }
            // SDIO host routes on the S3 (patch 0022 slave
            // model), gated on the P4, which has no SDIO slave.
            assert_eq!(gate_reason("esp32s3", "sdio-host"), None);
            assert!(gate_reason("esp32p4", "sdio-host").is_some());
            // CSI routes on the P4 (patch 0016 host model), gated on S3.
            assert_eq!(gate_reason("esp32p4", "csi"), None);
            assert!(gate_reason("esp32s3", "csi").is_some());
            // DVP routes on both chips (S3 LCD_CAM; P4 LCD_CAM
            // receiver is patch 0019).
            assert_eq!(gate_reason("esp32s3", "dvp"), None);
            assert_eq!(gate_reason("esp32p4", "dvp"), None);
            assert_eq!(gate_reason("esp32s3", "analog"), None);
            assert_eq!(gate_reason("esp32p4", "analog"), None);
        }

        #[test]
        fn twai_claim_resolves_by_routed_pads() {
            let ports = [
                esp_soc::TwaiPortState {
                    port: 0,
                    online: true,
                    listen_only: false,
                    bitrate: 500_000,
                    tx_pins: 1 << 4,
                    rx_pin: Some(5),
                },
                esp_soc::TwaiPortState {
                    port: 1,
                    online: false,
                    listen_only: false,
                    bitrate: 0,
                    tx_pins: 0,
                    rx_pin: None,
                },
            ];
            let claim = TwaiClaim {
                tx_pin: Some(4),
                rx_pin: Some(5),
                silent: false,
            };
            assert_eq!(twai_route(&ports, &claim), Some(0));
            // Listen-only claim (no TX pad) resolves on RX alone.
            assert_eq!(
                twai_route(
                    &ports,
                    &TwaiClaim {
                        tx_pin: None,
                        ..claim
                    }
                ),
                Some(0)
            );
            // Pads the firmware has not routed select nothing.
            assert_eq!(
                twai_route(
                    &ports,
                    &TwaiClaim {
                        tx_pin: Some(6),
                        rx_pin: Some(5),
                        silent: false,
                    }
                ),
                None,
                "TX pad not routed from this controller"
            );
            assert_eq!(
                twai_route(
                    &ports,
                    &TwaiClaim {
                        tx_pin: Some(4),
                        rx_pin: Some(7),
                        silent: false,
                    }
                ),
                None
            );
        }

        #[test]
        fn can_frame_conversion_round_trips_and_refuses_fd() {
            let frame = esp_periph::CanFrame {
                id: 0x7e8,
                extended: false,
                remote: false,
                dlc: 8,
                data: vec![4, 0x41, 0x0c, 0x2e, 0xe0, 0, 0, 0],
            };
            assert_eq!(
                proto_to_can_frame(&can_frame_to_proto(&frame)).unwrap(),
                frame
            );
            let fd = CanFrame {
                fd: true,
                data: vec![0; 12],
                ..can_frame_to_proto(&frame)
            };
            assert!(proto_to_can_frame(&fd).is_err(), "FD is a bus error here");
            // dlc 0 takes the data length; remote carries no data.
            let remote = CanFrame {
                remote: true,
                dlc: 0,
                data: vec![1, 2],
                ..can_frame_to_proto(&frame)
            };
            let got = proto_to_can_frame(&remote).unwrap();
            assert_eq!((got.dlc, got.data.len()), (2, 0));
        }

        fn cam_piece(data: Vec<u8>, end_of_frame: bool) -> CamFrame {
            CamFrame {
                data,
                end_of_frame,
                width: 4,
                height: 2,
                ..Default::default()
            }
        }

        /// Audit high 7: pieces without end_of_frame cannot
        /// grow without bound; the over-cap frame drops whole,
        /// its remaining pieces are discarded, and the next
        /// well-formed frame assembles normally.
        #[test]
        fn cam_assembler_caps_pieces_without_end_of_frame() {
            let mut a = CamAssembler::default();
            let piece = vec![0u8; 1 << 20];
            let mut kept = true;
            for _ in 0..40 {
                kept = a.push(&cam_piece(piece.clone(), false));
                if !kept {
                    break;
                }
            }
            assert!(!kept, "over-cap frame must drop");
            assert!(a.pop().is_none(), "dropped frame never queues");
            // Rest of the dropped frame is discarded, even a
            // piece that would fit on its own.
            assert!(a.push(&cam_piece(vec![1, 2, 3], false)));
            assert!(a.push(&cam_piece(vec![4], true)));
            assert!(a.pop().is_none());
            // Next frame assembles and queues.
            assert!(a.push(&cam_piece(vec![9, 9], false)));
            assert!(a.push(&cam_piece(vec![8], true)));
            let (w, h, data) = a.pop().unwrap();
            assert_eq!((w, h, &data[..]), (4, 2, &[9, 9, 8][..]));
            // Frame queue stays at four, oldest dropping.
            for i in 0..6u8 {
                assert!(a.push(&cam_piece(vec![i], true)));
            }
            let mut got = Vec::new();
            while let Some((_, _, d)) = a.pop() {
                got.push(d[0]);
            }
            assert_eq!(got, vec![2, 3, 4, 5]);
        }

        /// Audit high 7 / proto: UartRx backlog caps at 64 KiB.
        #[test]
        fn uart_rx_backlog_capped() {
            let mut q: VecDeque<(u8, u32, Vec<u8>)> = VecDeque::new();
            assert_eq!(push_uart_rx(&mut q, 5, 115200, &[7u8; 1000]), 0);
            let dropped = push_uart_rx(&mut q, 5, 115200, &vec![7u8; MAX_UART_RX_BYTES]);
            assert!(dropped > 0);
            let queued: usize = q.iter().map(|(_, _, d)| d.len()).sum();
            assert!(queued <= MAX_UART_RX_BYTES, "{queued}");
            assert!(q.iter().all(|(_, _, d)| d.len() <= 128));
        }

        #[test]
        fn cam_geometry_and_guest_alloc_caps() {
            // Audit medium 20.
            let mut a = CamAssembler::default();
            let mut bad = cam_piece(vec![1, 2, 3], true);
            bad.width = u32::MAX;
            assert!(!a.push(&bad), "implausible geometry drops whole");
            assert!(a.pop().is_none());
            assert!(a.push(&cam_piece(vec![9], true)), "next frame fine");
            assert!(a.pop().is_some());

            // SDIO: guest-written block size clamps, CMD53
            // total over the cap is a range error, not a
            // multi-megabyte reply resize.
            let router: SharedRouter = Arc::new(Mutex::new(Router::default()));
            let mut sdio = PartSdioDevice::new(
                router.clone(),
                0,
                1,
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
            );
            sdio.cccr_write(0x110, 0xff);
            sdio.cccr_write(0x111, 0xff);
            assert_eq!(sdio.blksz[1], MAX_SDIO_BLOCK_SIZE);
            // CMD53 read, func 1, block mode, max count 511:
            // the clamped block size bounds the total under
            // the cap (511*2048 < 1 MiB), where the unclamped
            // 0xffff block size resized replies to ~33 MiB.
            let arg = (1 << 28) | (1 << 27) | 511;
            assert_eq!(sdio.cmd53(arg), R5_TRN);
            assert!(sdio.xfer.as_ref().unwrap().total <= MAX_SDIO_TRANSFER_BYTES);

            // I2C write assembly NACKs past the cap.
            let mut dev = PartI2cDevice::new(router, 0x5d, (8, 7));
            for _ in 0..MAX_I2C_WRITE_BYTES {
                assert!(<PartI2cDevice as esp_periph::i2c::I2cDevice>::write(
                    &mut dev, 0
                ));
            }
            assert!(!<PartI2cDevice as esp_periph::i2c::I2cDevice>::write(
                &mut dev, 0
            ));
        }

        #[test]
        fn pads_wire_loops_uart_back_and_i2c_nacks_unrouted() {
            // part-links board: UART1 TX GPIO17 joined to RX
            // GPIO16 by a pads wire, no part on either pad.
            let router: SharedRouter = Arc::new(Mutex::new(Router::default()));
            router
                .lock_poison()
                .set_wires(Vec::new(), vec![(17, 16)])
                .unwrap();
            let board = PartBoard::new(router.clone(), 240_000_000);
            assert!(board.uses_uart_pins(), "pads wire needs the TX callback");
            board.uart_tx(
                0,
                esp_soc::uart::UartRoute::new(1, 1 << 17, Some(16), Some(115200)),
                b'x',
            );
            let rx = board.uart_rx();
            assert_eq!(rx.len(), 1);
            assert_eq!(
                (rx[0].pin, rx[0].baud, &rx[0].data[..]),
                (16, 115200, &b"x"[..])
            );
            // An address nobody routes to NACKs at start (a
            // device behind a closed switch channel likewise,
            // resolved in the router).
            let mut dev = PartI2cDevice::new(router, 0x44, (6, 5));
            assert!(!<PartI2cDevice as esp_periph::i2c::I2cDevice>::start(
                &mut dev, false
            ));
        }

        #[test]
        fn analog_volts_clamp_to_rail() {
            assert_eq!(analog_volts(1650), 1.65);
            assert_eq!(analog_volts(0), 0.0);
            assert_eq!(analog_volts(5000), 3.3);
        }
    }
}
