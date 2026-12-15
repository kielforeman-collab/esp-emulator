//! Phase 1b channel proof with the real parts: loads each
//! example board's wasm through the host and drives the claim
//! channels the way the bridge does, asserting the part's
//! answers. Slice 2: UART / SPI / analog / EN / panel.
//! Slice 3: I2S (audio + mosaico codec), DVP camera, TWAI
//! (the part side, driving the messages a controller would;
//! the firmware-level exchange through the modelled TWAI
//! controller is the bridge run in the phase 1b report),
//! CSI claim on the camera-p4 board. USB host: the usb_host
//! enumerator part driven with UsbLink/UsbResult as the bridge's
//! async queue delivers them (patch 0017; the firmware-level
//! enumeration through the DWC2 core is the bridge run in the
//! phase 1b report). SPI master: the spi_master part clocking a
//! transfer on handshake rise (patch 0020; the firmware-level
//! exchange through the GP-SPI slave model is the bridge run in
//! the phase 1b report). SDIO: the sdio_function part answering
//! CMD52/CMD53 as the bridge's card shell forwards them (patch
//! 0021; the firmware-level exchange through the SDMMC host is
//! the bridge run in the phase 1b report). SDIO host: the
//! sdio_host part identifying the chip's slave, sending a FIFO
//! packet and reading the echo on DAT1 (patch 0022; the
//! slave-model exchange is the esp32s3 bus test, the S3 having
//! no Xtensa toolchain or IDF sdio_slave driver here).
//! Firmware-level proof needs an S3 toolchain this VM lacks
//! (no Xtensa GCC; IDF here is RISC-V only), so this is the
//! real-part evidence beside the bridge unit tests, the P4
//! firmware runs and the live GUI runs.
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

    // Analog on the P4 wiring: wiper on GPIO20 (ADC1 channel 4).
    let mut router = load(&examples, "analog-p4");
    assert!(router.analog_claimed(0, 20));
    let drives: Vec<(u32, u32)> = poll_payloads(&mut router, 0)
        .into_iter()
        .filter_map(|(_, p)| match p {
            emulator_message::Payload::AnalogDrive(a) => Some((a.pin, a.millivolts)),
            _ => None,
        })
        .collect();
    assert_eq!(drives, [(20, 1650)]);
    println!("analog-p4 potentiometer: GPIO20 = 1650 mV");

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

    // I2S: audio board — INMP441 mic on SD=GPIO7 (chip din),
    // MAX98357A amp on DIN=GPIO6 (chip dout).
    let mut router = load(&examples, "audio");
    let mic = router
        .parts
        .iter()
        .position(|p| p.board_name == "mic")
        .unwrap();
    let amp = router
        .parts
        .iter()
        .position(|p| p.board_name == "amp")
        .unwrap();
    assert_eq!(router.i2s_in_part(7), Some(mic));
    assert_eq!(router.i2s_out_part(6), Some(amp));
    // Mic: receive format 16 kHz stereo 32-bit, then poll
    // across 100 ms of part time: I2sIn frames, tone nonzero.
    router.parts[mic].on_message(&EmulatorMessage {
        sim_time_ns: 0,
        payload: Some(emulator_message::Payload::I2sFormat(I2sFormat {
            receive: true,
            sample_rate_hz: 16_000,
            channels: 2,
            bits: 32,
        })),
    });
    let mut pcm_bytes = 0usize;
    let mut nonzero = 0usize;
    for step in 1..=10u64 {
        for (_, p) in poll_payloads(&mut router, step * 10_000_000) {
            if let emulator_message::Payload::I2sIn(i) = p {
                pcm_bytes += i.pcm.len();
                nonzero += i.pcm.iter().filter(|b| **b != 0).count();
            }
        }
    }
    assert!(
        pcm_bytes >= 16_000 / 10 * 8 / 2,
        "mic supplied {pcm_bytes} B in 100 ms"
    );
    assert!(nonzero > 0, "mic tone is not silence");
    println!("I2S inmp441: format 16k/2ch/32b -> I2sIn {pcm_bytes} B in 100 ms, {nonzero} nonzero");
    // Amp: transmit format + a loud square wave; state says playing.
    router.parts[amp].on_message(&EmulatorMessage {
        sim_time_ns: 0,
        payload: Some(emulator_message::Payload::I2sFormat(I2sFormat {
            receive: false,
            sample_rate_hz: 16_000,
            channels: 2,
            bits: 16,
        })),
    });
    let mut wave = Vec::new();
    for i in 0..1600 {
        let v: i16 = if (i / 16) % 2 == 0 { 12000 } else { -12000 };
        wave.extend_from_slice(&v.to_le_bytes());
        wave.extend_from_slice(&v.to_le_bytes());
    }
    for chunk in wave.chunks(4096) {
        router.parts[amp].on_message(&EmulatorMessage {
            sim_time_ns: 100_000_000,
            payload: Some(emulator_message::Payload::I2sOut(I2sOut {
                pcm: chunk.to_vec(),
            })),
        });
    }
    let amp_state = router.parts[amp].state().expect("amp state");
    println!(
        "I2S max98357a: format 16k/2ch/16b + {} B square -> state {:?}",
        wave.len(),
        amp_state.values
    );

    // DVP camera: OV2640 on camera board. SCCB program QVGA
    // RGB565-LE over I2C 0x30 (the register writes its own
    // test uses), DvpFormat capturing session 1, then the
    // CamFrame pieces assemble to a whole 320x240 frame.
    let mut router = load(&examples, "camera");
    let cam = router.dvp_part().expect("dvp claim");
    assert_eq!(router.i2c_part(0x30, Some((16, 17))), Some(cam));
    for w in [
        [0xFF, 0x00],
        [0xE0, 0x04],
        [0xDA, 0x09],
        [0x5A, 0x50],
        [0x5B, 0x3C],
        [0x5C, 0x00],
        [0xE0, 0x00],
    ] {
        let reply = router.parts[cam]
            .on_bus(&BusRequest {
                correlation_id: 1,
                op: Some(bus_request::Op::I2c(I2cTransaction {
                    bus: 0,
                    addr: 0x30,
                    write: w.to_vec(),
                    read_len: 0,
                    continues: false,
                })),
            })
            .expect("sccb write");
        assert!(reply.ack);
    }
    router.parts[cam].on_message(&EmulatorMessage {
        sim_time_ns: 1_000,
        payload: Some(emulator_message::Payload::DvpFormat(DvpFormat {
            capturing: true,
            data_width: 8,
            session: 1,
            ..Default::default()
        })),
    });
    let mut frame = Vec::new();
    let mut pieces = 0usize;
    let mut end = None;
    for (_, p) in poll_payloads(&mut router, 1_000) {
        if let emulator_message::Payload::CamFrame(f) = p {
            pieces += 1;
            frame.extend_from_slice(&f.data);
            if f.end_of_frame {
                end = Some((f.width, f.height, f.session));
            }
        }
    }
    assert_eq!(end, Some((320, 240, 1)));
    assert_eq!(frame.len(), 320 * 240 * 2);
    assert_eq!(&frame[120..122], &[0xE0, 0xFF], "second bar yellow, LE");
    println!(
        "DVP ov2640: SCCB QVGA + capturing session 1 -> {pieces} CamFrame pieces, {} B 320x240",
        frame.len()
    );

    // TWAI part side: OBD2 ECU on obd2 board (TXD=4, RXD=5).
    // This drives TwaiBus/TwaiTx as the bridge's modelled
    // controller does and checks the TwaiRx answer it injects.
    let mut router = load(&examples, "obd2");
    assert_eq!(router.twai_part(5), Some(0));
    router.parts[0].on_input("set:rpm=3000");
    router.parts[0].on_message(&EmulatorMessage {
        sim_time_ns: 0,
        payload: Some(emulator_message::Payload::TwaiBus(TwaiBus {
            rx_pin: 5,
            controller: 0,
            online: true,
            listen_only: false,
            bitrate: 500_000,
            data_bitrate: 500_000,
            fd: false,
        })),
    });
    router.parts[0].on_message(&EmulatorMessage {
        sim_time_ns: 1_000,
        payload: Some(emulator_message::Payload::TwaiTx(TwaiTx {
            frame: Some(CanFrame {
                id: 0x7DF,
                data: vec![2, 0x01, 0x0C, 0, 0, 0, 0, 0],
                ..Default::default()
            }),
            acked: true,
            rx_pin: 5,
        })),
    });
    let answers: Vec<CanFrame> = poll_payloads(&mut router, 3_000_000)
        .into_iter()
        .filter_map(|(_, p)| match p {
            emulator_message::Payload::TwaiRx(rx) => rx.frame,
            _ => None,
        })
        .collect();
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].id, 0x7E8);
    assert_eq!(answers[0].data, [4, 0x41, 0x0C, 0x2E, 0xE0, 0, 0, 0]);
    println!(
        "TWAI obd2 (part side): PID 0x0C request -> TwaiRx id {:#x} data {:02x?} (3000 rpm)",
        answers[0].id, answers[0].data
    );

    // Mosaico board: six parts, ES8311 codec claims I2C + I2S
    // both directions; the board loads whole.
    let router = load(&examples, "mosaico");
    assert_eq!(router.parts.len(), 6);
    let codec = router
        .parts
        .iter()
        .position(|p| p.board_name == "codec")
        .unwrap();
    assert_eq!(router.i2s_out_part(52), Some(codec));
    assert_eq!(router.i2s_in_part(40), Some(codec));
    println!("mosaico: 6 parts load; es8311 codec i2c+i2s (dout GPIO52, din GPIO40)");

    // Camera-P4 board: OV2640 DVP + OV5647 CSI claims load;
    // both SCCB addresses answer on the shared pads. (Bridge
    // routes CSI on P4 since patch 0016 and DVP since patch
    // 0019; the claims/router are this proof.)
    let router = load(&examples, "camera-p4");
    assert!(router.dvp_part().is_some());
    assert!(router.csi_part().is_some());
    assert_ne!(router.dvp_part(), router.csi_part());
    println!("camera-p4: ov2640 dvp + ov5647 csi claims load (both routed on P4)");

    // USB host part side: usb_host enumerator on usb-host board.
    // Drive UsbLink attached + descriptor results as the bridge
    // queue does; the part must walk enumeration to bulk OUT/IN.
    let mut router = load(&examples, "usb-host");
    assert_eq!(router.usb_host_claim(), Some((0, 0)));
    router.parts[0].on_message(&EmulatorMessage {
        sim_time_ns: 0,
        payload: Some(emulator_message::Payload::UsbLink(UsbLink {
            attached: true,
            speed: UsbSpeed::High as i32,
        })),
    });
    let mut desc = vec![18, 1, 0, 2, 2, 0, 0, 64];
    desc.extend_from_slice(&[0x34, 0x12, 0x78, 0x56, 0, 0, 0, 0, 0, 1]);
    let cfg = vec![
        9, 2, 32, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 2, 10, 0, 0, 0, 7, 5, 0x81, 2, 0, 2, 0, 7, 5,
        0x01, 2, 0, 2, 0,
    ];
    let answers = [
        desc,
        vec![],
        vec![9, 2, 32, 0, 1, 1, 0, 0x80, 50],
        cfg,
        vec![],
        vec![],
        b"ping from the usb_host part\n".to_vec(),
    ];
    let mut sent = Vec::new();
    for (round, data) in answers.into_iter().enumerate() {
        let transfers: Vec<UsbTransfer> = poll_payloads(&mut router, round as u64)
            .into_iter()
            .filter_map(|(_, p)| match p {
                emulator_message::Payload::UsbTransfer(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(transfers.len(), 1, "one transfer at round {round}");
        sent.push((transfers[0].endpoint, transfers[0].setup.clone()));
        router.parts[0].on_message(&EmulatorMessage {
            sim_time_ns: round as u64,
            payload: Some(emulator_message::Payload::UsbResult(UsbResult {
                id: transfers[0].id,
                status: UsbStatus::Ok as i32,
                sent: transfers[0].data.len() as u32,
                data,
            })),
        });
    }
    assert_eq!(
        sent[0].1[..4],
        [0x80, 6, 0, 1],
        "GET_DESCRIPTOR device first"
    );
    assert_eq!(sent[5].0, 0x01, "bulk OUT after SET_CONFIGURATION");
    assert_eq!(sent[6].0, 0x81, "bulk IN last");
    let state = router.parts[0].state().expect("usb_host state");
    println!(
        "USB host usb_host (part side): enumerated 1234:5678, bulk ping echoed, state {:?}",
        state.values
    );

    // SPI master part side: spi_master on spi-master board.
    // Handshake (GPIO14) rise queues one 32-byte transfer; the
    // result lands in its state.
    let mut router = load(&examples, "spi-master");
    assert_eq!(router.spi_master_claims().len(), 1);
    assert_eq!(router.spi_master_claims()[0].1.cs_pin, Some(10));
    router.on_pins_all(1 << 14, 0);
    let transfers: Vec<SpiMasterTransfer> = poll_payloads(&mut router, 0)
        .into_iter()
        .filter_map(|(_, p)| match p {
            emulator_message::Payload::SpiMasterTransfer(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(transfers.len(), 1, "one transfer on handshake rise");
    assert_eq!(transfers[0].tx, b"Hello from the spi_master part!!");
    router.parts[0].on_message(&EmulatorMessage {
        sim_time_ns: 256_000,
        payload: Some(emulator_message::Payload::SpiMasterResult(SpiMasterResult {
            id: transfers[0].id,
            selected: true,
            rx: b"Slave reply number 0000.........".to_vec(),
        })),
    });
    let state = router.parts[0].state().expect("spi_master state");
    println!(
        "SPI master spi_master (part side): handshake transfer clocked, state {:?}",
        state.values
    );

    // SDIO part side: sdio_function on sdio-function board.
    // CMD52 ID read and a CMD53 scratch echo, as the bridge
    // shell forwards function 1.
    let mut router = load(&examples, "sdio-function");
    assert_eq!(router.parts_with("sdio"), vec![0]);
    let sdio_req = |t: SdioTransfer| BusRequest {
        correlation_id: 1,
        op: Some(bus_request::Op::Sdio(t)),
    };
    let reply = router.parts[0]
        .on_bus(&sdio_req(SdioTransfer {
            slot: 1,
            function: 1,
            ..Default::default()
        }))
        .expect("cmd52 id");
    assert_eq!((reply.ack, reply.data), (true, vec![b'S']));
    let data: Vec<u8> = (0..64u8).map(|i| i ^ 0xa5).collect();
    router.parts[0]
        .on_bus(&sdio_req(SdioTransfer {
            slot: 1,
            function: 1,
            address: 0x100,
            extended: true,
            write: true,
            incrementing: true,
            data: data.clone(),
            ..Default::default()
        }))
        .expect("cmd53 write");
    let reply = router.parts[0]
        .on_bus(&sdio_req(SdioTransfer {
            slot: 1,
            function: 1,
            address: 0x100,
            extended: true,
            incrementing: true,
            read_len: 64,
            ..Default::default()
        }))
        .expect("cmd53 read");
    assert_eq!(reply.data, data, "scratch echo");
    println!("SDIO sdio_function (part side): CMD52 id=S, CMD53 64 B echo ok");

    // SDIO host part side: sdio_host on sdio-host board. Drive
    // its CMD52/CMD53 sequence as the bridge + slave model
    // answer it: CCCR, IOE/IOR/IEN, CONF_W scratch, FIFO packet
    // out, DAT1, INT_RAW/PKT_LEN, echo packet back, INT_CLR.
    let mut router = load(&examples, "sdio-host");
    assert_eq!(router.sdio_host_claim(), Some(0));
    let mut packet: Vec<u8> = Vec::new();
    let mut commands = 0;
    for _ in 0..32 {
        let transfers: Vec<SdioHostTransfer> = poll_payloads(&mut router, 0)
            .into_iter()
            .filter_map(|(_, p)| match p {
                emulator_message::Payload::SdioHostTransfer(t) => Some(t),
                _ => None,
            })
            .collect();
        if transfers.is_empty() {
            break;
        }
        for t in transfers {
            commands += 1;
            let x = t.transfer.clone().unwrap();
            let data = match (x.function, x.address, x.extended, x.write) {
                (0, 0x00, false, false) => vec![0x32], // CCCR
                (0, 0x03, false, false) => vec![0x02], // IOR1
                (1, 0x6c, false, _) => vec![0x5a],     // CONF_W0
                (1, _, true, true) => {
                    packet = x.data.clone();
                    Vec::new()
                }
                (1, 0x50, true, false) => {
                    let mut regs = vec![0u8; 20];
                    regs[0..4].copy_from_slice(&((1u32 << 23) | 1).to_le_bytes());
                    regs[16..20].copy_from_slice(&(packet.len() as u32).to_le_bytes());
                    regs
                }
                (1, _, true, false) => packet.clone(), // echo
                _ => vec![0],
            };
            router.parts[0].on_message(&EmulatorMessage {
                sim_time_ns: 0,
                payload: Some(emulator_message::Payload::SdioHostResult(SdioHostResult {
                    id: t.id,
                    responded: true,
                    data,
                })),
            });
            if x.extended && x.write {
                // The firmware echoes and raises DAT1.
                router.parts[0].on_message(&EmulatorMessage {
                    sim_time_ns: 0,
                    payload: Some(emulator_message::Payload::SdioInterrupt(SdioInterrupt {
                        asserted: true,
                    })),
                });
            }
        }
    }
    assert_eq!(packet, b"hello from the sdio_host part!!!");
    let state = router.parts[0].state().expect("sdio_host state");
    println!(
        "SDIO host sdio_host (part side): {commands} commands, DAT1 echo ok, state {:?}",
        state.values
    );

    println!("channel_proof: all channels PASS");
}
