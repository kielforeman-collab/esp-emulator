# Virtual DSI display part for esp-emu — plan

- **Fork:** `kielforeman-collab/esp-emulator`, forked from `espressif/esp-emulator`
  at HEAD `6279ab4` (v1.5.0), cloned on the Fedora desktop at
  `~/workspace/esp-emulator-fork`. This plan was researched against the VM copy
  at `~/workspace/esp-emulator` (same HEAD, read-only, nothing run or edited).
- **Goal:** a virtual display part for the Waveshare 10.1-inch MIPI-DSI panel
  (1280×800 landscape, RGB565) that works **in real time** — a live screen the
  host polls and draws — instead of the current `dsi-view` file dump to
  `dsi.png`.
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
   (or the `dsi-view` TCP route). Do not start writing the panel before Phase 0
   proves delivery.
4. **The `dsi-view` TCP route already works and stays the fallback.**
   `tools/cosim_tcp/devices/dsi_view.py` claims `dsi_claim(vc)` over
   `--cosim-tcp` and writes `dsi.png`. It proves the core *does* emit
   `DsiEvent`s for this firmware. The part route re-uses the same events, in
   the same process, instead of a second process + a PNG file.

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
  CO5300 uses `buffer = 1048576` (1 MiB) because a whole picture exceeds any
  one transfer. **A DSI part needs `buffer >= 131072`** (ABI requirement, §2);
  1 MiB is the sensible starting point (see §5 for band sizing).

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
| 6 | A real-time viewer | **Partial.** Browser: `part-worker.js` + demo pages already poll `render` (prebuilt; Mosaico page is the working example). CLI: only manual/scripted polling of `part NAME render` over `--control-tcp`; no built-in live window. A small viewer script (poll → image) is fork-side tooling, not core. | Fork: `tools/` viewer script (optional, Phase 1b) |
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
- Add unit tests in `esp-part` mirroring the existing `on_dvp_format` /
  `on_csi_format` test (~line 1813): a part with `ON_MESSAGE = true` that
  records the `DsiEvent` it was told.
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

## 5. Requirement: configurable sizing — all sizes, not just 1280×800

*(Kiel's sizing decision, 2026-12-08 — a requirement, not a suggestion.)*

The part **must be configurable and handle all sizes**, with 1280×800 as the
default/example for our Waveshare panel — not a part hard-coded to 1280×800.

### 5.1 Configuration via board JSON (the PARTS.md settings mechanism)

Board entries may carry settings alongside pins (PARTS.md: "A part may take
settings there too, such as a camera's `XCLK_HZ` or a panel's `W` and `H`").
Those settings arrive in `PartConfig.pins` (`map<string, uint32>`), i.e. the
part reads them by name in `configure()` exactly like pin numbers. Proposed
board entry (defaults shown):

```json
"display": { "module": "dsi_panel.wasm",
             "pins": { "W": 1280, "H": 800, "VC": 0, "FORMAT": 1 } }
```

- `W` / `H`: maximum / expected width and height in pixels. Defaults
  `1280` / `800`.
- `VC`: DSI virtual channel, 0–3. Default `0` (matches the firmware).
- `FORMAT`: pixel format the part should expect / advertise, `1` = RGB565_LE,
  `2` = BGR888 (the `DpiPixelFormat` enum values). Default `1`. At minimum
  RGB565 and BGR888 must be supported; RGB666/YUV are out of scope (the
  emulator does not describe those streams at all — see §2.2).
- No GPIO pins are needed for the display itself (DSI lanes are not GPIOs).
  Optional future pins, by name, if the board ever wires them: `RESET`,
  `BACKLIGHT` — watched, not driven, and never required.
- A board that omits `W`/`H`/`FORMAT` gets the defaults; a board that sets
  them gets exactly that panel. The part must not refuse a size it was not
  compiled for.

### 5.2 Adapting when the firmware changes size

- **The firmware's `DpiFormat` is authoritative, the board settings are a
  hint/cap.** On every `DpiFormat` event the part must compare
  `(width, height, format)` with what it currently holds and, on any change:
  reallocate its framebuffer to the new geometry, reset its dirty region to
  the whole screen, and update `part_state` (`width`, `height`, `dpi_format`
  — keeping `format` reserved for the `part_render` output layout so the two
  keys do not collide). The first frame after a format change comes whole
  from the emulator, so the part must be ready to accept it at the new size.
- A `DpiFormat` larger than the board's configured `W`/`H` must still work
  (grow the framebuffer; do not truncate or refuse) — the board values size
  the *initial* allocation and the documented default, they are not a hard
  limit. Conversely a smaller format must not leave stale pixels from a
  larger previous frame visible: reallocation must zero the new buffer.
- `streaming=false` must not clear the framebuffer (see §4.2).

### 5.3 Framebuffer / render cost at large sizes

| Size | RGB565 frame | BGR888 frame | RGBA frame (render output) |
|---|---|---|---|
| 640×480 | 614,400 B | 921,600 B | 1,228,800 B |
| 800×600 | 960,000 B | 1,440,000 B | 1,920,000 B |
| 1280×800 (default) | **2,048,000 B** | 3,072,000 B | 4,096,000 B |
| 1920×1080 | 4,147,200 B | 6,220,800 B | 8,294,400 B |

- **Store the framebuffer in the native incoming DPI format** (RGB565_LE or
  BGR888) and convert per band on the way out in `render()`. Compared to
  holding a full RGBA copy, this halves wasm RAM (2 MB vs 4 MB at 1280×800;
  4.1 MB vs 8.3 MB at 1920×1080 — comfortably within the native 64 MiB wasm
  memory cap), makes `DpiRows` a direct `copy_from_slice`, and avoids
  converting pixels that are overwritten before `render()` is called.
- **Multi-call banding (must be implemented — CO5300 does not do it):**
  `part_render` answers at most `part_buffer_len()` bytes, and `Part::render`
  traps (`assert!(len <= N)`) if a device returns more. CO5300 emits all dirty
  rows in one call because 480×480 RGBA fits in 1 MiB, so `dsi_panel` must
  add real chunking using the `PART_BUFFER` constant exported by
  `export_part!`:
  - Same 8-byte header as CO5300 (`first_row`, `row_count`, `width`, `height`,
    each `u16` LE) + band rows in the layout stated in `part_state`
    (`format=rgba-rows` or `rgb565-rows` — pick one and document it).
  - Cap each call to `max_rows = (PART_BUFFER - 8) / (width * out_bpp)`
    (guarding against `max_rows == 0` for extreme widths), emit
    `count = (last - first + 1).min(max_rows)`, and if `first + count <= last`,
    keep `Some((first + count, last))` in `self.dirty` for the next call.
  - With a 1 MiB (`1,048,576`-byte) buffer:
    - 1280×800 RGBA: 204 rows/call → **4 calls** for a full screen.
    - 1280×800 RGB565: 409 rows/call → **2 calls** for a full screen.
    - 1920×1080 RGBA: 136 rows/call → **8 calls** for a full screen.
  - **Viewer requirement:** the host/viewer must drain `render` in a **loop
    until it returns empty/`null`** per redraw (not one call per poll tick —
    one call per 10 Hz tick would take 400 ms just to finish one full-screen
    redraw).
- **Throughput reality check:** a full 1280×800 RGB565 frame is 2 MB. At 60
  fps of full-screen change that is ~122 MB/s of diff data through the wasm
  buffer plus the render copies. That is the worst case and will not be hit
  in practice: `DpiRows` sends only *changed* rows, Slint redraws are
  partial, and a still screen sends nothing. But the part must not make it
  worse — never re-emit unchanged rows, never convert the whole frame on
  every `render` call, and never allocate per frame. If profiling shows the
  CLI hex path (`part NAME render` returns hex — 2× the bytes as text) is
  the bottleneck, that is a host/tooling limit, not a reason to change the
  part's layout; the browser `render` message path carries raw bytes.
- Validation must include at least two sizes (e.g. 640×480 and 1280×800, and
  a mid-run format change) via unit tests and/or a 640×480 test firmware —
  see Phase 1 verification.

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

### Phase 1 — Minimal real-time display part

**Goal:** a `dsi_panel` part that holds the framebuffer, honours sleep/on,
and hands dirty rows out through `part_render`, at any configured size.

**Work:**

1. **`esp-part/src/lib.rs`** — finish the Phase 0 scaffolding properly:
   re-export `dsi_event`, `DsiClaim`, `DsiCommand`, `DsiEvent`, `DpiFormat`,
   `DpiRows`, `DpiPixelFormat`; add `dsi(vc)` helper; add
   `Device::on_dsi_event(&mut self, event: &DsiEvent, at_ns: u64)` (default
   no-op); extend the `ON_MESSAGE` doc; add the `Payload::DsiEvent` arm to
   `Part::on_message`; add unit tests mirroring the DVP/CSI tests (a device
   that records the events it was told, including a format change and a rows
   event that exceeds one piece).
2. **New part `examples/parts/dsi_panel/`** (new standalone crate with empty
   `[workspace]`, `esp-part = { path = "../../../esp-part" }`,
   `crate-type = ["cdylib"]`, own `Cargo.toml` / `README.md` / `src/lib.rs`,
   modelled on `co5300`):
   - `Default`: initialize `on = true, asleep = false` so pure-DPI firmware
     sending zero `DsiCommand`s displays immediately (see §4.2).
   - `configure()`: read `W` (default 1280), `H` (default 800), `VC`
     (default 0), `FORMAT` (default 1 = RGB565) from `PartConfig.pins`;
     allocate the framebuffer lazily (allocate on first `DpiFormat` if the
     board gave no size, so an unconfigured board still works).
   - `claims()`: `[dsi(self.vc)]`
     (+ optionally `watches` on `RESET`/`BACKLIGHT` pins if wired).
   - `on_dsi_event()`: `DsiCommand` → for DCS write data types (`0x05`,
     `0x15`, `0x39`), apply `SLPOUT`/`SLPIN`/`DISPON`/`DISPOFF`, ignore
     everything else (including generic writes and reads, which the emulator
     already answered with zeros); `DpiFormat` → reallocate native-format fb
     on change, mark whole screen dirty, update state; `DpiRows` → copy
     pixels directly into the native-format fb at `y`, extend the dirty row
     range. Handle a chip reset (emulated time going backwards) by dropping
     nothing — the emulator re-sends the first frame whole after a reset.
   - `render()`: CO5300-compatible 8-byte header (`first_row`, `row_count`,
     `width`, `height`, u16 LE) + **true multi-call banding** capped by
     `PART_BUFFER` (`max_rows = (PART_BUFFER - 8) / (width * out_bpp)`,
     guarding `max_rows == 0`), converting only the emitted band from the
     native fb to the stated output layout (recommend RGBA rows to match
     CO5300/browser canvas, or RGB565 rows to halve the bytes — decide once,
     document in `README.md` and `part_state`, do not support both in v1).
     Keep any remaining dirty rows in `self.dirty` for the next call; return
     `None` when nothing changed. Off/asleep ⇒ dark rows (do not expose the
     held framebuffer).
   - `state()`: `on`, `asleep`, `streaming`, `width`, `height`,
     `format=<rgba-rows|rgb565-rows>`, `dpi_format=<rgb565|bgr888>`, `vc`.
   - `export_part!(DsiPanel, buffer = 1048576)` (1 MiB — comfortably above
     the 131,072 minimum and enough for 204 RGBA rows per call at 1280 wide,
     i.e., 4 calls per full 1280×800 frame).
   - Unit tests in the part (no emulator): feed a synthetic `DpiFormat` +
     `DpiRows` through `on_dsi_event`, assert the framebuffer and multi-call
     banded `render` output (verifying all bands drain cleanly and fit inside
     `PART_BUFFER`); a format-change test (640×480 → 1280×800 reallocates
     and marks all dirty); sleep/display-off tests (default lit, `SLPIN`/
     `DISPOFF` render dark, `SLPOUT`/`DISPON` restore what it holds); a
     command test (unknown DCS opcodes and non-DCS `dt` values ignored).
3. **Board `examples/boards/dsi/board.json` + `README.md`:** the 1280×800
   default board for our panel, plus a documented 640×480 variant entry.
   ```json
   { "parts": { "display": { "module": "dsi_panel.wasm",
                              "pins": { "W": 1280, "H": 800, "VC": 0, "FORMAT": 1 } } } }
   ```
4. **Docs:** `docs/guides/PARTS.md` — add the DSI panel to the parts table
   and the "Run parts" section (a DSI entry claims no pins; the board's
   `W`/`H`/`VC` settings are the wiring). `examples/parts/dsi_panel/README.md`
   — the render layout, the state keys, what it does not model (brightness,
   rotation, TE pin — the DPI panel has no TE in our firmware; reads answered
   with zeros by the emulator).

**Verify:**

```sh
# Build and test (each crate is a standalone workspace; there is no root Cargo.toml)
rustup target add wasm32-unknown-unknown
cargo test --manifest-path esp-part/Cargo.toml
cargo test --manifest-path examples/parts/dsi_panel/Cargo.toml
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/parts/dsi_panel/Cargo.toml
# Run it (Muse bin, embedded rev-3 ROM, no --rom/--efuse)
esp-emu --chip esp32p4 --firmware ~/workspace/open-solar-esp32-muse.bin \
    --cosim-board examples/boards/dsi/board.json --control-tcp 127.0.0.1:5556
# Second terminal, repeatedly:
printf 'part display state\npart display render\n' | nc -N 127.0.0.1 5556
```

Pass criteria: `part display state` shows `width=1280 height=800
format=rgba-rows dpi_format=rgb565 on=true`; looping `part display render`
returns `ok <hex>` bands (4 calls for a full 1280×800 RGBA screen) with the
8-byte header decoding to the changed rows, then `ok` alone when drained/still
(change the firmware screen — e.g. wait for a Slint redraw — and a new
`render` returns new rows). For 640×480 and mid-run resize verification:
note that running the 1280×800 Muse binary against the 640×480 board JSON
will override `width`/`height` to 1280×800 as soon as `DpiFormat` arrives
(confirming the board hint shows 640×480 before `DpiFormat` and adapts
cleanly to 1280×800 on `DpiFormat`); verify 640×480 band rendering via unit
tests and/or a 640×480 test binary. **Real-time check:** a loop polling
`render` at ~10 Hz (draining all bands until `ok` on each tick) must show
successive frames as the UI animates; measure and record the poll→draw
latency and bytes per `render` call.

**Risks:** `Payload::DsiEvent` variant name differs from the guess (check
generated prost code first); a `DpiRows` piece larger than the buffer is
refused at load (the 131,072 minimum is a load-time refusal — set the buffer
first, test second); the browser host may cap wasm memory differently from
the native 64 MiB (test the browser path in Phase 1b, don't assume it);
`part_render` hex over the CLI control channel doubles the bytes — for
live viewing prefer the browser page or a binary consumer, not `nc` + hex.

**Files touched:** `esp-part/src/lib.rs`, `examples/parts/dsi_panel/`
(Cargo.toml, README.md, src/lib.rs), `examples/boards/dsi/board.json` +
`README.md`, `docs/guides/PARTS.md`.

#### Phase 1b — Browser (same part, second host)

- No part change: the same `.wasm` runs in `part-worker.js`. Note that the
  browser runtime (`pkg/esp_emu.js`, `pkg/esp_emu_bg.wasm`, `cosim.js`,
  `part-worker.js`, `vendor/esp_cosim_pb.js`) is **not in this git repo** —
  it ships in the prebuilt `esp-emu-<version>-wasm.tar.gz` release tarball
  (`docs/guides/PARTS.md`, "Use parts in your own page").
- Build a demo HTML page on the Mosaico pattern and place it alongside
  `dsi_panel.wasm` and the Muse bin in the unpacked `www/` folder (served via
  `python3 serve.py 8080`): on each animation frame, **drain `render` until
  `bytes` is `null`** so all dirty bands land in one frame, draw each band
  onto a `<canvas>`, and keep the last frame between polls (a still screen
  costs no copy).
- Verify in a desktop browser: the Slint UI appears and updates live as the
  firmware redraws; a still screen shows no network/CPU churn from the part.
- This is where "real time" is actually delivered — the CLI hex loop is a
  diagnostic, not the viewer. If a dedicated page is too much for Phase 1,
  a minimal fork-side viewer script (drain `part display render` over
  `--control-tcp`, decode hex, write/update a PNG or open a window) is the
  interim viewer; keep it under `tools/` and out of the part.

### Phase 2 — Touch (GT911 I2C part)

**Goal:** taps on the virtual screen reach the firmware as GT911 reports.

**Prerequisite (not code):** the firmware must enable touch with real pins.
Today `Touch::disabled()` is the default (pins `-1`, PLAN.md Q1 unverified).
Until Kiel confirms the Waveshare board's touch I2C pins, GT911 address
(0x5D vs 0x14) and INT/reset wiring from the schematic/listing, Phase 2
cannot be verified end-to-end — build the part, but do not claim touch works.

**Work:** new part `examples/parts/gt911/`, modelled on `cst9220`:

- `I2cClaim { addr: 0x5D default (board `addr` overrides to 0x14), scl, sda }`
  + `drives(INT)` (active-low pulse per new report, like CST9220's 2 ms
  pulse / 16 ms re-report while held).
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

**Verify:** run the firmware with touch enabled; `part touch input tap:640,400`
(or the browser page's pointer events) → the firmware logs a touch /
Slint navigates; `part touch state` shows the last point. Unit tests first
(register reads, ack/clear, INT pulse timing), emulator second.

**Files touched:** `examples/parts/gt911/` (new), `examples/boards/dsi/`
(touch entry once pins are known), `docs/guides/PARTS.md` (table row).

### Phase 3 — Upstreaming and keeping the fork diff minimal

- **Keep the fork's diff to the three areas above** (`esp-part` DSI support,
  `examples/parts/dsi_panel` (+ `gt911`), `examples/boards/dsi`, docs).
  Do not touch the prebuilt-core surface, `tools/cosim_tcp` (except an
  optional viewer script), or the firmware.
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
  upstream ask is small and concrete — "add DSI support to `esp-part` +
  an example DSI panel part" — filed as a PR against
  `espressif/esp-emulator` with the Phase 0/1 evidence (probe state/log,
  `part display render` output, tests). If Phase 0 fails (core does not route
  `DsiEvent` to parts), the upstream ask becomes a bug report with the
  minimal reproducer instead, and the fork stays on the `dsi-view` route.
- **Do not** propose changing the proto (no new fields are needed), do not
  propose a core change from this fork (there is no core here to change),
  and do not vendor a second copy of `esp-part` — the example parts depend
  on it by path (`esp-part = { path = "../../../esp-part" }`).
- Keep the fork rebased on upstream `main` (currently v1.5.0 / `6279ab4`)
  while the work is in flight; record the upstream HEAD the plan was
  validated against in the PR description.

## 7. The alternative that already works today (and why the part is better)

**Today:** two processes on the desktop —

```sh
esp-emu --chip esp32p4 --firmware ~/workspace/open-solar-esp32-muse.bin --cosim-tcp 127.0.0.1:5595 --net user &
python3 ~/workspace/esp-emulator/tools/cosim-tcp.py 5595 dsi-view --out ~/workspace/dsi.png
```

`dsi-view` holds the framebuffer and rewrites `dsi.png` (at most every
`--every` seconds, and once on exit). Open the PNG to see the screen.
Proven against this firmware; no fork, no build, no ABI work.

**Why it is not real time:** the screen exists only as a file that is
rewritten on a timer; there is no live surface, no interaction path (a PNG
cannot be tapped), and the viewer is a second process coupled by a TCP
socket and a port number. The part route puts the same `DsiEvent` stream
inside the emulator's own board: the host that runs the firmware also owns
the screen, polls `render` on its own redraw loop (browser) or control
channel (CLI), and — in Phase 2 — the same board carries the touch part, so
a tap on the virtual screen can reach the firmware. That is the difference
between "a screenshot that updates" and "a virtual device on the board".

**Keep `dsi-view` regardless:** it is the Phase 0 oracle (if `dsi-view` gets
frames and the part does not, the core is not routing to parts) and the
fallback if Phase 0 fails.

## 8. Open questions / decisions for Kiel

1. **Render layout:** RGBA rows (CO5300-compatible, browser-canvas-ready)
   or RGB565 rows (half the bytes)? Recommend RGBA for v1 (one layout,
   matches the existing display part and the browser path); revisit only on
   measured throughput evidence.
2. **Viewer:** browser demo page (the real real-time surface, Mosaico-style)
   or a fork-side CLI viewer script first? Recommend the browser page in
   Phase 1b; the CLI hex loop is diagnostic only.
3. **GT911 facts (Phase 2 blocker):** touch I2C pins, address (0x5D/0x14),
   INT/reset wiring from the Waveshare schematic — needed before touch can
   be verified, regardless of code.
4. **Upstream or fork-only?** If the work stays fork-only, the fork must
   carry the `esp-part` change indefinitely (every example part depends on
   it by path). Upstreaming the small `esp-part` + example-part PR is the
   cheaper long-term home.
5. **Panel identity:** exact Waveshare SKU / controller IC / init sequence
   (PLAN.md Q1). The part as planned does not need the vendor init table
   (size comes from `DpiFormat`), but the real hardware does — confirm it
   in parallel, not as part of this work.

## 9. File inventory (fork diff, planned)

| File | Action |
|---|---|
| `esp-part/src/lib.rs` | Add DSI re-exports, `dsi()` helper, `Device::on_dsi_event`, `Payload::DsiEvent` dispatch, tests |
| `examples/parts/dsi_panel/Cargo.toml` | New crate (`cdylib`, `esp-part` by path) |
| `examples/parts/dsi_panel/src/lib.rs` | New part (fb, DCS state, banded `render`, `state`) |
| `examples/parts/dsi_panel/README.md` | New (layout, state keys, what it does not model) |
| `examples/boards/dsi/board.json` | New (1280×800 default; 640×480 variant documented) |
| `examples/boards/dsi/README.md` | New |
| `examples/parts/gt911/*` | New, Phase 2 only |
| `docs/guides/PARTS.md` | Add DSI panel (+ GT911) to the table and wiring sections |
| `tools/` viewer script | Optional, Phase 1b interim only |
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
