# Pre-upstream audit mediums 12–14, 16, 17, 19 — fixes (2026-12-15)

Directed by Kiel after PR #43 (highs 5–11) merged; fork main
`1f0851f`, patches 0001–0023 on pristine esp32sim `09d6678`.
Audit: `esp-upstream-audit-20261215.md` (workspace). Medium 15 was
already fixed; medium 18 is fork-side. Nothing pushed upstream;
this is the staged fork change.

Method: sequential restack — pristine + patches applied in order,
each fix edited into the patch that owns the code and that patch
regenerated. Unamended patches are byte-identical to main. Final
fresh-clone restack of pristine + amended 0001–0023 is
byte-identical to the tested tree.

12. **RWX JIT mappings (0005 RV32, 0008 Xtensa).** Both x86-64
    backends now map code RW, flip filled pages to RX with
    `mprotect` before publishing, flip back on reset — never RWX.
    At most two `mprotect` calls per region/block compile, none
    per execution; compile holds `&mut` on the cache and
    execution needs `&mut Cpu`, so no page flips under running
    code. A failed RX flip publishes nothing (blocks stay
    interpreted). Xtensa's 256 MiB code cache is now lazy:
    allocated on first compile attempt, nothing mapped at
    construction or with `XTENSA_JIT=0`, a failed allocation is
    tried once. RV32 already allocated lazily. Residual: the
    upstream AArch64 backends still map RWX on Linux (macOS gets
    W^X from the JIT entitlement) — noted in both backends as an
    upstream follow-up, not changed here.
13. **Ungated ISA extensions (0005, 0009).** RV32 `cpop` is
    native only when `is_x86_feature_detected!("popcnt")`,
    otherwise it takes the interpreter helper. Xtensa
    float-to-int conversions emit `roundss` only with host
    SSE4.1, otherwise the interpreter helper (mirroring the
    existing FMA and PIE SSSE3/SSE4.1 gates). No SIGILL encoding
    is emitted on a host without the feature.
14. **Helper panics (0005, 0008).** JIT helpers run under
    `catch_unwind`; a panic is stashed, generated code exits
    immediately on the trap status, and the payload is re-raised
    with `resume_unwind` in ordinary Rust frames. Contract
    documented in both module headers: panic and state are the
    interpreter's, a caller that catches must not resume
    emulation on that state, `panic = "abort"` is unchanged,
    wasm installs no catch. Residual: Xtensa AArch64 helpers are
    upstream and unguarded yet; RV32 helpers are shared, so its
    AArch64 backend is covered in code (unexecuted here).
16. **Citations (0001, 0002, 0010, 0016, 0017, 0019, 0021).**
    Every register/bit/interrupt/pin value in those patches now
    cites header + version, verified against ESP-IDF v5.5.5
    headers (reg_base, interrupts, gpio_sig_map, uart_pins,
    hp_sys_clkrst) read at that tag: DSI/CSI/LCD_CAM headers gain
    the version, GT911 cites its datasheet (no IDF header
    describes the part), 0010's "as above" signal cites are full
    citations, 0017's queue header cites the USB 2.0 sections it
    follows, 0021's ESP-Hosted pins are cited as board wiring
    (esp_hosted 2.12.13 Kconfig defaults), not an IDF value.
    Pre-existing v5.5.3/v5.5.4 citations elsewhere in the tree
    were left as they stand.
17. **Fork vocabulary (0017).** part/proto/bridge renamed to
    consumer/caller in patch code and comments, esp-emulator
    reference removed. Public queue API unchanged, so the fork
    consumer does not break.
19. **Test gaps (0005, 0008, 0009, 0021).** New in-patch tests:
    RV32 W^X page flip, popcnt feature-absent emit, compiled
    `cpop` vs interpreted, helper-panic propagation; Xtensa W^X
    flip, impossible-cache mmap refusal, lazy allocation
    (also registered in the wasm test list), helper-panic
    propagation; roundss feature-absent emit; board SDIO
    function attach at the ESP-Hosted pins + DAT1 level.
    Existing bus-switch tests already covered the compiled-block
    bus-switch paths. 0006 is noted in the patches README as a
    drop candidate before upstream (measurement-only); it was
    not deleted.

0018 was regenerated for context only (0010's citation wording
changed a hunk it rewrites); no behaviour change.

Verification on the restacked tree: riscv-rv32 lib 24/24,
xtensa-lx7 lib 30/30, jit_diff 8/8, jit_divide 4/4,
jit_memory 4/4, jit_retw 4/4, esp32p4 lib 72/72, esp-soc
usb_host 21/21, esp-periph usb 21/21. Clippy `-D warnings`
clean: riscv-rv32/xtensa-lx7/esp32p4/esp-soc/esp-periph
`--all-targets`, and wasm (`esp32sim-wasm --features
jit-tests`, release). Not verified: AArch64 compile/run (no
a64 host/target used), full workspace test suite, live
firmware runs.

---

# Pre-upstream audit mediums 18 + 20 — fixes (2026-12-15)

Directed by Kiel after PR #43 (highs 5–11) merged; main
verified live at `1f0851f` (PR #43 merge), zero open PRs.
Audit: `esp-upstream-audit-20261215.md` (workspace).
Nothing upstream, nothing pushed from this staging.

## 20. Bridge mediums

- **Claims admission bounded.** A part's Register is
  part-controlled and conflict checking is pairwise, so
  unbounded claims made admission O(n²) in part-supplied n.
  Caps, refused by name at load: 64 claims per part, 64
  parts per board (checked in `load_board` before any
  module loads, and again in `Router::add`), 1024 total
  board claims, 256-byte Register name. Worst-case pairwise
  scan is now ~500k comparisons, once, at board load.
  Example parts claim single digits, so no legit board is
  near a cap.
- **Poll claim checks consistent.** One-way drives now all
  check the claim at admission and drop unclaimed with a
  named once-log: GpioDrive/PulseDrive need the pad in
  `GpioClaim.drive_pins` (new `Router::gpio_claimed`),
  I2sIn needs a data-in claim (`i2s_in_claimed`), TwaiRx
  needs a matching TwaiClaim (controller resolution still
  re-checked at service). Analog/EN/Time/UartRx/CamFrame/
  SdioInterrupt already checked. SPI-master/USB/SDIO-host
  transfers stay queued unclaimed on purpose — the proto
  answers every admitted transfer (Refused) — now commented
  as the deliberate exception.
- **Pin truncation checked.** Every pad a claim names is
  validated `< 64` at load (I2C/SPI/UART/I2S/DVP/SPI-master/
  TWAI/analog), I2C addr must be 7-bit with both pads, DSI
  virtual channel 0..=3. A pad of 256 refuses at load
  instead of truncating onto GPIO0. Second gates at the
  narrowing sites: `dvp_pins` (both boards, deduped),
  UART RX pad, I2C device addr, analog drive pad.
- **Guest-controlled allocation sizes capped.** SPI
  `rx_len` reply capped at 4 MiB (bridge fallback and
  part-routed path); I2C write assembly NACKs past
  64 KiB and part replies buffer at most 4 KiB per chunk;
  SDIO guest-written block size clamps to the 2048 spec
  maximum (CMD53 total then bounded under 1 MiB, with a
  range-error cap as second gate) and write data never
  buffers past the declared total; a part's declared
  shared buffer must lie inside its own memory, so
  `read_buffer` allocation is bounded by the memory cap.
- **Frame geometry validated, not trusted.** Shared
  `valid_frame_geometry` (bridge `frame.rs`): nonzero,
  axes fit the u16 render header, checked products,
  16 Mpx cap, pixel slice must hold the claimed frame.
  Enforced at the LCD/DSI board callbacks, the frame tap,
  the cosim DSI encoder, RGB565→RGBA conversion (empty
  result, no panic), dirty-band header encoding (checked
  u16 conversions, RGBA/geometry match), `PanelFeed`
  (checked products, 32 MiB frame cap, bpp bound), camera
  assembly (sensor geometry bounds; byte count unchecked
  so JPEG stays legal), and the esp32sim default
  `dsi_frame` conversion (patch 0024).
- **GUI ack-length/geometry parsing.** The cosim ack frame
  now shares the 16 MiB frame-length cap, checked from the
  header before allocation (it previously allocated the
  claimed length, up to 4 GiB). DpiFormat geometry is
  validated (checked narrowing, 8192-axis/16 Mpx cap)
  before the assembler allocates; `Frame::blank` and
  `RgbPoller` fall back instead of allocating from
  implausible geometry; render-reply bands validate
  geometry and band-inside-frame; board.json W/H use
  checked narrowing with fallback.
- **PID-reuse SIGSTOP guard.** Pause/resume no longer
  signal a bare pid. The child identity (pid +
  `/proc/<pid>/stat` start time + cmdline, captured at
  spawn with a bounded retry for the exec race) is stored
  in `EmuPid`; `set_paused` re-reads and refuses on any
  mismatch, so a recycled pid is never stopped. Restart,
  stop, and core-died paths store/clear the identity with
  the child they install or retire.

Compat breaks (intentional, named in errors/logs): parts
with >64 claims, boards with >64 parts or >1024 claims,
claims naming pads ≥64 / I2C addr >0x7f / missing I2C pads
/ DSI vc >3, unclaimed one-way poll drives (previously
applied for GPIO/Pulse/I2S/TWAI), SPI replies past 4 MiB
truncating, I2C writes past 64 KiB NACKing, SDIO block
size above 2048 clamping, implausible frame geometry
dropping, GUI refusing implausible ack/geometry, pause
refusing an unverifiable child identity.

## 18. API surface — documented, not redesigned

Exact inventory against pristine esp32sim `09d6678`
(the audit's "21" included the USB-host queue API beside
the trait hooks): **17 new trait hooks** — BoardModel
`sdio_devices`, `csi_frame`; SocBus `i2s_ports`,
`i2s_capture`, `i2s_tx_take`, `camera_capturing`,
`csi_capturing`, `twai_ports`, `twai_tx_take`,
`twai_receive`, `twai_receive_error`, `twai_set_bus_ack`,
`spi_slave_ports`, `spi_slave_clock`, `spi_slave_finish`,
`sdio_slave_transfer`, `sdio_slave_interrupt` — plus the
USB-host queue in esp-soc. Every hook is defaulted to the
absent-controller answer and appended (vtable offsets of
hot calls do not move). State snapshots already use named
structs (`I2sPortState`, `TwaiPortState`,
`SpiSlavePortState`, `SdioHostTransfer`, `SpiPins`,
`BoardEdge`).

Patch 0024 documents the hook contract on both traits:
defaulting, opt-in caching, poll cadence (state hooks must
not advance device time), drain bounds, synchronous
inject semantics, frame-geometry obligations, and the
`dsi_frame_owned` buffer-recycling choice (return the
buffer to the scanout pool or keep/share it; either is
correct, purely an allocation optimization).

Remaining tuple returns, with field order now documented
at the traits: `camera_frame`/`csi_frame`
`(width, height, pixels)` (camera is upstream's shape;
csi mirrors it), `csi_capturing` `(capturing, lanes)`,
`twai_tx_take` `(frame, acknowledged)`, `spi_slave_clock`
`(miso_bytes, cs_rose)`. Renaming these to named structs
(`CameraFrame`, `CsiCapture`, `TwaiTx`, `SpiSlaveClock`
are the obvious proposals) changes every implementor and
caller, including upstream's own boards for the mirrored
shapes — that is exactly the issue-first API discussion
CONTRIBUTING requires for a new subsystem surface, and
doing it fork-locally first would only create a second
rename when upstream picks its own names. No unilateral
redesign; the contract text above is written to drop
into that design issue as-is.

## Tests

Regression tests per fix: parts-host claims/pads/poll
helpers + PanelFeed geometry; bridge frame geometry,
DVP pins/SPI cap/display gate, camera geometry + SDIO/
I2C caps; GUI geometry/ack cap, render-reply geometry,
PID-identity refusal (real pause/resume, tampered
start-time and cmdline refused, child left running);
esp-soc `dsi_frame` geometry (patch 0024, verified
applying byte-for-byte onto the stack tree).
