# SDIO function: an example device part

An SDIO card function on the chip's SD/MMC host, as a Wi-Fi
co-processor presents. The firmware runs IDF's stock sdmmc IO
driver; identification (CMD5/CMD3/CMD7) and function 0
(CCCR/FBR/CIS) are answered by the bridge's card shell, and
CMD52/CMD53 to function 1 arrive at this part (`sdio` claim).

Function 1 register map:

| Address | Meaning |
|---|---|
| `0x00` | ID, reads `S` |
| `0x01` | version, reads 1 |
| `0x02` | interrupt pending (1 while DAT1 is asserted) |
| `0x03` | write 1 to raise the interrupt, 0 to clear it |
| `0x100..0x2ff` | 512-byte scratch window, CMD53 echo |

`part function input interrupt` raises DAT1 without a register
write. Its state shows CMD52/CMD53 counts and bytes moved.

One function only, no high-speed mode; the host shell offers
1-bit and 4-bit bus widths through the CCCR.

## Build and test

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
cargo test
```

The module is `target/wasm32-unknown-unknown/release/sdio_function.wasm`.
A board file wires it up (no pins: the SDIO pads are the host's):

```json
{ "parts": { "function": { "module": "sdio_function.wasm" } } }
```
