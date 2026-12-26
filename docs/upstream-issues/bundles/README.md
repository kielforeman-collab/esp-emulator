# Standalone bugfix bundles — NOT POSTED

Regenerated 2026-12-25 against pristine upstream `60e94fc`. The fork
stack versions of 0013/0014 carry context from earlier patches and do
not apply standalone; these minimal versions do. Verified: each
applies alone and sequentially (`git apply --check`), regression
tests pass, full esp32p4 suite green with 0014 (43+4+2), 0013
regression test green. To submit: branch from upstream main, apply
patch, commit, PR with body below. Kiel posts; nothing sent yet.

## PR 1 — `0013-standalone.patch`

Title: esp32p4: present interrupt lines when a device timer fires
while both cores sleep

Body: `Peripherals::tick` dropped `Dispatch::tick`'s source-changed
flag, so `SocBus::devices` never marked `irq_dirty` for a systimer
period elapsing with no register writes (both cores in
`wait_for_intr`, FreeRTOS idle). The tick was presented once, while
the guest was still writing registers, and never again —
`vTaskDelay` in a fresh IDF build slept forever (found via IDF
ethernet/basic stalling in PHY-reset delay). S3/C6 already propagate
the flag; P4 was the odd one out. Fix: return the flag, OR it into
`irq_dirty`. Regression test programs target 0 periodic as IDF does
and asserts three consecutive periods mark dirty with no register
writes. Goldens unchanged (to confirm on submission run).

— Kiel Foreman

## PR 2 — `0014-standalone.patch`

Title: esp32p4: mount UART2, UART3 and UART4

Body: Only UART0/1 were mounted; UART2–4 (0x500CC000/0x500CD000/
0x500CE000, ETS_UART2/3/4 = 33/34/35, IDF v5.5.5 reg_base.h /
interrupts.h) fell through to register RAM, so `uart_hal_init`'s
REG_UPDATE bit (0x98 bit 0) was stored and never self-cleared and
the driver spun forever (found via a second Modbus channel on
UART2). Mount all five HP UARTs, extend `UART_FIFOS`, name the new
sources. Regression test asserts REG_UPDATE self-clears on 2/3/4.
Goldens unchanged (to confirm on submission run).

— Kiel Foreman
