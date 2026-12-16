# Protocol freeze — cosim / control / parts contract

Phase 0 deliverable from `docs/core-speed-plan.md`: the contract a
replacement core must implement so the native GUI is reused unchanged.
Extracted Dec 13, 2026 from `proto/esp_cosim.proto` (1,939 lines),
`proto/PART_ABI.md` (996 lines), and GUI source
(`tools/esp-emu-gui/src/{emu,cosim,control,rgb}.rs`) on fork main.
Either track implements against this paper, not against the closed
core's behaviour. Where this summary and the proto/ABI files disagree,
the proto/ABI files win; this freeze records the surface the GUI
actually uses.

## Versions

- `ProtoVersion.PROTO_VERSION_CURRENT = 1`, checked at handshake;
  mismatch is a refused registration. Bump on any incompatible change;
  adding an optional field or oneof arm does not need a bump.
- `PartAbiVersion.PART_ABI_VERSION_CURRENT = 1`. A host that does not
  implement the version a wasm part reports refuses it.

## CLI surface (GUI → core process)

The GUI spawns the core binary as (`emu.rs`):

```
esp-emu --chip <esp32p4|esp32s3|…> --firmware <merged .bin> \
  --cosim-tcp 127.0.0.1:<port> --control-tcp 127.0.0.1:<port> \
  --net user [--cosim-board <board.json>]
```

- `--firmware` is a merged whole-flash image (raw; Intel HEX also
  accepted by the closed core — a shim must convert or reject it).
- Ports are loopback TCP chosen by the GUI (currently cosim 5597,
  control 5556). Core listens; GUI connects.
- `--cosim-board` is omitted for the DSI panel path (GUI claims the
  channel itself) and present for board-part paths (e.g. dsi-touch).
- Exit/save semantics, log file, and restart behaviour are GUI-side
  (M10 ordering: spawn replacement before killing the old child).

## cosim-tcp (frames)

Wire framing (`cosim.rs`):

- GUI → core: 4-byte LE length + raw `EmulatorMessage` protobuf.
- Core → GUI: 4-byte LE length + [2-byte LE topic length + topic +
  `EmulatorMessage` protobuf].
- `EmulatorMessage.sim_time_ns`: absolute virtual time in ns since
  chip reset (the guest's own 16 MHz systimer timeline), not wall
  time. Same-timestamp messages keep order.
- Handshake: GUI sends `Register` (field 4) with version, name, and
  `Claim`; core replies `RegisterAck` (field 5). One consumer per
  DSI virtual channel.
- DSI path: GUI claims DSI vc 0 (`DsiClaim{vc}`). Core emits
  `DsiEvent` (field 36): `command`, `format` (`DpiFormat`: streaming,
  width, height, format 1=RGB565 / 2=BGR888), `rows` (`DpiRows`:
  frame, y, rows, pixels — exactly `rows` rows of framebuffer bytes).
  GUI converts RGB565→RGBA GUI-side.
- RGB path: `LcdEvent` (field 52) exists in the proto; the closed
  core never emits it, so CrowPanel pixels do not flow today. A
  replacement core emitting `LcdEvent` — or serving the control-tcp
  render poll below — unblocks RGB. Phase 0 measured esp32sim's
  LCD_CAM producing 2,236 frames in one 60 s CrowPanel run, so the
  pixel source exists on Track A.
- Full message catalogue (claims for GPIO/I2C/SPI/UART/I2S/USB/camera/
  TWAI/analog, bus request/reply, clock sync) is the proto file;
  the GUI today consumes DSI events and clock/part state only.
  Parts consume the rest through the parts host.

## control-tcp (input + queries)

Line-based, one command per line, `ok …` replies (`control.rs`,
`rgb.rs`). The closed core is effectively single-client (measured
Dec 13); the bridge serves clients concurrently (thread per
connection, capped, bounded 64 KiB lines, idle timeout) since the
Dec 15 audit blocker-4 fix. Bridge token auth: with
`--control-token` / `ESP_CONTROL_TOKEN` set, the first line must
be `auth <token>`; a non-loopback control bind is refused without
a token. The GUI generates a per-session token for its bridge
child (env, not argv) and auths on connect; loopback without a
token (manual bridge, closed core) is unchanged. Commands the
GUI sends:

- `part <touch> input down:X,Y` / `move:X,Y` / `up` / `tap:X,Y` —
  GT911 touch input to the named board part.
- `reset` — guest reset; emulator process survives.
- `part list` → `ok` + part names (`ok` alone = none).
- `part <name> state` → `ok NAME=VALUE …`.
- `part clock` → `ok <emulated_ms>` — core-speed HUD source.
- `part <name> render` → `ok <hex>` where hex decodes to an 8-byte
  header (first_row, rows, width, height; u16 LE) + RGBA rows;
  `ok` alone or rows=0 means nothing new (dirty-band poll, ~500 ms,
  so RGB via this path caps at ~2 fps).
- `part <name> input redraw` — ask the RGB panel to re-emit.

Input semantics frozen from the audit fixes: input while paused is
held in a bounded FIFO (64) and delivered in order on resume;
queries while paused are dropped as stale; a full restart discards
held input and counts it.

## Parts ABI

Wasm parts (`dsi_panel`, `rgb_panel`, `panel_common`, `gt911`, …)
register claims and exchange `EmulatorMessage` protobufs per
`proto/PART_ABI.md`; Rust host side is `esp-part/src/lib.rs`. A
replacement core must host the same parts with the same claim/message
semantics, staged per plan Phase 1a/1b (minimal I2C host first, full
claim router second). Part state surfaces to the GUI only through
the control-tcp queries above.

## Accounting identity (verification contract)

Any core + GUI combination must satisfy, per cosim session:
frames presented + coalesced == frames received, with the
shutdown-flush frame counted only when the GUI presents it (Reset
path) and not on final shutdown. This identity is the regression
gate for display work in every phase.
