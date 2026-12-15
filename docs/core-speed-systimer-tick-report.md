# Systimer tick delivery fix — FreeRTOS `vTaskDelay` stall

Date: 2026-12-14. Follow-up to Phase 1c (`docs/core-speed-phase1c-report.md`),
whose remainder priced this at 2–4 AI-hours. Kiel directed it after
PR #31 merged. Nothing upstream (esp32sim or Espressif); D5 untouched.

## Symptom

Fresh IDF v5.5.5 ESP32-P4 builds (`ethernet/basic`, fresh AGC) stalled
in the first `vTaskDelay` poll: the FreeRTOS systimer tick fired once
and never again (98.6% `esp_cpu_wait_for_intr`, 1× source-53 IRQ),
reproducing with `--net none`. The Dec 8 AGC binary ticked normally in
the same tree, which is why this read as a fresh-build problem.

## Root cause

Not the systimer model. The MMIO trace shows IDF programming target 0
periodic on unit 1, 16000 counts (1 ms at 16 MHz), CONF work/stall
enables set, INT_ENA set — and the comparator does fire every period
(`int_raw` sets). The interrupt was simply never presented:

- `esp_periph::Dispatch::tick` returns whether any clocked device's
  interrupt sources changed during the tick.
- The P4 wrapper discarded it: `Peripherals::tick` was
  `{ Dispatch::tick(self, cycles); }`, and `SocBus::devices` called it
  without marking `irq_dirty`.
- The machine re-derives and presents interrupt lines only when
  `irq_dirty` is set (or a register write sets it — every peripheral
  write does).

So a tick period elapsing while the guest was actively writing
registers got presented by the next write; a period elapsing while
both cores slept in `wait_for_intr` (the FreeRTOS idle task, exactly
the `vTaskDelay` case) never was. The Dec 8 AGC binary masked the bug
with constant DSI/GDMA/UART register traffic. The S3 bus
(`irq_dirty |= self.periph.tick(...)`) and the C6 bus
(`irq_dirty |= Dispatch::tick(...)`) already propagated the flag; the
P4 was the odd one out. This affected every clocked P4 device, not
just the systimer — any timer/GDMA/DSI source asserting during sleep
was equally invisible until the next register write.

## Fix

Patch `0013-esp32p4-tick-irq-dirty.patch` (2 files, +30/−3):

- `esp32p4/src/periph.rs`: `Peripherals::tick` returns the
  source-changed flag.
- `esp32p4/src/bus.rs`: `devices` does
  `self.irq_dirty |= self.periph.tick(...)`, plus a regression test
  that programs the tick as IDF does (CONF `0xfd800002`, TARGET0_CONF
  `0xc0003e80`, COMP0_LOAD, INT_ENA) and asserts three consecutive
  periods each mark the lines dirty with no register writes in
  between, clearing INT_CLR as the tick ISR does.

## Live evidence

- **IDF `ethernet/basic`** (esp_eth + LAN87xx PHY driver, the Phase 1c
  stall case) through the bridge `--net user`: PHY reset completes,
  `Ethernet Started`, DHCP DISCOVER → OFFER → REQUEST → ACK,
  `Ethernet Link Up`, `eth ip: 10.0.2.15, mask: 255.255.255.0,
  gw: 10.0.2.2`, `Ethernet Got IP Address` at guest 1172 ms. This is
  the driver-level DHCP proof Phase 1c owed.
- **Fresh AGC build**: still stalls after the modbus UART init log,
  before Ethernet bring-up, guest time advancing with high insn
  counts (busy poll, not sleep). That is a different wait from the
  tick stall — `vTaskDelay` itself is proven fixed by
  `ethernet/basic` — and remains open; panel IP proof is gated on it.
- **Muse GUI identity**: muse-opt + dsi-touch, GUI-spawned bridge
  `--net user`, Xvfb + lavapipe: status bar recv 187, pres 186
  (one frame in flight; identity exact), bridge 0.924× at 20 s,
  1100 DSI frames. The known lavapipe `--secs`-expiry segfault ate
  the exit SUMMARY; identity is from the live status bar
  (x11grab), as in prior phases.

## Tests

- esp32p4 lib 57/57 (56 + the new regression test), clippy
  `-D warnings` clean for esp32p4 all targets.
- Patch verified applying to the pre-change tree byte-for-byte.
  Independent pristine `09d6678` + 0001–0013 re-verification was not
  run: a fresh clone needs Kiel's execution-risk approval, as with
  patch 0011's caveat.

## Remainder

- Fresh AGC busy-poll stall after modbus UART init: diagnosed and
  fixed in patch 0014 (UART2-4 were unmodelled;
  `docs/core-speed-agc-uart-stall-report.md`). Panel IP proof now
  gated on the firmware's placeholder RMII pins (schematic).
- Pristine-stack re-verification of 0013 on Kiel's clone approval.
