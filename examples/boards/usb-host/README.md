# usb-host board

The [usb_host part](../../parts/usb_host/README.md) as the computer
at the other end of the chip's USB-OTG cable (port 0). Run USB
device firmware (for example ESP-IDF's `tusb_serial_device`) with
this board and the part enumerates it and exchanges bulk data:

```sh
esp-emu-bridge --chip esp32p4 --firmware <image> \
    --cosim-board examples/boards/usb-host/board.json ...
```

`part host state` over control-tcp shows the enumeration stage,
VID:PID, endpoints and what came back; `part host input ping`
repeats the bulk exchange.
