# SDIO host: an example device part

The host processor on an SDIO link where the chip is the slave
function, as an ESP-Hosted host presents. The firmware drives
the chip's SDIO slave controller (HINF/SLCHOST/SLC on the
ESP32-S3, esp32sim patch 0022); identification (CMD5/CMD3/CMD7)
is the emulator's, and this part runs CMD52/CMD53 from its
`sdio_host` claim.

On load it identifies the card (CCCR read, IOE1, IOR1 retry
until the firmware sets IOREADY1, IENM+IEN1), writes and reads
back the SLCHOST CONF_W0 scratch byte, sends one 32-byte packet
into the function 1 FIFO (CMD53 at `0x1f800 - len`), waits for
DAT1, reads INT_RAW..PKT_LEN and the echo packet, and clears
the interrupt through INT_CLR. `part host input start` runs the
sequence again. Its state shows the stage, CCCR/IOR/scratch
bytes, DAT1, INT_RAW, packet length, and whether the echo
matched.

Gated on the ESP32-P4, which has no SDIO slave controller
(SDMMC host only); the claim routes on the ESP32-S3. IDF's
`sdio_slave` driver does not support the S3, so the paired
firmware (`test_apps/sdio_slave`) programs the registers
directly.

## Build and test

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
cargo test
```

The module is `target/wasm32-unknown-unknown/release/sdio_host.wasm`.
A board file wires it up (no pins: the slave pads are fixed):

```json
{ "parts": { "host": { "module": "sdio_host.wasm" } } }
```
