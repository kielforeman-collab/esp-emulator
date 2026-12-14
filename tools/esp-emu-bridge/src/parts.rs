//! Phase 1b bridge glue: board parts (esp-parts-host) wired to
//! esp32sim. I2C parts attach as byte-level `I2cDevice`s whose
//! transactions are assembled and handed to `part_on_bus`;
//! touch input goes to the board's `touch` part via
//! `part_on_input`; parts are polled each run chunk and their
//! GpioDrive/PulseDrive messages drive chip GPIO inputs.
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
