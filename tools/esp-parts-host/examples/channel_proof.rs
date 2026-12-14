//! Phase 1b slice 2 channel proof with the real parts:
//! loads each example board's wasm through the host and drives
//! UART / SPI / analog / EN / panel claims the way the bridge
//! does, asserting the part's answers. Firmware-level proof
//! needs an S3 toolchain this VM lacks (no Xtensa GCC; IDF
//! here is RISC-V only), so this is the real-part evidence
//! beside the bridge unit tests and the live GUI runs.
//!
//! usage: channel_proof <examples-dir>   (boards + parts under it)

use esp_parts_host::proto::*;
use esp_parts_host::{board::load_board, PanelFeed, Router};
use std::path::{Path, PathBuf};

fn load(examples: &Path, board: &str) -> Router {
    load_board(&examples.join("boards").join(board).join("board.json"))
        .unwrap_or_else(|e| panic!("load board {board}: {e}"))
}

fn poll_payloads(router: &mut Router, now_ns: u64) -> Vec<(String, emulator_message::Payload)> {
    router
        .poll_all(now_ns)
        .into_iter()
        .filter_map(|(name, msg)| msg.payload.map(|p| (name, p)))
        .collect()
}

fn main() {
    let examples = PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("usage: channel_proof <examples-dir>"),
    );

    // UART: MH-Z19B on co2 board (part TX=GPIO5, RX=GPIO4, so
    // the claim from the chip's end is tx=4, rx=5).
    let mut router = load(&examples, "co2");
    assert_eq!(router.uart_part(4), Some(0));
    assert_eq!(router.uart_claim(0), Some((4, 5)));
    let read_cmd = [0xFF, 0x01, 0x86, 0, 0, 0, 0, 0, 0x79];
    for (round, want_ppm) in [(0u64, [0x01, 0x90]), (1, [0x04, 0xB0])] {
        if round == 1 {
            router.parts[0].on_input("set:co2=1200");
        }
        router.parts[0].on_message(&EmulatorMessage {
            sim_time_ns: round * 1_000_000_000,
            payload: Some(emulator_message::Payload::UartTx(UartTx {
                port: 1,
                data: read_cmd.to_vec(),
            })),
        });
        let answers: Vec<Vec<u8>> = poll_payloads(&mut router, round * 1_000_000_000)
            .into_iter()
            .filter_map(|(_, p)| match p {
                emulator_message::Payload::UartRx(rx) => Some(rx.data),
                _ => None,
            })
            .collect();
        assert_eq!(answers.len(), 1, "one UartRx answer");
        assert_eq!(&answers[0][..4], &[0xFF, 0x86, want_ppm[0], want_ppm[1]]);
        println!(
            "UART mhz19b round {round}: UartTx read -> UartRx {:02x?} ({} ppm)",
            answers[0],
            u16::from_be_bytes(want_ppm)
        );
    }

    // SPI: TMP123 on thermometer board (CS=GPIO7).
    let mut router = load(&examples, "thermometer");
    assert_eq!(router.spi_part(7), Some(0));
    for (round, want) in [(0u64, [0x0C, 0x80]), (1, [0x0D, 0x00])] {
        if round == 1 {
            router.parts[0].on_input("warmer");
        }
        let reply = router.parts[0]
            .on_bus(&BusRequest {
                correlation_id: round + 1,
                op: Some(bus_request::Op::Spi(SpiTransfer {
                    bus: 2,
                    tx: vec![0, 0],
                    rx_len: 2,
                    ..Default::default()
                })),
            })
            .expect("spi reply");
        assert!(reply.ack);
        assert_eq!(reply.data, want, "TMP123 word round {round}");
        println!("SPI tmp123 round {round}: rx {:02x?}", reply.data);
    }
    // Write-only transfer: no answer needed, not a failure.
    let none = router.parts[0]
        .on_bus_expect(
            &BusRequest {
                correlation_id: 99,
                op: Some(bus_request::Op::Spi(SpiTransfer {
                    bus: 2,
                    tx: vec![0xAA],
                    rx_len: 0,
                    ..Default::default()
                })),
            },
            false,
        )
        .expect("write-only spi");
    assert!(none.is_none());
    println!("SPI tmp123 write-only: no reply, part alive");

    // Analog: potentiometer wiper on GPIO3.
    let mut router = load(&examples, "analog");
    assert!(router.analog_claimed(0, 3));
    for (round, want_mv) in [(0u64, 1650u32), (1, 1980)] {
        if round == 1 {
            router.parts[0].on_input("more");
        }
        let drives: Vec<(u32, u32)> = poll_payloads(&mut router, round)
            .into_iter()
            .filter_map(|(_, p)| match p {
                emulator_message::Payload::AnalogDrive(a) => Some((a.pin, a.millivolts)),
                _ => None,
            })
            .collect();
        assert_eq!(drives, [(3, want_mv)]);
        println!("analog potentiometer round {round}: GPIO3 = {want_mv} mV");
    }

    // EN: watchdog on WDI=GPIO4, RESET=EN. No kick inside the
    // startup window -> EnDrive low, then release queued
    // 200 ms ahead; EnLevel broadcast reaches it.
    let mut router = load(&examples, "watchdog");
    assert!(router.en_claimed(0), "watchdog claims EN via RESET=\"EN\"");
    router.on_pins_all(u64::MAX, 0);
    // One poll drain queues both edges: low now, release
    // stamped 200 ms ahead (it must land while held).
    let drives: Vec<(u64, bool)> = router
        .poll_all(3_100_000_000)
        .into_iter()
        .filter_map(|(_, msg)| match msg.payload {
            Some(emulator_message::Payload::EnDrive(e)) => Some((msg.sim_time_ns, e.level)),
            _ => None,
        })
        .collect();
    assert_eq!(
        drives,
        [(3_100_000_000, false), (3_300_000_000, true)],
        "EN low, release queued 200 ms ahead"
    );
    router.broadcast_en(false, 3_100_000_000);
    println!("EN watchdog: low at 3.1 s, release queued for 3.3 s");

    // Panel: dsi_panel with PanelFeed diffing + render bands.
    let mut router = load(&examples, "dsi");
    let idx = router.dsi_part(0).expect("dsi panel claim");
    let (w, h) = (1280u32, 800u32);
    let mut feed = PanelFeed::default();
    let mut frame = vec![0u8; (w * h * 2) as usize];
    let send = |router: &mut Router, feed: &mut PanelFeed, frame: &[u8], no: u64| -> usize {
        if feed.format_changed(w, h, DpiPixelFormat::Rgb565Le as i32) {
            router.parts[idx].on_message(&EmulatorMessage {
                sim_time_ns: 0,
                payload: Some(emulator_message::Payload::DsiEvent(DsiEvent {
                    what: Some(dsi_event::What::Format(DpiFormat {
                        streaming: true,
                        width: w,
                        height: h,
                        format: DpiPixelFormat::Rgb565Le as i32,
                    })),
                })),
            });
        }
        let pieces = feed.feed(no, w, h, DpiPixelFormat::Rgb565Le as i32, 2, frame);
        let rows: u32 = pieces.iter().map(|p| p.rows).sum();
        for rows in pieces {
            router.parts[idx].on_message(&EmulatorMessage {
                sim_time_ns: 0,
                payload: Some(emulator_message::Payload::DsiEvent(DsiEvent {
                    what: Some(dsi_event::What::Rows(rows)),
                })),
            });
        }
        rows as usize
    };
    assert_eq!(send(&mut router, &mut feed, &frame, 1), 800, "first whole");
    assert_eq!(send(&mut router, &mut feed, &frame, 2), 0, "still: no rows");
    for b in &mut frame[100 * 2560..180 * 2560] {
        *b = 0xFF;
    }
    assert_eq!(send(&mut router, &mut feed, &frame, 3), 80, "10% dirty");
    let bands = router.render_bands(idx);
    assert!(!bands.is_empty(), "panel render bands");
    let band = &bands[0];
    let (first_row, rows, bw, bh) = (
        u16::from_le_bytes([band[0], band[1]]),
        u16::from_le_bytes([band[2], band[3]]),
        u16::from_le_bytes([band[4], band[5]]),
        u16::from_le_bytes([band[6], band[7]]),
    );
    println!(
        "panel dsi_panel: diffed rows 800/0/80, render {} band(s), first header row={first_row} rows={rows} {bw}x{bh}",
        bands.len()
    );
    assert_eq!((bw, bh), (1280, 800));

    println!("channel_proof: all channels PASS");
}
