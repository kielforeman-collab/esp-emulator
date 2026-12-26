//! Part-links proof with the real parts: loads
//! examples/boards/part-links/board.json (knob -> ADS1115 on a
//! shared net, two buttons on one GPIO, two SHT31s behind a
//! TCA9548A switch, two HC595s in an SPI chain, a pads wire)
//! through the host and drives the upstream 1.6 semantics the
//! way the bridge does, asserting each part's answers.
//!
//! Build the parts first (each examples/parts/<p>):
//!   cargo build --release --target wasm32-unknown-unknown
//! usage: part_links_proof <examples-dir>

use esp_parts_host::proto::*;
use esp_parts_host::{board::load_board, Router};
use std::path::{Path, PathBuf};

fn idx(router: &Router, name: &str) -> usize {
    router
        .parts
        .iter()
        .position(|p| p.board_name == name)
        .unwrap_or_else(|| panic!("no part {name}"))
}

fn state(router: &mut Router, name: &str, key: &str) -> String {
    let i = idx(router, name);
    router.parts[i]
        .state()
        .and_then(|s| s.values.get(key).cloned())
        .unwrap_or_else(|| panic!("part {name} state has no {key}"))
}

/// One I2C transaction on the chip bus (SCL6/SDA5), routed
/// through the switch state; None = nobody answers (NACK).
fn i2c(router: &mut Router, addr: u32, write: &[u8], read_len: u32) -> Option<BusReply> {
    let part = router.i2c_route(addr, (6, 5))?;
    let req = BusRequest {
        correlation_id: 1,
        op: Some(bus_request::Op::I2c(I2cTransaction {
            bus: 0,
            addr,
            write: write.to_vec(),
            read_len,
            continues: false,
        })),
    };
    router.on_bus_routed(part, &req, true).unwrap()
}

fn main() {
    let examples = PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("usage: part_links_proof <examples-dir>"),
    );
    let board: &Path = &examples.join("boards/part-links/board.json");
    let mut router = load_board(board).unwrap_or_else(|e| panic!("load part-links: {e}"));
    assert_eq!(router.parts.len(), 9);
    assert_eq!(router.pad_wires, [(17, 16)], "UART loopback pads wire");

    // Knob -> ADS1115 on net 1: poll, forward, the ADC hears it.
    let knob = idx(&router, "knob");
    let mut forwarded = false;
    for (name, msg) in router.poll_all(0) {
        if name == "knob" {
            if let Some(emulator_message::Payload::AnalogDrive(a)) = &msg.payload {
                assert_eq!((a.pin, a.millivolts), (1, 1650), "knob halfway");
                forwarded = router.forward_net(knob, &msg);
            }
        }
    }
    assert!(forwarded, "knob drive carried on net 1");
    assert_eq!(
        state(&mut router, "adc", "a0"),
        "1650",
        "ADS1115 A0 hears the knob"
    );
    // ADS1115 conversion: config single-ended AIN0, +-2.048 V,
    // one-shot; then read the conversion register.
    let reply = i2c(&mut router, 0x48, &[0x01, 0xC5, 0x83], 0).expect("ads answers");
    assert!(reply.ack);
    let reply = i2c(&mut router, 0x48, &[0x00], 2).expect("ads answers");
    let code = i16::from_be_bytes([reply.data[0], reply.data[1]]);
    assert!(
        (code - 26400).abs() < 200,
        "1650 mV of 2048 mV full scale is ~26400, got {code}"
    );
    println!("net analog: knob 1650 mV -> ADS1115 a0=1650 conversion={code}");

    // Two buttons share GPIO4: claim accepted, levels AND.
    let (b1, b2) = (idx(&router, "b1"), idx(&router, "b2"));
    router.parts[b1].on_input("press");
    router.parts[b2].on_input("press");
    for (name, msg) in router.poll_all(1_000_000) {
        if let Some(emulator_message::Payload::GpioDrive(d)) = &msg.payload {
            if d.pin == 4 {
                let i = idx(&router, &name);
                router.note_gpio_drive(i, 4, d.level);
            }
        }
    }
    assert_eq!(
        router.gpio_and(4),
        Some(false),
        "either button holds GPIO4 low"
    );
    router.parts[b1].on_input("release");
    for (name, msg) in router.poll_all(2_000_000) {
        if let Some(emulator_message::Payload::GpioDrive(d)) = &msg.payload {
            if d.pin == 4 {
                let i = idx(&router, &name);
                router.note_gpio_drive(i, 4, d.level);
            }
        }
    }
    assert_eq!(router.gpio_and(4), Some(false), "b2 still holds it low");
    router.parts[b2].on_input("release");
    for (name, msg) in router.poll_all(3_000_000) {
        if let Some(emulator_message::Payload::GpioDrive(d)) = &msg.payload {
            if d.pin == 4 {
                let i = idx(&router, &name);
                router.note_gpio_drive(i, 4, d.level);
            }
        }
    }
    assert_eq!(router.gpio_and(4), Some(true), "both released");
    println!("shared GPIO4: AND of two buttons");

    // Switch: closed channels do not answer; open each in turn.
    assert!(
        i2c(&mut router, 0x44, &[0x2C, 0x06], 6).is_none(),
        "closed: NACK"
    );
    let t0 = idx(&router, "t0");
    router.parts[t0].on_input("set:temperature=18");
    let t1 = idx(&router, "t1");
    router.parts[t1].on_input("set:temperature=30");
    for (open, want) in [(0x01u8, "18"), (0x02, "30")] {
        let reply = i2c(&mut router, 0x70, &[open], 0).expect("mux answers");
        assert!(reply.ack);
        // The switch state was captured from the poll right
        // after on_bus, before the reply returned.
        let mux = idx(&router, "mux");
        assert_eq!(router.switch_open(mux), u32::from(open));
        let reply = i2c(&mut router, 0x44, &[0x2C, 0x06], 6).expect("sensor behind open channel");
        assert!(reply.ack, "open channel sensor acks");
        let raw = u16::from_be_bytes([reply.data[0], reply.data[1]]);
        let temp = -45.0 + 175.0 * f64::from(raw) / 65535.0;
        assert!(
            (temp - want.parse::<f64>().unwrap()).abs() < 0.1,
            "channel {open:#x}: {temp} C, want {want}"
        );
        println!("switch ch{}: SHT31 {temp:.1} C", open.trailing_zeros());
    }
    let reply = i2c(&mut router, 0x70, &[0x00], 0).expect("mux answers");
    assert!(reply.ack);
    assert!(
        i2c(&mut router, 0x44, &[0x2C, 0x06], 6).is_none(),
        "closed again: NACK"
    );

    // SPI chain: write A5 3C on CS10; sr1 keeps 3C, sr2 gets A5.
    let template = SpiTransfer {
        tx: vec![0xA5, 0x3C],
        rx_len: 0,
        ..Default::default()
    };
    let _reply = router.spi_transfer(10, template, 100).unwrap();
    assert_eq!(state(&mut router, "sr1", "outputs"), "0x3C");
    assert_eq!(state(&mut router, "sr2", "outputs"), "0xA5");
    // Full-duplex read clocks the chain: sr2's old byte comes
    // back to the chip while 11 22 go in (sr1=0x22, sr2=0x11).
    let template = SpiTransfer {
        tx: vec![0x11, 0x22],
        rx_len: 2,
        ..Default::default()
    };
    let reply = router
        .spi_transfer(10, template, 200)
        .unwrap()
        .expect("read answers");
    assert!(reply.ack);
    assert_eq!(
        reply.data,
        [0xA5, 0x3C],
        "sr2 shifts out its old register, then sr1s"
    );
    assert_eq!(state(&mut router, "sr1", "outputs"), "0x22");
    assert_eq!(state(&mut router, "sr2", "outputs"), "0x11");
    println!("SPI chain: sr1=0x22 sr2=0x11 after A5 3C then 11 22");

    println!("part-links proof: all checks passed");
}
