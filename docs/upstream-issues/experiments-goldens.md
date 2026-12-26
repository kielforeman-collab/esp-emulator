# Experiments / goldens still owed before posting (2026-12-25)

Per upstream CONTRIBUTING protocol. None of this blocks the fork;
all of it blocks claiming upstream-ready numbers.

## Per PR

- **0013 / 0014:** nothing — bugfixes with regression tests; state
  goldens unchanged (verify: run golden suite on pristine+bundle,
  confirm zero regenerations).
- **RV32 JIT (0005):** median `user` time, alternating builds, on
  c3/c6/p4-hello; `experiments.md` entry citing EX269/EX270; goldens
  unchanged statement verified; encoder rework onto `jit_x64.rs`
  re-run differential (16k programs) after rework.
- **Xtensa delta (0008/0009/0011):** same-workload A/B vs merged #502
  base (hello/MicroPython/Wi-Fi shapes #502 used), median user time;
  encoder fixture check against clang for new encodings (match #502's
  244-insn fixture standard); goldens bit-identical statement;
  macOS x86-64 W^X runtime check (unverified); AArch64 compile check.
- **DSI/CSI/DVP (0001/0002/0004/0016/0019):** experiments entry for
  scanout path; frame-count/golden evidence from panel firmware;
  stub list in PR body (D-PHY/ULPS/ECC-CRC/ISP).
- **Hooks (0010/0023/0024):** no perf claim; API examples compile
  against a board in-tree (breadboard) as evidence.
- **EMAC/TWAI/USB/SPI (0012/0015/0017/0020):** wire-time/queue
  behaviour tests already in patches; state NAT/golden impact.
- **ADC/I2S/tick (0018/0003):** tick-deferral ratio re-measured on
  new base (old 1.58× was pre-rebase); ADC calibration evidence.
- **SDIO (0021/0022):** S3 firmware live proof still owed (no Xtensa
  toolchain in VM) — state derived-not-verified until then.

## Global

- CI matrix: Linux x86-64 (have), macOS x86-64 + AArch64 (owed,
  upstream CI will cover once PRs open — say so, don't claim).
- Release-mode test run (debug only so far on rebased stack).
- Live firmware/GUI run on rebased base (in progress Dec 25).
- Dell ratio measurements for S3 JIT delta (still unmeasured).
