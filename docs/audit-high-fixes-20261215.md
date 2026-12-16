# Pre-upstream audit highs 5–11 — fixes (2026-12-15)

Directed by Kiel after PR #42 (blockers) merged. Audit:
`esp-upstream-audit-20261215.md` (workspace). Nothing upstream.

5. **Bus trait raw pointers (patch 0023).** Safety contract
   documented on the trait/methods in `emu-core/src/bus.rs`
   (validity window, bus-switch, aliasing, version semantics,
   wrapper forward-or-refuse, entry/cache extents); debug
   asserts at `TlbEntry::with_span`; saturating span. No API
   redesign — that stays an upstream discussion. Residual: no
   choke point for the FastMem/FastCache pointers themselves.
   Unverified wording check: S3 `rebuild_page_table` zeroes
   versions; contract requires paired invalidation (presumed
   load/reset boundary, not proven here).
6. **Parts-host aggregate limits.** PR #42 caps verified real
   (1 memory/64 MiB, 4 tables × 65,536, 1 instance); claim
   text corrected to per-memory/per-table accuracy; tests for
   second memory, oversized non-exported memory, fifth table.
7. **Part-fed queues capped**, drops logged once per queue:
   due times clamp to now+60 s; edges 65,536, analog/EN/touch
   4,096, I2S-in 1,024 pieces/4 MiB, TWAI RX 4,096,
   USB/SPI/SDIO-host pending 256 + 1 MiB payload, UART RX
   64 KiB, time credit capped 60 s, camera assembled-frame
   cap 32 MiB (over-cap frame drops whole, next assembles).
8. **board.json confined:** relative plain-component module
   paths only (absolute/`..`/`.` refused by name), resolution
   board dir → explicit `ESP_PARTS_DIR` → examples build
   output, cwd fallback removed, symlink escape refused,
   board.json ≤1 MiB, wasm ≤16 MiB. All 32 example parts load.
9. **HEX/flash/PSRAM caps:** HEX record past 64 MiB refused
   before resizing; firmware file >256 MiB / raw >64 MiB
   refused; `--flash-mb 1..=64`, `--psram-mb 0..=64`.
10. **cosim-tcp:** 16-connection cap, 256 KiB frame cap read
    in 8 KiB chunks (length header allocates nothing), 10 s
    handshake/write timeouts, non-loopback refused without
    `--cosim-token`/`ESP_COSIM_TOKEN` (first frame
    `auth <token>`; deliberately not the GUI control token).
11. **Lock poisoning:** `lock_poison()`/`wait_poison()`
    helpers; all 112 prod `.lock().unwrap()` sites replaced.

Compat breaks (intentional, named in errors): board modules
via absolute/`..`/cwd/escaping-symlink paths; `ESP_PARTS_DIR`
no longer overrides a board-dir copy; flash/PSRAM >64 MiB;
cosim non-loopback without token, frames >256 KiB, >16
clients; queue-cap drops; due times >60 s clamp. Loopback GUI
flow unchanged.

Tests: bridge 56 passed/3 ignored, parts-host 16/16, emu-core
5/5, xtensa-lx7 jit_diff/jit_memory 4/4+4/4, esp32s3 cache
15/15; fmt clean; clippy only pre-existing warnings on
untouched lines.
