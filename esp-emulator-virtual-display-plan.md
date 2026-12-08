# Virtual DSI display part for esp-emu — plan

- **Fork:** `kielforeman-collab/esp-emulator`, forked from `espressif/esp-emulator`
  at HEAD `6279ab4` (v1.5.0), cloned on the Fedora desktop at
  `~/workspace/esp-emulator-fork`. This plan was researched against the VM copy
  at `~/workspace/esp-emulator` (same HEAD, read-only, nothing run or edited).
- **Goal:** a **high-performance, easy-to-use** virtual display for the
  Waveshare 10.1-inch MIPI-DSI panel (1280×800 landscape, RGB565 — and any
  other DSI resolution) that runs **in real time** with one-command launch,
  zero-config auto-sizing, and sub-frame live updates instead of the current
  `dsi-view` file dump to `dsi.png`.
- **Target firmware:** OpenSolarPi ESP32, `muse/` build,
  `firmware/open-solar-esp32/muse/src/display.rs` + `touch.rs`.
- **Date:** 2026-12-08. Status: plan only. Nothing in the fork has been changed.

## 0. Headline findings (read this first)

1. **Yes — a `.wasm` part *can* claim DSI today, at the protocol level.**
   `proto/esp_cosim.proto` defines `DsiClaim { virtual_channel }` (field 20 of
   `Claim`) and `EmulatorMessage.dsi_event = 36`, and `proto/PART_ABI.md`
   documents `DsiEvent` (command / `DpiFormat` / `DpiRows`) and requires a
   part that claims a DSI panel to offer a buffer of **at least 131,072 bytes**.
   DSI is **not** in PART_ABI.md's "What a part cannot claim yet" list (that
   list is only SPI-master, SDIO, and the clock). The claim names **no pads**:
   DSI lanes are dedicated pads outside the GPIO matrix; the virtual channel
   (0–3, exclusive per channel) is the only selector, and the claim is refused
   on a chip with no DSI host (in practice ESP32-P4 only).
2. **But no part does it today, and the part SDK does not support it.**
   `esp-part/src/lib.rs` has **no** `dsi()` claim helper, no `on_dsi_event`
   `Device` method, no `DsiClaim`/`DsiEvent`/`DpiFormat`/`DpiRows` in its
   `pub use proto::{...}` list or `prelude`, and its `on_message` dispatch
   (`Part::on_message`, ~line 1046) handles `UartTx`, `PwmState`, `GpioEdges`,
   `EnLevel`, `I2sFormat`, `I2sOut`, `DvpFormat`, `CsiFormat`, `TwaiBus`,
   `TwaiTx` — and drops `DsiEvent` into `_ => {}` (silently ignored). There is
   **no example DSI panel part** in `examples/parts/` (only SSD1306 on I2C and
   CO5300 on QSPI draw screens). So the missing work is in the **fork's own
   code** (`esp-part` + a new example part), not in writing a part against the
   existing SDK.
3. **The emulator core is not in this repo, so it cannot be forked/patched.**
   The README says: "This repository holds the installer, the guides, helper
   tools, example parts and test apps. Prebuilt binaries are on the releases
   page." There is no Rust core source in the clone (no `esp-emu` binary crate;
   only `esp-emu-relay`, `esp-part`, `examples/`, `tools/`, `proto/`, `docs/`).
   The DSI host modelling, the `--cosim-tcp` router, the `--cosim-board` host
   and `part-worker.js` are all in the **prebuilt** binary / wasm tarball.
   Consequence: the plan must work **within the published ABI**. If Phase 0
   (below) shows the prebuilt host does *not* actually deliver `DsiEvent` to a
   `.wasm` part despite the ABI promising it, that is a **closed-core gap that
   the fork cannot fix** — the only recourse is an upstream issue/discussion
   (or the `--cosim-tcp` live viewer route). Do not start writing the panel
   before Phase 0 proves delivery.
4. **Performance & usability come from pairing an optimized `.wasm` part with
   a zero-friction live viewer.**
   - **Inside `esp-part` + `dsi_panel.wasm`:** add zero-copy
     `Device::render_into(&mut self, buf: &mut [u8]) -> usize` (eliminates
     a 4 MiB shadow buffer and an extra memcpy per band), track dirty rows in
     a **per-row bitset** (preserving disjoint diffs instead of CO5300's
     bounding box — up to 10× less work on dashboard UIs), store the
     framebuffer natively (RGB565/BGR888), convert on the fly with LUT +
     packed `u32` writes, size the shared buffer to **4 MiB + 8 B** (full
     1280×800 RGBA frame in **one** call), and support `on_input("redraw")`
     for instant repaint when a viewer attaches late.
   - **Two live viewers for two use cases:**
     - **Daily native desktop dev (`tools/dsi-live.py`, pure Python stdlib):**
       one-command launcher (`python3 tools/dsi-live.py --firmware app.bin`)
       that runs native-speed `esp-emu` and streams pushed binary `DpiRows`
       over `--cosim-tcp` (raw RGB565 — **zero polling, zero ASCII-hex
       inflation**, 4× less IPC traffic than `--control-tcp` RGBA-hex) to a
       live `<canvas>` UI with FPS HUD, fit/zoom, screenshot (`S`), reset
       (`R`), and click/drag touch forwarding. Also supports `--control-tcp`
       attach mode for testing `dsi_panel.wasm` directly on `--cosim-board`.
     - **Browser emulation (`dsi-demo.html` + `dsi_panel.wasm`):** drag-and-drop
       `.bin` page using zero-copy `ImageData` views over worker `Uint8Array`
       and `requestAnimationFrame` backpressure — zero install, works with
       `gt911.wasm`.
5. **`dsi-view` stays the oracle and fallback.**
   `tools/cosim_tcp/devices/dsi_view.py` already proves the core emits
   `DsiEvent`s for this firmware; `tools/dsi-live.py`'s binary `--cosim-tcp`
   mode uses the exact same wire stream in real time (zero PNG file polling),
   so even if Phase 0 hit a prebuilt-core snag, you still get a 60 FPS native
   live display immediately.

## 1. How virtual parts work today

### 1.1 The contract: `proto/PART_ABI.md` + `proto/esp_cosim.proto`

- A part is a **WebAssembly module** (`.wasm`, `cdylib` crate). It runs
  sandboxed, outside the emulator, and cannot reach the network, files, or
  anything outside itself.
- Two hosts implement the same ABI and are held to one recorded transcript:
  the **native emulator** behind `--cosim-board`, and the **browser's**
  `part-worker.js`. A part written once runs in both.
- Exports (required unless noted): `part_abi_version` (= 1),
  `part_buffer` / `part_buffer_len`, `part_configure`, `part_register`,
  `part_on_pins`, `part_poll`, plus optional `part_on_bus` (I2C/SPI),
  `part_on_message` (one-way messages), `part_state`, `part_render`,
  `part_audio_*`, `part_video_format` / `part_video_in`.
- **One shared buffer**, owned by the part. The host writes a question there,
  calls the function, reads the answer back from the same place. A host never
  writes more than `part_buffer_len()`; a message that does not fit is not
  handed over, never truncated. A part that needs more than the buffer can grow
  its memory (native host caps wasm memory at **64 MiB**).
- Call order: `part_configure` (board placement) → `part_register` (claims) →
  `part_on_pins` (levels at accept) → run: `part_on_pins` on pin changes,
  `part_on_bus` per bus transaction, `part_on_message` → `part_poll` per
  one-way message, `part_poll` after every pin change and every 1 ms heartbeat
  (called repeatedly until it returns 0, max 256 answers), `part_render` /
  `part_state` whenever somebody looks/draws (never by the emulator itself).
- **Claims** (`Register.claims`) are exclusive where they must be: a pin, an
  I2C address, an SPI chip-select, a DSI virtual channel. A part the chip
  refuses stops the run before the firmware starts, with the reason.
- **Reset:** the chip resets, the board does not. A part keeps its state, its
  driven levels are re-applied, `part_on_pins` is called with post-reset
  levels, and emulated time restarts near zero (treat held deadlines as void).

### 1.2 The Rust SDK: `esp-part/`

- `esp-part/src/lib.rs` (~2,060 lines) is the ABI done once: a part is a type
  implementing `Device`, plus one `export_part!` line. `cargo test` runs the
  device on the host, no emulator needed. Build:
  `rustup target add wasm32-unknown-unknown && cargo build --release
  --target wasm32-unknown-unknown` → `target/wasm32-unknown-unknown/release/<name>.wasm`.
- Helpers already present (the DSI ones are the gap — see §3):
  `drives` / `watches` / `reads_pwm` / `reads_edges`, `serial`, `can_bus`,
  `analog`, `en`, `i2s`, `dvp`, `csi`, plus `camera::Sensor` /
  `camera::Stream` for cameras. `Device` has `on_dvp_format` /
  `on_csi_format` as the pattern to copy for DSI.
- `export_part!(Device, buffer = N)` sets the shared-buffer size.
  CO5300 uses `buffer = 1048576` (1 MiB) and OV5647 uses `buffer = 6220800`
  (6.2 MiB). **A DSI part needs `buffer >= 131072`** (ABI requirement, §2);
  using **`buffer = 4194312`** (4 MiB + 8 B header) fits a full 1280×800 RGBA
  frame in **one** `render` call with zero extra shadow buffer via
  `render_into` (see §5.3).

### 1.3 The two display parts to copy

**SSD1306** (`examples/parts/ssd1306/`, 128×64 mono OLED on I2C):

- `ON_BUS = true`, `I2cClaim { addr: 0x3C default, scl, sda }`.
- `on_bus` parses the control byte (command vs display data) into GDDRAM;
  `render` hands out 1,024 bytes (1 bit/pixel, rows top-first, MSB leftmost)
  when changed, else `None` ("nothing new costs nothing").
- `state` reports `on`, `inverted`, `width=128`, `height=64`, `format=mono`.

**CO5300** (`examples/parts/co5300/`, 480×480 AMOLED on QSPI — the closest
model to ours):

- `ON_BUS = true`, `SpiClaim { cs, clk, mosi/miso/wp/hd }` + `drives(TE)`.
- `on_bus` parses the 4-byte QSPI opcode word (`0x02` command, `0x32`
  quad-data, `0x03` read), then DCS commands: `01` SWRESET, `10/11` sleep,
  `28/29` display off/on, `2A/2B` column/row window, `2C/3C` memory write,
  `3A` pixel format (RGB565 = 2 B/px, RGB666/888 = 3 B/px), `34/35` TE,
  `51` brightness. Pixels land in an RGBA framebuffer; `render` hands out
  **only the dirty rows**, with an 8-byte header (first row, row count,
  width, height — each u16 LE) followed by those rows as RGBA, top to bottom.
  Off/asleep ⇒ dark, whatever the memory holds. Note: CO5300 emits all dirty
  rows in **one** call (`self.dirty.take()`) because its full 480×480 RGBA
  frame + header (921,608 B) fits inside its 1 MiB buffer — it does **not**
  implement multi-call banding, which `dsi_panel` must add itself (see §5.3).
- `poll` pulses the TE pin (1 ms high at each 60 Hz refresh, sent as a run of
  8 refreshes, 20 ms ahead) while TE is on.
- Unit tests in the same file drive it through `on_bus`/`render`/`poll`
  without an emulator — the pattern Phase 1 must copy.

### 1.4 Board files and driving parts

- Board JSON, run with `--cosim-board board.json`:
  ```json
  { "parts": {
      "display": { "module": "co5300.wasm",
                   "pins": { "CS": 50, "SCK": 42, "D0": 36, "D1": 51, "D2": 35, "D3": 9, "TE": 43 } },
      "touch":   { "module": "cst9220.wasm",
                   "pins": { "SCL": 3, "SDA": 56, "INT": 6 } }
  } }
  ```
  (mosaico board; OLED board is `{"oled": {"module": "ssd1306.wasm",
  "pins": {"SCL": 6, "SDA": 5}}, "button": {...}}`.)
- A board entry may also carry **settings**: PARTS.md §"Run parts…" —
  "A part may take settings there too, such as a camera's `XCLK_HZ` or a
  panel's `W` and `H`: a value is handed to the part as it is, and only a pin
  the part claims is checked against the chip's pads." Those settings arrive
  in `PartConfig.pins` (`map<string, uint32>` in the proto) — i.e. the same
  map carries both GPIO numbers and numeric settings, distinguished by name.
  `addr` is a separate board field (`"addr": "0x45"` or `69`; hex as a string).
- Control channel (`--control-tcp HOST:PORT`, one command per line):
  `part list`, `part NAME add MODULE [PIN=GPIO ...] [addr=N]` (hot-plug while
  running), `part NAME remove`, `part NAME input KIND`,
  `part NAME input set:QUANTITY=VALUE`, `part NAME state`,
  **`part NAME render`** — "what the part draws that is new since it was last
  asked, in hex: `ok 0ff0...`, in the layout the part states. `ok` alone when
  nothing is new; `err` for a part without `part_render`".
- **Key consequence for "real time": `part_render` is pull-based.** Nothing
  in the emulator pushes pixels to a viewer. Real-time display = a host that
  polls `render` often (the browser page redraws its picture of the part on
  each `render` message; on the CLI a script must loop `part display render`
  over the control socket and convert the hex to an image). There is no
  push/frame-callback channel to add in the fork — the browser host and the
  native host are both prebuilt.

## 2. How MIPI-DSI is handled today

### 2.1 The core side (prebuilt — observe, don't assume you can change it)

- `docs/guides/FEATURES.md`: **MIPI DSI · CSI · ISP · H.264 is ✅ on P4 only.**
  "MIPI DSI on P4: `esp_lcd` starts a DPI panel and refreshes it. A program
  connected with `--cosim-tcp` receives the panel commands and the frames, and
  `tools/cosim-tcp.py PORT dsi-view` displays them."
- `docs/guides/HOST-INTERFACES.md` (§ DSI, ~line 457): "`dsi-view` is the
  panel on ESP32-P4's MIPI-DSI link: it draws what the firmware shows, through
  the stock `esp_lcd` DSI bus, DBI command channel and DPI panel, into a PNG."
  A panel claims a virtual channel (`dsi_claim(vc)`, 0 unless the firmware
  says otherwise), **not pads**. "The device draws the frame buffer; it does
  not apply the panel's own state (sleep, display off, brightness). A read
  the firmware makes of the panel is answered by the emulator with zeros."
  "There is no command-line flag that writes frames: the device is that."
- The firmware side is stock IDF: `esp_lcd_new_dsi_bus` → `esp_lcd_new_panel_dpi`
  → `panel_reset` / `panel_init` / `panel_disp_on_off(true)` →
  `esp_lcd_panel_draw_bitmap` per redraw. No firmware change is needed for a
  virtual panel — the firmware never knows the component is virtual.

### 2.2 The wire protocol: `DsiEvent` (proto, fields 1832–1905)

One `EmulatorMessage.dsi_event` (payload 36, emu → consumer), three arms:

| Arm | Meaning |
|---|---|
| `DsiCommand { dt, data }` | One packet the firmware sent through the generic (DBI) interface, as sent, in order. `dt` = MIPI data type: `0x05` DCS short write, `0x15` DCS short write +1 param, `0x39` DCS long write, `0x03/0x13/0x23/0x29` generic writes, `0x04/0x14/0x24` generic + `0x06` DCS reads. Short packet: `data` = 2 header bytes (command, parameter); long: payload (command, then parameters). A panel that attaches late is first sent the packets it missed (last 256 on the link). **Reads are answered by the emulator with zeros** — a panel across this boundary answers too late; the part sees the request and may ignore it. |
| `DpiFormat { streaming, width, height, format }` | The video stream's size and pixel layout, sent **when it changes**. `format`: `RGB565_LE` (1, 16-bit LE words — what `esp_lcd`/LVGL write) or `BGR888` (2, 3 bytes B-G-R). A stream the emulator does not carry (RGB666, YUV) is not described at all. `streaming=false`: stream stopped, "what the glass shows is the panel's business". |
| `DpiRows { frame, y, rows, pixels }` | Rows of a frame that **differ** from the last frame this consumer was sent, in the frame buffer's own bytes. A still screen sends nothing; the first frame after attach / chip reset / format change comes whole. Pieces of **at most 64 KiB of pixels, always whole rows**; `pixels` is exactly `rows` rows of `DpiFormat.width`. `frame` increments per frame, same on all of one frame's rows. |

### 2.3 The TCP consumer today: `tools/cosim_tcp/devices/dsi_view.py`

- `claims() = [wire.dsi_claim(vc)]` (default vc 0, `--vc` flag).
- `dsi(ev)`: `command` → print if `--commands`; `format` → (re)allocate
  `fb = bytearray(w*h*bpp)`, print `stream on/off: WxH`; `rows` → copy pixels
  into `fb` at `y*w*bpp`, mark dirty. `render()` converts the whole fb to
  RGB rows; `Picture` rewrites the PNG at most every `--every` seconds and
  once more on exit. It does **not** apply sleep/display-off/brightness.
- This is the reference implementation of a DSI consumer in ~100 lines, and
  the proof that the core emits these events for our firmware. The part
  (Phase 1) is the same state machine, moved inside a `.wasm` part, with
  `part_render` in place of the PNG writer.
- **Exclusivity warning:** one consumer per virtual channel. A part claiming
  vc 0 and `dsi-view` claiming vc 0 at the same time will fight; run one or
  the other, never both on the same channel.

## 3. What is MISSING for a real-time virtual DSI display part

| # | Piece | Exists today? | Where the change goes |
|---|---|---|---|
| 1 | Proto + ABI contract for DSI | **Yes.** `DsiClaim`, `DsiEvent`, `DpiFormat`, `DpiRows`, `DpiPixelFormat` in `proto/esp_cosim.proto`; `DsiEvent` documented in `proto/PART_ABI.md` (incl. ≥131,072-byte buffer rule). No proto change needed. | — (none) |
| 2 | Core routing of `DsiEvent` to a `.wasm` part | **Unknown — must be proven (Phase 0).** The ABI promises it and DSI is absent from the "cannot claim yet" list, but the core is prebuilt and not in the repo, so this cannot be inspected — only tested empirically. If it is not delivered, the fork cannot fix it (see §0.3). | Prebuilt core (upstream) — *not* forkable |
| 3 | `esp-part` DSI support | **No.** No `dsi()` claim helper, no `on_dsi_event` trait method, no DSI types in `pub use proto` / `prelude`, `on_message` drops `DsiEvent`. | **Fork: `esp-part/src/lib.rs`** (add, mirroring `csi()` / `on_csi_format`) |
| 4 | A DSI panel part | **No.** No `examples/parts/*dsi*`. | **Fork: new `examples/parts/dsi_panel/`** (Rust, `esp-part`-based, modelled on `co5300`) |
| 5 | A board that wires it | **No.** No board JSON with a DSI display. | **Fork: new `examples/boards/dsi/`** (`board.json` + README) |
| 6 | A real-time viewer | **Partial.** Browser: `part-worker.js` + demo pages already poll `render` (prebuilt; Mosaico page is the working example). Native desktop: no live window/viewer yet, and `--control-tcp` `part NAME render` hex-encodes bytes. | **Fork: `tools/dsi-live.py`** (one-command native launcher + high-FPS live viewer, Phase 1b) + **`dsi-demo.html`** (browser demo page, Phase 1c) |
| 7 | Panel init-command handling | **Part-side, to write.** The panel's DBI commands arrive as `DsiCommand`s; the part must interpret the DCS subset it cares about (see §4). | New part (§4) |
| 8 | Touch | **Separate, later.** GT911 is an I2C part, independent of DSI (see §4.3, Phase 2). | Fork: new `examples/parts/gt911/` |

### The exact `esp-part` gap (for the implementer)

In `esp-part/src/lib.rs`:

- `pub use proto::{...}` (line ~49) and `pub mod prelude` (~line 58) do not
  re-export `dsi_event`, `DsiClaim`, `DsiCommand`, `DsiEvent`, `DpiFormat`,
  `DpiRows`, `DpiPixelFormat` (`dsi_event` is needed to match
  `dsi_event::What::{Command, Format, Rows}`).
- No helper next to `csi()` (~line 165):
  ```rust
  /// The claim to be the MIPI-DSI panel on virtual channel `vc`.
  /// The chip has one DSI host and its lanes are dedicated pads, so it names none.
  pub fn dsi(virtual_channel: u32) -> Claim {
      Claim { what: Some(claim::What::Dsi(DsiClaim { virtual_channel })) }
  }
  ```
- `Device` trait has no `on_dsi_event(&mut self, _event: &DsiEvent, _at_ns: u64) {}`,
  and the trait doc for `ON_MESSAGE` (~line 183) does not list DSI.
- `Part::on_message` (~line 1046) needs:
  `Some(Payload::DsiEvent(e)) => self.device.on_dsi_event(&e, msg.sim_time_ns),`
  (confirm the generated prost variant name — `Payload::DsiEvent` — from
  `esp_cosim.proto` field 36 before writing it).
- **High-performance zero-copy render hook (`Device::render_into`):** today
  `Part::render` (~line 1114) calls `self.device.render() -> Option<&[u8]>`
  and then `self.buffer[..len].copy_from_slice(picture)`, forcing large
  display parts to hold a duplicate 1–4 MiB `self.out: Vec<u8>` and copy every
  band twice. Mirroring `Device::audio_out(&mut self, buf: &mut [u8]) -> usize`,
  add a backwards-compatible default method on `Device`:
  ```rust
  /// Write the picture directly into the part's shared buffer, returning its
  /// length in bytes (0 for nothing new). Defaults to copying from `render()`.
  fn render_into(&mut self, buf: &mut [u8]) -> usize {
      let Some(picture) = self.render() else { return 0 };
      let len = picture.len();
      assert!(len <= buf.len(), "{}: a {len}-byte picture does not fit its {}-byte buffer", Self::NAME, buf.len());
      buf[..len].copy_from_slice(picture);
      len
  }
  ```
  and update `Part::render(&mut self)` to split-borrow `let Self { buffer, device } = self;`
  and call `device.render_into(&mut buffer[..])` (asserting `len <= N`).
  Existing parts (`ssd1306`, `co5300`) stay 100% unchanged; `dsi_panel`
  overrides `render_into` to write directly into `buf` with zero shadow
  allocation, zero extra memcpy, and automatic access to `buf.len()`.
- Add unit tests in `esp-part` mirroring the existing `on_dvp_format` /
  `on_csi_format` test (~line 1813): a part with `ON_MESSAGE = true` that
  records the `DsiEvent` it was told, plus a `render_into` direct-write test.
- Note the buffer rule in the helper's docs: a DSI part must be exported with
  `buffer >= 131072` or the host refuses it at load.

## 4. The target panel and firmware (facts, not assumptions)

### 4.1 Panel

- **Waveshare 10.1-inch MIPI-DSI capacitive touch display, 1280×800
  landscape, RGB565.** Exact SKU, panel controller IC, init sequence, timing
  and backlight/reset wiring are **unverified** (OpenSolarPi PLAN.md Q1 —
  checklist item, Kiel to confirm from the listing / on arrival).
- The firmware's timing values are placeholders for a generic 1280×800@60
  panel (76 MHz pixel clock, 2-lane DSI @ ~500 Mbps/lane). Wrong timing shows
  as a shifted/torn image on real hardware, not a crash; in the emulator the
  timing is irrelevant — only `width`, `height` and `format` from `DpiFormat`
  matter.

### 4.2 What the Muse firmware actually sends

From `firmware/open-solar-esp32/muse/src/display.rs` (read-only reference):

- `esp_lcd_new_dsi_bus { bus_id: 0, num_data_lanes: 2, lane_bit_rate_mbps: 500 }`
- `esp_lcd_new_panel_dpi { virtual_channel: 0, dpi_clock_freq_mhz: 76,
  pixel_format / in_color_format / out_color_format: RGB565, num_fbs: 1,
  video_timing: 1280×800 }`
- Then `panel_reset` → `panel_init` → `panel_disp_on_off(panel, true)`, and
  per redraw `esp_lcd_panel_draw_bitmap(panel, 0, 0, 1280, 800, fb)` — a
  **full-frame** push from a ~2 MB RGB565 framebuffer in PSRAM.
- **No vendor init sequence (and no DBI DCS commands).** In ESP-IDF,
  `esp_lcd_new_panel_dpi` creates a pure DPI video-stream panel with no DBI
  `esp_lcd_panel_io_handle_t`; its `init`/`disp_on_off` controls the DPI
  bridge/clock and does **not** emit DCS `SLPOUT (0x11)` or `DISPON (0x29)`
  packets (those only come from a vendor DBI wrapper driver). `RESET_GPIO`
  and `BACKLIGHT_GPIO` are also `-1` (skipped). The part must therefore:
  - **default to `on = true, asleep = false`** (unlike CO5300, which defaults
    to off/asleep), so a pure-DPI firmware that sends zero `DsiCommand`s
    displays immediately once `DpiFormat`/`DpiRows` arrive;
  - still honor `SLPIN`/`SLPOUT` (`0x10`/`0x11`) and `DISPOFF`/`DISPON`
    (`0x28`/`0x29`) when a firmware *does* send them over DBI — filtering
    `DsiCommand.dt` to DCS write types (`0x05`, `0x15`, `0x39`) so generic
    writes or read requests are not misread as DCS opcodes;
  - ignore any other command it does not model (accept and change nothing),
    rather than failing on an unknown opcode;
  - **not** depend on receiving a vendor init table to know the panel size —
    size comes from `DpiFormat`, not from commands (see §5);
  - remember reads are answered with zeros by the emulator, so the firmware
    never blocks on a panel read in the emulator (on real hardware it would
    read the controller's ID/status).
- `streaming` in `DpiFormat` tells the part when the DPI stream is running;
  when it stops, "what the glass shows is the panel's business" — keep the
  last frame (do not clear it).

### 4.3 Touch is a separate part (GT911, I2C)

- `muse/src/touch.rs`: GT911, I2C address **0x5D (default) or 0x14**,
  400 kHz, status register `0x814E` (bit 7 = data ready, low nibble = count),
  point 1 at `0x814F` (id, X lo/hi, Y lo/hi, size lo/hi), write `0` to `0x814E`
  to clear. Coordinates in 1280×800 units.
- **But touch is currently disabled in the firmware**: `TOUCH_SDA_GPIO` /
  `TOUCH_SCL_GPIO` are `-1` and `Touch::disabled()` is the default — "I2C bus
  pins, GT911 address and reset GPIO are UNVERIFIED (PLAN.md Q1)". So a GT911
  part has nothing to talk to until the firmware enables touch with real pins.
  Model it on `examples/parts/cst9220/` (same shape: I2C claim + INT pin
  driven low per new report + `on_input` tap/drag/lift + 16-bit register
  addressing), but with the GT911 register map above instead of CST9220's
  `0xD000` report. Phase 2 only.
- A DSI display part must **not** bundle touch: one part per component, like
  the Mosaico board (separate `display`, `touch`, `gauge`, `codec`, `imu`
  entries). The display part claims only `DsiClaim` (+ optionally watches
  reset/backlight GPIOs if the board ever wires them).

## 5. Requirements: configurable sizing, high performance, and ease of use

*(Kiel's sizing decision, 2026-12-08 — a requirement, not a suggestion.)*

The virtual display must **handle all DSI sizes** (1280×800 as the default for
the Waveshare panel, not hard-coded), run at **smooth real-time frame rates**
with minimal CPU/memory overhead, and be **one-command easy to launch and
interact with**.

### 5.1 Zero-config defaults + optional overrides in board JSON

Board entries may carry settings alongside pins (PARTS.md: "A part may take
settings there too, such as a camera's `XCLK_HZ` or a panel's `W` and `H`").
Those settings arrive in `PartConfig.pins` (`map<string, uint32>`), i.e. the
part reads them by name in `configure()`.

**Zero-config minimal board entry** (works for any DSI firmware on VC 0):

```json
{ "parts": { "display": { "module": "dsi_panel.wasm" } } }
```

**Explicit / customized board entry** (when overriding channel, pre-boot
geometry, or wiring optional GPIOs):

```json
"display": { "module": "dsi_panel.wasm",
             "pins": { "W": 1280, "H": 800, "VC": 0, "FORMAT": 1 } }
```

- `W` / `H`: initial / expected width and height in pixels. Defaults
  `1280` / `800`. Automatically overridden once `DpiFormat` arrives.
- `VC`: DSI virtual channel, 0–3. Default `0` (matches the firmware).
- `FORMAT`: initial expected pixel format, `1` = RGB565_LE, `2` = BGR888
  (the `DpiPixelFormat` enum values). Default `1`. Both RGB565_LE and BGR888
  must be supported; RGB666/YUV are out of scope (the emulator does not
  describe those streams — see §2.2).
- No GPIO pins are needed for the display itself (DSI lanes are not GPIOs).
  Optional future pins, by name, if the board ever wires them: `RESET`
  (active low), `BACKLIGHT` (active high) — watched, not driven, and never
  required.
- A board that omits `pins` completely still works out of the box. The part
  must never refuse a resolution it was not compiled for.

### 5.2 Adapting when the firmware changes size

- **The firmware's `DpiFormat` is authoritative; board settings are only the
  initial hint.** On every `DpiFormat` event the part compares
  `(width, height, format)` against what it currently holds and, on any
  change: reallocates its framebuffer to the new geometry, marks all rows
  dirty, and updates `part_state` (`width`, `height`, `dpi_format` — keeping
  `format` reserved for the `part_render` output layout so the two keys do
  not collide). The first frame after a format change arrives whole from the
  emulator.
- **Safety cap:** guard against corrupted or absurd `DpiFormat` dimensions
  (`width == 0 || height == 0 || width > 4096 || height > 4096 ||
  width * height * bpp > 32 MiB`) so malformed metadata never triggers a WASM
  OOM trap inside the 64 MiB native memory cap.
- Growing beyond the board's initial `W`/`H` must work seamlessly; shrinking
  must zero the new buffer so no stale pixels remain.
- `streaming=false` must **not** clear the framebuffer (see §4.2).

### 5.3 High-performance rendering pipeline inside `dsi_panel.wasm`

| Size | RGB565 frame | BGR888 frame | RGBA frame (render output) | Full-screen `render` calls (4 MiB buf) |
|---|---|---|---|---|
| 640×480 | 614,400 B | 921,600 B | 1,228,800 B | **1** |
| 800×600 | 960,000 B | 1,440,000 B | 1,920,000 B | **1** |
| 1280×800 (default) | **2,048,000 B** | 3,072,000 B | **4,096,000 B** | **1** |
| 1920×1080 | 4,147,200 B | 6,220,800 B | 8,294,400 B | **2** |

Six concrete optimizations keep `dsi_panel.wasm` fast enough for smooth
real-time UIs within the 64 MiB native WASM cap:

1. **Zero-copy `Device::render_into(&mut self, buf: &mut [u8]) -> usize`:**
   writes the 8-byte header + converted pixel band straight into the shared
   WASM buffer instead of returning `&self.out` for `Part::render` to memcpy
   a second time (see §3). Saves 4 MiB of WASM RAM and removes 1 full-band
   copy on every render call.
2. **4 MiB + 8 B shared buffer (`export_part!(DsiPanel, buffer = 4194312)`):**
   upstream camera parts already use 3–6.2 MiB (`sc101iot`: 3,145,728;
   `ov5647`: 6,220,800). With `render_into`, total WASM RAM at 1280×800 is
   only **~6.2 MB** (2.0 MB native fb + 4.0 MB buffer — <10% of the 64 MiB
   cap), yet an **entire 1280×800 RGBA redraw fits in ONE `render` call**
   (4,096,008 B ≤ 4,194,312 B) with zero mid-frame tearing and zero extra
   round-trips. Larger panels (e.g. 1920×1080) still band cleanly via
   `max_rows = (buf.len() - 8) / (width * 4)` (2 calls at 1080p), and partial
   redraws emit **only** their dirty bytes regardless of buffer capacity.
3. **Per-row dirty bitset (`Vec<u64>`), NOT a single `(min_y, max_y)` span:**
   CO5300 tracks one bounding box `(first, last)`. On a dashboard UI (e.g.,
   OpenSolarPi updating a 40-row top status bar and a 40-row bottom footer),
   a bounding box collapses to `(0, 799)` — re-sending **100% of the screen
   (4.1 MB)** when only **10% (410 KB)** changed, throwing away the
   emulator's own row-diffing! A 1-bit-per-row bitset (`Vec<u64>`, 16 bytes
   for 1080p) preserves disjoint row runs:
   - On `DpiRows`: compare each incoming row slice against `self.fb`
     (`src != dst`); copy and set the row's dirty bit **only** when bytes
     actually differ (eliminates spurious redraws on identical frames).
   - On `render_into`: find the first set dirty bit (`trailing_zeros()`),
     extend across contiguous dirty rows (bridging tiny 1–2 row clean gaps so
     anti-aliased text doesn't fragment into dozens of micro-calls, while
     skipping large clean regions), cap to `max_rows`, emit that band, and
     clear only those bits.
   - **Result:** up to **10× less bandwidth and CPU** on dashboard / partial
     updates.
4. **Native-format framebuffer + LUT-based pixel conversion + zero per-frame
   allocations:**
   - Store `self.fb` in the incoming DPI format (`RGB565_LE` or `BGR888`),
     halving WASM RAM and keeping `DpiRows` ingestion to a direct row compare
     + `copy_from_slice` (overwritten frames before the next `render` cost
     zero conversion).
   - Convert only emitted dirty rows in `render_into`: for RGB565_LE → RGBA,
     use 128 bytes of L1-hot channel lookup tables (`R5[32]`, `G6[64]`,
     `B5[32]`) writing packed `u32` RGBA words (`0xFF00_0000 | b<<16 | g<<8 | r`)
     directly into `buf` (benchmark vs a lazily-built 256 KiB `[u32; 65536]`
     direct LUT in `cargo test` and pick the faster one on `wasm32`).
   - When off/asleep (`!on || asleep`), fill `buf` in `u32` chunks
     (`0xFF00_0000u32.to_le_bytes()`) instead of per-pixel `flat_map`.
   - Zero heap allocations during `on_dsi_event` or `render_into` once
     `DpiFormat` is established.
5. **CO5300-compatible band header (`format=rgba-rows`):**
   8-byte header (`first_row`, `row_count`, `width`, `height`, each `u16` LE)
   followed by `row_count * width * 4` RGBA bytes. One layout across both
   display parts (`co5300` and `dsi_panel`) means browser `<canvas>` uses
   zero-copy `ImageData` views with no JS color conversion.
6. **`on_input("redraw")` for instant late-attach / reconnect recovery:**
   `PART_ABI.md` specifies that `part_render` returns nothing when a screen
   is static. Without a refresh trigger, closing and reopening a viewer (or
   reloading a browser tab) against a static screen leaves the viewer blank
   until the firmware next redraws. Implementing `on_input("redraw")` to mark
   all rows `0..height` dirty lets any viewer request the full current screen
   on connect in one standard ABI call (`part display input redraw` /
   `{ type: "input", kind: "redraw" }`).

### 5.4 Ease-of-use & live viewing architecture (picking the right transport)

Because `--control-tcp` `part NAME render` is prebuilt to return **ASCII hex**
(2× byte inflation + polling) while `--cosim-tcp` pushes **raw binary
`DpiRows`** immediately (raw RGB565, 0 hex overhead, 0 polling delay), the
cleanest, fastest, easiest experience uses **two complementary viewers**:

| Mode | Emulation Speed | Display Transport | Full 1280×800 Frame | Typical Partial Update (80 rows) | Best For |
|---|---|---|---|---|---|
| **Native Desktop Live (`tools/dsi-live.py`, `--cosim-tcp` default)** | **Native (5–10× faster than browser WASM)** | Pushed binary `DpiRows` (raw RGB565) → local WebSocket → `<canvas>` with 65K `Uint32Array` LUT + dirty-rect `putImageData` | **2.0 MB, ~1–3 ms**, 0 poll delay | **205 KB, <1 ms** | **Daily ESP32-P4 / Slint desktop dev** |
| **Browser Live (`dsi-demo.html` + `dsi_panel.wasm`)** | Browser WASM | Worker `Uint8Array` (`rgba-rows`, 4 MiB buf = 1 call, zero-copy `ImageData` view) | **4.1 MB (1 call), <5 ms** paint | **410 KB (1 call), <1 ms** | **Zero-install browser demos, upstream parity** |
| **Native Board (`--cosim-board` + `dsi_panel.wasm` + `--control-tcp`)** | Native | Pull ASCII hex (`part display render`, persistent TCP + `TCP_NODELAY`) | 8.2 MB hex (1 call) | 820 KB hex (1 call) | **CI/testing, `--cosim-board` part verification** |

Note that `--cosim-tcp` and `--cosim-board` run **side by side** on the same
emulator (`docs/guides/HOST-INTERFACES.md`), so native desktop runs can still
use `.wasm` parts for I2C/GPIO peripherals alongside `tools/dsi-live.py` —
just never claim DSI VC 0 on both simultaneously.

#### Design of `tools/dsi-live.py` (zero-dependency, one-command desktop experience)

- **Zero third-party dependencies:** pure Python 3 stdlib (`socket`,
  `http.server`, `hashlib`/`base64`/`struct` for RFC 6455 WebSocket,
  `threading`, `zlib` for PNG screenshot export). Works out of the box on
  Fedora, Ubuntu, macOS, Windows, Wayland, X11, and **over SSH port
  forwarding** without installing PyQt/SDL2/GTK.
- **One-command launch (default):**
  ```sh
  python3 tools/dsi-live.py --firmware ~/workspace/open-solar-esp32-muse.bin
  ```
  Automatically picks free local ports, spawns `esp-emu --chip esp32p4
  --firmware ... --cosim-tcp 127.0.0.1:<p1> --control-tcp 127.0.0.1:<p2>
  --net user` (no stale `--rom`/`--efuse`), opens/prints the local live
  display URL (`http://127.0.0.1:<http>`), streams UART console output to the
  terminal, and **cleanly terminates `esp-emu` on Ctrl-C** (zero orphan
  processes).
- **Attach mode (for existing runs or `--cosim-board` verification):**
  - `python3 tools/dsi-live.py --cosim-tcp 127.0.0.1:5595` (binary push mode)
  - `python3 tools/dsi-live.py --control-tcp 127.0.0.1:5556 --part display`
    (polls `dsi_panel.wasm` over one persistent `TCP_NODELAY` socket, sends
    `part display input redraw` on connect, drains all dirty bands per tick)
- **Fast browser canvas frontend (embedded in `dsi-live.py`, ~150 lines JS):**
  - Precomputes a 65,536-entry `Uint32Array` RGB565→ABGR LUT once (<1 ms);
    converting 1280×800 takes **<0.5 ms** in JS and uploads only the changed
    dirty rectangle via `ctx.putImageData(img, 0, 0, 0, y, w, rows)`.
  - **Built-in dev toolbar & shortcuts:**
    - **Fit / 1:1 / 2× zoom** (aspect-ratio-preserving CSS scaling so 1280×800
      fits cleanly on any laptop screen).
    - **Live HUD** (toggleable): resolution, FPS, dirty-row %, emulated time,
      transport throughput.
    - **`S` / Screenshot button:** instant lossless PNG download of the exact
      framebuffer.
    - **`R` / Reset button:** sends `reset` over `--control-tcp` without
      closing the viewer.
    - **Auto-reconnect:** survives `ChipReset` and emulator restarts cleanly.
    - **Touch-ready pointer overlay (Phase 2):** maps scaled mouse/touch
      coordinates to native `(0..W-1, 0..H-1)` and forwards `down:X,Y` /
      `move:X,Y` / `up` to GT911 (either via `--control-tcp` `part touch
      input ...` or a companion GT911 device on the same `--cosim-tcp`
      session).

#### Design of `dsi-demo.html` + `tools/setup-dsi-web.sh` (browser experience)

- **Drag-and-drop `.bin` loader:** drop any ESP32-P4 firmware `.bin` onto the
  page and click **Run** (no hand-editing JS filenames).
- **Zero-copy band painting:** constructs a `Uint8ClampedArray` view over
  `bytes.buffer` at offset `bytes.byteOffset + 8` and calls
  `ctx.putImageData(new ImageData(view, w, count), 0, firstRow)` directly.
- **In-flight backpressure:** tracks `pendingRender`; on `requestAnimationFrame`
  issues `render`, drains immediately while `bytes !== null`, and pauses until
  the next animation frame once `bytes === null` (zero worker queue buildup,
  zero idle CPU/copy).
- **One-command setup (`tools/setup-dsi-web.sh <path/to/www>`):** builds
  `dsi_panel.wasm` (`--release --target wasm32-unknown-unknown`) and copies
  `dsi_panel.wasm` + `dsi-demo.html` into the unpacked release `www/` folder.

#### Measurable performance targets

| Metric | Target | How measured |
|---|---|---|
| `dsi_panel.wasm` full 1280×800 RGB565→RGBA `render_into` | **<2 ms** (0 heap allocs) | Unit benchmark in `examples/parts/dsi_panel` |
| `dsi_panel.wasm` full 1280×800 `render` round-trips | **1 call** (4 MiB buffer) | Unit test + `part display render` |
| Disjoint 40-row top + 40-row bottom update bytes | **≤410 KB** (vs 4.1 MB bounding box) | Unit test on dirty bitset |
| `tools/dsi-live.py` (`--cosim-tcp`) live desktop display | **≥30–60 FPS**, **<15 ms** frame-to-glass, **<1% CPU** idle | HUD metrics against Muse Slint animation |
| `dsi-demo.html` static-screen idle cost | **0 pixel bytes copied**, 0 queued worker messages | Browser DevTools Performance / HUD |

## 6. Phased plan

### Phase 0 — Spike: prove `DsiEvent` reaches a `.wasm` part (do this first)

**Goal:** answer the one question the fork cannot fix by code: does the
prebuilt host deliver `DsiEvent` to a part that claims `DsiClaim`?

**Work:**

1. In the fork, add a *throwaway* probe part — do not build the real panel
   yet. Because `esp-part` has no DSI support, the probe must bypass it:
   either (a) a minimal hand-written `.wasm` module implementing the ABI
   exports directly (`part_configure` / `part_register` returning a `Register`
   with `claim::What::Dsi(DsiClaim { virtual_channel: 0 })`, `part_on_message`
   recording decoded `EmulatorMessage` counters into `part_state`, buffer
   131,072+), or (b) a temporary local patch to `esp-part` adding just the
   claim + dispatch (the Phase 1 change, done early, behind no API promise).
   Prefer (b) — it is the real code path, and the probe then *is* the Phase 1
   scaffolding. Note: a `.wasm` part has no console (`println!` prints
   nowhere), so expose arrival counters/fields (`formats`, `rows`, `commands`,
   `width`, `height`, `dpi_format`) through `part_state()`.
2. Board file `examples/boards/dsi-spike/board.json` (or a scratch board
   outside the repo — do not commit scratch boards):
   ```json
   { "parts": { "display": { "module": "dsi_panel.wasm", "pins": { "W": 1280, "H": 800, "VC": 0 } } } }
   ```
3. Run the known-good firmware — the Muse bin that `dsi-view` already shows
   frames for — with the embedded rev-3 ROM (no `--rom`/`--efuse`; the Muse
   bin is rev 3.1 and the rev-0 ROM refuses it — see the 2026-12-08 log:
   "image built for silicon v3.1..v3.99 but the loaded ROM serves
   v0.0..v1.99"), optionally adding `--cosim-log events.jsonl` to record
   every message crossing the boundary:
   ```sh
   esp-emu --chip esp32p4 --firmware ~/workspace/open-solar-esp32-muse.bin \
       --cosim-board board.json --control-tcp 127.0.0.1:5556 \
       --cosim-log events.jsonl
   ```
   Then in a second terminal: query `part display state` (shows registration
   and the `DpiFormat` / `DpiRows` arrival counters) and call
   `part display render`, which should return *something* once the first
   frame lands.

**Verify (pass criteria):** `part display state` (and/or `events.jsonl`)
shows a `DpiFormat { streaming: true, width: 1280, height: 800, format:
RGB565_LE }` and at least one `DpiRows` frame, and `part display render`
returns non-empty bytes. If the part registers but **no** `DsiEvent` ever
arrives while `dsi-view` on the same firmware *does* get frames, **stop**:
the prebuilt host does not route DSI to parts, the fork cannot fix it, and
the correct move is an upstream issue with a minimal reproducer (probe part
+ board + firmware) — do not keep building the panel. Fall back to §7.

**Risks:** the probe may be refused at load for a too-small buffer (fix:
`buffer >= 131072`); a stale `--rom`/`--efuse` from earlier runs will refuse
the Muse bin before any part loads (fix: drop both flags); the part and
`dsi-view` cannot share vc 0 (run one at a time).

**Files touched:** `esp-part/src/lib.rs` (DSI claim + dispatch, provisional),
new probe part under `examples/parts/dsi_panel/` (skeleton only),
`examples/boards/dsi-spike/board.json` (scratch, preferably uncommitted).

### Phase 1 — High-performance virtual DSI display part

**Goal:** a zero-config, high-performance `dsi_panel.wasm` part that holds a
native-format framebuffer, tracks disjoint dirty rows via bitset, honours
sleep/on and `on_input("redraw")`, and writes bands zero-copy into its shared
buffer at any resolution.

**Work:**

1. **`esp-part/src/lib.rs`** — finish the Phase 0 scaffolding properly:
   re-export `dsi_event`, `DsiClaim`, `DsiCommand`, `DsiEvent`, `DpiFormat`,
   `DpiRows`, `DpiPixelFormat`; add `dsi(vc)` helper; add
   `Device::on_dsi_event(&mut self, event: &DsiEvent, at_ns: u64)` (default
   no-op); extend the `ON_MESSAGE` doc; add the `Payload::DsiEvent` arm to
   `Part::on_message`; add backwards-compatible
   `Device::render_into(&mut self, buf: &mut [u8]) -> usize` and route
   `Part::render` through it; add unit tests mirroring the DVP/CSI tests plus
   a `render_into` direct-write test.
2. **New part `examples/parts/dsi_panel/`** (new standalone crate with empty
   `[workspace]`, `esp-part = { path = "../../../esp-part" }`,
   `crate-type = ["cdylib"]`, own `Cargo.toml` / `README.md` / `src/lib.rs`,
   modelled on `co5300`):
   - `Default`: initialize `on = true, asleep = false` so pure-DPI firmware
     sending zero `DsiCommand`s displays immediately (see §4.2).
   - `configure()`: read optional `W` (default 1280), `H` (default 800), `VC`
     (default 0), `FORMAT` (default 1 = RGB565), `RESET`, `BACKLIGHT` from
     `PartConfig.pins`; omit `pins` completely and it still works with defaults;
     allocate the framebuffer lazily on first `DpiFormat`.
   - `claims()`: `[dsi(self.vc)]`
     (+ optionally `watches` on `RESET`/`BACKLIGHT` pins if wired).
   - `on_dsi_event()`:
     - `DsiCommand` → for DCS write data types (`0x05`, `0x15`, `0x39`),
       apply `SLPOUT`/`SLPIN`/`DISPON`/`DISPOFF`, ignore everything else
       (including generic writes and reads).
     - `DpiFormat` → guard dimensions (`1..=4096`, `w*h*bpp <= 32 MiB`); on
       change reallocate native-format `self.fb` + `dirty_rows: Vec<u64>`
       bitset, mark all rows dirty, update state.
     - `DpiRows` → for each incoming row, compare against `self.fb`
       (`src != dst`); copy and set its dirty bit **only** when bytes changed
       (zero spurious redraws, zero heap allocations). Handle a chip reset
       without dropping state — the emulator re-sends the first post-reset
       frame whole.
   - `on_input()`: handle `"redraw"` by marking all rows `0..height` dirty so
     reconnecting/late-attaching viewers immediately get the current static
     screen.
   - `render_into(&mut self, buf: &mut [u8]) -> usize`:
     - Write CO5300-compatible 8-byte header (`first_row`, `row_count`,
       `width`, `height`, u16 LE) directly into `buf` (zero `self.out` copy).
     - Scan `dirty_rows` bitset (`trailing_zeros()`) for the next contiguous
       dirty run (bridging ≤ 2 clean rows to avoid micro-fragmentation while
       skipping large clean regions), cap to
       `max_rows = (buf.len() - 8) / (width * 4)` (guarding `max_rows == 0`),
       convert only those rows using LUT + packed `u32` RGBA writes (or
       chunked `0xFF00_0000u32` when off/asleep), clear those dirty bits, and
       return the byte count (`0` when clean).
   - `state()`: `on`, `asleep`, `streaming`, `width`, `height`,
     `format=rgba-rows`, `dpi_format=<rgb565|bgr888>`, `vc`, `frames`.
   - `export_part!(DsiPanel, buffer = 4194312)` (4 MiB + 8 B header — fits a
     full 1280×800 RGBA frame in **1 call** with ~6.2 MB total WASM RAM;
     1920×1080 bands cleanly in 2 calls).
   - Unit tests + micro-benchmark in the part (no emulator):
     - Full 1280×800 `DpiFormat` + `DpiRows` → verify 1-call `render_into`
       output, header fields, and RGB565/BGR888 pixel accuracy.
     - Disjoint dirty-row bitset test (rows `0..40` and `760..800` dirty →
       emits two 40-row bands totaling ≤410 KB, never rows `40..760`).
     - Multi-call banding test (1920×1080 or small synthetic buffer → drains
       all bands cleanly to `0`).
     - Identical-row no-op test (re-sending identical pixels sets no dirty bits).
     - Mid-run format-change test (640×480 → 1280×800 → 320×240 reallocates
       zeroed buffer and marks all dirty; invalid/oversized dimensions ignored).
     - Sleep/display-off tests (default lit; `SLPIN`/`DISPOFF` emit dark
       frame; `SLPOUT`/`DISPON` restore held pixels) + unknown/non-DCS `dt`
       command test.
     - `on_input("redraw")` test on a clean static screen → re-emits full
       screen on next `render_into`.
     - Release-mode timing check verifying full 1280×800 RGB565→RGBA
       `render_into` completes in **<2 ms**.
3. **Board `examples/boards/dsi/board.json` + `README.md`:** minimal
   zero-config board JSON (`{ "parts": { "display": { "module":
   "dsi_panel.wasm" } } }`) plus documented explicit `W`/`H`/`VC`/`FORMAT`
   override examples and one-liner build/run commands.
4. **Docs:** `docs/guides/PARTS.md` — add the DSI panel to the parts table
   and the "Run parts" section (zero-pin claim, optional `W`/`H`/`VC`
   settings, `redraw` input). `examples/parts/dsi_panel/README.md` — render
   layout, state keys, `redraw` input, performance characteristics, and what
   it does not model (brightness, rotation, TE pin; reads answered with zeros
   by the emulator).

**Verify:**

```sh
# Build and test (each crate is a standalone workspace; there is no root Cargo.toml)
rustup target add wasm32-unknown-unknown
cargo test --manifest-path esp-part/Cargo.toml
cargo test --release --manifest-path examples/parts/dsi_panel/Cargo.toml
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/parts/dsi_panel/Cargo.toml
cp examples/parts/dsi_panel/target/wasm32-unknown-unknown/release/dsi_panel.wasm examples/boards/dsi/
# Run it (Muse bin, embedded rev-3 ROM, no --rom/--efuse)
esp-emu --chip esp32p4 --firmware ~/workspace/open-solar-esp32-muse.bin \
    --cosim-board examples/boards/dsi/board.json --control-tcp 127.0.0.1:5556
# Second terminal:
printf 'part display state\npart display render\n' | nc -N 127.0.0.1 5556
```

Pass criteria: `part display state` shows `width=1280 height=800
format=rgba-rows dpi_format=rgb565 on=true`; `part display render` returns
the full 1280×800 RGBA screen in **1 call** (`ok <hex>`), then `ok` alone
when still; sending `part display input redraw` followed by `part display
render` immediately re-emits the static frame. For 640×480 and mid-run resize
verification: confirm a 640×480 board hint reports `640×480` before
`DpiFormat` and adapts cleanly to `1280×800` when Muse starts; verify 640×480
and 1920×1080 band rendering via unit tests (and/or a 640×480 test binary).

**Risks:** `Payload::DsiEvent` variant name differs from the guess (check
generated prost code first); a `DpiRows` piece larger than the buffer is
refused at load (the 131,072 minimum is a load-time refusal — 4 MiB exceeds
it by 32×); `part_render` hex over `--control-tcp` doubles the bytes (solved
for desktop dev by Phase 1b's binary `--cosim-tcp` mode, and for browser by
Phase 1c's binary `Uint8Array` path).

**Files touched:** `esp-part/src/lib.rs`, `examples/parts/dsi_panel/`
(Cargo.toml, README.md, src/lib.rs), `examples/boards/dsi/board.json` +
`README.md`, `docs/guides/PARTS.md`.

#### Phase 1b — One-command high-FPS native live viewer (`tools/dsi-live.py`)

**Goal:** make daily native ESP32-P4 desktop development effortless and fast
(30–60 FPS, zero pip installs, one command).

**Work:**

- Add `tools/dsi-live.py` (pure Python 3 stdlib, reuses `tools/cosim_tcp/wire.py`):
  - **One-command launcher mode:** `--firmware <bin>` (plus passthrough
    `--emu-arg ...`, `--board <json>` for non-DSI parts, `--port <http>`,
    `--no-open`) spawns native `esp-emu` on auto-picked loopback ports, opens
    the live display page in the default browser (or prints the URL for
    headless/SSH port forwarding), forwards UART logs to stdout, and cleanly
    terminates `esp-emu` on exit/Ctrl-C.
  - **Two transport backends:**
    1. **Default `--cosim-tcp` binary push mode:** registers `dsi_claim(vc)`
       over `TCP_NODELAY`, streams raw RGB565/BGR888 `DpiRows` directly over
       binary WebSocket frames to the embedded `<canvas>` frontend (65,536-entry
       `Uint32Array` LUT + dirty-rect `ctx.putImageData` → <1 ms paint, zero
       polling, zero hex inflation).
    2. **`--control-tcp` board-part mode (`--part display`):** maintains one
       persistent `TCP_NODELAY` socket to `--control-tcp`, sends `part display
       input redraw` on viewer connect, drains all `render` bands per frame,
       and paints them onto the same `<canvas>` UI — ideal for live visual
       testing of `dsi_panel.wasm` on `--cosim-board`.
  - **Embedded UI conveniences:** Fit / 1:1 / 2× zoom, toggleable live HUD
    (FPS, resolution, dirty %, throughput), Screenshot (`S` → lossless PNG),
    Reset (`R` → `reset` over `--control-tcp`), auto-reconnect across chip
    resets, and touch-ready pointer event capture (wired in Phase 2).
- **Verify:** run `python3 tools/dsi-live.py --firmware ~/workspace/open-solar-esp32-muse.bin`,
  confirm the Slint UI renders live at 1280×800 with ≥30–60 FPS during
  animations, <1% idle CPU when still, `S` downloads a pixel-accurate PNG,
  `R` cleanly resets and redraws, and Ctrl-C leaves zero orphan `esp-emu`
  processes. Also verify `--control-tcp` mode against `--cosim-board
  examples/boards/dsi/board.json`.

#### Phase 1c — Browser demo page (`dsi-demo.html` + `tools/setup-dsi-web.sh`)

- No part change: the same `dsi_panel.wasm` runs in `part-worker.js`. Note
  that the browser runtime (`pkg/esp_emu.js`, `pkg/esp_emu_bg.wasm`,
  `cosim.js`, `part-worker.js`, `vendor/esp_cosim_pb.js`) is **not in this
  git repo** — it ships in the prebuilt `esp-emu-<version>-wasm.tar.gz`
  release tarball (`docs/guides/PARTS.md`, "Use parts in your own page").
- Add `examples/boards/dsi/dsi-demo.html` (drag-and-drop `.bin` loader,
  auto-resizing `<canvas>`, zero-copy `Uint8ClampedArray` `ImageData` view,
  `requestAnimationFrame` with in-flight backpressure draining all dirty bands
  per frame, `redraw` on reconnect/reset, FPS + emulated-speed HUD, UART
  console, Screenshot & Reset buttons, auto-wired pointer events when a
  `touch` worker is loaded).
- Add `tools/setup-dsi-web.sh <path/to/www>`: one command to build
  `dsi_panel.wasm` and copy `dsi_panel.wasm` + `dsi-demo.html` into the
  unpacked release `www/` folder (then run `python3 serve.py 8080`).
- Verify in a desktop browser: drop the Muse `.bin`, confirm the Slint UI
  appears and updates live, confirm 0 pixel copies when idle, and check
  memory usage in browser DevTools.

### Phase 2 — Touch (GT911 I2C part)

**Goal:** clicks/taps and drags on the virtual screen (in either
`tools/dsi-live.py` or `dsi-demo.html`) reach the firmware as GT911 reports.

**Prerequisite (not code):** the firmware must enable touch with real pins.
Today `Touch::disabled()` is the default (pins `-1`, PLAN.md Q1 unverified).

*Status Dec 8, 2026 (Phase 2):* the pins are now sourced from Waveshare's
own BSPs and board docs, not guessed — every Waveshare ESP32-P4 board puts
the GT911 on the shared internal I2C bus, SDA=GPIO7 / SCL=GPIO8, address
0x5D default (0x14 alternate, selected by the INT level at reset), and does
**not** route GT911 INT/RST, so the driver polls. Sources:
`waveshareteam/ESP32-P4-NANO-WIFI6-DB` BSP README (GT911 on GPIO7/8,
`bsp_touch_new()` tries 0x5D then 0x14), `docs.waveshare.com`
ESP32-P4-NANO-WIFI6-DB peripheral table, `espp` ESP32-P4-ETH BSP
(internal I2C SDA=GPIO7/SCL=GPIO8, GT911 polled, INT/RST not routed).
The board entry wires exactly that (no INT). Still hardware-unverified:
the exact board SKU (ESP32-P4-POE-ETH-KIT-B/-NH candidates) and therefore
the 0x5D-vs-0x14 strapping on Kiel's unit — the test firmware below
enables touch at 0x5D on GPIO7/8 and is a test-only build, never the
shipped firmware. If the real unit straps 0x14, the firmware must probe
both addresses the way Waveshare's `bsp_touch_new()` does.

**Work:** new part `examples/parts/gt911/`, modelled on `cst9220`:

- `I2cClaim { addr: 0x5D default (board `addr` overrides to 0x14), scl, sda }`
  + `drives(INT)` (active-low pulse per new report, like CST9220's 2 ms
  pulse / 16 ms re-report while held).
- Configurable `W`/`H` settings in `PartConfig.pins` (default `1280`/`800`,
  matching the display — never hard-coded to one size).
- `on_bus`: 16-bit register addressing; `0x814E` status (bit 7 ready, low
  nibble count), `0x814F` point 1 (id, X lo/hi, Y lo/hi, size lo/hi); write
  `0` to `0x814E` clears. Reads of unmodelled registers return zeros.
- `on_input`: `tap:X,Y`, `down:X,Y`, `move:X,Y`, `up` (matching CST9220's
  colon/comma syntax — no spaces, because `--control-tcp`'s
  `part NAME input KIND [after MS | at MS]` splits on whitespace); `poll`
  manages the hold/release timing and INT pulses, including the minimum-press
  rule so a quick tap is still read.
- Board: add `"touch": { "module": "gt911.wasm", "pins": { "SCL": …,
  "SDA": …, "INT": … } }` to `examples/boards/dsi/board.json` once pins are
  known. The display part is untouched.
- Wire pointer events in both `tools/dsi-live.py` (forwarding `down:X,Y` /
  `move:X,Y` / `up` to `part touch input ...` over `--control-tcp`, which
  coexists cleanly with `--cosim-tcp` video!) and `dsi-demo.html` (posting to
  the `gt911.wasm` worker).

**Verify:** run the firmware with touch enabled; click/drag on the live
canvas or run `part touch input tap:640,400` → the firmware logs a touch /
Slint navigates; `part touch state` shows the last point. Unit tests first
(register reads, ack/clear, INT pulse timing, coordinate clamping), emulator
second.

**Files touched:** `examples/parts/gt911/` (new), `examples/boards/dsi/`
(touch entry once pins are known), `tools/dsi-live.py` + `dsi-demo.html`
(enable touch forwarding), `docs/guides/PARTS.md` (table row).

### Phase 3 — Upstreaming and keeping the fork diff minimal

- **Keep the upstreamable core diff clean and minimal:** `esp-part` (`dsi()`,
  `on_dsi_event`, `render_into`), `examples/parts/dsi_panel` (+ `gt911`),
  `examples/boards/dsi`, and `docs/guides/PARTS.md`. Keep `tools/dsi-live.py`
  and `tools/setup-dsi-web.sh` self-contained so they can be proposed as a
  separate follow-up PR or kept in the fork without complicating the SDK PR.
  Do not touch the prebuilt-core surface, existing `tools/cosim_tcp` devices,
  or the firmware.
- **Tests are the upstream currency.** The repo holds both hosts to "one
  recorded transcript" (PART_ABI.md: "Two hosts, one transcript") — a change
  to what a host does with a part is a change to that transcript. The fork's
  changes are part-side only, so they should not move the transcript, but
  run the repo's part tests before proposing anything upstream:
  `cargo test --manifest-path esp-part/Cargo.toml` and each example part's
  `cargo test` (each crate is its own standalone workspace), plus
  `esp-emu-relay/tests/` if applicable (the core test apps live in
  `test_apps/`).
- **Upstream route:** the DSI claim is already in the published ABI, so the
  upstream ask is small and concrete — "add DSI support and zero-copy
  `render_into` to `esp-part` + an example DSI panel part" — filed as a PR
  against `espressif/esp-emulator` with the Phase 0/1 evidence (probe
  state/log, `part display render` output, tests, and render benchmarks). If
  Phase 0 fails (core does not route `DsiEvent` to parts), the upstream ask
  becomes a bug report with the minimal reproducer, while `tools/dsi-live.py`
  (`--cosim-tcp` mode) still delivers the 60 FPS desktop virtual display
  immediately.
- **Do not** propose changing the proto (no new fields are needed), do not
  propose a core change from this fork (there is no core here to change),
  and do not vendor a second copy of `esp-part` — the example parts depend
  on it by path (`esp-part = { path = "../../../esp-part" }`).
- Keep the fork rebased on upstream `main` (currently v1.5.0 / `6279ab4`)
  while the work is in flight; record the upstream HEAD the plan was
  validated against in the PR description.

## 7. Comparison: `dsi-view` today vs `tools/dsi-live.py` vs `dsi_panel.wasm`

**Today (`dsi-view`):** two manual processes writing a PNG file on a timer —

```sh
esp-emu --chip esp32p4 --firmware ~/workspace/open-solar-esp32-muse.bin --cosim-tcp 127.0.0.1:5595 --net user &
python3 ~/workspace/esp-emulator/tools/cosim-tcp.py 5595 dsi-view --out ~/workspace/dsi.png
```

`dsi-view` proves the core emits `DsiEvent`s for Muse, but a PNG rewritten on
a timer is not interactive, requires two terminals and manual cleanup, and
gives no real-time feedback on animations or touches.

**Why combining `dsi_panel.wasm` + `tools/dsi-live.py` is strictly better:**

- **For daily native desktop work (`tools/dsi-live.py --firmware ...`):**
  one command, native ESP32-P4 emulation speed, binary pushed `DpiRows` (raw
  RGB565 — 4× less IPC traffic than `--control-tcp` RGBA-hex, 0 polling
  delay), instant zoom/screenshot/reset/HUD, and click/drag touch passthrough
  (coexisting with `gt911.wasm` on `--cosim-board`). Works even if Phase 0
  ever uncovered a prebuilt-core `.wasm` routing bug.
- **For browser emulation, declarative boards, and upstream (`dsi_panel.wasm`):**
  runs inside the emulator's own board (`--cosim-board` and browser
  `part-worker.js`) with zero-copy `render_into`, 1-call 1280×800 redraws,
  disjoint dirty-row bitset tracking, and `on_input("redraw")` — giving a
  true zero-install browser virtual device alongside `gt911.wasm`.
- **Keep `dsi-view` untouched** as the Phase 0 oracle and minimal reference
  implementation.

## 8. Open questions / decisions for Kiel

1. **Desktop live viewer surface (Phase 1b):** zero-dependency local web
   canvas served by `tools/dsi-live.py` (works on Fedora Wayland/X11, macOS,
   Windows, and over SSH with zero pip installs) vs adding an optional native
   SDL2/pygame window flag (`--window`)? Recommend shipping the zero-dep web
   canvas first (fastest to build, zero install friction, <0.5 ms JS LUT
   render) and adding `--window` only if you want a standalone desktop window
   outside the browser.
2. **Phase ordering:** prove Phase 0 first (15 min), then build Phase 1
   (`esp-part` + `dsi_panel.wasm`) and Phase 1b (`tools/dsi-live.py`)
   together? Or build `tools/dsi-live.py` (`--cosim-tcp` mode) immediately
   so you have a 60 FPS live display on Fedora today while Phase 0/1 runs?
3. **GT911 facts (Phase 2 blocker):** touch I2C pins, address (0x5D/0x14),
   INT/reset wiring from the Waveshare schematic — needed before touch can
   be verified end-to-end, regardless of code.
4. **Upstream or fork-only?** Recommend upstreaming the clean `esp-part`
   (`dsi()`, `on_dsi_event`, `render_into`) + `examples/parts/dsi_panel` PR
   to `espressif/esp-emulator` so the fork does not carry `esp-part` patches
   indefinitely.
5. **Panel identity:** exact Waveshare SKU / controller IC / init sequence
   (PLAN.md Q1). The virtual display does not need the vendor init table
   (size comes from `DpiFormat`), but real hardware does — confirm in
   parallel.

## 9. File inventory (fork diff, planned)

| File | Action |
|---|---|
| `esp-part/src/lib.rs` | Add DSI re-exports (`dsi_event`, `DsiClaim`, `DsiCommand`, `DsiEvent`, `DpiFormat`, `DpiRows`, `DpiPixelFormat`), `dsi()` helper, `Device::on_dsi_event`, `Payload::DsiEvent` dispatch, zero-copy `Device::render_into`, tests |
| `examples/parts/dsi_panel/Cargo.toml` | New standalone crate (`[workspace]`, `cdylib`, `esp-part` by path) |
| `examples/parts/dsi_panel/src/lib.rs` | New part (native fb, per-row dirty bitset, DCS state, LUT `render_into`, 4 MiB buffer, `on_input("redraw")`, `state`, unit tests + perf check) |
| `examples/parts/dsi_panel/README.md` | New (layout, state keys, `redraw` input, zero-config usage, what it does not model) |
| `examples/boards/dsi/board.json` | New (zero-config default + documented size/VC override variants) |
| `examples/boards/dsi/README.md` | New (one-liner build/test/run recipes) |
| `examples/boards/dsi/dsi-demo.html` | New, Phase 1c (drag-and-drop browser demo page with zero-copy canvas + backpressure) |
| `tools/dsi-live.py` | New, Phase 1b (zero-dep one-command native launcher + high-FPS live viewer for `--cosim-tcp` & `--control-tcp`) |
| `tools/setup-dsi-web.sh` | New, Phase 1c (one-command build + copy into unpacked `www/` release bundle) |
| `examples/parts/gt911/*` | New, Phase 2 only (configurable-size I2C GT911 touch part) |
| `docs/guides/PARTS.md` | Add DSI panel (+ GT911) to the table and wiring sections |
| `proto/esp_cosim.proto`, `proto/PART_ABI.md` | **No change** (DSI already specified) |
| Emulator core | **Not in repo — no change possible from this fork** |

## 10. Sources checked (VM copy, read-only)

- `proto/PART_ABI.md` — part exports, claims, `DsiEvent` + ≥131,072-byte
  buffer rule, "What a part cannot claim yet", two-hosts-one-transcript.
- `proto/esp_cosim.proto` — `DsiClaim` (~line 1828), `DsiEvent` / `DsiCommand`
  / `DpiFormat` / `DpiRows` / `DpiPixelFormat` (~1832–1905), `EmulatorMessage`
  field 36, `PartConfig.pins` map.
- `esp-part/src/lib.rs` — `Device` trait, `on_message` dispatch, `csi()` /
  `on_csi_format` as the copy pattern, `export_part!` buffer argument.
- `examples/parts/co5300/src/lib.rs` + `README.md` — QSPI panel, dirty-row
  banded `render`, TE pulses, unit tests without an emulator.
- `examples/parts/ssd1306/src/lib.rs` + `README.md` — I2C display, `render`
  layout, `state` keys.
- `examples/parts/cst9220/src/lib.rs` — I2C touch template for Phase 2.
- `examples/boards/oled/board.json`, `examples/boards/mosaico/board.json` —
  board JSON shape, settings in `pins`.
- `docs/guides/PARTS.md` — parts intro, board files, settings (`W`/`H`),
  control-channel `part … render`, browser pages.
- `docs/guides/HOST-INTERFACES.md` — `dsi-view` section (~line 457),
  co-simulation over TCP, host control channel.
- `docs/guides/FEATURES.md` — MIPI DSI ✅ on P4 only.
- `tools/cosim_tcp/devices/dsi_view.py` — reference DSI consumer
  (`dsi_claim`, format/rows/commands, PNG writer).
- `README.md` — "This repository holds the installer, the guides, helper
  tools, example parts and test apps" (core is prebuilt).
- Firmware reference (not part of the fork):
  `firmware/open-solar-esp32/muse/src/display.rs` (vc 0, RGB565, DPI,
  no vendor init, reset/backlight −1) and `src/touch.rs` (GT911 0x5D/0x14,
  regs `0x814E`/`0x814F`, touch currently disabled, pins unverified).
