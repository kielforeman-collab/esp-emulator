# Analog board (ESP32-P4): a potentiometer on ADC1 channel 4

The P4 wiring of the [analog board](../analog/README.md): the potentiometer's
wiper on GPIO 20, which is ADC1 channel 4 on the ESP32-P4 and the pad
[`test_apps/adc_oneshot`](../../../test_apps/adc_oneshot) reads there at
12 dB through the stock `adc_oneshot` driver and the chip's curve-fitting
calibration. The knob starts half way, 1650 mV; `part knob input more` on
the control channel turns it to 60 %, 1980 mV. See the analog board's
README for the commands and how to build the pieces; build the firmware
with `idf.py set-target esp32p4`.
