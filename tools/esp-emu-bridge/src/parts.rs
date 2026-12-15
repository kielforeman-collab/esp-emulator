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

use esp_parts_host::proto::*;
use esp_parts_host::Router;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub type SharedRouter = Arc<Mutex<Router>>;

const READ_CHUNK: u32 = 64;
static CORRELATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Byte-level adapter: one claimed I2C address of one part.
pub struct PartI2cDevice {
    router: SharedRouter,
    part: usize,
    addr: u32,
    write: Vec<u8>,
    read_buf: VecDeque<u8>,
    read_started: bool,
    dispatched_write: bool,
}

impl PartI2cDevice {
    pub fn new(router: SharedRouter, part: usize, addr: u32) -> Self {
        PartI2cDevice {
            router,
            part,
            addr,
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
        let mut router = self.router.lock().unwrap();
        let part = router.parts.get_mut(self.part)?;
        match part.on_bus(&req) {
            Ok(reply) => Some(reply),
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
        }
        true
    }
    fn write(&mut self, b: u8) -> bool {
        self.write.push(b);
        true
    }
    fn read(&mut self) -> u8 {
        if self.read_buf.is_empty() {
            let continues = self.read_started;
            self.read_started = true;
            self.dispatched_write = true;
            match self.dispatch(READ_CHUNK, continues) {
                Some(reply) if reply.ack => self.read_buf.extend(reply.data),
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
    }
}

/// I2C devices for every I2C claim on the board, attached on
/// both esp32sim buses (bus index is what the peripheral sees;
/// pads named in the claim are the board's wiring fact).
pub fn i2c_devices(router: &SharedRouter) -> Vec<(u8, u8, Box<dyn esp_periph::i2c::I2cDevice>)> {
    let mut out: Vec<(u8, u8, Box<dyn esp_periph::i2c::I2cDevice>)> = Vec::new();
    let claims: Vec<(usize, u32)> = {
        let r = router.lock().unwrap();
        r.parts
            .iter()
            .enumerate()
            .flat_map(|(i, p)| {
                p.claims.iter().filter_map(move |c| match &c.what {
                    Some(claim::What::I2c(i2c)) => Some((i, i2c.addr)),
                    _ => None,
                })
            })
            .collect()
    };
    for (part, addr) in claims {
        for bus in [0u8, 1] {
            out.push((
                bus,
                addr as u8,
                Box::new(PartI2cDevice::new(router.clone(), part, addr)),
            ));
        }
    }
    out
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
///   (`gate_reason`): CSI on S3 (no CSI host there), SDIO device
///   (no SocBus attach for an SDIO
///   function; the SDMMC model answers SD cards, CMD52/53 are
///   not offered to a part), SDIO host (no SDIO slave
///   controller model).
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
            "sdio" => Some("no SocBus attach for an SDIO function; the SDMMC model answers SD cards and does not offer CMD52/53 to a part"),
            "sdio-host" => Some("esp32sim has no SDIO slave controller model"),
            _ => None,
        }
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
        /// Assembled camera frames waiting for the receiver's
        /// next pull, and the pieces of the frame being built.
        cam_frames: VecDeque<(u32, u32, Arc<Vec<u8>>)>,
        cam_pieces: Vec<u8>,
        /// The CSI claimant's assembled frames, likewise.
        csi_frames: VecDeque<(u32, u32, Arc<Vec<u8>>)>,
        csi_pieces: Vec<u8>,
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
            if self.inner.lock().unwrap().logged.insert(key) {
                eprintln!("[bridge] {msg}");
            }
        }

        pub fn uses_uart_pins(&self) -> bool {
            self.router.lock().unwrap().has_uart_claims()
        }

        pub fn uses_spi_pins(&self) -> bool {
            self.router.lock().unwrap().has_spi_claims()
        }

        fn cycle_ns(&self, cycle: u64) -> u64 {
            ((cycle as u128 * 1_000_000_000) / self.cpu_hz.max(1) as u128) as u64
        }

        /// Chip transmitted a byte: hand it to the part claiming
        /// that TX pad as UartTx (<=128-byte pieces; byte-at-a-
        /// time here, which the ABI allows — a frame may arrive
        /// in pieces), then poll that part so its answer queues
        /// for uart_rx at once.
        pub fn uart_tx(&self, cycle: u64, route: esp_soc::uart::UartRoute, byte: u8) {
            let now_ns = self.cycle_ns(cycle);
            let r = self.router.lock().unwrap();
            let Some(idx) = (0..64u32).find_map(|pin| {
                (route.tx_pins & (1u64 << pin) != 0)
                    .then(|| r.uart_part(pin))
                    .flatten()
            }) else {
                return; // nobody claimed this pad: reaches no device
            };
            if let Some(baud) = route.baud {
                self.inner.lock().unwrap().uart_baud.insert(idx, baud);
            }
            let part_name = r.parts[idx].board_name.clone();
            drop(r);
            self.log_once(
                "uart-tx-routed",
                format!(
                    "UART{} TX routed to part {part_name} (baud {:?})",
                    route.port, route.baud
                ),
            );
            let mut r = self.router.lock().unwrap();
            r.parts[idx].on_message(&EmulatorMessage {
                sim_time_ns: now_ns,
                payload: Some(emulator_message::Payload::UartTx(UartTx {
                    port: route.port as u32,
                    data: vec![byte],
                })),
            });
            let msgs = r.parts[idx].poll(now_ns);
            drop(r);
            for msg in msgs {
                self.queue_poll_message(idx, msg);
            }
        }

        /// Device-to-chip bytes for esp32sim's uart_rx callback.
        pub fn uart_rx(&self) -> Vec<esp_soc::uart::UartInput> {
            self.inner
                .lock()
                .unwrap()
                .uart_rx
                .drain(..)
                .map(|(pin, baud, data)| esp_soc::uart::UartInput::new(pin, baud, data))
                .collect()
        }

        /// A poll message from a part that the run loop does not
        /// schedule itself (UartRx). Returns true when consumed.
        pub fn queue_poll_message(&self, part: usize, msg: EmulatorMessage) -> bool {
            match msg.payload {
                Some(emulator_message::Payload::UartRx(rx)) => {
                    self.queue_uart_rx(part, &rx.data);
                    true
                }
                _ => false,
            }
        }

        pub fn queue_uart_rx(&self, part: usize, data: &[u8]) {
            let claim = self.router.lock().unwrap().uart_claim(part);
            let Some((_, rx_pin)) = claim else {
                self.log_once(
                    "uart-rx-unclaimed",
                    "UartRx from a part with no UartClaim dropped".into(),
                );
                return;
            };
            let baud = self.inner.lock().unwrap().uart_baud.get(&part).copied();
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
            let mut inner = self.inner.lock().unwrap();
            for chunk in data.chunks(128) {
                inner
                    .uart_rx
                    .push_back((rx_pin as u8, baud, chunk.to_vec()));
            }
        }

        /// One GP-SPI transfer with pin routes (S3). CS semantics
        /// from the selected-CS mask; replies pad/truncate to
        /// rx_len with 0xFF, ack=false is an undriven MISO.
        pub fn spi_transfer_pins(
            &self,
            host: u8,
            pins: esp_soc::board::SpiPins,
            tx: &[u8],
            rx_len: usize,
        ) -> Vec<u8> {
            let undriven = vec![0xFF; rx_len];
            let r = self.router.lock().unwrap();
            let claims: Vec<(usize, u32)> = r
                .parts
                .iter()
                .enumerate()
                .flat_map(|(i, p)| {
                    p.claims.iter().filter_map(move |c| match &c.what {
                        Some(claim::What::Spi(s)) => s.cs_pin.map(|cs| (i, cs)),
                        _ => None,
                    })
                })
                .collect();
            let idx = match spi_route(pins.cs, &claims) {
                Ok(Some(idx)) => idx,
                Ok(None) => return undriven,
                Err(hit) => {
                    drop(r);
                    self.log_once(
                        "spi-multi-cs",
                        format!(
                            "SPI transfer selects {} claimed chip selects at once; answered undriven",
                            hit.len()
                        ),
                    );
                    return undriven;
                }
            };
            let req = BusRequest {
                correlation_id: CORRELATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
                op: Some(bus_request::Op::Spi(SpiTransfer {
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
                })),
            };
            let part_name = r.parts[idx].board_name.clone();
            drop(r);
            self.log_once(
                "spi-routed",
                format!("SPI{host} transfer routed to part {part_name} by chip select"),
            );
            let mut r = self.router.lock().unwrap();
            match r.parts[idx].on_bus_expect(&req, rx_len > 0) {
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
        /// A frame from a part with neither claim is dropped and
        /// said once.
        pub fn queue_cam_frame(&self, part: usize, frame: &CamFrame) {
            let (dvp, csi) = {
                let r = self.router.lock().unwrap();
                (r.dvp_part() == Some(part), r.csi_part() == Some(part))
            };
            if !dvp && !csi {
                self.log_once(
                    "camframe-unclaimed",
                    "CamFrame from a part with no DvpClaim or CsiClaim dropped".into(),
                );
                return;
            }
            let mut guard = self.inner.lock().unwrap();
            let inner = &mut *guard;
            let (pieces, frames) = if csi {
                (&mut inner.csi_pieces, &mut inner.csi_frames)
            } else {
                (&mut inner.cam_pieces, &mut inner.cam_frames)
            };
            pieces.extend_from_slice(&frame.data);
            if frame.end_of_frame {
                let data = Arc::new(std::mem::take(pieces));
                if frames.len() >= 4 {
                    frames.pop_front();
                }
                frames.push_back((frame.width, frame.height, data));
            }
        }

        /// The next assembled camera frame for the receiver, if
        /// the sensor part has sent one.
        pub fn camera_frame(&self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
            self.inner.lock().unwrap().cam_frames.pop_front()
        }

        /// The next assembled CSI frame for the bridge's DW-GDMA
        /// pull, if the sensor part has sent one.
        pub fn csi_frame(&self) -> Option<(u32, u32, Arc<Vec<u8>>)> {
            self.inner.lock().unwrap().csi_frames.pop_front()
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
                "uart", "spi", "i2s", "time", "en", "i2c", "gpio", "twai", "usb-host", "spi-master",
            ] {
                assert_eq!(gate_reason("esp32s3", kind), None, "{kind} s3");
                assert_eq!(gate_reason("esp32p4", kind), None, "{kind} p4");
            }
            // Gated on both, reason named.
            for kind in ["sdio", "sdio-host"] {
                assert!(gate_reason("esp32s3", kind).is_some(), "{kind} s3");
                assert!(gate_reason("esp32p4", kind).is_some(), "{kind} p4");
            }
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

        #[test]
        fn analog_volts_clamp_to_rail() {
            assert_eq!(analog_volts(1650), 1.65);
            assert_eq!(analog_volts(0), 0.0);
            assert_eq!(analog_volts(5000), 3.3);
        }
    }
}
