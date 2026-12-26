# DSI scanout dirty-page copy (patch 0030)

Fork-only. PR #58 (patch 0029) merged by Kiel; fork main `484d2f9`
verified live before starting.

## Profile (HP i5-8250U, post-0029 bridge, headless board-none, unpaced)

eu-stack sampling of the emulator thread: `memcpy` leaf 16/38 samples
(42%) on AGC touch, 4/18 (22%) on muse. The copy is DW-GDMA scanout:
the whole 1280x800 RGB565 frame (~2 MiB) copied out of guest PSRAM
every vsync, ~900 frames/s wall on AGC at 15x. In board/GUI mode the
bridge then copied it again (`Arc::from(Vec)`).

## What

Patch 0030 (3 files, +248/-40) plus the bridge hook migration:

- The P4 bus caches the last two whole frames scanned out (two
  entries: a double-buffered panel alternates sources), with the
  source spans they came from and a snapshot of their 256-byte page
  versions (`code_ver`, bumped by every guest, DMA and JIT-inline
  store). A repeat scanout of the same source copies only pages
  whose version moved, coalesced into runs so a full redraw is one
  memcpy; an unchanged frame is delivered as the same shared
  allocation. A remap changes a span and forces a full copy, so
  version numbers from a different physical page are never compared.
  The per-frame scan walks two precomputed arrays (~8k counters for
  1280x800), no span search.
- Frames are `Arc<[u8]>` end to end: `DsiFrame.pixels`, and a new
  appended `BoardModel::dsi_frame_shared` hook (default forwards to
  `dsi_frame`). The bus updates its cached frame copy-on-write
  (`Arc::make_mut`), so a frame the board still holds is never
  mutated; while held, the next changed frame clones. A board
  overriding only `dsi_frame_owned` no longer sees P4 scanout frames
  and should move to the shared hook.
- The bridge overrides `dsi_frame_shared` and queues the scanout
  allocation directly — the `Vec -> Arc` copy is gone.
- Partial/multi-block frames keep the assembling path unchanged and
  do not populate the cache. A faulting source delivers nothing and
  error-completes, exactly as before. Frame counts, vsync and
  interrupt semantics are untouched.

Exactness rests on the version contract: every write path that can
reach the framebuffer bumps the page version of what it wrote (CPU
store, JIT inline store `inc`, JIT helpers, DMA `DmaView::write`,
`invalidate_code` for host-side loads). An unmoved version therefore
means unmoved bytes.

## Verification

- New `dw_gdma_whole_frame_dirty_page_scanout` test: unchanged frame
  delivered as the identical allocation (`Arc::ptr_eq`), a guest
  store to one page lands exactly with clean pages intact, and the
  previously delivered frame still held by the board is not mutated.
- esp32p4 75/75 + harts/revision; esp-soc 708 pass, 7 NAT UDP
  failures (environmental, pre-existing in the VM sandbox).
- Clippy on touched crates: only the pre-existing `bool::then` lint.
- Patch applies on the 0029 stack tip and reproduces the working
  tree byte-for-byte.

## HP measure

Alternating old (0029) / new (0030) bridge builds, headless
board-none, unpaced:

- AGC touch guest seconds at wall 10 s: old 151.394 / 153.878
  (15.1-15.4x), new 160.772 / 170.300 (16.1-17.0x) — **+6 to +11%**.
- muse guest seconds at wall 20 s: old 66.917 / 66.900 (3.34x),
  new 72.628 / 72.078 (3.60-3.63x) — **+8%**.

Board mode (dsi-touch board, the GUI's bridge path):

- AGC unpaced guest at wall 10 s: old 92.133 s (9.21x),
  new 122.922 s (12.29x) — **+33%** (dirty copy plus the removed
  bridge `Vec -> Arc` copy; the queue holding frames is why board
  mode was slower than headless).
- muse paced `--speed-limit 1`: both 20.006 guest s / 20.0 wall =
  **1.000x**, identical frame count (1191) and instruction count.

Frames and instructions per guest second are unchanged in every run.

Not verified: GUI window on a real display (Kiel's visual check;
bridge board mode above is the same code path), CrowPanel (Xtensa
untouched), macOS/AArch64 (no arch-specific code), a panel whose
framebuffer is split across non-contiguous MMU pages beyond the
span logic's unit coverage.
