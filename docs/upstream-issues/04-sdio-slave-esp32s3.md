# Draft issue 04 — NOT POSTED

**Proposed title:** Proposal: SDIO slave controller on ESP32-S3 (derived model, not silicon-verified)

---

## Use case

Firmware that presents an SDIO function to an external host — ESP-Hosted
style co-processor setups being the obvious case — cannot run on the S3
model today: there is no SDIO slave (HINF/SLCHOST/SLC) model mounted, so
a host has nothing to enumerate. I have a working model in my fork.
Because of the caveat below, I want agreement on whether it belongs
upstream at all before splitting PRs.

## The caveat, up front

**This model is derived, not verified.** The S3 carries the SDIO slave
hardware (IDF v5.5.5: `SOC_SDIO_SLAVE_SUPPORTED` for esp32/c5/c6/c61 —
note the ESP32-P4 has no SDIO slave at all, host only, and my fork
gates it there rather than inventing hardware). There is no stock IDF
SDIO-slave driver for the S3 to test against, and I have no S3 silicon
setup for this. The model is the existing C6 SDIO slave model moved to
shared `esp-periph` and mounted on S3 (SLC interrupt source 11, IDF
v5.5.5), with identification (CMD5/CMD3/CMD7), CMD52 R5 responses,
CMD53 chunked FIFO/DMA in both directions, and DAT1 interrupt. It
carries no "verified on silicon" notes from the C6, per CONTRIBUTING.
Expect pushback; that is the point of opening the issue first.

## What exists, and where it stops

- C6 SDIO slave model exists in-tree; S3 mounts nothing.
- The reverse direction (firmware as SDIO host, external function) is a
  separate, smaller piece in my fork (card shell: CMD5/3/7, CCCR/FBR/
  CIS, CMD52/53 forwarding, DAT1 polling) proven against stock `sdmmc`
  IO firmware on P4. That half is driver-verified and could land
  independently; it is not what this issue is asking about, but the two
  share vocabulary and I would rather not land one in a shape that
  blocks the other.

## Evidence

- Bus-level test with both ends in-process: CCCR IOE/IOR/IEN, CMD53
  packet descriptor round-trip, DAT1 raised and released on INT_CLR,
  echo byte-identical.
- External-host harness: 13 commands enumerated and answered, DAT1 echo
  and 32 B echo verified.
- **Not** done: S3 firmware live run (no Xtensa toolchain in the
  environment where this was built; the test app is written and
  labelled unbuilt), silicon comparison, ESP-Hosted end-to-end.
- Suites with the stack: esp-periph 173/173, esp32s3 174/174,
  esp32c6 68/68 (the move does not regress the C6).

## Proposed PR split

1. Pure move: C6 SDIO slave model → shared `esp-periph`, no behaviour
   change, C6 tests unchanged.
2. S3 mount + identification/CMD52/CMD53/DAT1, derived-not-verified
   stated in the PR body and code comments.
3. (Separate) SDIO function attach for firmware-as-host.

## Questions for maintainers

1. Is a derived-not-verified S3 SDIO slave welcome, welcome behind a
   flag/board opt-in, or not welcome until someone verifies against
   silicon or a real host?
2. If welcome: is the pure-move-then-mount split the right shape?
3. Any existing work on ESP-Hosted/co-processor support this should
   build on instead? I searched issues for "SDIO slave" and found none.

— Kiel Foreman
