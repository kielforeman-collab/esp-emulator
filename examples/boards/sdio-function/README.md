# sdio-function board

The `sdio_function` part as the SDIO function on the chip's
SD/MMC host. On the ESP32-P4 it sits at the ESP-Hosted slot-1
pins (CLK 18, CMD 19, D0-D3 14-17); on the ESP32-S3 it answers
on the slot whose clock the firmware routes to a pad. Pair with
`test_apps/sdio_function`.
