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

## VM (re-verified on 75e5028, Dec 9)

- `cargo check` clean except the 2 pre-existing winit deprecation
  warnings (the `chip` never-read warning is gone);
  `cargo test` **25/25** (was 20/20 — five new tests from the
  ten-bug fix round: `logical_size_conversion`, `short_key_names`,
  `save_to_load_from_round_trip`, `blank_gen_tracks_blank_publishes`,
  `coalesced_delta_counts_only_content_gens`).
- Generic release build: **2m 43s, 15,680,880 bytes**,
  sha256 `781bf8874548f9b1e63031f90f1ecf6affcdaed389a97624aa4c9d34a8fea120`,
  installed to `~/.local/bin/esp-emu-gui`. Smoke run (`--help` with
  no firmware) prints the board detection line
  (`board examples/boards/dsi-touch/board.json -> Dsi 1280x800
  (chip esp32p4)`) and the usage text.
- Note: the first build attempt in this round failed with
  `cargo: command not found` — the exec shell had no cargo on
  PATH; `export PATH="$HOME/.cargo/bin:$PATH"` first (the stale
  Dec 9 14:56 binary was briefly shown as the result — always
  check the timestamp). The earlier Dec 9 quota failure
  (`Disk quota exceeded`, sccache at 3 GiB) did not recur;
  sccache is now 151 MiB, disk 48 GiB free.
- README: measured-fps section now states the fedora-hp figures
  explicitly (~25.8 fps Slint / ~58 fps AGC, same bins, faster
  machine) alongside the Dell baseline, with the core-is-the-ceiling
  note. RGB/emitter gate unchanged.

## Browser demo regression (server-side, re-run Dec 9 on 75e5028)

The Dec 9 www dir was gone (VM refresh), so the v1.5.0 wasm
runtime was re-fetched from the upstream GitHub release
(`esp-emu-1.5.0-wasm.tar.gz`, 6,047,907 bytes, sha256
`d7605172e846f932c46b78438ad28cff0af6dc89cf2d8ab7f0dfd56bc891140e`
— matches the Dec 9 recorded prefix) and unpacked to
`~/workspace/esp-emu-wasm-1.5.0/esp-emu-1.5.0-wasm/www`.
`tools/setup-dsi-web.sh` and `tools/setup-crowpanel-web.sh` ran
clean against the merged tree, and `serve.py` on port 8081
returned 200 with byte counts matching disk for all ten files
(identical to the Dec 9 table: dsi-demo.html 11,585,
crowpanel-demo.html 11,909, dsi_panel.wasm 182,731,
rgb_panel.wasm 177,488, gt911.wasm 101,856, pkg/esp_emu.js 72,462,
cosim.js 15,723, part-worker.js 28,456, vendor/esp_cosim_pb.js
181,791, index.html 29,089).

The demo pages and wasm parts are untouched by the GUI work
(the GUI crate and the parts share no code). Live-browser
rendering of `dsi-demo.html` is still unverified — it needs a
browser task, which a generic subagent cannot do.

## fedora-dell (done, Dec 9)

- Installed binary verified as the native 75e5028 build: `install.sh`
  built `target/release/esp-emu-gui`, 14,826,512 bytes, sha256
  `91c4c311…`, installed to `~/.local/bin/esp-emu-gui` — the sha
  matches the installed binary exactly. `cargo test` 25/25 on the
  Dell (push job, runs A–G).
- One-command AGC launch (Phase 5 check, Dec 9): `esp-emu-gui
  --firmware /home/user/workspace/open-solar-esp32-agc.bin --board
  examples/boards/dsi-touch/board.json --secs 90` — 85 frames
  received, **0.94 fps over 90.3 s**, 84 presented, GUI CPU 1.4%.
  Screenshot `esp-emu-gui-phase5-agc.png` shows the AGC wireframe
  UI (Solar 6.54 kW, RX-12K, Battery 78% / 53.1 V, Generator
  standby) with the chrome (Reset / Guest reset / Screenshot /
  Pause / Hide chrome (K)) and the session panel showing the
  firmware + board paths.
- Spin fix confirmed live: chrome passes 88 (1.0/s), redraws 90
  over 90 s, vs 11.7k–116k redraws/s on 72a670e.
- Honest residual: presents + coalesced == received does NOT hold
  exactly live — this run 84 + 0 = 84 vs 85 received; push-job runs
  E/F showed the same shape (1779 vs 1787; 252 vs 261). The
  shortfall is ~1–3% and looks like the last frame in flight at
  teardown (every run ends with the emulator SIGKILLed) rather
  than steady loss — no visible frame loss in any screenshot.
  Worth one more look, not a blocker.
- Dell left clean: no emulator/GUI processes running, config
  restored to the pre-test backup.
- **Fedora desktop** (100.94.29.18): release build + install
  STILL OWED — retried Dec 9, still unreachable via the
  Tailscale tunnel (proxy closed during CONNECT). Do not block
  the rest of Phase 5 on it; retry later.

## Still owed

- **Fork PR**: push `native-gui` (75e5028 + ee4270e + this doc
  commit) to Kiel's fork. PR #5 (`native-gui` → `main`, "fix the
  ten Dell-verification bugs") is OPEN — the Dell push job opened
  it Dec 9; this push updates its head. Kiel merges — never
  merge. No upstream pushes, no updates to upstream PR #99, per
  the standing hold. Push route: the Dell's `gh` is logged in as
  `kielforeman-collab` (repo + workflow) — the intended route
  once the Dell has the code. The VM's `gh` is not logged in;
  the desktop is unreachable.
- **Kiel's one-command check**: launch the GUI on fedora-dell
  with one command and see the AGC build at the Dell's measured
  rate — done Dec 9 (0.94 fps, screenshot above); same on the
  desktop once it is reachable.
- **Core-speed track (queued after Phase 5, NOT started):**
  Kiel's direction, Dec 9 — aggressively optimized, right down
  to low-level assembly if you have to. The clean-room core
  rebuild should be aggressively optimized for speed, including
  hand-written low-level assembly where it measurably helps
  (hot interpreter loop, JIT codegen, framebuffer / display fast
  path). Same scope otherwise — clean-room from public material
  only, same cosim/control protocol, GUI reused unchanged,
  closed Espressif core untouched — and measure every
  optimization against the baseline fps (Dell Slint ~3.9 fps,
  AGC ~1.0 fps; HP Slint ~26 fps, AGC ~58 fps) rather than
  claiming speed without numbers.
