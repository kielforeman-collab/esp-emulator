/*
 * SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
 *
 * SPDX-License-Identifier: Apache-2.0
 */

//! The host MCU at the other end of an SPI link where the chip is
//! the slave (a Wi-Fi co-processor board): it watches the slave's
//! handshake line and clocks one 32-byte transfer each time the
//! firmware raises it, as IDF's `spi_slave/sender` example does on
//! a second board. README.md says what it models.

use esp_part::prelude::*;

/// The chip select and handshake pads, as the board wires them.
const CS: &str = "CS";
const HANDSHAKE: &str = "HANDSHAKE";

/// What the master clocks in: 32 bytes, the receiver example's
/// transaction length.
const TX: &[u8] = b"Hello from the spi_master part!!";

struct SpiMaster {
    cs: Option<u32>,
    handshake: Option<u32>,
    handshake_high: bool,
    queued: bool,
    next_id: u64,
    transfers: u32,
    selected: u32,
    received: Vec<u8>,
}

impl Default for SpiMaster {
    fn default() -> Self {
        SpiMaster {
            cs: None,
            handshake: None,
            handshake_high: false,
            queued: false,
            next_id: 1,
            transfers: 0,
            selected: 0,
            received: Vec::new(),
        }
    }
}

impl Device for SpiMaster {
    const NAME: &'static str = "spi_master";
    const ON_MESSAGE: bool = true;

    fn configure(&mut self, config: &PartConfig) {
        self.cs = config.pins.get(CS).copied();
        self.handshake = config.pins.get(HANDSHAKE).copied();
    }

    fn claims(&self) -> Vec<Claim> {
        let mut claims = vec![spi_master(self.cs)];
        if let Some(pin) = self.handshake {
            claims.push(watches(1u64 << pin));
        }
        claims
    }

    fn on_pins(&mut self, levels: u64, _now_ns: u64) {
        if let Some(pin) = self.handshake {
            let high = levels >> pin & 1 == 1;
            if high && !self.handshake_high {
                self.queued = true;
            }
            self.handshake_high = high;
        }
    }

    fn poll(&mut self, now_ns: u64) -> Option<EmulatorMessage> {
        if !self.queued {
            return None;
        }
        self.queued = false;
        let id = self.next_id;
        self.next_id += 1;
        Some(spi_master_transfer(
            SpiMasterTransfer { id, tx: TX.to_vec(), sck_hz: 1_000_000, hold_cs: false },
            now_ns,
        ))
    }

    fn on_spi_result(&mut self, result: &SpiMasterResult, _at_ns: u64) {
        self.transfers += 1;
        if result.selected {
            self.selected += 1;
            self.received = result.rx.clone();
        }
    }

    fn on_input(&mut self, name: &str) {
        if name == "transfer" {
            self.queued = true;
        }
    }

    fn state(&self) -> Option<State> {
        Some(
            State::new()
                .set("transfers", self.transfers)
                .set("selected", self.selected)
                .set("received", String::from_utf8_lossy(&self.received).into_owned()),
        )
    }
}

esp_part::export_part!(SpiMaster, buffer = 512);

#[cfg(test)]
mod tests {
    use super::*;

    fn master() -> SpiMaster {
        let mut m = SpiMaster::default();
        let pins = [(CS.to_string(), 10), (HANDSHAKE.to_string(), 14)].into();
        m.configure(&PartConfig { pins, ..Default::default() });
        m
    }

    #[test]
    fn it_claims_the_chip_select_and_watches_handshake() {
        let claims = master().claims();
        assert_eq!(claims.len(), 2);
        match &claims[0].what {
            Some(claim::What::SpiMaster(c)) => assert_eq!(c.cs_pin, Some(10)),
            other => panic!("not a SPI-master claim: {other:?}"),
        }
    }

    #[test]
    fn handshake_rise_clocks_one_transfer() {
        let mut m = master();
        assert!(m.poll(0).is_none());
        m.on_pins(1 << 14, 0);
        match m.poll(5).unwrap().payload {
            Some(esp_part::Payload::SpiMasterTransfer(t)) => {
                assert_eq!(t.tx, TX);
                assert_eq!(t.sck_hz, 1_000_000);
            }
            other => panic!("not a transfer: {other:?}"),
        }
        assert!(m.poll(6).is_none(), "one transfer per rise");
        m.on_spi_result(
            &SpiMasterResult { id: 1, selected: true, rx: b"slave reply".to_vec() },
            100,
        );
        assert_eq!(m.transfers, 1);
        assert_eq!(m.received, b"slave reply");
    }
}
