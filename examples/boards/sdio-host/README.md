# sdio-host board

The `sdio_host` part as the SDIO host of the chip's SDIO slave
controller. Routes on the ESP32-S3 (HINF 0x6000B000, SLCHOST
0x60015000, SLC 0x60018000; esp32sim patch 0022); gated on the
ESP32-P4, which has no SDIO slave. Pair with
`test_apps/sdio_slave`.
