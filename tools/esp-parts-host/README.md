# esp-parts-host

Phase 1b slice 1 (`docs/core-speed-plan.md`,
`docs/core-speed-phase1b-report.md`): a `wasmi` host for
`PART_ABI` parts (`proto/PART_ABI.md`) plus the claim router,
so `examples/parts/*.wasm` run unchanged behind the bridge.

- `Part::load(board_name, wasm, config)` — export/ABI checks,
  configure → register, buffer protocol, failure-by-name.
- `Router` — exclusive-claim checks, I2C/SPI/DSI/LCD lookups,
  poll/on_pins fan-out.
- `board::load_board(path)` — board.json loading; module
  paths must be confined relative paths (no absolute/`..`),
  resolving from the board dir, then `ESP_PARTS_DIR` when
  set, then `examples/parts/<stem>` build output. The cwd
  is never searched.
- `examples/panel_bench.rs` — panel-part throughput gate:
  `cargo run --release --example panel_bench -- <dsi_panel.wasm> [frames] [dirty]`

Routed claims: I2C, GPIO, DSI, LCD, SPI lookup. Recorded
unrouted (later slices): UART, analog, I2S, camera, EN,
SPI-master, time, USB, TWAI, SDIO.

```sh
cargo test --release --manifest-path tools/esp-parts-host/Cargo.toml
```
