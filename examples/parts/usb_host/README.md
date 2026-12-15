# USB host: an example host part

The computer at the other end of the chip's USB-OTG cable, written in
Rust. The firmware is the device (TinyUSB CDC, HID, MSC, ...); this
part is what it is plugged into. To start a part of your own, copy the
simpler [push button](../pushbutton/README.md) and follow its "Make
your own part" steps; this one shows what a USB host part adds: a
host claim (`usb_host`), `ON_MESSAGE`, `on_usb_link`,
`on_usb_result` and `usb_transfer`.

## What it models

When the firmware turns its pull-up on, the emulator resets the bus
and tells the part the device is there and at what speed. The part
then enumerates it the way a host stack does:

1. `GET_DESCRIPTOR` device, `SET_ADDRESS` 1;
2. `GET_DESCRIPTOR` configuration (head, then whole);
3. `SET_CONFIGURATION`;
4. a bulk OUT (`ping from the usb_host part`) on the first bulk OUT
   endpoint and a bulk IN read on the first bulk IN endpoint — a
   CDC-ACM echo firmware answers with the same bytes.

Its state shows the stage, speed, VID:PID, configuration, endpoints
(`address/type:max-packet`), bytes sent and what came back.
`part host input ping` runs the bulk exchange again.

Transfers cross, not packets: control, bulk and interrupt endpoints,
one per endpoint at a time, different endpoints side by side, each
answered exactly once (`Ok`, `Stall`, `Timeout`, `NoDevice`,
`Overflow`, `Refused`). Isochronous endpoints are served like bulk,
with none of their timing. Suspend, resume and remote wake-up are
not modelled.

## What it does not model

- Class drivers: it finds bulk endpoints and pings them, whatever
  the class. A HID or MSC device enumerates and then (usually) has
  no bulk pair to ping, or stalls the ping.
- String descriptors, alternate settings, hubs.
- The P4 full-speed controller (port 1): only port 0 is modelled
  (ESP32-S3 full-speed, ESP32-P4 high-speed).

## Build and test

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
cargo test
```

The module is `target/wasm32-unknown-unknown/release/usb_host.wasm`.
A board file puts it on the chip's USB port:

```json
{ "parts": { "host": { "module": "usb_host.wasm" } } }
```
