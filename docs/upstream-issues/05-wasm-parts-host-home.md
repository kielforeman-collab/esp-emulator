# Draft issue 05 (OPTIONAL / LATER) — NOT POSTED

**Proposed title:** Discussion: does a sandboxed WebAssembly parts host belong in esp32sim?

---

## Why this is a discussion, not a proposal

Everything else I have to offer upstream is chip models, JIT backends or
hooks. This one is a new subsystem with no obvious upstream home today,
so I am asking whether it belongs here at all before proposing a shape.
It lives in my fork and works there; "keep it in your fork" is a
perfectly good answer.

## Use case

Board devices — touch controllers, sensors, panels, modems, cameras —
are the long tail of emulation. In-tree models cover the common ones,
but every project has parts nobody else needs. My fork loads board
devices as WebAssembly modules ("parts") behind a small stable ABI:
a part declares claims (I2C address+pads, GPIO drive mask, SPI CS pad,
DSI virtual channel, TWAI, USB host, SDIO, I2S, analog, UART, camera…)
and the host routes chip-side events to it and part messages back.
33 example parts run unchanged today; every claim kind routes on at
least one chip. A part is data, not a fork: boards can be shared as
JSON + `.wasm` without recompiling the emulator.

## Design points that might matter upstream

- **Sandbox:** zero host functions, no WASI. A part can only answer
  through the ABI buffer protocol. Fuel-bounded execution per entry
  point (a looping part is failed by name in bounded time, not a hung
  emulator), aggregate memory/table/instance caps, bounded queues on
  every part-fed channel, board files confined to plain relative paths
  (no traversal, no cwd module search).
- **Claims are exclusive and checked at load:** conflicts refused by
  name; a claim the chip cannot route is gated at board load with the
  reason logged — nothing silently dropped, nothing faked.
- **Relation to existing direction:** #166/#325 put models in your own
  crate/process behind `BoardModel`; #393/#394 let a host draw its own
  circuit at pin level. A parts host is the in-process, sandboxed,
  shareable-artifact version of the same idea. It composes with the
  hook surface in my companion proposal rather than replacing it.
- **Known limit:** a full-change 1280×800 panel part costs ~20 ms/frame
  in the interpreter-based wasm runtime (~50 fps, misses 60); dirty-row
  delivery brings typical frames to 1–6 ms, and native scanout stays
  the panel fast path regardless. A JIT wasm runtime would close the
  gap at the cost of a large dependency, which I assume is a non-starter
  here — another reason this may belong outside.

## Questions for maintainers

1. Is there any appetite for a parts/board-artifact system in esp32sim,
   or is the intended answer permanently "models in your own crate"
   (#166/#325)?
2. If there is: in-tree crate, separate repo under the same org, or
   documented ABI only with the host left external?
3. Dependency policy: my host uses wasmi. Is any wasm runtime acceptable
   in-tree, or does that alone settle question 1?

— Kiel Foreman
