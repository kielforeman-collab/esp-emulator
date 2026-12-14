# esp-parts-host

Phase 1b slice 1 (`docs/core-speed-plan.md`,
`docs/core-speed-phase1b-report.md`): a `wasmi` host for
`PART_ABI` parts (`proto/PART_ABI.md`) plus the claim router,
so `examples/parts/*.wasm` run unchanged behind the bridge.

- `Part::load(board_name, wasm, config)` — export/ABI checks,
  configure → register, buffer protocol, failure-by-name.
- `Router` — exclusive-claim checks, I2C/SPI/DSI/LCD lookups,
  poll/on_pins fan-out.
- `board::load_board(path)` — board.json loading; modules
  resolve from the board dir, `ESP_PARTS_DIR`, cwd, or
  `examples/parts/<stem>` build output.
- `examples/panel_bench.rs` — panel-part throughput gate:
  `cargo run --release --example panel_bench -- <dsi_panel.wasm> [frames] [dirty]`

Routed claims: I2C, GPIO, DSI, LCD, SPI lookup. Recorded
unrouted (later slices): UART, analog, I2S, camera, EN,
SPI-master, time, USB, TWAI, SDIO.

```sh
cargo test --release --manifest-path tools/esp-parts-host/Cargo.toml
```
