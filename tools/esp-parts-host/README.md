# esp-parts-host

Phase 1b slice 1 (`docs/core-speed-plan.md`,
`docs/core-speed-phase1b-report.md`): a `wasmi` host for
`PART_ABI` parts (`proto/PART_ABI.md`) plus the claim router,
so `examples/parts/*.wasm` run unchanged behind the bridge.

- `Part::load(board_name, wasm, config)` — export/ABI checks,
  configure → register, buffer protocol, failure-by-name.
- `Router` — claim checks (upstream 1.6 part links: shared
  pads AND / latest voltage, nets from 64 up between parts,
  I2C switch routing, SPI chains, shared UART/TWAI nodes),
  net forwarding, poll/on_pins fan-out.
- `board::load_board(path)` — board.json loading; module
  paths must be confined relative paths (no absolute/`..`),
  resolving from the board dir, then `ESP_PARTS_DIR` when
  set, then `examples/parts/<stem>` build output. The cwd
  is never searched.
- `examples/panel_bench.rs` — panel-part throughput gate:
  `cargo run --release --example panel_bench -- <dsi_panel.wasm> [frames] [dirty]`

Part-links proof with the real parts (build the six
`examples/parts/*` wasm first, release wasm32):
`cargo run --manifest-path tools/esp-parts-host/Cargo.toml --example part_links_proof -- examples`
loads `examples/boards/part-links` and asserts knob→ADS1115
net analog, shared-button AND, TCA9548A open/closed SHT31
routing, and the HC595 SPI chain. Board `devices` and wire
types other than `net`/`pads` are refused by name.

```sh
cargo test --release --manifest-path tools/esp-parts-host/Cargo.toml
```
