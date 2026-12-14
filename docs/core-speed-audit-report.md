# Core-Speed Code Audit Report (Phases 0–3)

**Date:** 2026-12-13  
**Base commit:** `5d96989` (`main`, PRs #14–#19)  
**Scope:**
- `patches/esp32sim/0001-esp32p4-mipi-dsi-dw-gdma.patch`
- `patches/esp32sim/0002-gt911-p4-i2c0.patch`
- `patches/esp32sim/0003-esp32p4-tick-deferral.patch`
- `patches/esp32sim/0004-dsi-scanout-owned.patch`
- `tools/esp-emu-bridge/` (`main.rs`, `shim.rs`, `control.rs`, `state.rs`, `cosim.rs`, `frame.rs`, `Cargo.toml`)
- `tools/esp-emu-gui/src/cosim.rs` (Phase 3 diff in `2d6c48f`)

---

## Summary

| ID | Severity | Component | Issue |
| --- | --- | --- | --- |
| H1 | High | `tools/esp-emu-bridge/src/cosim.rs` | `DpiRows` chunk size up to 256 KiB pixels breaches 64 KiB proto cap and can exceed 256 KiB wire frame limit |
| H2 | High | `tools/esp-emu-bridge/src/cosim.rs` | Unchecked addition in `skip_field` (panic in debug / infinite loop in release on crafted varint) |
| H3 | High | `patches/esp32sim/0001-*.patch` | Duplicate VSYNC interrupt (both `tick()` and `push_frame()`), stale `accum` on mode change, unbounded `payload_fifo` |
| H4 | High | `tools/esp-emu-gui/src/cosim.rs` & `bridge/src/frame.rs` | Missing `#[inline(always)]` on `rgb565_to_rgba_scalar` called from `#[target_feature(enable = "avx2")]` |
| H5 | High | `tools/esp-emu-bridge/src/cosim.rs` & `state.rs` | Stale `DsiEncoder` state (`announced` / `last`) survives guest `reset` |
| H6 | High | `patches/esp32sim/0002-*.patch` | Torn 16-bit GT911 touch coordinates across per-byte mutex locks |
| H7 | High | `tools/esp-emu-bridge/src/main.rs` | `TouchEvent::Tap` wall-clock timer is not cancelled by subsequent `Down`/`Move` |
| M1 | Medium | `tools/esp-emu-bridge/src/cosim.rs` | 5 ms polling loop, per-drain 256 KiB `Vec` allocation, and multi-client queue stealing |
| M2 | Medium | `patches/esp32sim/0001-*.patch` & `0004-*.patch` | DW-GDMA single-LLI assumption and 2 MiB/frame zero-fill allocation churn |
| M3 | Medium | `patches/esp32sim/0003-*.patch` | `idle_skip_limit` capped at 32,768 cycles (~91 µs) and `refresh_tick_budget` called without flushing `tick_pending` |
| L1 | Low | `tools/esp-emu-bridge/src/control.rs` | Empty lines return `err unknown command ""` instead of no reply |
| L2 | Low | `tools/esp-emu-bridge/src/control.rs` | `part display state` emits uppercase keys (`CHIP=`, `WIDTH=`, …) vs lowercase in panel parts |
| L3 | Low | `tools/esp-emu-bridge/src/frame.rs` | `(width * height * 4) as usize` can overflow `u32` before widening |
| L4 | Low | `tools/esp-emu-bridge/src/main.rs` | `--cosim-board` log hardcodes `"display geometry comes from LCD_CAM frames"` even on ESP32-P4 DSI |

---

## High-Impact / Correctness Findings

### H1. Cosim `DpiRows` frame-size violation (`> 64 KiB` / `> 256 KiB`)
- **Location:** `tools/esp-emu-bridge/src/cosim.rs:247` (`DsiEncoder::encode_into`)
- **Problem:**
  ```rust
  let max_rows = (256 * 1024 / row_bytes).max(1); // Phase 3: was 64 KiB
  ```
  - `proto/esp_cosim.proto` and `proto/PART_ABI.md` cap `DpiRows` at **64 KiB of pixels** (`65,536` bytes) so any `.wasm` part with the minimum 131,072-byte buffer can receive it.
  - `docs/guides/HOST-INTERFACES.md` states that a `--cosim-tcp` frame larger than **256 KiB** closes the connection.
  - At 1280×800 RGB565 (`row_bytes = 2560`), `102 * 2560 = 261,120` bytes + framing header happens to stay just under 256 KiB, masking the bug. For any display width where `row_bytes` divides `256 * 1024` (for example, 1024 px RGB565 → `128 * 2048 = 262,144` bytes + ~30 bytes of protobuf/topic/length header), the wire frame exceeds 256 KiB.
- **Recommended fix:** Either restore the `64 * 1024` pixel cap for full `esp_cosim.proto` / `.wasm` part compatibility, or cap at `(256 * 1024 - 128) / row_bytes` if strictly targeting the native GUI and document the protocol divergence in `docs/protocol-freeze.md`.

### H2. Unchecked addition in protobuf `skip_field`
- **Location:** `tools/esp-emu-bridge/src/cosim.rs:370-381` (`skip_field`)
- **Problem:** Wire types 1 (`i + 8`), 2 (`n + len as usize`), and 5 (`i + 4`) perform unchecked integer addition. A crafted large varint `len` overflows `usize` (panicking in debug builds or wrapping to a small offset in release builds, creating an infinite loop in `is_register`).
- **Recommended fix:** Use `i.checked_add(8)`, `i.checked_add(4)`, and `usize::try_from(len).ok().and_then(|l| n.checked_add(l))` (matching the GUI audit M7 fix).

### H3. Duplicate VSYNC interrupt, stale `accum`, and unbounded `payload_fifo` in P4 DSI model
- **Location:** `patches/esp32sim/0001-esp32p4-mipi-dsi-dw-gdma.patch` (`esp32p4/src/dsi.rs`)
- **Problem:**
  1. `Dsi::tick()` raises `self.int_raw |= 1 << 1` (VSYNC) when `next_vsync` expires, **and** `Dsi::push_frame()` (called from `dw_gdma_pump`) *also* raises `self.int_raw |= 1 << 1` on every completed frame. This fires VSYNC twice per frame period from two unsynchronized clocks.
  2. `accum` is never cleared when DPI is disabled or geometry changes, allowing leftover partial-frame bytes from a prior mode to corrupt the next frame.
  3. `payload_fifo` (`write(0x070)`) has no upper bound if guest firmware writes payload words without issuing `GEN_HDR` (`0x06c`).
- **Recommended fix:** Drive VSYNC from a single source (either the `tick()` cadence or `push_frame()`, not both), clear `accum` on DPI disable / geometry change, and bound `payload_fifo`.

### H4. Missing `#[inline(always)]` on `rgb565_to_rgba_scalar` under AVX2 dispatch
- **Locations:**
  - `tools/esp-emu-gui/src/cosim.rs:338-344`
  - `tools/esp-emu-bridge/src/frame.rs:200-222`
- **Problem:** Both files call a plain `fn rgb565_to_rgba_scalar` from `#[target_feature(enable = "avx2")] unsafe fn rgb565_to_rgba_avx2`. Without `#[inline(always)]` on the callee, LLVM is not guaranteed to inline across the target-feature boundary (especially under different `opt-level` or `codegen-units` settings); if it does not inline, execution silently falls back to baseline SSE2.
- **Recommended fix:** Annotate `rgb565_to_rgba_scalar` with `#[inline(always)]`.

### H5. Stale `DsiEncoder` state across guest `reset`
- **Locations:** `tools/esp-emu-bridge/src/cosim.rs:88`, `tools/esp-emu-bridge/src/state.rs:85`
- **Problem:** `state.dsi.reset()` clears the pending event queue, but the cosim writer thread's local `DsiEncoder` retains `self.announced` and `self.last` from before the reset. If post-reset firmware uses the same display geometry, no fresh `DpiFormat` is emitted and the first post-reset frame diffs against pre-reset pixels (or is dropped completely if identical).
- **Recommended fix:** Add a `reset_gen: AtomicU64` on `DsiTap` incremented in `reset()`, and reset `enc = DsiEncoder::new()` in the writer loop whenever `reset_gen` advances.

### H6. Torn 16-bit GT911 touch coordinates
- **Location:** `patches/esp32sim/0002-gt911-p4-i2c0.patch` (`esp-soc/src/devices/gt911.rs`)
- **Problem:** `Gt911::reg()` locks `self.touch` on every individual byte read across `0x814e..=0x8156`. If the host updates touch coordinates between reading `0x8150` (X low byte) and `0x8151` (X high byte), firmware observes a torn 16-bit coordinate.
- **Recommended fix:** Snapshot `TouchState` once when `0x814e` is read (or on I2C read start) and serve `0x814f..=0x8156` from the snapshot.

### H7. `TouchEvent::Tap` wall-clock timer cancels subsequent drags
- **Location:** `tools/esp-emu-bridge/src/main.rs:327-349`
- **Problem:** `TouchEvent::Tap(x, y)` sets `pending_up = Some(Instant::now() + 150ms)` (wall clock rather than emulated time), and a subsequent `Down` or `Move` does not clear `pending_up`. A press or drag starting within 150 ms of a tap is prematurely released when the stale timer expires.
- **Recommended fix:** Clear `pending_up = None` on `Down`, `Move`, and `Up`.

---

## Medium / Performance & Concurrency Findings

### M1. Cosim writer polling, per-drain allocation, and multi-client race
- **Location:** `tools/esp-emu-bridge/src/cosim.rs:32-46, 105-120`
- **Problems:**
  - The writer polls `state.dsi.pop()` with `std::thread::sleep(Duration::from_millis(5))` instead of waiting on a `Condvar`, adding up to 5 ms of frame jitter and ~200 wakeups/s while idle.
  - A fresh `Vec::with_capacity(256 * 1024)` is allocated inside the `Some(ev)` branch on every drain instead of reusing a single buffer across iterations (`buf.clear()`).
  - `serve()` spawns a thread per accepted TCP connection sharing the same `state.dsi` queue; if a client reconnects before the prior socket observes EOF, both writer threads steal events from each other.
- **Recommended fix:** Use a `Condvar` to wake the writer on push/reset/close, hoist `buf` outside the loop, and enforce single active consumer (or disconnect the previous writer on new registration).

### M2. DW-GDMA single-LLI assumption & 2 MiB/frame zero-fill churn
- **Locations:** `patches/esp32sim/0001-esp32p4-mipi-dsi-dw-gdma.patch`, `patches/esp32sim/0004-dsi-scanout-owned.patch`
- **Problems:**
  - `dw_gdma_pump` disables the channel after a single LLI and ignores `lli.llp` and `ctl1` `shadowreg_or_lli_last`. This works for `esp_lcd_panel_dpi`'s single-block-per-frame ISR re-arm, but would break multi-LLI descriptor chains.
  - Even with Phase 3 owned scanout, `let mut data = vec![0u8; bytes]` still allocates and zero-fills ~2 MiB per frame (60×/s ≈ 120 MB/s of fresh zeroing and allocator churn).
- **Recommended fix:** Recycle a small pool (e.g., 2 buffers) of owned `Vec<u8>` allocations when `Arc::try_unwrap` succeeds, or avoid zero-filling before overwriting from PSRAM. Document or implement LLI chaining if multi-block transfers are needed later.

### M3. Tick deferral idle-skip cap & `refresh_tick_budget` ordering
- **Location:** `patches/esp32sim/0003-esp32p4-tick-deferral.patch` (`esp32p4/src/soc.rs`)
- **Problems:**
  - `idle_skip_limit()` delegates directly to `tick_deadline()`, which is capped at `32768` cycles (~91 µs at 360 MHz). On idle-heavy firmware waiting for a 10 ms FreeRTOS tick, sleeping cores still wake ~110 times per tick. Allowing `idle_skip_limit` to advance to the true earliest device deadline when `!cadence_active()` could yield further speedup on idle-heavy workloads like AGC.
  - `refresh_tick_budget()` is called from `uart_input_queued` and `attach_board_devices` without flushing `tick_pending` first. This works today for `cycles_until_timer()`, but is fragile if `uart_deadline()` or `board.next_deadline()` assumes `tick_pending == 0`.
- **Recommended fix:** Flush `tick_pending` before recomputing deadlines in `refresh_tick_budget()`, and consider lifting the `32768` cap specifically for `idle_skip_limit()` when no cadence device is active.

---

## Low / Minor Nits

- **L1 (`tools/esp-emu-bridge/src/control.rs:49`):** Empty lines return `err unknown command ""` instead of producing no reply per `docs/guides/HOST-INTERFACES.md`.
- **L2 (`tools/esp-emu-bridge/src/control.rs:83`):** `part display state` emits uppercase keys (`CHIP=`, `WIDTH=`, `HEIGHT=`, `FRAMES=`) whereas `dsi_panel` / `rgb_panel` use lowercase keys.
- **L3 (`tools/esp-emu-bridge/src/frame.rs:181`):** `(width * height * 4) as usize` multiplies in `u32` before widening; compute `(width as usize).checked_mul(height as usize)?.checked_mul(4)` instead.
- **L4 (`tools/esp-emu-bridge/src/main.rs:197`):** `--cosim-board` log hardcodes `"display geometry comes from LCD_CAM frames"` even when running ESP32-P4 DSI.

---

## Verified Strengths

- **Zero-copy Phase 3 scanout path:** Moving `Arc<Vec<u8>>` directly from DW-GDMA scanout (`0004-dsi-scanout-owned.patch`) through `DsiTap` into slice-diffed `DpiRows` encoding cleanly eliminates the prior multi-copy pipeline.
- **Exact MMIO timing under tick deferral:** Flushing `tick_pending` before every peripheral MMIO read/write (`0003-esp32p4-tick-deferral.patch`) preserves guest-visible register timing while substantially reducing per-round overhead.
- **Transparent dependency & clean-room boundary:** Path dependencies in `tools/esp-emu-bridge/Cargo.toml` against a pinned `esp32sim` commit plus explicit patch files in `patches/esp32sim/` keep the D5 upstream/carry boundary clear and reproducible.

---

## Resolution status (2026-12-14)

All 14 findings re-verified against main `8e04bbc` (PR #23 merged):
all present as described, none wrong or already fixed. All 14 fixed:

- **H1** 64 KiB `DpiRows` cap restored (32 vs 8 messages/full frame,
  same pixel bytes). **H2** `skip_field` checked arithmetic.
  **H3** single-source VSYNC, `accum` clear, bounded payload FIFO
  (patch 0007). **H4** `#[inline(always)]` both converters.
  **H5** encoder reset generation. **H6** GT911 snapshot (0007).
  **H7** tap timer cleared on Down/Move/Up.
- **M1** Condvar writer, reused drain buffer, single consumer.
  **M2** LLI chaining + no-zero-fill append + buffer pool (0007;
  bridge returns `None`, pool fills only for synchronous boards).
  **M3** tick flush + quiet cap 32768 → 4194304 cycles (0007;
  bridge board now reports no GPIO edges so the lift applies).
- **L1** empty line: no reply. **L2** lowercase state keys.
  **L3** checked RGBA length. **L4** geometry source by chip.

Patch 0007 is numbered to avoid PR #21's 0006 (Phase 5, open) and
is diffed against pristine + 0001–0005.
