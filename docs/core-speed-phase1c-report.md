# Phase 1c report — ESP32-P4 EMAC + bridge networking

Date: 2026-12-14. Plan: `docs/core-speed-plan.md` Phase 1c, the gated
extra ("an EMAC model is a further 2–5 weeks (Phase 1c)"; muse
networking). Kiel directed it after PR #30 merged. Nothing upstream
(esp32sim or Espressif); D5 untouched.

## What landed

Patch `0012-esp32p4-emac.patch` (5 files, +588/−2) against pristine
esp32sim `09d6678` + 0001–0011, plus bridge wiring:

- **`esp32p4/src/emac.rs`** (new): the P4 Ethernet MAC at
  0x50098000 (DMA registers at +0x1000 via a `device_set!` alias),
  interrupt source 92 (`ETS_ETH_MAC_INTR_SOURCE`, IDF v5.5.5
  `soc/interrupts.h`). Register offsets/bits from IDF v5.5.5
  `register/hw_ver3/soc/emac_reg.h` and
  `register/hw_ver1/soc/emac_{mac,dma}_struct.h`; descriptor layout
  from `hal/include/hal/emac_hal.h`.
  - MAC configuration / frame filter / address registers as
    readback; receive filter passes broadcast, multicast per
    PAM/DBF, promiscuous/receive-all, and programmed address
    registers 0–7.
  - MDIO (GMII address/data, busy self-clears) to one stub PHY at
    address 1, LAN87xx-shaped because that is the chipset muse/AGC
    firmware selects (`RmiiEthChipset::LAN87XX`, PHY address
    auto-detect): ID1/ID2 0x0007/0xc0f1, BMSR link-up +
    autoneg-complete, ANLPAR 100FD-capable, PSCSR speed indication
    6 (100Base-TX full-duplex). Other MDIO addresses read 0xFFFF.
  - DMA: bus-mode (software reset self-clears), operation-mode
    (flush-TX-FIFO self-clears, start/stop raise RPS/TPS), status
    write-1-to-clear with NIS/AIS summaries composed from the
    interrupt-enable register, current-descriptor registers,
    missed-frame counter readback.
  - TX/RX descriptor rings pumped by the bus (`emac_pump`, beside
    the DW-GDMA pump): chained or ring mode, multi-descriptor
    frames both ways, Own-bit writeback, RDES0 first/last +
    frame length including the 4-byte FCS (the IDF driver
    subtracts it; the FCS bytes are not written), RI/TI/TU/RU,
    bounded walks (4096 descriptors, 16 KiB frames) so
    guest-programmed rings error-complete instead of panicking.
    A short RX ring leaves the frame queued whole and raises RU.
  - Frames go to esp32sim's existing virtual network
    (`esp_soc::net::VirtualNet`): DHCP/ARP/ICMP/DNS on
    10.0.2.0/24 (station 10.0.2.15, gateway 10.0.2.2), with
    user-mode NAT to the host network when attached. NAT inbound
    is polled at most every 1 ms of guest time. The network
    survives a guest reset (the cable stays plugged in).
  - No network attached: MDIO and registers still answer, TX
    frames are counted and dropped, nothing is received. One flag
    test per device tick when idle.
- **Bridge**: `--net user`/`nat` on ESP32-P4 now attaches the
  virtual network + NAT (`attach_emac_net`); `--net none` leaves
  the MAC unattached; unknown modes are logged, not silently
  accepted. The GUI already passes `--net user`, so muse/AGC get
  networking with no GUI change. S3 `--net` remains
  accepted-not-bridged (Wi-Fi path), logged as before.

## Stubbed, honestly

- **PHY/RMII**: no RMII signalling, no MDC clock, no
  autonegotiation timing, no cable/link-down. The stub always
  reports link up at 100 Mb/s full-duplex. PHY power-down is
  stored but does not drop the link.
- **PTP**: timestamp registers are readback only; no timestamp
  capture (TDES0 timestamp-status never sets), no PPS/target
  interrupts.
- Flow control / pause frames, VLAN tag insert/strip, checksum
  offload status bits, hash-table filtering, LPI/PMT wake: not
  modelled; frames pass unmodified.
- DMA channel 1/2 register blocks (+0x1100/+0x1200) are not
  mounted; the IDF driver uses channel 0.
- TX/RX pacing is per device tick (cadence cap while a network is
  attached), not wire-rate: a frame lands whole, no inter-frame
  gap or serialization delay.

## Live evidence

- **Direct-register proof firmware** (IDF v5.5.5, esp32p4, built
  for this phase; programs EMAC/MDIO/DMA directly, no esp_eth, no
  FreeRTOS-delay reliance) through the bridge with `--net user`:
  PHY auto-detect scan found addr 1 (ID1 0x0007, ID2 0xc0f1, BMSR
  0x782d link-up + autoneg-complete, PSCSR 0x1018 = 100 Mb/s
  full-duplex); PHY reset self-cleared; DHCP DISCOVER →
  OFFER yiaddr 10.0.2.15 (siaddr 10.0.2.2) → REQUEST → ACK
  10.0.2.15; ARP who-has 10.0.2.2 answered
  (02:53:49:4d:00:02); ICMP echo to the gateway answered
  (id 0x1234). DMA status ended 0x00370041 (TI|RI|NIS standing,
  both engines waiting). Log:
  `esp-live-runs/phase1c/emac-proof2.log` (local run dir).
- **IDF `ethernet/basic` example** (esp_eth + LAN87xx PHY driver):
  reaches MAC init, DMA software reset, MAC address programming
  and MDIO BMCR read/write (0x3100) at PHY addr 1, then stalls in
  the PHY-reset `vTaskDelay` poll: the FreeRTOS systimer tick
  fires once and does not re-arm in this firmware configuration
  (profile: 98.6% `esp_cpu_wait_for_intr`, 1× source-53 IRQ, no
  EMAC IRQ). This is a pre-existing emulator tick issue, not an
  EMAC failure — the Dec 8 AGC binary ticks normally in the same
  tree, and the stall reproduces with `--net none`. Driver-level
  DHCP proof is therefore still owed; it is gated on the tick
  issue, priced in the remainder.
- **muse/AGC panel firmware**: Dec 9 AGC bin runs (DSI streaming)
  but predates Ethernet bring-up. A fresh AGC build (Dec 14)
  stalls before Ethernet bring-up, identically with `--net none`
  and with zero MDIO accesses — same pre-existing tick/fresh-build
  issue, unrelated to EMAC. The Dec 8 muse-opt bin under the GUI
  logs `network: bring-up failed (ESP_ERR_INVALID_ARG)` and
  continues without Ethernet (firmware-side config; RMII pins/PHY
  are unverified placeholders in that build).
- **GUI identity exact**: muse-opt + dsi-touch board, bridge
  spawned by the GUI with `--net user` (EMAC virtual network
  attached), Xvfb + lavapipe: status bar recv 113, pres 113,
  coal 0 (113+0=113), input ack 78 err 0, core ~29%. The known
  lavapipe `--secs`-expiry segfault ate the exit SUMMARY, as in
  prior phases; identity is from the live status bar.

## Tests

- esp32p4 lib 56/56 (6 new: MDIO PHY answers/floats, PHY reset,
  status W1C + summaries, sw-reset/flush self-clear, RX filter,
  bus-level DHCP DISCOVER→OFFER through the rings with RI|NIS on
  source 92). Same 56/56 in a fresh pristine clone with
  0001–0012 applied (patches 0001–0011 fetched from main — the
  local 0007 copy was stale); the five touched files byte-identical
  to the build tree.
- clippy `-D warnings` clean for esp32p4 (all targets).
- Bridge 36/36 (3 ignored), one pre-existing shim clippy warning
  untouched. Bridge built against the local esp32sim tree with
  0012 applied (path deps swapped to the neon tree for the build,
  as in 1b slice 3; the PR keeps the standard `../../../esp32sim`
  path).

## Remainder, priced (AI hours)

- Link-down / autonegotiation timing / PHY power-down semantics:
  ~1–2 h, only if firmware link-state handling needs testing.
- PTP timestamp capture + target interrupt: ~2–4 h.
- Flow control, VLAN, checksum-offload status, hash filter:
  ~2–4 h together, gated on a firmware need.
- Wire-rate pacing: ~1 h, cosmetic.
- S3 Wi-Fi networking through the bridge (esp32sim NAT exists
  behind its AP model): ~2–4 h, separate from EMAC.
- muse/AGC firmware IP proof on the panel: gated on the fresh
  AGC build reaching Ethernet bring-up (see live evidence).
- ~~FreeRTOS systimer tick one-shot stall in fresh IDF v5.5.5
  builds~~: fixed by patch 0013
  (`docs/core-speed-systimer-tick-report.md`) — the P4 bus dropped
  the device-tick source-changed flag, so ticks elapsing during
  `wait_for_intr` were never presented. Driver-level esp_eth DHCP
  proof done (lease 10.0.2.15); panel IP proof still gated on a
  separate fresh-AGC busy-poll stall after modbus UART init.
