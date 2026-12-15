# SPI master: an example host part

The host MCU at the other end of an SPI link where the chip is the
slave, as on a board where an ESP32 is the Wi-Fi co-processor. The
firmware runs IDF's stock `spi_slave` driver; this part claims the
chip select that driver listens on (`spi_master`), watches the
handshake pad, and clocks one 32-byte transfer
(`Hello from the spi_master part!!`) at 1 MHz each time the
firmware raises it — what IDF's `examples/peripherals/spi_slave/sender`
does on a second board. `part master input transfer` clocks one
without waiting for the handshake.

Its state shows the transfer count, how many selected a slave, and
what the slave sent back.

Full duplex, whole bytes: what `spi_slave` serves. The half-duplex
slave (`spi_slave_hd`) selects nothing. SPI mode and bit order are
not checked; bytes are bytes.

## Build and test

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
cargo test
```

The module is `target/wasm32-unknown-unknown/release/spi_master.wasm`.
A board file wires it to the slave's pads:

```json
{ "parts": { "master": { "module": "spi_master.wasm",
                         "pins": { "CS": 10, "HANDSHAKE": 14 } } } }
```
