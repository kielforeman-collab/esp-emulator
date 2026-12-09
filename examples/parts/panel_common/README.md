# panel_common — shared core for the DPI display panels

`dsi_panel` and `rgb_panel` were ~70% duplicated code: the expand
tables, the RGB565 lookup table, the `dpi_format_*` helpers, the dirty
bitset, `convert_rows`, `apply_format`, `apply_rows`, and the
`render_into` band logic were near-verbatim copies — and the duplication
had already caused a repeated bug (the empty-bitset panic on
`mark_all_dirty` before the first `DpiFormat` was fixed in `dsi_panel`,
then had to be fixed again in `rgb_panel`). This crate holds that shared
core once, as `PanelCore`.

What stays in each panel (deliberately *not* shared):

- `dsi_panel`: the DSI event source (`DsiEvent`), the DCS command
  channel (SLPIN/SLPOUT/DISPOFF/DISPON), the VC claim, and the
  `on`/`asleep` state that blanks the band.
- `rgb_panel`: the LCD_CAM event source (`LcdEvent`), the backlight and
  VSYNC pin watching (BL low blanks the band, VSYNC edges are counted),
  and the `lcd` claim.

Behaviour contract (unchanged from the two panels before the split):

- `DpiRows` are diffed against the framebuffer: only rows whose bytes
  actually changed get a dirty bit.
- `render_band` emits one contiguous dirty run per call (bridging gaps
  of at most 2 clean rows), capped to the buffer, as the 8-byte header
  plus `count * width * 4` RGBA bytes — the `rgba-rows` layout.
- `streaming == false` keeps the last frame, not a blank screen.
- A malformed `DpiRows` is ignored, never a trap (u64 length check).
- `mark_all_dirty` before the first `DpiFormat` is a no-op.

Tests:

```sh
cargo test --manifest-path examples/parts/panel_common/Cargo.toml
cargo test --release --manifest-path examples/parts/panel_common/Cargo.toml
```
