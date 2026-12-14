//! esp-parts-host — Phase 1b (docs/core-speed-plan.md): a `wasmi`
//! host for `PART_ABI` parts (`proto/PART_ABI.md`), so
//! `examples/parts/*.wasm` run unchanged behind the bridge.
//!
//! Slice 1 scope, honestly:
//! - Full export surface checked at load; ABI version refused if
//!   not 1; shared-buffer protocol exactly as PART_ABI.md states
//!   (host asks `part_buffer`/`part_buffer_len` before every use,
//!   never writes more than the buffer holds, a return longer
//!   than the buffer reads as 0, memory capped at 64 MiB).
//! - Claim router: I2C (address + pads), GPIO drive/watch, DSI
//!   virtual channel, LCD, SPI chip-select are routed; every
//!   other claim kind is parsed, recorded, and reported as
//!   unrouted (UART/analog/I2S/camera/USB/TWAI/SDIO/EN/time are
//!   later slices — the part still loads, its routed claims work).
//! - A trap or undecodable reply fails that part by name and it
//!   is not called again (PART_ABI.md "When a call fails"); the
//!   rest of the board keeps running. A bus transaction the
//!   failed part was answering returns an error to the caller —
//!   the bridge stops that transaction, it does not fake a reply.

pub mod board;

pub mod proto {
    #![allow(clippy::doc_overindented_list_items)]
    include!(concat!(env!("OUT_DIR"), "/esp_cosim.v1.rs"));
}

use prost::Message;
use proto::*;
use wasmi::{Engine, Linker, Memory, Module, Store, TypedFunc};

/// PART_ABI.md: the command-line host caps part memory at 64 MiB.
const MEMORY_CAP: usize = 64 << 20;
/// PART_ABI.md: `part_poll` is called again until 0, at most 256.
const POLL_MAX: usize = 256;

type Limiter = wasmi::StoreLimits;

type F0 = TypedFunc<(), i32>;
type F1 = TypedFunc<i32, ()>;
type F1r = TypedFunc<i32, i32>;
type FPins = TypedFunc<(i64, i64), ()>;
type FPoll = TypedFunc<i64, i32>;

/// One loaded part: its wasmi instance plus the claims it
/// registered. Calls follow PART_ABI.md order and failure rules.
pub struct Part {
    /// Board name (the key in board.json), for logs/control.
    pub board_name: String,
    /// Name from its Register, for logs.
    pub name: String,
    pub claims: Vec<Claim>,
    /// Claim kinds this slice records but does not route yet.
    pub unrouted: Vec<&'static str>,
    failed: Option<String>,
    store: Store<Limiter>,
    memory: Memory,
    f_buffer: F0,
    f_buffer_len: F0,
    f_configure: F1,
    f_register: F0,
    f_on_pins: FPins,
    f_on_bus: Option<F1r>,
    f_on_message: Option<F1>,
    f_poll: FPoll,
    f_on_input: F1,
    f_state: Option<F0>,
    f_render: Option<F0>,
}

impl Part {
    /// Load, check exports + ABI version, configure, register.
    /// `config` is the board's wiring for this part.
    pub fn load(board_name: &str, wasm: &[u8], config: &PartConfig) -> Result<Part, String> {
        let engine = Engine::default();
        let module = Module::new(&engine, wasm)
            .map_err(|e| format!("part {board_name}: bad wasm module: {e}"))?;
        let mut store = Store::new(
            &engine,
            wasmi::StoreLimitsBuilder::new()
                .memory_size(MEMORY_CAP)
                .build(),
        );
        store.limiter(|l| l as &mut dyn wasmi::ResourceLimiter);
        let linker = Linker::<Limiter>::new(&engine);
        let instance = linker
            .instantiate_and_start(&mut store, &module)
            .map_err(|e| format!("part {board_name}: instantiate failed: {e}"))?;
        let memory = instance
            .get_memory(&store, "memory")
            .ok_or_else(|| format!("part {board_name}: missing required export \"memory\""))?;
        let get = |store: &mut Store<Limiter>, name: &str| {
            instance
                .get_typed_func::<(), i32>(store, name)
                .map_err(|_| format!("part {board_name}: missing required export {name:?}"))
        };
        let f_abi = get(&mut store, "part_abi_version")?;
        let version = f_abi
            .call(&mut store, ())
            .map_err(|e| format!("part {board_name}: part_abi_version trapped: {e}"))?;
        if version != PartAbiVersion::Current as i32 {
            return Err(format!(
                "part {board_name}: PART_ABI version {version}, host implements {}",
                PartAbiVersion::Current as i32
            ));
        }
        let mut part = Part {
            board_name: board_name.to_string(),
            name: String::new(),
            claims: Vec::new(),
            unrouted: Vec::new(),
            failed: None,
            memory,
            f_buffer: get(&mut store, "part_buffer")?,
            f_buffer_len: get(&mut store, "part_buffer_len")?,
            f_configure: instance
                .get_typed_func::<i32, ()>(&mut store, "part_configure")
                .map_err(|_| {
                    format!("part {board_name}: missing required export \"part_configure\"")
                })?,
            f_register: get(&mut store, "part_register")?,
            f_on_pins: instance
                .get_typed_func::<(i64, i64), ()>(&mut store, "part_on_pins")
                .map_err(|_| {
                    format!("part {board_name}: missing required export \"part_on_pins\"")
                })?,
            f_on_bus: instance
                .get_typed_func::<i32, i32>(&mut store, "part_on_bus")
                .ok(),
            f_on_message: instance
                .get_typed_func::<i32, ()>(&mut store, "part_on_message")
                .ok(),
            f_poll: instance
                .get_typed_func::<i64, i32>(&mut store, "part_poll")
                .map_err(|_| format!("part {board_name}: missing required export \"part_poll\""))?,
            f_on_input: instance
                .get_typed_func::<i32, ()>(&mut store, "part_on_input")
                .map_err(|_| {
                    format!("part {board_name}: missing required export \"part_on_input\"")
                })?,
            f_state: instance
                .get_typed_func::<(), i32>(&mut store, "part_state")
                .ok(),
            f_render: instance
                .get_typed_func::<(), i32>(&mut store, "part_render")
                .ok(),
            store,
        };
        // configure -> register, in that order (PART_ABI.md).
        let cfg = config.encode_to_vec();
        if cfg.len() > part.buffer_len()? {
            return Err(format!(
                "part {board_name}: PartConfig ({} bytes) does not fit its {}-byte buffer; unregistered",
                cfg.len(),
                part.buffer_len()?
            ));
        }
        part.write_buffer(&cfg)?;
        part.call1(part.f_configure, cfg.len() as i32, "part_configure")?;
        let reg_bytes = part.call0_bytes(part.f_register, "part_register")?;
        if reg_bytes.is_empty() {
            return Err(format!("part {board_name}: part_register returned nothing"));
        }
        let register = Register::decode(&reg_bytes[..])
            .map_err(|e| format!("part {board_name}: Register does not decode: {e}"))?;
        if register.proto_version != ProtoVersion::Current as u32 {
            return Err(format!(
                "part {board_name}: proto_version {}, host implements {}",
                register.proto_version,
                ProtoVersion::Current as u32
            ));
        }
        part.name = register.name;
        part.claims = register.claims;
        // A part claiming a bus must export part_on_bus; a part
        // claiming a one-way channel must export part_on_message.
        for claim in &part.claims {
            match &claim.what {
                Some(claim::What::I2c(_)) | Some(claim::What::Spi(_))
                    if part.f_on_bus.is_none() =>
                {
                    return Err(format!(
                        "part {board_name}: claims a bus but does not export part_on_bus"
                    ));
                }
                Some(claim::What::Uart(_))
                | Some(claim::What::I2s(_))
                | Some(claim::What::Dvp(_))
                | Some(claim::What::Csi(_))
                | Some(claim::What::Dsi(_))
                | Some(claim::What::Lcd(_))
                | Some(claim::What::UsbHost(_))
                | Some(claim::What::Twai(_))
                    if part.f_on_message.is_none() =>
                {
                    return Err(format!(
                        "part {board_name}: claims a one-way channel but does not export part_on_message"
                    ));
                }
                _ => {}
            }
            if let Some(kind) = unrouted_kind(claim) {
                part.unrouted.push(kind);
            }
        }
        Ok(part)
    }

    pub fn failed(&self) -> Option<&str> {
        self.failed.as_deref()
    }

    fn fail(&mut self, what: &str, err: impl std::fmt::Display) -> String {
        let msg = format!(
            "part {} ({}) failed in {what}: {err}",
            self.board_name, self.name
        );
        if self.failed.is_none() {
            eprintln!("[parts-host] {msg}");
            self.failed = Some(msg.clone());
        }
        msg
    }

    fn buffer(&mut self) -> Result<(usize, usize), String> {
        let at = self
            .f_buffer
            .call(&mut self.store, ())
            .map_err(|e| self.fail("part_buffer", e))?;
        let len = self
            .f_buffer_len
            .call(&mut self.store, ())
            .map_err(|e| self.fail("part_buffer_len", e))?;
        if at < 0 || len < 0 {
            return Err(self.fail("part_buffer", "negative offset/length"));
        }
        Ok((at as usize, len as usize))
    }

    fn buffer_len(&mut self) -> Result<usize, String> {
        Ok(self.buffer()?.1)
    }

    fn write_buffer(&mut self, bytes: &[u8]) -> Result<(), String> {
        let (at, len) = self.buffer()?;
        if bytes.len() > len {
            return Err(format!(
                "part {}: {}-byte message does not fit its {len}-byte buffer",
                self.board_name,
                bytes.len()
            ));
        }
        self.memory
            .write(&mut self.store, at, bytes)
            .map_err(|e| self.fail("buffer write", e))
    }

    fn read_buffer(&mut self, n: i32) -> Result<Vec<u8>, String> {
        let (at, len) = self.buffer()?;
        // A return longer than the buffer reads as 0 (PART_ABI.md).
        if n <= 0 || n as usize > len {
            return Ok(Vec::new());
        }
        let mut out = vec![0u8; n as usize];
        self.memory
            .read(&self.store, at, &mut out)
            .map_err(|e| self.fail("buffer read", e))?;
        Ok(out)
    }

    fn call1(&mut self, f: F1, arg: i32, what: &str) -> Result<(), String> {
        if self.failed.is_some() {
            return Ok(());
        }
        f.call(&mut self.store, arg).map_err(|e| self.fail(what, e))
    }

    fn call0_bytes(&mut self, f: F0, what: &str) -> Result<Vec<u8>, String> {
        let n = f
            .call(&mut self.store, ())
            .map_err(|e| self.fail(what, e))?;
        self.read_buffer(n)
    }

    /// Handshake/reset/pin-change levels (whole word each time).
    pub fn on_pins(&mut self, levels: u64, now_ns: u64) {
        if self.failed.is_some() {
            return;
        }
        if let Err(e) = self
            .f_on_pins
            .call(&mut self.store, (levels as i64, now_ns as i64))
        {
            self.fail("part_on_pins", e);
        }
    }

    /// A bus transaction this part claimed. Error = the part
    /// failed answering; the caller must not fake a reply.
    pub fn on_bus(&mut self, request: &BusRequest) -> Result<BusReply, String> {
        if let Some(f) = &self.failed {
            return Err(f.clone());
        }
        let Some(f) = self.f_on_bus else {
            return Err(format!("part {} has no part_on_bus", self.board_name));
        };
        let bytes = request.encode_to_vec();
        self.write_buffer(&bytes)?;
        let n = f
            .call(&mut self.store, bytes.len() as i32)
            .map_err(|e| self.fail("part_on_bus", e))?;
        let reply_bytes = self.read_buffer(n)?;
        if reply_bytes.is_empty() {
            return Err(self.fail("part_on_bus", "returned nothing"));
        }
        BusReply::decode(&reply_bytes[..])
            .map_err(|e| self.fail("part_on_bus", format!("BusReply does not decode: {e}")))
    }

    /// A one-way message addressed to this part. A message that
    /// does not fit is not handed over (never truncated).
    pub fn on_message(&mut self, msg: &EmulatorMessage) {
        if self.failed.is_some() {
            return;
        }
        let Some(f) = self.f_on_message else { return };
        let bytes = msg.encode_to_vec();
        if self.write_buffer(&bytes).is_err() {
            eprintln!(
                "[parts-host] part {}: {}-byte message does not fit buffer, not handed over",
                self.board_name,
                bytes.len()
            );
            return;
        }
        let _ = self.call1(f, bytes.len() as i32, "part_on_message");
    }

    /// Drain what the part has to say (until 0, at most 256).
    /// Undecodable poll messages are logged and ignored.
    pub fn poll(&mut self, now_ns: u64) -> Vec<EmulatorMessage> {
        let mut out = Vec::new();
        if self.failed.is_some() {
            return out;
        }
        for _ in 0..POLL_MAX {
            let n = match self.f_poll.call(&mut self.store, now_ns as i64) {
                Ok(n) => n,
                Err(e) => {
                    self.fail("part_poll", e);
                    break;
                }
            };
            if n == 0 {
                break;
            }
            match self.read_buffer(n) {
                Ok(bytes) if !bytes.is_empty() => match EmulatorMessage::decode(&bytes[..]) {
                    Ok(m) => out.push(m),
                    Err(e) => eprintln!(
                        "[parts-host] part {}: poll message does not decode, ignored: {e}",
                        self.board_name
                    ),
                },
                _ => break,
            }
        }
        out
    }

    pub fn on_input(&mut self, name: &str) {
        if self.failed.is_some() {
            return;
        }
        if self.write_buffer(name.as_bytes()).is_ok() {
            let f = self.f_on_input;
            let _ = self.call1(f, name.len() as i32, "part_on_input");
        }
    }

    pub fn state(&mut self) -> Option<PartState> {
        let f = self.f_state?;
        if self.failed.is_some() {
            return None;
        }
        let bytes = self.call0_bytes(f, "part_state").ok()?;
        if bytes.is_empty() {
            return None;
        }
        PartState::decode(&bytes[..]).ok()
    }

    pub fn render(&mut self) -> Vec<u8> {
        let Some(f) = self.f_render else {
            return Vec::new();
        };
        if self.failed.is_some() {
            return Vec::new();
        }
        self.call0_bytes(f, "part_render").unwrap_or_default()
    }
}

/// Claim kinds slice 1 records but does not route to the chip yet.
fn unrouted_kind(claim: &Claim) -> Option<&'static str> {
    match &claim.what {
        Some(claim::What::Uart(_)) => Some("uart"),
        Some(claim::What::Analog(_)) => Some("analog"),
        Some(claim::What::I2s(_)) => Some("i2s"),
        Some(claim::What::Dvp(_)) => Some("dvp"),
        Some(claim::What::Csi(_)) => Some("csi"),
        Some(claim::What::En(_)) => Some("en"),
        Some(claim::What::SpiMaster(_)) => Some("spi-master"),
        Some(claim::What::Time(_)) => Some("time"),
        Some(claim::What::UsbHost(_)) => Some("usb-host"),
        Some(claim::What::Twai(_)) => Some("twai"),
        Some(claim::What::Sdio(_)) => Some("sdio"),
        Some(claim::What::SdioHost(_)) => Some("sdio-host"),
        _ => None,
    }
}

/// The claim router: exclusive claims checked at registration
/// (all-or-nothing, conflict named), routed lookups by claim.
#[derive(Default)]
pub struct Router {
    pub parts: Vec<Part>,
}

impl Router {
    pub fn add(&mut self, part: Part) -> Result<(), String> {
        for claim in &part.claims {
            for other in &self.parts {
                for oc in &other.claims {
                    if let Some(conflict) = claim_conflict(claim, oc) {
                        return Err(format!(
                            "part {} refused: {conflict} already claimed by part {}",
                            part.board_name, other.board_name
                        ));
                    }
                }
            }
        }
        self.parts.push(part);
        Ok(())
    }

    /// Index of the part answering I2C `addr` on pads (scl, sda).
    /// Pads must match when the caller knows them; `None` pads
    /// match any claim for the address (bridge bus attach, where
    /// esp32sim routes by bus index, not pads).
    pub fn i2c_part(&self, addr: u32, pads: Option<(u32, u32)>) -> Option<usize> {
        self.parts.iter().position(|p| {
            p.claims.iter().any(|c| match &c.what {
                Some(claim::What::I2c(i2c)) => {
                    i2c.addr == addr
                        && pads.is_none_or(|(scl, sda)| {
                            i2c.scl_pin == Some(scl) && i2c.sda_pin == Some(sda)
                        })
                }
                _ => false,
            })
        })
    }

    pub fn spi_part(&self, cs_pin: u32) -> Option<usize> {
        self.parts.iter().position(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::Spi(s)) if s.cs_pin == Some(cs_pin)))
        })
    }

    pub fn dsi_part(&self, virtual_channel: u32) -> Option<usize> {
        self.parts.iter().position(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::Dsi(d)) if d.virtual_channel == virtual_channel))
        })
    }

    pub fn lcd_part(&self) -> Option<usize> {
        self.parts.iter().position(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::Lcd(_))))
        })
    }

    pub fn part_named(&mut self, board_name: &str) -> Option<&mut Part> {
        self.parts.iter_mut().find(|p| p.board_name == board_name)
    }

    pub fn on_pins_all(&mut self, levels: u64, now_ns: u64) {
        for p in &mut self.parts {
            p.on_pins(levels, now_ns);
        }
    }

    /// Poll every part; returns (board_name, message) in order.
    pub fn poll_all(&mut self, now_ns: u64) -> Vec<(String, EmulatorMessage)> {
        let mut out = Vec::new();
        for p in &mut self.parts {
            for m in p.poll(now_ns) {
                out.push((p.board_name.clone(), m));
            }
        }
        out
    }
}

fn claim_conflict(a: &Claim, b: &Claim) -> Option<String> {
    match (&a.what, &b.what) {
        (Some(claim::What::I2c(x)), Some(claim::What::I2c(y)))
            if x.addr == y.addr && x.scl_pin == y.scl_pin && x.sda_pin == y.sda_pin =>
        {
            Some(format!(
                "I2C address {:#04x} on SCL{:?}/SDA{:?}",
                x.addr, x.scl_pin, x.sda_pin
            ))
        }
        (Some(claim::What::Gpio(x)), Some(claim::What::Gpio(y)))
            if x.drive_pins & y.drive_pins != 0 =>
        {
            Some(format!(
                "GPIO drive pins {:#x}",
                x.drive_pins & y.drive_pins
            ))
        }
        (Some(claim::What::Spi(x)), Some(claim::What::Spi(y))) if x.cs_pin == y.cs_pin => {
            Some(format!("SPI chip-select pad {:?}", x.cs_pin))
        }
        (Some(claim::What::Dsi(x)), Some(claim::What::Dsi(y)))
            if x.virtual_channel == y.virtual_channel =>
        {
            Some(format!("DSI virtual channel {}", x.virtual_channel))
        }
        (Some(claim::What::Lcd(_)), Some(claim::What::Lcd(_))) => Some("LCD panel".into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal PART_ABI part in WAT: buffer at 1024, claims
    /// I2C 0x5d on SCL8/SDA7, answers bus with ack + [0x81].
    /// Register bytes are hand-encoded protobuf:
    /// Register{proto_version:1, name:"t", claims:[{i2c:{addr:93,
    /// scl_pin:8, sda_pin:7}}]} — built by prost here and baked
    /// via a data segment is overkill; instead the part writes
    /// length-prefixed bytes the test patches in? No: keep the
    /// WAT self-contained with the exact bytes.
    fn wat_part() -> Vec<u8> {
        let register = Register {
            proto_version: 1,
            name: "t".into(),
            claims: vec![Claim {
                what: Some(claim::What::I2c(I2cClaim {
                    addr: 0x5d,
                    scl_pin: Some(8),
                    sda_pin: Some(7),
                })),
            }],
        }
        .encode_to_vec();
        let reply = BusReply {
            correlation_id: 0,
            ack: true,
            data: vec![0x81],
            op: BusOp::I2c as i32,
        }
        .encode_to_vec();
        let esc = |b: &[u8]| b.iter().map(|x| format!("\\{x:02x}")).collect::<String>();
        let wat = format!(
            r#"(module
              (memory (export "memory") 1)
              (data (i32.const 2048) "{}")
              (data (i32.const 3072) "{}")
              (func (export "part_abi_version") (result i32) i32.const 1)
              (func (export "part_buffer") (result i32) i32.const 1024)
              (func (export "part_buffer_len") (result i32) i32.const 512)
              (func (export "part_configure") (param i32))
              (func (export "part_register") (result i32)
                (memory.copy (i32.const 1024) (i32.const 2048) (i32.const {}))
                i32.const {})
              (func (export "part_on_pins") (param i64 i64))
              (func (export "part_on_bus") (param i32) (result i32)
                (memory.copy (i32.const 1024) (i32.const 3072) (i32.const {}))
                i32.const {})
              (func (export "part_poll") (param i64) (result i32) i32.const 0)
              (func (export "part_on_input") (param i32))
            )"#,
            esc(&register),
            esc(&reply),
            register.len(),
            register.len(),
            reply.len(),
            reply.len()
        );
        wat::parse_str(wat).expect("wat")
    }

    #[test]
    fn load_register_and_bus_roundtrip() {
        let mut part = Part::load("touch", &wat_part(), &PartConfig::default()).unwrap();
        assert_eq!(part.name, "t");
        assert_eq!(part.claims.len(), 1);
        let reply = part
            .on_bus(&BusRequest {
                correlation_id: 7,
                op: Some(bus_request::Op::I2c(I2cTransaction {
                    bus: 0,
                    addr: 0x5d,
                    write: vec![0x81, 0x4e],
                    read_len: 1,
                    continues: false,
                })),
            })
            .unwrap();
        assert!(reply.ack);
        assert_eq!(reply.data, [0x81]);
        assert!(part.poll(0).is_empty());
        part.on_pins(u64::MAX, 1000);
        part.on_input("tap:1,2");
    }

    #[test]
    fn router_refuses_conflicting_i2c_claim() {
        let mut router = Router::default();
        router
            .add(Part::load("a", &wat_part(), &PartConfig::default()).unwrap())
            .unwrap();
        let err = router
            .add(Part::load("b", &wat_part(), &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("already claimed"), "{err}");
        assert_eq!(router.i2c_part(0x5d, Some((8, 7))), Some(0));
        assert_eq!(router.i2c_part(0x5d, Some((1, 2))), None);
        assert_eq!(router.i2c_part(0x14, None), None);
    }

    #[test]
    fn missing_export_refused_by_name() {
        let wasm = wat::parse_str(
            r#"(module (memory (export "memory") 1)
                 (func (export "part_abi_version") (result i32) i32.const 1))"#,
        )
        .unwrap();
        let err = Part::load("x", &wasm, &PartConfig::default())
            .err()
            .expect("must refuse");
        assert!(err.contains("part_buffer"), "{err}");
    }
}
