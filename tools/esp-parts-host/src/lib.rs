//! esp-parts-host — Phase 1b (docs/core-speed-plan.md): a `wasmi`
//! host for `PART_ABI` parts (`proto/PART_ABI.md`), so
//! `examples/parts/*.wasm` run unchanged behind the bridge.
//!
//! Slice 3 scope, honestly:
//! - Full export surface checked at load; ABI version refused if
//!   not 1; shared-buffer protocol exactly as PART_ABI.md states
//!   (host asks `part_buffer`/`part_buffer_len` before every use,
//!   never writes more than the buffer holds, a return longer
//!   than the buffer reads as 0; at most one memory, capped
//!   at 64 MiB total — declared initial size checked at load,
//!   growth via StoreLimits — plus at most 4 tables of at
//!   most 65,536 elements each and one instance).
//! - Every entry point runs under a wasmi fuel budget (audit
//!   blocker 3): a part that loops traps out-of-fuel and fails
//!   by name instead of hanging the emulator under the router
//!   mutex. Budgets are per public call, shared by the buffer
//!   helper calls inside it and across a whole poll/render
//!   drain; `ESP_PARTS_FUEL=<n>` overrides every budget and
//!   `ESP_PARTS_FUEL_DEBUG=1` logs fuel used per call.
//! - Claim router: every claim kind is conflict-checked at
//!   registration (exclusive pads/ports/channels named on
//!   refusal) and malformed claims are refused at load. The
//!   bridge wires kinds to esp32sim board callbacks where the
//!   chip model exposes one and logs a named gate at board load
//!   where it does not (see tools/esp-emu-bridge/src/parts.rs
//!   for the per-chip table); a gated part still loads and its
//!   routed claims work — nothing is silently dropped.
//! - Panel frames are diffed row by row (`PanelFeed`) before
//!   DpiRows pieces are handed to a panel part: only changed
//!   rows cross, in <=64 KiB pieces, first frame whole.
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
/// Aggregate store caps (audit high 6): one instance, one
/// memory (so MEMORY_CAP is the 64 MiB total, not per-memory;
/// wasmi's memory_size/table_elements limits are per memory /
/// per table, hence the count caps beside them), at most
/// MAX_TABLES tables of at most MAX_TABLE_ELEMENTS elements
/// each. A Rust part has one table sized by its function
/// count (thousands).
const MAX_TABLES: usize = 4;
const MAX_TABLE_ELEMENTS: usize = 65_536;
/// Fuel budgets per entry point (audit blocker 3). Sized from
/// measured legit use (`ESP_PARTS_FUEL_DEBUG=1`, channel_proof
/// over every board + panel_bench 1280x800, Dec 15 2026):
/// load max 3.06M (panel framebuffer init), configure 118k,
/// register 23k, on_bus 22k, on_pins/on_input/state <3k,
/// on_message 1.56M, poll drain 0.91M, render drain 29.5M
/// (full-frame RGB565->RGBA, ~26 fuel/pixel — the binding
/// case, hence FUEL_MESSAGE). Release wasmi burns ~400M
/// simple-loop fuel/s, so the worst-case stall under the
/// router mutex is ~0.25 s once, then the part is failed.
/// One budget covers a whole public call (buffer helpers
/// included) and a whole poll/render drain.
const FUEL_LOAD: u64 = 20_000_000;
const FUEL_CALL: u64 = 5_000_000;
const FUEL_MESSAGE: u64 = 100_000_000;

/// `ESP_PARTS_FUEL` overrides every budget (escape hatch for a
/// legit part that outgrows them; 0 is ignored, never "off").
#[cfg(test)]
thread_local! {
    /// Test-only budget override: debug wasmi burns ~3M
    /// fuel/s, so trapping at the real FUEL_MESSAGE budget
    /// would take ~30 s+ in a debug test run.
    static TEST_FUEL: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

fn fuel_budget(default: u64) -> u64 {
    #[cfg(test)]
    if let Some(v) = TEST_FUEL.with(|c| c.get()) {
        return v;
    }
    use std::sync::OnceLock;
    static OVERRIDE: OnceLock<Option<u64>> = OnceLock::new();
    let v = OVERRIDE.get_or_init(|| {
        std::env::var("ESP_PARTS_FUEL")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v > 0)
    });
    v.unwrap_or(default)
}

fn fuel_debug() -> bool {
    use std::sync::OnceLock;
    static DEBUG: OnceLock<bool> = OnceLock::new();
    *DEBUG.get_or_init(|| std::env::var_os("ESP_PARTS_FUEL_DEBUG").is_some())
}
/// PART_ABI.md: `part_poll` is called again until 0, at most 256.
const POLL_MAX: usize = 256;
/// Claim admission caps (audit medium 20): a Register is part-
/// controlled, and conflict checking is pairwise, so unbounded
/// claims made admission O(n^2) in part-supplied n (and every
/// routed lookup linear in it). 64 claims is far past any real
/// part (the example boards' parts claim single digits); 64
/// parts / 1024 total claims bound the pairwise check at
/// ~500k comparisons worst case, once, at board load.
pub const MAX_CLAIMS_PER_PART: usize = 64;
pub const MAX_PARTS: usize = 64;
pub const MAX_TOTAL_CLAIMS: usize = 1024;
/// Register name cap: it lands in logs and error strings.
const MAX_PART_NAME: usize = 256;
/// Largest panel frame `PanelFeed` diffs (audit medium 20):
/// guest-programmed geometry must not size host allocations.
/// 32 MiB matches the camera assembled-frame cap; a 1920x1080
/// BGR888 frame is ~6 MiB.
pub const MAX_PANEL_FRAME_BYTES: usize = 32 << 20;
/// GPIO pads are numbered below 64 on every modelled chip
/// (pin masks are u64); a claim naming a pad at or past 64
/// is malformed, never truncated into a real pad.
pub const MAX_GPIO_PIN: u32 = 64;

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
    failed: Option<String>,
    /// Budget of the in-flight/last call, for fuel-debug logs.
    fuel_set: u64,
    fuel_what: &'static str,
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
        // Fuel on, eager translation: lazy translation charges
        // translation fuel to whichever call first touches a
        // function, making budgets depend on call history.
        let mut config_engine = wasmi::Config::default();
        config_engine.consume_fuel(true);
        config_engine.compilation_mode(wasmi::CompilationMode::Eager);
        let engine = Engine::new(&config_engine);
        let module = Module::new(&engine, wasm)
            .map_err(|e| format!("part {board_name}: bad wasm module: {e}"))?;
        // The limiter caps growth, not the declared initial
        // size: refuse an exported memory already over the cap
        // before instantiation allocates it.
        if let Some(wasmi::ExternType::Memory(ty)) = module.get_export("memory") {
            let initial = ty.minimum().saturating_mul(65_536);
            if initial > MEMORY_CAP as u64 {
                return Err(format!(
                    "part {board_name}: memory declares {initial} bytes, over the {MEMORY_CAP}-byte cap; refused at load"
                ));
            }
        }
        let mut store = Store::new(
            &engine,
            wasmi::StoreLimitsBuilder::new()
                .memory_size(MEMORY_CAP)
                .memories(1)
                .tables(MAX_TABLES)
                .table_elements(MAX_TABLE_ELEMENTS)
                .instances(1)
                .build(),
        );
        store.limiter(|l| l as &mut dyn wasmi::ResourceLimiter);
        // Instantiation runs the start function: budget it.
        let _ = store.set_fuel(fuel_budget(FUEL_LOAD));
        let linker = Linker::<Limiter>::new(&engine);
        let instance = linker
            .instantiate_and_start(&mut store, &module)
            .map_err(|e| format!("part {board_name}: instantiate failed: {e}"))?;
        let _ = store.set_fuel(fuel_budget(FUEL_LOAD));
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
            failed: None,
            fuel_set: fuel_budget(FUEL_LOAD),
            fuel_what: "load",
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
        part.set_fuel(FUEL_LOAD, "part_configure");
        part.write_buffer(&cfg)?;
        part.call1(part.f_configure, cfg.len() as i32, "part_configure")?;
        part.set_fuel(FUEL_LOAD, "part_register");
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
        if register.claims.len() > MAX_CLAIMS_PER_PART {
            return Err(format!(
                "part {board_name}: {} claims, over the {MAX_CLAIMS_PER_PART}-claim cap; refused at load",
                register.claims.len()
            ));
        }
        if register.name.len() > MAX_PART_NAME {
            return Err(format!(
                "part {board_name}: Register name is {} bytes, over the {MAX_PART_NAME}-byte cap; refused at load",
                register.name.len()
            ));
        }
        part.name = register.name;
        part.claims = register.claims;
        // A part claiming a bus must export part_on_bus; a part
        // claiming a one-way channel must export part_on_message.
        part.set_fuel(FUEL_LOAD, "part_buffer_len");
        let buffer_len = part.buffer_len()?;
        for claim in &part.claims {
            match &claim.what {
                Some(claim::What::I2c(_))
                | Some(claim::What::Spi(_))
                | Some(claim::What::Sdio(_))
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
                | Some(claim::What::SpiMaster(_))
                | Some(claim::What::Time(_))
                | Some(claim::What::SdioHost(_))
                    if part.f_on_message.is_none() =>
                {
                    return Err(format!(
                        "part {board_name}: claims a one-way channel but does not export part_on_message"
                    ));
                }
                _ => {}
            }
            validate_claim(board_name, claim, buffer_len)?;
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

    /// Arm the fuel budget for one public call. The buffer
    /// helpers and call1/call0_bytes deliberately do not reset
    /// it: one budget bounds the whole call, drain included.
    fn set_fuel(&mut self, default: u64, what: &'static str) {
        if fuel_debug() && self.fuel_set > 0 {
            let left = self.store.get_fuel().unwrap_or(0);
            eprintln!(
                "[parts-host] part {} {} used {} fuel (budget {})",
                self.board_name,
                self.fuel_what,
                self.fuel_set.saturating_sub(left),
                self.fuel_set
            );
        }
        self.fuel_set = fuel_budget(default);
        self.fuel_what = what;
        let _ = self.store.set_fuel(self.fuel_set);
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
        // The declared buffer must lie inside the part's own
        // memory (audit medium 20): read_buffer allocates the
        // returned length, so a buffer claim past the memory
        // (or past the memory cap) must not size a host alloc.
        let (at, len) = (at as usize, len as usize);
        let mem = self.memory.data_size(&self.store);
        if len > MEMORY_CAP || at.checked_add(len).is_none_or(|end| end > mem) {
            return Err(self.fail(
                "part_buffer",
                format!("buffer {at}+{len} is outside the {mem}-byte memory"),
            ));
        }
        Ok((at, len))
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
        self.set_fuel(FUEL_CALL, "part_on_pins");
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
        self.on_bus_expect(request, true)
            .map(|r| r.expect("expected reply"))
    }

    /// `on_bus` for a transfer nothing waits on (SPI rx_len 0):
    /// the part may return 0 and that is not a failure
    /// (PART_ABI.md "On SPI"). With `expect` set, returning
    /// nothing fails the part, as `on_bus` always did.
    pub fn on_bus_expect(
        &mut self,
        request: &BusRequest,
        expect: bool,
    ) -> Result<Option<BusReply>, String> {
        if let Some(f) = &self.failed {
            return Err(f.clone());
        }
        let Some(f) = self.f_on_bus else {
            return Err(format!("part {} has no part_on_bus", self.board_name));
        };
        self.set_fuel(FUEL_CALL, "part_on_bus");
        let bytes = request.encode_to_vec();
        self.write_buffer(&bytes)?;
        let n = f
            .call(&mut self.store, bytes.len() as i32)
            .map_err(|e| self.fail("part_on_bus", e))?;
        let reply_bytes = self.read_buffer(n)?;
        if reply_bytes.is_empty() {
            if expect {
                return Err(self.fail("part_on_bus", "returned nothing"));
            }
            return Ok(None);
        }
        BusReply::decode(&reply_bytes[..])
            .map(Some)
            .map_err(|e| self.fail("part_on_bus", format!("BusReply does not decode: {e}")))
    }

    /// A one-way message addressed to this part. A message that
    /// does not fit is not handed over (never truncated).
    pub fn on_message(&mut self, msg: &EmulatorMessage) {
        if self.failed.is_some() {
            return;
        }
        let Some(f) = self.f_on_message else { return };
        self.set_fuel(FUEL_MESSAGE, "part_on_message");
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
        // One budget for the whole drain, not per message.
        self.set_fuel(FUEL_MESSAGE, "part_poll");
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
        self.set_fuel(FUEL_CALL, "part_on_input");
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
        self.set_fuel(FUEL_CALL, "part_state");
        let bytes = self.call0_bytes(f, "part_state").ok()?;
        if bytes.is_empty() {
            return None;
        }
        PartState::decode(&bytes[..]).ok()
    }

    pub fn render(&mut self) -> Vec<u8> {
        self.set_fuel(FUEL_MESSAGE, "part_render");
        self.render_inner()
    }

    /// One render band under the caller's already-armed budget
    /// (Router::render_bands arms once for the whole drain).
    fn render_inner(&mut self) -> Vec<u8> {
        let Some(f) = self.f_render else {
            return Vec::new();
        };
        if self.failed.is_some() {
            return Vec::new();
        }
        self.call0_bytes(f, "part_render").unwrap_or_default()
    }
}

/// The claim kind's name, for board-load logs and gate lines.
pub fn claim_kind(claim: &Claim) -> &'static str {
    match &claim.what {
        Some(claim::What::Gpio(_)) => "gpio",
        Some(claim::What::I2c(_)) => "i2c",
        Some(claim::What::Spi(_)) => "spi",
        Some(claim::What::Uart(_)) => "uart",
        Some(claim::What::Analog(_)) => "analog",
        Some(claim::What::I2s(_)) => "i2s",
        Some(claim::What::Dvp(_)) => "dvp",
        Some(claim::What::Dsi(_)) => "dsi",
        Some(claim::What::En(_)) => "en",
        Some(claim::What::Csi(_)) => "csi",
        Some(claim::What::SpiMaster(_)) => "spi-master",
        Some(claim::What::Time(_)) => "time",
        Some(claim::What::UsbHost(_)) => "usb-host",
        Some(claim::What::Twai(_)) => "twai",
        Some(claim::What::Sdio(_)) => "sdio",
        Some(claim::What::SdioHost(_)) => "sdio-host",
        Some(claim::What::Lcd(_)) => "lcd",
        None => "empty",
    }
}

/// Claims the host refuses at load, per PART_ABI.md / the proto:
/// a UART claim needs both pads and they must differ, an SPI
/// claim needs its chip select, a panel part's buffer must hold
/// a 64 KiB row piece beside its envelope (131072), a part
/// reading edges needs room for a 512-width run (2581), an I2S
/// claim needs a data pad, a DVP claim exactly eight data pads,
/// a TWAI claim its RX pad (TX may be left out: listen-only),
/// and an SPI-master claim its chip select.
fn validate_claim(board_name: &str, claim: &Claim, buffer_len: usize) -> Result<(), String> {
    let refuse = |why: &str| Err(format!("part {board_name}: {why}; refused at load"));
    // Every pad a claim names must be a GPIO number (audit
    // medium 20): downstream code narrows pads to u8, and a
    // pad of 256 must refuse here, not truncate onto GPIO0.
    let pad = |p: Option<u32>| p.is_none_or(|p| p < MAX_GPIO_PIN);
    let pads_ok = match &claim.what {
        Some(claim::What::I2c(i)) => pad(i.scl_pin) && pad(i.sda_pin),
        Some(claim::What::Spi(spi)) => [
            spi.cs_pin,
            spi.clk_pin,
            spi.mosi_pin,
            spi.miso_pin,
            spi.wp_pin,
            spi.hd_pin,
        ]
        .iter()
        .all(|p| pad(*p)),
        Some(claim::What::Uart(u)) => pad(u.tx_pin) && pad(u.rx_pin),
        Some(claim::What::Analog(a)) => a.pin < MAX_GPIO_PIN,
        Some(claim::What::I2s(i)) => [i.bclk_pin, i.ws_pin, i.dout_pin, i.din_pin]
            .iter()
            .all(|p| pad(*p)),
        Some(claim::What::Dvp(d)) => {
            d.pclk_pin < MAX_GPIO_PIN
                && d.vsync_pin < MAX_GPIO_PIN
                && pad(d.de_pin)
                && pad(d.hsync_pin)
                && pad(d.xclk_pin)
                && d.data_pins.iter().all(|p| *p < MAX_GPIO_PIN)
        }
        Some(claim::What::SpiMaster(m)) => [m.cs_pin, m.clk_pin, m.mosi_pin, m.miso_pin]
            .iter()
            .all(|p| pad(*p)),
        Some(claim::What::Twai(t)) => pad(t.tx_pin) && pad(t.rx_pin),
        _ => true,
    };
    if !pads_ok {
        return refuse("claim names a pad at or past GPIO64, which no modelled chip has");
    }
    match &claim.what {
        Some(claim::What::I2c(i)) if i.addr > 0x7f => {
            refuse("I2cClaim addr is not a 7-bit address")
        }
        Some(claim::What::I2c(i)) if i.scl_pin.is_none() || i.sda_pin.is_none() => {
            refuse("I2cClaim needs scl_pin and sda_pin")
        }
        Some(claim::What::Dsi(d)) if d.virtual_channel > 3 => {
            refuse("DsiClaim virtual_channel is outside 0..=3")
        }
        Some(claim::What::Uart(u)) => match (u.tx_pin, u.rx_pin) {
            (Some(tx), Some(rx)) if tx != rx => Ok(()),
            _ => refuse("UartClaim needs tx_pin and rx_pin, different pads"),
        },
        Some(claim::What::Spi(spi)) if spi.cs_pin.is_none() => {
            refuse("SpiClaim without a chip-select pad")
        }
        Some(claim::What::Dsi(_)) | Some(claim::What::Lcd(_)) if buffer_len < 131072 => {
            refuse("panel claim with a buffer under 131072 bytes")
        }
        Some(claim::What::Gpio(g)) if g.edge_pins != 0 && buffer_len < 2581 => {
            refuse("edge_pins claim with a buffer under 2581 bytes")
        }
        Some(claim::What::I2s(i)) if i.dout_pin.is_none() && i.din_pin.is_none() => {
            refuse("I2sClaim with no data pad (dout_pin/din_pin)")
        }
        Some(claim::What::I2s(i)) if i.dout_pin.is_some() && i.dout_pin == i.din_pin => {
            refuse("I2sClaim dout_pin and din_pin are the same pad")
        }
        Some(claim::What::Dvp(d)) if d.data_pins.len() != 8 => {
            refuse("DvpClaim needs exactly eight data pads")
        }
        Some(claim::What::Twai(t)) if t.rx_pin.is_none() => refuse("TwaiClaim without an rx_pin"),
        Some(claim::What::Twai(t)) if t.tx_pin.is_some() && t.tx_pin == t.rx_pin => {
            refuse("TwaiClaim tx_pin and rx_pin are the same pad")
        }
        Some(claim::What::SpiMaster(m)) if m.cs_pin.is_none() => {
            refuse("SpiMasterClaim without a chip-select pad")
        }
        None => refuse("claim with no kind"),
        _ => Ok(()),
    }
}

/// Dirty-row diffing for panel parts (PART_ABI.md DsiEvent /
/// LcdEvent): a `DpiRows` is rows that differ from the last
/// frame this part was sent, a still screen is no call at all,
/// and the first frame comes whole. One feed per panel part;
/// geometry or format change resets it (next frame whole).
#[derive(Default)]
pub struct PanelFeed {
    format: Option<(u32, u32, i32)>,
    prev: Vec<u8>,
    /// Rows handed over / frames seen, for logs and tests.
    pub rows_sent: u64,
    pub frames: u64,
}

impl PanelFeed {
    /// True when `format` differs from the last one fed (the
    /// caller sends DpiFormat first, then the rows).
    pub fn format_changed(&self, w: u32, h: u32, format: i32) -> bool {
        self.format != Some((w, h, format))
    }

    /// Diff `pixels` (w*h*bpp, framebuffer bytes) against the
    /// last frame fed; returns the changed-row pieces to send,
    /// coalesced into runs and split at 64 KiB of pixels.
    pub fn feed(
        &mut self,
        frame_no: u64,
        w: u32,
        h: u32,
        format: i32,
        bpp: usize,
        pixels: &[u8],
    ) -> Vec<DpiRows> {
        // Guest-programmed geometry is validated, never
        // trusted to size host work (audit medium 20):
        // checked products, a frame-byte cap, and the pixel
        // slice must actually hold the frame claimed.
        let Some(frame_bytes) = (w as usize)
            .checked_mul(h as usize)
            .and_then(|px| px.checked_mul(bpp))
        else {
            return Vec::new();
        };
        let row_bytes = w as usize * bpp;
        if w == 0
            || h == 0
            || bpp == 0
            || bpp > 4
            || frame_bytes > MAX_PANEL_FRAME_BYTES
            || pixels.len() < frame_bytes
        {
            return Vec::new();
        }
        let whole = self.format_changed(w, h, format) || self.prev.len() != frame_bytes;
        self.format = Some((w, h, format));
        self.frames += 1;
        let rows_per = (65536 / row_bytes).max(1) as u32;
        let mut out = Vec::new();
        let mut y = 0u32;
        while y < h {
            let changed = |row: u32| {
                whole
                    || self.prev[row as usize * row_bytes..(row as usize + 1) * row_bytes]
                        != pixels[row as usize * row_bytes..(row as usize + 1) * row_bytes]
            };
            if !changed(y) {
                y += 1;
                continue;
            }
            // One run of changed rows, split into <=64 KiB pieces.
            let run_start = y;
            while y < h && changed(y) {
                y += 1;
            }
            let mut piece = run_start;
            while piece < y {
                let rows = rows_per.min(y - piece);
                out.push(DpiRows {
                    frame: frame_no,
                    y: piece,
                    rows,
                    pixels: pixels[piece as usize * row_bytes..(piece + rows) as usize * row_bytes]
                        .to_vec(),
                });
                self.rows_sent += rows as u64;
                piece += rows;
            }
        }
        self.prev.clear();
        self.prev.extend_from_slice(&pixels[..frame_bytes]);
        out
    }

    /// Forget the last frame (guest reset): next frame whole.
    pub fn reset(&mut self) {
        self.format = None;
        self.prev.clear();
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
        // Admission caps (audit medium 20), checked before the
        // pairwise conflict scan they bound.
        if self.parts.len() >= MAX_PARTS {
            return Err(format!(
                "part {} refused: board already holds {MAX_PARTS} parts (the cap)",
                part.board_name
            ));
        }
        let total: usize = self.parts.iter().map(|p| p.claims.len()).sum();
        if total + part.claims.len() > MAX_TOTAL_CLAIMS {
            return Err(format!(
                "part {} refused: board claims would pass the {MAX_TOTAL_CLAIMS}-claim cap",
                part.board_name
            ));
        }
        // One-per-consumer kinds refuse a second claim in the
        // same part (proto: I2sClaim/DvpClaim/SpiMasterClaim/
        // UsbHostClaim name no pad/port in their messages).
        for (i, claim) in part.claims.iter().enumerate() {
            for oc in &part.claims[i + 1..] {
                if let Some(conflict) = claim_conflict(claim, oc, true) {
                    return Err(format!(
                        "part {} refused: {conflict} claimed twice by the same part",
                        part.board_name
                    ));
                }
            }
        }
        for claim in &part.claims {
            for other in &self.parts {
                for oc in &other.claims {
                    if let Some(conflict) = claim_conflict(claim, oc, false) {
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

    /// Indices of parts holding a claim of `kind` (claim_kind).
    pub fn parts_with(&self, kind: &str) -> Vec<usize> {
        self.parts
            .iter()
            .enumerate()
            .filter(|(_, p)| p.claims.iter().any(|c| claim_kind(c) == kind))
            .map(|(i, _)| i)
            .collect()
    }

    pub fn has_kind(&self, kind: &str) -> bool {
        self.parts
            .iter()
            .any(|p| p.claims.iter().any(|c| claim_kind(c) == kind))
    }

    /// Index of the part claiming I2S data-out pad `dout_pin`
    /// (chip transmits; the part is sent I2sOut).
    pub fn i2s_out_part(&self, dout_pin: u32) -> Option<usize> {
        self.parts.iter().position(|p| {
            p.claims.iter().any(
                |c| matches!(&c.what, Some(claim::What::I2s(i)) if i.dout_pin == Some(dout_pin)),
            )
        })
    }

    /// Index of the part claiming I2S data-in pad `din_pin`
    /// (chip receives; the part sends I2sIn).
    pub fn i2s_in_part(&self, din_pin: u32) -> Option<usize> {
        self.parts.iter().position(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::I2s(i)) if i.din_pin == Some(din_pin)))
        })
    }

    /// The USB-host claim, if one part holds it: (part index, port).
    /// Exclusive per port (claim conflict), and a UsbTransfer names
    /// no port, so the bridge takes it from here.
    pub fn usb_host_claim(&self) -> Option<(usize, u32)> {
        self.parts.iter().enumerate().find_map(|(i, p)| {
            p.claims.iter().find_map(|c| match &c.what {
                Some(claim::What::UsbHost(u)) => Some((i, u.port)),
                _ => None,
            })
        })
    }

    /// The SDIO-host claim on the board: the part index, if any.
    /// One consumer per chip (proto SdioHostClaim); the router
    /// refuses a second at load.
    pub fn sdio_host_claim(&self) -> Option<usize> {
        self.parts.iter().enumerate().find_map(|(i, p)| {
            p.claims.iter().find_map(|c| match &c.what {
                Some(claim::What::SdioHost(_)) => Some(i),
                _ => None,
            })
        })
    }

    /// Every SPI-master claim on the board: (part index, claim).
    /// One per part (proto SpiMasterClaim: a transfer names no pad).
    pub fn spi_master_claims(&self) -> Vec<(usize, SpiMasterClaim)> {
        self.parts
            .iter()
            .enumerate()
            .flat_map(|(i, p)| {
                p.claims.iter().filter_map(move |c| match &c.what {
                    Some(claim::What::SpiMaster(m)) => Some((i, *m)),
                    _ => None,
                })
            })
            .collect()
    }

    /// The DVP camera part, if one claimed (pclk exclusive).
    pub fn dvp_part(&self) -> Option<usize> {
        self.parts_with("dvp").into_iter().next()
    }

    /// The CSI sensor part, if one claimed (exclusive).
    pub fn csi_part(&self) -> Option<usize> {
        self.parts_with("csi").into_iter().next()
    }

    /// Index of the part whose TwaiClaim names `rx_pin` (the
    /// messages name the bus by it).
    pub fn twai_part(&self, rx_pin: u32) -> Option<usize> {
        self.parts.iter().position(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::Twai(t)) if t.rx_pin == Some(rx_pin)))
        })
    }

    /// Every TWAI claim on the board: (part index, claim). A part
    /// may hold several, one per bus (proto TwaiClaim).
    pub fn twai_claims(&self) -> Vec<(usize, TwaiClaim)> {
        self.parts
            .iter()
            .enumerate()
            .flat_map(|(i, p)| {
                p.claims.iter().filter_map(move |c| match &c.what {
                    Some(claim::What::Twai(t)) => Some((i, *t)),
                    _ => None,
                })
            })
            .collect()
    }

    /// The TwaiClaim of `part` a TwaiRx names: by its rx_pin when
    /// the message carries one, else the part's only claim (with
    /// several, a frame that names none is dropped, per proto).
    pub fn twai_claim(&self, part: usize, rx_pin: Option<u32>) -> Option<TwaiClaim> {
        let claims: Vec<TwaiClaim> = self
            .twai_claims()
            .into_iter()
            .filter(|(i, _)| *i == part)
            .map(|(_, t)| t)
            .collect();
        match rx_pin {
            Some(pin) => claims.into_iter().find(|t| t.rx_pin == Some(pin)),
            None if claims.len() == 1 => claims.into_iter().next(),
            None => None,
        }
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

    /// Index of the part on the serial line whose chip-TX pad
    /// is `tx_pin` (UartClaim names pads from the chip's end).
    pub fn uart_part(&self, tx_pin: u32) -> Option<usize> {
        self.parts.iter().position(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::Uart(u)) if u.tx_pin == Some(tx_pin)))
        })
    }

    /// The (tx_pin, rx_pin) a part claimed, chip's end.
    pub fn uart_claim(&self, part: usize) -> Option<(u32, u32)> {
        self.parts
            .get(part)?
            .claims
            .iter()
            .find_map(|c| match &c.what {
                Some(claim::What::Uart(u)) => Some((u.tx_pin?, u.rx_pin?)),
                _ => None,
            })
    }

    pub fn has_uart_claims(&self) -> bool {
        self.parts.iter().any(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::Uart(_))))
        })
    }

    pub fn has_spi_claims(&self) -> bool {
        self.parts.iter().any(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::Spi(_))))
        })
    }

    /// True when this part claimed the analog pad it drives.
    pub fn analog_claimed(&self, part: usize, pin: u32) -> bool {
        self.parts.get(part).is_some_and(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::Analog(a)) if a.pin == pin))
        })
    }

    pub fn has_analog_claims(&self) -> bool {
        self.parts.iter().any(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::Analog(_))))
        })
    }

    /// True when this part claimed `pin` in GpioClaim
    /// drive_pins — the only pads its GpioDrive/PulseDrive
    /// poll messages may drive (audit medium 20).
    pub fn gpio_claimed(&self, part: usize, pin: u32) -> bool {
        pin < MAX_GPIO_PIN
            && self.parts.get(part).is_some_and(|p| {
                p.claims.iter().any(|c| {
                    matches!(&c.what, Some(claim::What::Gpio(g)) if g.drive_pins & (1u64 << pin) != 0)
                })
            })
    }

    /// True when this part holds an I2S data-in claim — the
    /// only parts whose I2sIn poll messages are queued.
    pub fn i2s_in_claimed(&self, part: usize) -> bool {
        self.parts.get(part).is_some_and(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::I2s(i)) if i.din_pin.is_some()))
        })
    }

    /// True when this part may pull EN low (EnClaim).
    pub fn en_claimed(&self, part: usize) -> bool {
        self.parts.get(part).is_some_and(|p| {
            p.claims
                .iter()
                .any(|c| matches!(&c.what, Some(claim::What::En(_))))
        })
    }

    /// The board's panel part: DSI virtual channel 0 or LCD.
    pub fn panel_part(&self) -> Option<usize> {
        self.dsi_part(0).or_else(|| self.lcd_part())
    }

    /// EnLevel is a broadcast: every part that exports
    /// part_on_message is told, claimant or not (PART_ABI.md).
    pub fn broadcast_en(&mut self, level: bool, at_ns: u64) {
        let msg = EmulatorMessage {
            sim_time_ns: at_ns,
            payload: Some(emulator_message::Payload::EnLevel(EnLevel { level })),
        };
        for p in &mut self.parts {
            p.on_message(&msg);
        }
    }

    /// Drain a part's render bands until it has nothing new.
    /// Bounded: a part that always answers is cut off, as poll
    /// is at 256.
    pub fn render_bands(&mut self, part: usize) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let Some(p) = self.parts.get_mut(part) else {
            return out;
        };
        // One budget for the whole drain, not per band.
        p.set_fuel(FUEL_MESSAGE, "part_render");
        for _ in 0..256 {
            let band = p.render_inner();
            if band.is_empty() {
                break;
            }
            out.push(band);
        }
        out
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

/// Exclusive-claim conflicts, per the proto claim comments.
/// `same_part` adds the one-per-consumer rules (a second pad
/// of one I2S direction, a second DVP/CSI/SPI-master/USB-host/
/// SDIO claim in one part); across parts those kinds conflict
/// only on the exclusive pad/port itself. TimeClaim is the
/// opposite: several holders are the design, so only a
/// duplicate in one part conflicts.
fn claim_conflict(a: &Claim, b: &Claim, same_part: bool) -> Option<String> {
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
        (Some(claim::What::Uart(x)), Some(claim::What::Uart(y)))
            if [x.tx_pin, x.rx_pin]
                .iter()
                .flatten()
                .any(|pad| Some(*pad) == y.tx_pin || Some(*pad) == y.rx_pin) =>
        {
            Some("UART pad".into())
        }
        (Some(claim::What::Analog(x)), Some(claim::What::Analog(y))) if x.pin == y.pin => {
            Some(format!("analog pad GPIO{}", x.pin))
        }
        // One source per analog pad: another part's GPIO drive
        // on it conflicts too (the same part may claim both).
        (Some(claim::What::Analog(x)), Some(claim::What::Gpio(y)))
        | (Some(claim::What::Gpio(y)), Some(claim::What::Analog(x)))
            if x.pin < 64 && y.drive_pins & (1u64 << x.pin) != 0 =>
        {
            Some(format!("analog pad GPIO{} (GPIO drive)", x.pin))
        }
        (Some(claim::What::I2s(x)), Some(claim::What::I2s(y))) => {
            if x.dout_pin.is_some() && x.dout_pin == y.dout_pin {
                Some(format!("I2S data-out pad {:?}", x.dout_pin))
            } else if x.din_pin.is_some() && x.din_pin == y.din_pin {
                Some(format!("I2S data-in pad {:?}", x.din_pin))
            } else if same_part && x.dout_pin.is_some() && y.dout_pin.is_some() {
                Some("second I2S data-out pad".into())
            } else if same_part && x.din_pin.is_some() && y.din_pin.is_some() {
                Some("second I2S data-in pad".into())
            } else {
                None
            }
        }
        (Some(claim::What::Dvp(x)), Some(claim::What::Dvp(y))) => {
            if x.pclk_pin == y.pclk_pin {
                Some(format!("DVP pixel-clock pad GPIO{}", x.pclk_pin))
            } else if same_part {
                Some("second DVP camera".into())
            } else {
                None
            }
        }
        (Some(claim::What::Csi(_)), Some(claim::What::Csi(_))) => {
            Some("CSI sensor (one CSI host)".into())
        }
        (Some(claim::What::SpiMaster(x)), Some(claim::What::SpiMaster(y))) => {
            if x.cs_pin == y.cs_pin {
                Some(format!("SPI-master chip-select pad {:?}", x.cs_pin))
            } else if same_part {
                Some("second SPI-master claim".into())
            } else {
                None
            }
        }
        // A chip-select pad claimed as master or as device.
        (Some(claim::What::SpiMaster(x)), Some(claim::What::Spi(y)))
        | (Some(claim::What::Spi(y)), Some(claim::What::SpiMaster(x)))
            if x.cs_pin.is_some() && x.cs_pin == y.cs_pin =>
        {
            Some(format!("SPI chip-select pad {:?}", x.cs_pin))
        }
        (Some(claim::What::UsbHost(x)), Some(claim::What::UsbHost(y))) => {
            if x.port == y.port {
                Some(format!("USB host port {}", x.port))
            } else if same_part {
                Some("second USB-host claim".into())
            } else {
                None
            }
        }
        (Some(claim::What::Twai(x)), Some(claim::What::Twai(y)))
            if [x.tx_pin, x.rx_pin]
                .iter()
                .flatten()
                .any(|pad| Some(*pad) == y.tx_pin || Some(*pad) == y.rx_pin) =>
        {
            Some("TWAI pad".into())
        }
        (Some(claim::What::Sdio(_)), Some(claim::What::Sdio(_))) => {
            Some("SDIO device (one per chip)".into())
        }
        (Some(claim::What::SdioHost(_)), Some(claim::What::SdioHost(_))) => {
            Some("SDIO host (one per chip)".into())
        }
        (Some(claim::What::Time(_)), Some(claim::What::Time(_))) if same_part => {
            Some("second TimeClaim".into())
        }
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
        wat_part_claims(vec![Claim {
            what: Some(claim::What::I2c(I2cClaim {
                addr: 0x5d,
                scl_pin: Some(8),
                sda_pin: Some(7),
            })),
        }])
    }

    fn wat_part_claims(claims: Vec<Claim>) -> Vec<u8> {
        wat_part_bodies(claims, "", "i32.const 0")
    }

    /// wat_part_claims with custom part_configure / part_poll
    /// bodies (poll body must leave an i32).
    fn wat_part_bodies(claims: Vec<Claim>, configure: &str, poll: &str) -> Vec<u8> {
        let register = Register {
            proto_version: 1,
            name: "t".into(),
            claims,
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
              (func (export "part_configure") (param i32) {configure})
              (func (export "part_register") (result i32)
                (memory.copy (i32.const 1024) (i32.const 2048) (i32.const {}))
                i32.const {})
              (func (export "part_on_pins") (param i64 i64))
              (func (export "part_on_bus") (param i32) (result i32)
                (memory.copy (i32.const 1024) (i32.const 3072) (i32.const {}))
                i32.const {})
              (func (export "part_poll") (param i64) (result i32) {poll})
              (func (export "part_on_message") (param i32))
              (func (export "part_on_input") (param i32))
            )"#,
            esc(&register),
            esc(&reply),
            register.len(),
            register.len(),
            reply.len(),
            reply.len(),
            configure = configure,
            poll = poll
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

    #[test]
    fn router_refuses_uart_and_analog_conflicts() {
        let uart = |tx, rx| {
            wat_part_claims(vec![Claim {
                what: Some(claim::What::Uart(UartClaim {
                    tx_pin: Some(tx),
                    rx_pin: Some(rx),
                })),
            }])
        };
        let mut router = Router::default();
        router
            .add(Part::load("a", &uart(4, 5), &PartConfig::default()).unwrap())
            .unwrap();
        assert_eq!(router.uart_part(4), Some(0));
        assert_eq!(router.uart_claim(0), Some((4, 5)));
        // Same pad in the other direction still conflicts.
        let err = router
            .add(Part::load("b", &uart(6, 4), &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("UART pad"), "{err}");

        let analog = |pin| {
            wat_part_claims(vec![Claim {
                what: Some(claim::What::Analog(AnalogClaim { pin })),
            }])
        };
        let mut router = Router::default();
        router
            .add(Part::load("knob", &analog(3), &PartConfig::default()).unwrap())
            .unwrap();
        assert!(router.analog_claimed(0, 3));
        let err = router
            .add(Part::load("ntc", &analog(3), &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("analog pad GPIO3"), "{err}");
        // Another part driving that pad as GPIO conflicts too.
        let gpio = wat_part_claims(vec![Claim {
            what: Some(claim::What::Gpio(GpioClaim {
                drive_pins: 1 << 3,
                ..Default::default()
            })),
        }]);
        let err = router
            .add(Part::load("led", &gpio, &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("analog pad GPIO3"), "{err}");
    }

    #[test]
    fn malformed_claims_refused_at_load() {
        let unwired_uart = wat_part_claims(vec![Claim {
            what: Some(claim::What::Uart(UartClaim::default())),
        }]);
        let err = Part::load("co2", &unwired_uart, &PartConfig::default())
            .err()
            .expect("must refuse");
        assert!(err.contains("UartClaim"), "{err}");
        let no_cs = wat_part_claims(vec![Claim {
            what: Some(claim::What::Spi(SpiClaim::default())),
        }]);
        let err = Part::load("thermo", &no_cs, &PartConfig::default())
            .err()
            .expect("must refuse");
        assert!(err.contains("chip-select"), "{err}");
        // The WAT buffer is 512 bytes: a panel claim needs 131072.
        let panel = wat_part_claims(vec![Claim {
            what: Some(claim::What::Dsi(DsiClaim { virtual_channel: 0 })),
        }]);
        let err = Part::load("display", &panel, &PartConfig::default())
            .err()
            .expect("must refuse");
        assert!(err.contains("131072"), "{err}");
    }

    #[test]
    fn claims_capped_and_pads_checked_at_load() {
        // Audit medium 20: unbounded claims made pairwise
        // admission O(n^2) in part-supplied n.
        let many = wat_part_claims(
            (0..MAX_CLAIMS_PER_PART + 1)
                .map(|_| Claim {
                    what: Some(claim::What::Gpio(GpioClaim::default())),
                })
                .collect(),
        );
        let err = Part::load("many", &many, &PartConfig::default())
            .err()
            .expect("must refuse");
        assert!(err.contains("claim cap"), "{err}");
        // A pad of 256 must refuse, never truncate to GPIO0.
        for claims in [
            vec![Claim {
                what: Some(claim::What::Uart(UartClaim {
                    tx_pin: Some(256),
                    rx_pin: Some(5),
                })),
            }],
            vec![Claim {
                what: Some(claim::What::Dvp(DvpClaim {
                    pclk_pin: 12,
                    vsync_pin: 13,
                    data_pins: vec![4, 5, 6, 7, 8, 9, 10, 256],
                    ..Default::default()
                })),
            }],
            vec![Claim {
                what: Some(claim::What::I2c(I2cClaim {
                    addr: 0x80,
                    scl_pin: Some(8),
                    sda_pin: Some(7),
                })),
            }],
            vec![Claim {
                what: Some(claim::What::I2c(I2cClaim {
                    addr: 0x5d,
                    scl_pin: None,
                    sda_pin: Some(7),
                })),
            }],
        ] {
            assert!(
                Part::load("bad", &wat_part_claims(claims), &PartConfig::default()).is_err(),
                "malformed claim must refuse at load"
            );
        }
        // Poll-claim helpers: only claimed pads/directions.
        let gpio = wat_part_claims(vec![
            Claim {
                what: Some(claim::What::Gpio(GpioClaim {
                    drive_pins: 1 << 3,
                    ..Default::default()
                })),
            },
            Claim {
                what: Some(claim::What::I2s(I2sClaim {
                    din_pin: Some(7),
                    ..Default::default()
                })),
            },
        ]);
        let mut router = Router::default();
        router
            .add(Part::load("p", &gpio, &PartConfig::default()).unwrap())
            .unwrap();
        assert!(router.gpio_claimed(0, 3));
        assert!(!router.gpio_claimed(0, 4));
        assert!(!router.gpio_claimed(0, 256));
        assert!(router.i2s_in_claimed(0));
        assert!(!router.i2s_in_claimed(1));
    }

    #[test]
    fn panel_feed_refuses_implausible_geometry() {
        // Audit medium 20: guest geometry must not overflow
        // or size host allocations.
        let mut feed = PanelFeed::default();
        let px = [0u8; 16];
        assert!(feed.feed(1, u32::MAX, u32::MAX, 1, 2, &px).is_empty());
        assert!(feed.feed(1, 0, 4, 1, 2, &px).is_empty());
        assert!(feed.feed(1, 4, 0, 1, 2, &px).is_empty());
        assert!(feed.feed(1, 4, 4, 1, 0, &px).is_empty());
        assert!(feed.feed(1, 4, 4, 1, 8, &px).is_empty());
        // Geometry claims more pixels than the slice holds.
        assert!(feed.feed(1, 100, 100, 1, 2, &px).is_empty());
        // Over the frame cap even with a big enough claim.
        assert!(feed.feed(1, 8192, 8192, 1, 2, &vec![0u8; 1024]).is_empty());
        assert_eq!(feed.frames, 0, "refused geometry is not a frame");
    }

    #[test]
    fn panel_feed_sends_only_changed_rows() {
        // 4x6 RGB565: row_bytes 8.
        let frame = |rows: &[u8]| -> Vec<u8> { rows.iter().flat_map(|r| [*r; 8]).collect() };
        let mut feed = PanelFeed::default();
        let f1 = frame(&[1, 2, 3, 4, 5, 6]);
        let pieces = feed.feed(1, 4, 6, 1, 2, &f1);
        assert_eq!(pieces.len(), 1, "first frame whole, one piece");
        assert_eq!((pieces[0].y, pieces[0].rows), (0, 6));
        // Still screen: no call at all.
        assert!(feed.feed(2, 4, 6, 1, 2, &f1).is_empty());
        // Rows 1 and 4-5 change: two runs.
        let f2 = frame(&[1, 9, 3, 4, 8, 8]);
        let pieces = feed.feed(3, 4, 6, 1, 2, &f2);
        assert_eq!(
            pieces.iter().map(|p| (p.y, p.rows)).collect::<Vec<_>>(),
            [(1, 1), (4, 2)]
        );
        assert_eq!(pieces[0].pixels, [9; 8]);
        assert_eq!(feed.rows_sent, 6 + 3);
        // Format change: whole again.
        let pieces = feed.feed(4, 4, 6, 2, 2, &f2);
        assert_eq!(pieces.iter().map(|p| p.rows).sum::<u32>(), 6);
        // Reset (guest reboot): whole again.
        feed.reset();
        assert!(feed.format_changed(4, 6, 2));
        assert_eq!(feed.feed(5, 4, 6, 2, 2, &f2)[0].rows, 6);
    }

    #[test]
    fn panel_feed_splits_pieces_at_64kib() {
        // 1280x800 RGB565: 2560-byte rows, 25 rows per piece.
        let (w, h) = (1280u32, 800u32);
        let pixels = vec![7u8; (w * h * 2) as usize];
        let mut feed = PanelFeed::default();
        let pieces = feed.feed(1, w, h, 1, 2, &pixels);
        assert!(pieces.iter().all(|p| p.pixels.len() <= 65536));
        assert_eq!(pieces.iter().map(|p| p.rows).sum::<u32>(), h);
        assert_eq!(pieces[0].rows, 25);
        // 10% dirty at the bottom: only those rows cross.
        let mut f2 = pixels.clone();
        for b in &mut f2[(720 * 2560)..] {
            *b = 9;
        }
        let pieces = feed.feed(2, w, h, 1, 2, &f2);
        assert_eq!(pieces.iter().map(|p| p.rows).sum::<u32>(), 80);
        assert_eq!(pieces[0].y, 720);
    }
    #[test]
    fn router_refuses_slice3_conflicts() {
        let i2s = |dout, din| {
            wat_part_claims(vec![Claim {
                what: Some(claim::What::I2s(I2sClaim {
                    dout_pin: dout,
                    din_pin: din,
                    ..Default::default()
                })),
            }])
        };
        let mut router = Router::default();
        router
            .add(Part::load("amp", &i2s(Some(6), None), &PartConfig::default()).unwrap())
            .unwrap();
        assert_eq!(router.i2s_out_part(6), Some(0));
        // Same data-out pad, another part: refused named.
        let err = router
            .add(Part::load("amp2", &i2s(Some(6), None), &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("I2S data-out pad"), "{err}");
        // A mic on another pad/direction coexists (audio board).
        router
            .add(Part::load("mic", &i2s(None, Some(7)), &PartConfig::default()).unwrap())
            .unwrap();
        assert_eq!(router.i2s_in_part(7), Some(1));
        // Two I2S claims in one part, second data-out pad.
        let two = wat_part_claims(vec![
            Claim {
                what: Some(claim::What::I2s(I2sClaim {
                    dout_pin: Some(1),
                    ..Default::default()
                })),
            },
            Claim {
                what: Some(claim::What::I2s(I2sClaim {
                    dout_pin: Some(2),
                    ..Default::default()
                })),
            },
        ]);
        let err = Router::default()
            .add(Part::load("codec", &two, &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("second I2S data-out pad"), "{err}");

        let dvp = |pclk| {
            wat_part_claims(vec![Claim {
                what: Some(claim::What::Dvp(DvpClaim {
                    pclk_pin: pclk,
                    vsync_pin: 13,
                    data_pins: (4..12).collect(),
                    ..Default::default()
                })),
            }])
        };
        let mut router = Router::default();
        router
            .add(Part::load("cam", &dvp(12), &PartConfig::default()).unwrap())
            .unwrap();
        assert_eq!(router.dvp_part(), Some(0));
        let err = router
            .add(Part::load("cam2", &dvp(12), &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("DVP pixel-clock pad GPIO12"), "{err}");

        let csi = wat_part_claims(vec![Claim {
            what: Some(claim::What::Csi(CsiClaim {})),
        }]);
        let mut router = Router::default();
        router
            .add(Part::load("csi", &csi, &PartConfig::default()).unwrap())
            .unwrap();
        assert_eq!(router.csi_part(), Some(0));
        let err = router
            .add(Part::load("csi2", &csi, &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("CSI sensor"), "{err}");

        let twai = |tx, rx| {
            wat_part_claims(vec![Claim {
                what: Some(claim::What::Twai(TwaiClaim {
                    tx_pin: tx,
                    rx_pin: rx,
                    silent: false,
                })),
            }])
        };
        let mut router = Router::default();
        router
            .add(Part::load("ecu", &twai(Some(4), Some(5)), &PartConfig::default()).unwrap())
            .unwrap();
        assert_eq!(router.twai_part(5), Some(0));
        assert_eq!(router.twai_claims().len(), 1);
        assert_eq!(
            router.twai_claim(0, None).map(|t| (t.tx_pin, t.rx_pin)),
            Some((Some(4), Some(5))),
            "the only claim needs no rx_pin named"
        );
        assert_eq!(
            router.twai_claim(0, Some(5)).map(|t| t.tx_pin),
            Some(Some(4))
        );
        assert!(
            router.twai_claim(0, Some(9)).is_none(),
            "a bus it did not claim"
        );
        let err = router
            .add(Part::load("ecu2", &twai(Some(6), Some(4)), &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("TWAI pad"), "{err}");

        // SPI-master CS collides with an SPI device CS.
        let master = wat_part_claims(vec![Claim {
            what: Some(claim::What::SpiMaster(SpiMasterClaim {
                cs_pin: Some(7),
                ..Default::default()
            })),
        }]);
        let mut router = Router::default();
        router
            .add(Part::load("host", &master, &PartConfig::default()).unwrap())
            .unwrap();
        let device = wat_part_claims(vec![Claim {
            what: Some(claim::What::Spi(SpiClaim {
                cs_pin: Some(7),
                ..Default::default()
            })),
        }]);
        let err = router
            .add(Part::load("dev", &device, &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("SPI chip-select pad"), "{err}");

        let usb = |port| {
            wat_part_claims(vec![Claim {
                what: Some(claim::What::UsbHost(UsbHostClaim { port })),
            }])
        };
        let mut router = Router::default();
        router
            .add(Part::load("usb", &usb(0), &PartConfig::default()).unwrap())
            .unwrap();
        let err = router
            .add(Part::load("usb2", &usb(0), &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("USB host port 0"), "{err}");

        let sdio = wat_part_claims(vec![Claim {
            what: Some(claim::What::Sdio(SdioClaim {})),
        }]);
        let mut router = Router::default();
        router
            .add(Part::load("card", &sdio, &PartConfig::default()).unwrap())
            .unwrap();
        let err = router
            .add(Part::load("card2", &sdio, &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("SDIO device"), "{err}");

        let sdio_host = wat_part_claims(vec![Claim {
            what: Some(claim::What::SdioHost(SdioHostClaim {})),
        }]);
        let mut router = Router::default();
        router
            .add(Part::load("host", &sdio_host, &PartConfig::default()).unwrap())
            .unwrap();
        assert_eq!(router.sdio_host_claim(), Some(0));
        let err = router
            .add(Part::load("host2", &sdio_host, &PartConfig::default()).unwrap())
            .unwrap_err();
        assert!(err.contains("SDIO host"), "{err}");

        // Several TimeClaim holders are the design.
        let time = wat_part_claims(vec![Claim {
            what: Some(claim::What::Time(TimeClaim {})),
        }]);
        let mut router = Router::default();
        router
            .add(Part::load("t1", &time, &PartConfig::default()).unwrap())
            .unwrap();
        router
            .add(Part::load("t2", &time, &PartConfig::default()).unwrap())
            .unwrap();
        assert_eq!(router.parts_with("time"), [0, 1]);
    }

    struct FuelGuard;
    impl FuelGuard {
        fn set(v: u64) -> Self {
            TEST_FUEL.with(|c| c.set(Some(v)));
            FuelGuard
        }
    }
    impl Drop for FuelGuard {
        fn drop(&mut self) {
            TEST_FUEL.with(|c| c.set(None));
        }
    }

    /// Audit blocker 3 regression: a part that loops forever in
    /// an entry point traps out-of-fuel and fails by name in
    /// bounded time instead of hanging the host; afterwards it
    /// is not called again and a legit part still works.
    #[test]
    fn looping_part_fails_by_name_within_fuel_budget() {
        let _fuel = FuelGuard::set(2_000_000);
        let wasm = wat_part_bodies(vec![], "", "(loop (br 0)) i32.const 0");
        let mut part = Part::load("looper", &wasm, &PartConfig::default()).unwrap();
        let t0 = std::time::Instant::now();
        assert!(part.poll(0).is_empty());
        let elapsed = t0.elapsed();
        let failed = part.failed().expect("looping part must fail");
        assert!(failed.contains("looper"), "{failed}");
        assert!(failed.contains("part_poll"), "{failed}");
        assert!(failed.to_lowercase().contains("fuel"), "{failed}");
        // At the real FUEL_MESSAGE budget a release build
        // traps in ~0.25 s (~400M simple-loop fuel/s measured);
        // this test's 2M override traps in well under 5 s in
        // either profile.
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "out-of-fuel trap took {elapsed:?}"
        );
        // Failed part is not called again (returns at once).
        let t0 = std::time::Instant::now();
        assert!(part.poll(0).is_empty());
        part.on_pins(u64::MAX, 0);
        assert!(t0.elapsed() < std::time::Duration::from_secs(1));
        // A legit part on the same board is unaffected.
        let mut good = Part::load("touch", &wat_part(), &PartConfig::default()).unwrap();
        assert!(good.poll(0).is_empty());
        assert!(good.failed().is_none());
    }

    /// Looping in part_configure is refused at load, by name.
    #[test]
    fn looping_configure_refused_at_load() {
        let _fuel = FuelGuard::set(2_000_000);
        let wasm = wat_part_bodies(vec![], "(loop (br 0))", "i32.const 0");
        let t0 = std::time::Instant::now();
        let err = Part::load("looper", &wasm, &PartConfig::default())
            .err()
            .expect("must refuse");
        assert!(err.contains("looper"), "{err}");
        assert!(err.to_lowercase().contains("fuel"), "{err}");
        assert!(t0.elapsed() < std::time::Duration::from_secs(5));
    }

    /// Audit high 6: aggregate caps — a memory declaring over
    /// 64 MiB initially, and a table over the element cap, are
    /// refused at load instead of allocating first.
    #[test]
    fn oversized_memory_and_table_refused_at_load() {
        let big_mem = wat::parse_str(
            r#"(module (memory (export "memory") 2048)
                 (func (export "part_abi_version") (result i32) i32.const 1))"#,
        )
        .unwrap();
        let err = Part::load("big", &big_mem, &PartConfig::default())
            .err()
            .expect("must refuse");
        assert!(err.contains("cap"), "{err}");
        let big_table = wat::parse_str(
            r#"(module (memory (export "memory") 1)
                 (table 100000 funcref)
                 (func (export "part_abi_version") (result i32) i32.const 1))"#,
        )
        .unwrap();
        let err = Part::load("big", &big_table, &PartConfig::default())
            .err()
            .expect("must refuse");
        assert!(err.contains("instantiate"), "{err}");
        // The caps are aggregate, not just about the exported
        // memory: a second memory, a non-exported oversized
        // memory, and a fifth table are all refused at load
        // (the StoreLimits counts, enforced at instantiation).
        for (tag, wat) in [
            (
                "two memories",
                r#"(module (memory (export "memory") 1) (memory 1)
                     (func (export "part_abi_version") (result i32) i32.const 1))"#,
            ),
            (
                "non-exported oversized memory",
                r#"(module (memory 2048)
                     (func (export "part_abi_version") (result i32) i32.const 1))"#,
            ),
            (
                "five tables",
                r#"(module (memory (export "memory") 1)
                     (table 1 funcref) (table 1 funcref) (table 1 funcref)
                     (table 1 funcref) (table 1 funcref)
                     (func (export "part_abi_version") (result i32) i32.const 1))"#,
            ),
        ] {
            let wasm = wat::parse_str(wat).unwrap();
            assert!(
                Part::load("big", &wasm, &PartConfig::default()).is_err(),
                "{tag} must be refused at load"
            );
        }
    }

    #[test]
    fn malformed_slice3_claims_refused_at_load() {
        let cases: Vec<(Claim, &str)> = vec![
            (
                Claim {
                    what: Some(claim::What::I2s(I2sClaim::default())),
                },
                "no data pad",
            ),
            (
                Claim {
                    what: Some(claim::What::Dvp(DvpClaim {
                        data_pins: vec![1, 2, 3],
                        ..Default::default()
                    })),
                },
                "eight data pads",
            ),
            (
                Claim {
                    what: Some(claim::What::Twai(TwaiClaim::default())),
                },
                "rx_pin",
            ),
            (
                Claim {
                    what: Some(claim::What::SpiMaster(SpiMasterClaim::default())),
                },
                "chip-select",
            ),
        ];
        for (claim, want) in cases {
            let wasm = wat_part_claims(vec![claim]);
            let err = Part::load("x", &wasm, &PartConfig::default())
                .err()
                .expect("must refuse");
            assert!(err.contains(want), "{err} lacks {want}");
        }
    }
}
