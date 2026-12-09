# Phase 5 — Packaging

## What was built

- **`tools/esp-emu-gui/install.sh`** (executable): builds a
  release and installs it to `~/.local/bin/esp-emu-gui`.
  Default is a machine-tuned build (`RUSTFLAGS="-C
  target-cpu=native"`); `--generic` builds a portable binary
  without it; `--no-install` builds only. Prints the binary
  size + sha256 after the build.
- **One-command launch** (from the fork root, after install):
  `esp-emu-gui --firmware <bin> --board <board.json>`.
  Firmware, board, scaling, zoom, and key bindings persist to
  `$XDG_CONFIG_HOME/esp-emu-gui/config.toml`
  (`~/.config/esp-emu-gui/config.toml` fallback); the window
  size and zoom are saved on exit automatically.
- **README** (`tools/esp-emu-gui/README.md`): rewritten for
  Phases 3–5 — install, DSI + RGB run modes, full flag table,
  key bindings, measured-fps expectations (with the honest
  core-is-the-ceiling note), settings behaviour, wasm-part
  builds, module layout, known limits.

## VM (done, Dec 9)

- `cargo check` clean; `cargo test` 20/20 (was 9/9 — new tests:
  letterbox mapping both modes, RGB board parsing, render-reply
  parsing, poller apply/reject, old-config parsing, window
  round-trip).
- Generic release build: 11m 49s, 15,670,520 bytes, installed
  to `~/.local/bin/esp-emu-gui`. Smoke run (`--help` with no
  firmware) prints the board detection line
  (`board examples/boards/dsi-touch/board.json -> Dsi 1280x800
  (chip esp32p4)`) and the usage text.
- Note: the first build attempt failed with `Disk quota exceeded
  (os error 122)` while the sccache cache sat at 3 GiB — clearing
  `~/.cache/sccache` freed ~3 GiB and the build passed. The
  filesystem reports 48 GiB free; the quota error is not fully
  understood — if it recurs, clear the sccache cache first.

## Browser demo regression (server-side, done Dec 9)

The unpacked v1.5.0 wasm runtime was re-fetched from the
upstream GitHub release (sha256 verified against the release
SHA256SUMS: `d7605172…`) because the desktop copy was
unreachable. `tools/setup-dsi-web.sh` and
`tools/setup-crowpanel-web.sh` ran clean against the merged
tree, and `serve.py` on port 8081 returned 200 with byte counts
matching disk for all ten files:

| File | Bytes |
|---|---|
| dsi-demo.html | 11,585 |
| crowpanel-demo.html | 11,909 |
| dsi_panel.wasm | 182,731 |
| rgb_panel.wasm | 177,488 |
| gt911.wasm | 101,856 |
| pkg/esp_emu.js | 72,462 |
| cosim.js | 15,723 |
| part-worker.js | 28,456 |
| vendor/esp_cosim_pb.js | 181,791 |
| index.html | 29,089 |

The demo pages and wasm parts are untouched by the GUI work
(the GUI crate and the parts share no code). Live-browser
rendering of `dsi-demo.html` is still unverified — it needs a
browser task, which a generic subagent cannot do.

## Still owed

- **fedora-dell**: `cargo test` + `install.sh` (native build)
  + 60 s verification runs (DSI Slint + AGC, letterbox window,
  RGB CrowPanel) + manual RGB probe. Blocked on the bundle /
  branch-divergence go-ahead — see PHASE3.md.
- **Fedora desktop** (100.94.29.18): release build + install.
  Unreachable via the Tailscale tunnel on Dec 9 (proxy closed
  during CONNECT, twice; fedora-hp the same way). Retry later;
  do not block the rest of the job on it.
- **Fork PR**: commit `native-gui` (0688efa + this doc commit),
  push to Kiel's fork, open a PR for Kiel to merge. Kiel merges
  — never merge. No upstream pushes, no updates to upstream
  PR #99, per the standing hold. Push route: the Dell's `gh`
  is logged in as `kielforeman-collab` (repo + workflow) — the
  intended route once the Dell has the code. The VM's `gh` is
  not logged in; the desktop is unreachable.
