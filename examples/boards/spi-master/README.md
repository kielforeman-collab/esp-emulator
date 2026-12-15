# spi-master board

The `spi_master` part as host MCU of a chip running IDF's
`spi_slave` driver on SPI2: CS GPIO10, handshake GPIO14 (MOSI
GPIO11, SCLK GPIO12, MISO GPIO13 in the receiver firmware,
`test_apps/spi_slave_receiver`). Each handshake rise clocks one
32-byte transfer; the firmware prints what it received and what
it sent back.
