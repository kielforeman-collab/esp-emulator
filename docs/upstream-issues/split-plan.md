# Stack → upstream PR split plan (updated 2026-12-25, base `60e94fc`)

24 fork patches → ~13 upstream PRs. One at a time, as reviewed.
Issue-first where marked. Nothing posted yet.

| # | PR | Patches | Issue first? | Notes |
|---|---|---|---|---|
| 1 | P4 tick irq-dirty fix | 0013 standalone bundle | No | Ideal first PR; regression test included |
| 2 | P4 UART2–4 mount | 0014 standalone bundle | No | IDF v5.5.5 bases/IRQs cited |
| 3 | RV32 x86-64 JIT backend | 0005 (+ encoder rework onto `jit_x64.rs`) | 01 | Experiments/goldens owed (see file) |
| 4 | Xtensa JIT safety: W^X + EMPTY-TLB + catch_unwind | part of 0008 | Mention in 01 | Small, standalone, shared host.rs |
| 5 | Xtensa calls/entry/loops native | rest of 0008 | Mention in 01 | On merged #502 backend, HOT=32 kept |
| 6 | Xtensa FPU native 50/50 | 0009 | Mention in 01 | Post-#532 semantics |
| 7 | Xtensa PIE 202/220 + MAC16 | 0011 | Mention in 01 | Differential cases included |
| 8 | P4 MIPI-DSI + DW-GDMA scanout + GT911/I2C0 | 0001+0002+0004+DSI part of 0007 | 02 | Squash; split 0007 three ways |
| 9 | P4 CSI host + LCD_CAM DVP | 0016+0019 | 02 | Camera hooks part of 03 evidence |
| 10 | Board/SocBus hook surface + contract | 0010+0023+0024 + hooks in others | 03 | API-design PR; tuple wart stated |
| 11 | Independents: EMAC, TWAI, USB-host queue, SPI slave | 0012, 0015, 0017, 0020 | 03 covers hooks | Four small PRs if maintainers prefer |
| 12 | P4 ADC/I2S0-RX + tick deferral | 0018 split, 0003 | No/02 | ADC attribution included |
| 13 | SDIO: function attach, then slave move-then-mount | 0021, 0022 split | 04 | Slave derived-not-verified caveat |

Drop candidate: 0006 SMP-stats (measurement tool; offer only if wanted).
Fork-only, no upstream home proposed: bridge, parts host (issue 05
asks), GUI. Patches 0007 remainder folds into 8/10 as applicable.
