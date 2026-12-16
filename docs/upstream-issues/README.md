# Upstream design-issue drafts (esp32sim) — NOT POSTED

Drafts prepared 2026-12-15 for Kiel Foreman's review. **Nothing here has
been posted upstream.** Each file is one proposed issue for
[mikroverk/esp32sim](https://github.com/mikroverk/esp32sim), written to its
CONTRIBUTING.md rule: "For a larger change (a new chip, a new subsystem, a
new way of attaching devices), open an issue first so the approach can be
agreed before the code is written." There is no `.github/ISSUE_TEMPLATE`
upstream (checked 2026-12-15), so the drafts follow the shape of recent
proposal issues (#393, #325): use case, what exists and where it stops,
proposed approach, evidence, open questions.

State behind the drafts: fork patch stack 0001–0024 against pinned
upstream `09d6678`, verified 2026-12-15 to still be current upstream main
(zero drift, PR #45). Audit blockers/highs/mediums fixed in fork PRs
#42–#44 before drafting.

## Duplicate / overlap check (live, 2026-12-15)

Searched upstream issues for x86_64 JIT, Xtensa JIT, RISC-V JIT, MIPI DSI,
CSI camera, SDIO slave, BoardModel/SocBus hooks, wasm parts. No existing
issue covers any of the four topics. Related open work the drafts cite
rather than duplicate:

- **PR #502 (open, mateuszsikora): "Xtensa JIT: an x86-64 backend"** —
  overlaps our patches 0008/0009/0011 directly. Draft 01 is therefore
  reframed: it proposes only the RV32 x86-64 backend (which #502
  explicitly does not cover) and offers our Xtensa FPU/PIE/MAC16 coverage
  and differential tests as follow-on material for #502's backend, not a
  competing backend. **Decision for Kiel before posting:** if #502 merges,
  patches 0008/0009/0011 need rework onto its `host.rs`/`jit_x64.rs`
  structure; do not submit them as-is.
- Issue #393 / PR #394 (`breadboard` board) and closed issue #325 (socket
  transport for `BoardModel`): draft 03 (hook surface) and draft 05
  (parts host) cite both; #325's direction ("a hook in esp32sim, with the
  models in your own crate", following #166) is the precedent draft 03
  builds on.

## The drafts

1. `01-rv32-x86-64-jit.md` — RV32 region JIT x86-64 backend (patch 0005),
   plus the Xtensa overlap note re #502.
2. `02-esp32p4-display-camera.md` — P4 MIPI-DSI host/bridge, DW-GDMA
   scanout, GT911/I2C0, MIPI-CSI host, LCD_CAM DVP receiver
   (patches 0001, 0002, 0004, 0016, 0019 + DSI parts of 0007).
3. `03-socbus-boardmodel-hook-surface.md` — the defaulted
   BoardModel/SocBus hook surface external boards consume
   (patches 0010, 0023, 0024 + hooks inside 0001/0012/0015/0017/0020/0021/0022).
4. `04-sdio-slave-esp32s3.md` — SDIO slave controller on S3, derived-not-
   verified caveat prominent (patch 0022, split move-then-mount; 0021
   separate).
5. `05-wasm-parts-host-home.md` — optional/later: whether a sandboxed
   wasm parts host has an upstream home at all. Fork code today; post only
   if Kiel wants that conversation.

## Suggested posting order (Kiel's call, one at a time)

Per CONTRIBUTING, long series open one at a time as earlier ones are
reviewed. Suggested: 01 first (smallest, self-contained, EX270 already
names the gap), then 02, then 03 (02's board hooks are part of its
evidence), then 04. The two small independent bugfixes (0013 tick
irq-dirty, 0014 UART2–4) need no issue and can go as PRs first to unlock
CI approval for a first-time contributor, per the audit sequence.

Each draft is signed Kiel Foreman. Edit freely before posting; the
"Questions for maintainers" sections are the actual decision points.
