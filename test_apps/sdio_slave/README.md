# sdio_slave test app (ESP32-S3, direct-register)

The firmware end of the `sdio-host` board: it programs the
chip's SDIO slave controller (HINF 0x6000B000, SLCHOST
0x60015000, SLC 0x60018000) directly, loads one receive
descriptor, and echoes every packet the `sdio_host` part sends
back through the send link with a to-host interrupt (DAT1).

Direct-register because IDF's `sdio_slave` driver does not
support the ESP32-S3 (`SOC_SDIO_SLAVE_SUPPORTED` is set only
for esp32/esp32c5/esp32c6/esp32c61 in IDF v5.5.5, and there is
no `hal/esp32s3/sdio_slave_ll.h`); the register sequence is the
one IDF's `sdio_slave_hal` runs on the supported chips. The
ESP32-P4 has no SDIO slave controller at all.

**Not built on the development VM**: it has no Xtensa toolchain
(RISC-V IDF only), so this app is syntax-checked only; the
register-level proof is the esp32s3 bus test
`the_sdio_slave_answers_an_external_host` in esp32sim patch
0022, which runs this same sequence against the model. Build
with a stock IDF v5.5.5 S3 toolchain:

```sh
idf.py set-target esp32s3 build
```
