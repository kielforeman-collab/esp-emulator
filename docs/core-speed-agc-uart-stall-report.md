# Fresh AGC busy-poll stall — UART2 was not modelled

Date: 2026-12-14. Follow-up to the systimer tick fix
(`docs/core-speed-systimer-tick-report.md`), whose remainder priced
this at 2–4 AI-hours. Kiel directed it after PR #32 merged.
Nothing upstream (esp32sim or Espressif); D5 untouched.

## Symptom

The fresh Dec 14 AGC build (IDF v5.5.5, ELF SHA `f05bca782…`)
stalled after the Modbus UART init log, before Ethernet bring-up:
guest time advancing, billions of instructions, one
`uart: queue free spaces: 10` line. Busy poll, not sleep — a
different wait from the systimer tick stall.

## Root cause (exact)

Profile of the stalled guest (esp32sim CLI `--profile`, full app
ELF for symbols): core0 47.8% in three PCs —
`uart_hal_init+0x2a..+0x30` (0x400b6e5e/62/64), the loop

```
lw   a4, 152(a5)     ; base + 0x98
andi a4, a4, 1
bnez a4, loop
```

`uart_hal_init` sets REG_UPDATE (UART_REG_UPDATE_REG, offset 0x98,
bit 0) and spins until hardware clears it. Core1 was parked in
`esp_cpu_wait_for_intr` (49.5%), as expected.

The P4 model mounted only UART0 (0x500CA000) and UART1
(0x500CB000). AGC's second Modbus channel is UART2 at 0x500CC000
(IDF v5.5.5 `reg_base.h`: DR_REG_UART0..4_BASE, 0x1000 apart from
0x500CA000), which fell through to generic register RAM — the
REG_UPDATE bit was stored and never self-cleared, so the driver
spun forever. UART1 init had already succeeded (the one queue
line); the hang was UART2's `Rs485Channel::new`, before
`EthNetwork::bring_up`.

## Fix

Patch `0014-esp32p4-uart2-4.patch` (2 files, +26/−7):

- `esp32p4/src/periph.rs`: `uart: [Uart; 2]` → `[Uart; 5]`;
  UART2/3/4 mounted at 0x500CC000/0x500CD000/0x500CE000 with
  interrupt sources 33/34/35 (IDF v5.5.5 `interrupts.h`
  ETS_UART2/3/4_INTR_SOURCE, sequential after UART0=31/UART1=32);
  source names added. Same shared C6-layout model as UART0/1, so
  REG_UPDATE at 0x98 reads back cleared.
- `esp32p4/src/bus.rs`: `UART_FIFOS` covers all five ports (FIFO
  sub-word-store guard, INT_ENA latency, board TX routing), and
  board UART RX routes are computed for ports 0–4.
- Regression test `uart2_to_4_reg_update_self_clears`: writes
  REG_UPDATE on UART2/3/4 and asserts it reads back 0.

Patch verified applying to the pre-change tree byte-for-byte.
Independent pristine `09d6678` + 0001–0014 re-verification was not
run: a fresh clone needs Kiel's execution-risk approval, as with
patches 0011/0013.

## Live evidence

- **Fresh AGC, bridge `--net user` + dsi-touch board, unpaced**:
  both Modbus UART inits complete (two `queue free spaces: 10`
  lines), Ethernet bring-up is reached, modbus scan completes at
  guest 1920 ms (`ScanReport { inverter: [], packs: [], … }` — no
  devices on the buses, as expected), main loop runs: guest
  240.3 s / wall 50.0 s = 4.81×, 14,402 DSI frames. Before the fix
  the same run sat at guest 6.9 s / wall 40.1 s = 0.173× with one
  DSI frame.
- **Ethernet bring-up still fails, firmware-side**: `invalid
  TX_EN GPIO number` → `network: ethernet bring-up failed
  (ESP_ERR_INVALID_ARG) - continuing offline`. The RMII pins in
  opensolarpi `common/src/eth.rs` (GPIO 36–44) are documented
  UNVERIFIED placeholders (PLAN.md Q1) and are not valid P4 RMII
  IOMUX pads, so IDF rejects them before any EMAC register access.
  That is a firmware config item needing the board schematic, not
  an emulator gap; panel IP proof stays gated on it. The EMAC
  model itself is proven by Phase 1c + IDF `ethernet/basic` DHCP
  (PR #31/#32).
- **Muse GUI identity**: muse-opt + dsi-touch, GUI-spawned bridge
  `--net user`, Xvfb + lavapipe: status bar recv 101, pres 101,
  coal 0 (101+0=101 exact), input ack 58 err 0, core ~44% at
  30 s. Identity from the live status bar (x11grab), as in prior
  phases.

## Tests

esp32p4 lib 58/58 (57 + the new regression test), clippy
`-D warnings` clean for esp32p4 all targets.

## Remainder

- Panel IP proof: gated on real RMII pins/PHY from the AGC board
  schematic (opensolarpi `common/src/eth.rs`, PLAN.md Q1), then a
  firmware rebuild — no emulator work known to be needed.
- Pristine-stack re-verification of 0014 on Kiel's clone approval.
