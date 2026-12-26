# Upstream submission package (esp32sim) — NOT POSTED

Updated 2026-12-25. **Nothing here has been posted upstream.** Kiel's
call when/if each piece goes; submit later, one at a time per upstream
CONTRIBUTING ("open an issue first" for new subsystems; long series one
at a time as earlier ones are reviewed).

State: fork stack 0001–0024 rebased onto upstream main `60e94fc`
(204 commits past the old pin `09d6678`, incl. merged #502 Xtensa
x86-64 JIT and #532 FP/PIE fixes), fork PR #48 merged 2026-12-25.
Xtensa delta reworked onto the merged #502 backend (216/242 ops
native-named vs upstream 127). This package supersedes the Dec 15
drafts in fork PRs #46/#47 (close those when this lands).

## Contents

- `01-rv32-x86-64-jit.md` — issue draft, updated for merged #502/#532.
- `02-esp32p4-display-camera.md` — issue draft (DSI/CSI/DVP/GT911).
- `03-socbus-boardmodel-hook-surface.md` — issue draft (17 hooks).
- `04-sdio-slave-esp32s3.md` — issue draft (derived-not-verified).
- `05-wasm-parts-host-home.md` — optional/later discussion draft.
- `bundles/` — standalone, upstream-ready 0013 + 0014 bugfix patches
  regenerated against pristine `60e94fc` (stack versions do not apply
  standalone; these do — verified apply independently and sequentially,
  regression tests pass, esp32p4 suite 43+4+2 green) with draft PR
  bodies. These need no issue and go first.
- `split-plan.md` — the ~13-PR sequence for the full stack.
- `experiments-goldens.md` — measurements/goldens each PR still owes
  before posting.

## Suggested order (Kiel's call)

1. 0013 PR, then 0014 PR (unlock first-time-contributor CI approval).
2. Issue 01 (RV32 JIT) → its PR; Xtensa safety fixes can ride along
   as small standalone PRs if maintainers want them early.
3. Issue 02 → display/camera PRs. 4. Issue 03 → hook-surface PR.
5. Issue 04 → SDIO slave move-then-mount. 6. Issue 05 only if wanted.

Each draft signed Kiel Foreman. Edit freely before posting.
