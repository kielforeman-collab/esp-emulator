# Draft issue 03 — NOT POSTED

**Proposed title:** Proposal: a defaulted BoardModel/SocBus hook surface for external boards (display, camera, TWAI, USB host, SPI slave, SDIO, I2S, analog)

---

## Use case

Following the direction in #166 and #325 — "a hook in esp32sim, with the
models in your own crate" — I run esp32sim as a library under my own
board host: the chip models live in esp32sim, the board devices (panel,
touch, sensors, modem-style parts) live outside it. `BoardModel` already
covers UART, GPIO edges/levels and I2C devices well. What it does not
cover is everything my boards attach beyond that: a DSI panel receiving
scanout, a camera sensor supplying frames, a CAN transceiver on TWAI, a
USB host enumerating the firmware's device, an SPI master clocking the
firmware's slave, an SDIO function the firmware hosts (and the reverse),
I2S audio in/out, analog inputs, EMAC frames. Today each of those needs
a new defaulted trait hook, and I have accumulated 17 of them in my fork.
That is exactly the kind of surface that should be agreed before code,
so this issue proposes the surface, not any one device.

## What exists, and where it stops

| Mechanism | What it gives | Why it does not cover this |
|---|---|---|
| `BoardModel` today | UART TX/RX by route/pin/baud, GPIO output/edges/input levels, I2C devices | No display scanout, camera frames, or any bus-master/slave counterpart for TWAI/USB/SPI/SDIO/I2S/analog |
| #393/#394 breadboard | Every pin's duty/direction/level for a host that draws its own circuit | Pin-level only; a DSI panel or CAN bus is not a pin |
| #325 socket transport (closed) | Board in another process over a socket | Transport for the existing trait; the trait still lacks the calls above |

## Proposed approach (implemented in my fork, happy to change it)

Defaulted methods on `BoardModel`/`SocBus` only — a board that overrides
nothing behaves exactly as today, instruction counts and console output
unchanged, idle cost zero (hooks are polled only where the chip model
already has work). Grouped by shape, not by my patch history:

- **Frame sinks/sources:** DSI scanout bands (changed rows, owned-buffer
  variant with buffer recycling), camera frame supply for CSI/DVP with
  format notification.
- **Bus counterparts:** TWAI frame TX/RX with ACK semantics; USB host
  async transfer queue (submit/cancel, per-endpoint FIFO, every transfer
  answered exactly once — Ok/Stall/Timeout/NoDevice/Overflow/Refused);
  SPI master clocking a firmware slave (result stamped at CS rise);
  SDIO function attach (CMD52/53 forwarded, DAT1 interrupt) and SDIO
  host counterpart; I2S TX capture / RX supply with format; analog
  input levels by pad; EMAC frames into the existing virtual network.
- **Pin routing:** claims resolve by pad (UART-by-pad, SPI-by-CS, I2C
  address+pads) so a board attaches to the pins firmware actually
  muxes, with conflicts refused by name at attach time.
- **Safety contract:** the `Bus` trait hands JIT backends raw
  fast-memory pointers (pre-existing; AArch64 relies on it identically).
  My fork documents the contract precisely — validity across bus
  switches, aliasing, version semantics, wrapper forward-or-refuse,
  entry/cache extents — with debug asserts, rather than redesigning the
  API unilaterally. SECURITY.md puts JIT guest-to-host escape in scope,
  so I expect scrutiny here and welcome a sounder-by-construction
  direction if maintainers prefer it (that is a bigger, breaking change;
  I priced it separately and did not do it).

Known wart, stated plainly: several hooks return tuples where named
structs would read better, and the owned-scanout buffer-recycling design
will draw discussion. Both are cheap to change now and expensive after
external boards depend on them — which is why this issue comes first.

## Evidence

- One external consumer (mine) drives all 17 hooks in production use:
  panel+touch firmware, camera firmware, CAN/OBD-II, USB CDC-ACM echo
  enumeration, SPI slave receiver, SDIO function/host, I2S echo, ADC
  oneshot — each with stock IDF drivers on the firmware side and the
  counterpart outside esp32sim.
- Defaulted-hook discipline checked: existing boards/goldens unchanged
  with no board attached; per-hook unit tests; queue bounds and
  guest-controlled allocation caps on every hook that accepts
  guest-sized data (the guest must not crash or OOM the emulator).
- Register/interrupt/clock facts in the chip-side halves cite IDF
  v5.5.5 headers; nothing claimed as silicon-verified that was derived.

## Proposed PR split

The hook surface itself as one API-design PR (hooks + contract docs, no
new chip models), then chip models one topic per PR on top (display/
camera per my companion proposal; EMAC, TWAI, USB, SPI slave, SDIO as
independents), opened one at a time as earlier ones are reviewed,
stacks registered where they depend.

## Questions for maintainers

1. Is a defaulted-hook surface the right shape at all, or should
   external boards get a narrower, versioned interface (e.g. one
   `attach` returning a channel set) before the hook count grows?
2. Tuple returns vs named structs: rename now, or accept tuples for
   density as elsewhere in the tree?
3. Bus raw-pointer contract: document-and-assert as proposed, or
   redesign to be sound by construction despite the API break?
4. Should any of these counterparts instead be in-tree board devices
   (like the existing GT911/LED models) rather than hooks?

— Kiel Foreman
