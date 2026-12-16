# Audit blocker fixes — Dec 15, 2026

Fixes for blockers 1–4 and the ADC attribution from the upstream-readiness
audit (esp-upstream-audit-20261215.md). Patches 0005/0008/0018 amended in
place so the eventual upstream PRs are clean; no new patch number.

1. **Xtensa JIT null-TLB deref (0008).** Native `run` (x64 + AArch64) now
   passes a static all-EMPTY TLB when the current bus has no fast memory,
   instead of null: every compiled probe misses to the helper path and the
   null version pointer is never dereferenced. Zero emitted-code change.
   Regression test segfaulted before (SIGSEGV), passes after.
2. **RV32 JIT region version indices (0005).** Region entry is gated on the
   current bus's page-version length (`Region::max_vidx` stored per slot);
   on a shorter bus the block interprets and the region is re-entered on
   switch-back. WASM helpers are now built per call for the current bus
   type instead of baked into the module. Regression tests failed before
   (compiled member executed via OOB version read), pass after.
3. **Wasm parts-host CPU bound.** wasmi fuel on, eager compilation;
   budgets per call class (load 20M, call 5M, message/poll/render drain
   100M) measured against legit maxima (render drain 29.5M is binding);
   out-of-fuel fails the part by name. Aggregate StoreLimits (1 memory
   64 MiB, 4 tables, 65536 elements, 1 instance) plus declared-initial
   memory check. `ESP_PARTS_FUEL` override, `ESP_PARTS_FUEL_DEBUG` usage log.
4. **control-tcp.** 64 KiB bounded lines, thread-per-connection (cap 16),
   idle/write/auth timeouts, non-loopback bind refused without a token,
   token auth (`--control-token` / `ESP_CONTROL_TOKEN`, first line
   `auth <token>`). GUI generates a per-session token for its bridge child
   (env, never argv) and auths on connect; closed core unchanged.
   Scripts connecting to a GUI-spawned bridge now need the token — set
   `ESP_CONTROL_TOKEN` for both. Non-loopback binds that worked
   unauthenticated now refuse without a token.
5. **ADC attribution (0018).** P4 coefficient tables now covered by the
   Apache-2.0 attribution in README, esp-periph/LICENSE-ADC, sar_adc.rs.

Verification: pristine 09d6678 + amended 0001–0022 applies clean and is
byte-identical to the tested tree; xtensa compiled-block tests, riscv-rv32
lib (20), esp-periph ADC (5) pass in the restacked tree. Fork side:
esp-parts-host 12/12 (debug+release), channel_proof all PASS, panel_bench,
part_inventory 32 parts; bridge 42 passed/3 ignored; GUI 81 passed/1 ignored.

Remaining from the audit: highs 5–11 (Bus-trait raw-pointer contract,
unbounded part-fed queues, board.json path traversal, HEX alloc, cosim-tcp
DoS, lock poisoning), mediums 12–20, and process prep (rebase onto current
upstream, design issues, PR splits). AArch64 backends not compile-checked
(no target installed); RV32 WASM helper change compile-checked, not executed.
