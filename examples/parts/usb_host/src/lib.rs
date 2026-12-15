/*
 * SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
 *
 * SPDX-License-Identifier: Apache-2.0
 */

//! The computer at the other end of the chip's USB-OTG cable: it
//! enumerates whatever device the firmware presents (TinyUSB CDC,
//! HID, MSC, ...) and then talks to its first bulk endpoints.
//! README.md says what it models.

use esp_part::prelude::*;
use std::collections::VecDeque;

/// Standard requests and descriptor types (USB 2.0 §9.4).
const GET_DESCRIPTOR: u8 = 6;
const SET_ADDRESS: u8 = 5;
const SET_CONFIGURATION: u8 = 9;
const DEVICE: u8 = 1;
const CONFIGURATION: u8 = 2;

/// What the host sends on the first bulk OUT endpoint once the device
/// is configured, and then reads back on the first bulk IN endpoint.
/// A CDC-ACM echo firmware answers it as-is.
const PING: &[u8] = b"ping from the usb_host part\n";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Detached,
    DeviceDescriptor,
    SetAddress,
    ConfigHead,
    ConfigFull,
    SetConfig,
    BulkOut,
    BulkIn,
    Done,
    Failed,
}

struct UsbHost {
    stage: Stage,
    speed: i32,
    vendor: u16,
    product: u16,
    config_value: u8,
    config_total: u16,
    endpoints: Vec<(u8, u8, u16)>, // address, attributes, max packet
    bulk_out: Option<u8>,
    bulk_in: Option<u8>,
    sent: u32,
    received: Vec<u8>,
    error: String,
    queue: VecDeque<EmulatorMessage>,
    next_id: u64,
    now_ns: u64,
}

impl Default for UsbHost {
    fn default() -> Self {
        UsbHost {
            stage: Stage::Detached,
            speed: UsbSpeed::Unspecified as i32,
            vendor: 0,
            product: 0,
            config_value: 0,
            config_total: 0,
            endpoints: Vec::new(),
            bulk_out: None,
            bulk_in: None,
            sent: 0,
            received: Vec::new(),
            error: String::new(),
            queue: VecDeque::new(),
            next_id: 1,
            now_ns: 0,
        }
    }
}

impl UsbHost {
    fn control(&mut self, setup: [u8; 8]) {
        let id = self.next_id;
        self.next_id += 1;
        self.queue.push_back(usb_transfer(
            UsbTransfer {
                id,
                endpoint: 0,
                setup: setup.to_vec(),
                data: Vec::new(),
                length: 0,
                timeout_us: 1_000_000,
            },
            self.now_ns,
        ));
    }

    fn get_descriptor(&mut self, kind: u8, len: u16) {
        self.control([0x80, GET_DESCRIPTOR, 0, kind, 0, 0, len as u8, (len >> 8) as u8]);
    }

    fn fail(&mut self, why: String) {
        self.stage = Stage::Failed;
        self.error = why;
    }

    fn parse_config(&mut self, data: &[u8]) {
        self.endpoints.clear();
        let mut i = 0;
        while i + 2 <= data.len() {
            let (len, kind) = (data[i] as usize, data[i + 1]);
            if len < 2 || i + len > data.len() {
                break;
            }
            if kind == 5 && len >= 7 {
                let ep = (
                    data[i + 2],
                    data[i + 3],
                    u16::from_le_bytes([data[i + 4], data[i + 5]]) & 0x7ff,
                );
                self.endpoints.push(ep);
                // First bulk endpoints either way (attributes & 3 == 2).
                if ep.1 & 3 == 2 {
                    if ep.0 & 0x80 != 0 {
                        self.bulk_in.get_or_insert(ep.0);
                    } else {
                        self.bulk_out.get_or_insert(ep.0);
                    }
                }
            }
            i += len;
        }
    }

    fn bulk_exchange(&mut self) {
        match (self.bulk_out, self.bulk_in) {
            (Some(out), Some(_)) => {
                self.stage = Stage::BulkOut;
                let id = self.next_id;
                self.next_id += 1;
                self.queue.push_back(usb_transfer(
                    UsbTransfer {
                        id,
                        endpoint: out as u32,
                        setup: Vec::new(),
                        data: PING.to_vec(),
                        length: 0,
                        timeout_us: 1_000_000,
                    },
                    self.now_ns,
                ));
            }
            _ => self.stage = Stage::Done, // enumerated; nothing bulk to talk to
        }
    }
}

impl Device for UsbHost {
    const NAME: &'static str = "usb_host";
    const ON_MESSAGE: bool = true;

    fn configure(&mut self, _config: &PartConfig) {}

    fn claims(&self) -> Vec<Claim> {
        vec![usb_host(0)]
    }

    fn poll(&mut self, now_ns: u64) -> Option<EmulatorMessage> {
        self.now_ns = now_ns;
        self.queue.pop_front()
    }

    fn on_usb_link(&mut self, link: &UsbLink, at_ns: u64) {
        self.now_ns = at_ns;
        self.speed = link.speed;
        self.queue.clear();
        if link.attached {
            self.stage = Stage::DeviceDescriptor;
            self.error.clear();
            self.received.clear();
            self.sent = 0;
            self.get_descriptor(DEVICE, 18);
        } else {
            self.stage = Stage::Detached;
        }
    }

    fn on_usb_result(&mut self, result: &UsbResult, at_ns: u64) {
        self.now_ns = at_ns;
        if result.status != UsbStatus::Ok as i32 {
            self.fail(format!("transfer {} status {}", result.id, result.status));
            return;
        }
        match self.stage {
            Stage::DeviceDescriptor => {
                if result.data.len() < 18 {
                    self.fail(format!("short device descriptor: {} bytes", result.data.len()));
                    return;
                }
                self.vendor = u16::from_le_bytes([result.data[8], result.data[9]]);
                self.product = u16::from_le_bytes([result.data[10], result.data[11]]);
                self.stage = Stage::SetAddress;
                self.control([0x00, SET_ADDRESS, 1, 0, 0, 0, 0, 0]);
            }
            Stage::SetAddress => {
                self.stage = Stage::ConfigHead;
                self.get_descriptor(CONFIGURATION, 9);
            }
            Stage::ConfigHead => {
                if result.data.len() < 9 {
                    self.fail("short configuration head".into());
                    return;
                }
                self.config_total = u16::from_le_bytes([result.data[2], result.data[3]]);
                self.config_value = result.data[5];
                self.stage = Stage::ConfigFull;
                self.get_descriptor(CONFIGURATION, self.config_total);
            }
            Stage::ConfigFull => {
                self.parse_config(&result.data);
                self.stage = Stage::SetConfig;
                self.control([0x00, SET_CONFIGURATION, self.config_value, 0, 0, 0, 0, 0]);
            }
            Stage::SetConfig => self.bulk_exchange(),
            Stage::BulkOut => {
                self.sent = result.sent;
                self.stage = Stage::BulkIn;
                if let Some(inp) = self.bulk_in {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.queue.push_back(usb_transfer(
                        UsbTransfer {
                            id,
                            endpoint: inp as u32,
                            setup: Vec::new(),
                            data: Vec::new(),
                            length: 512,
                            timeout_us: 2_000_000,
                        },
                        self.now_ns,
                    ));
                }
            }
            Stage::BulkIn => {
                self.received = result.data.clone();
                self.stage = Stage::Done;
            }
            _ => {}
        }
    }

    fn on_input(&mut self, name: &str) {
        // "ping" again once configured.
        if name == "ping" && self.stage == Stage::Done {
            self.bulk_exchange();
        }
    }

    fn state(&self) -> Option<State> {
        let endpoints: Vec<String> = self
            .endpoints
            .iter()
            .map(|(a, at, mps)| format!("{a:#04x}/{}:{mps}", at & 3))
            .collect();
        Some(
            State::new()
                .set("stage", format!("{:?}", self.stage))
                .set("speed", self.speed)
                .set("vid", format!("{:#06x}", self.vendor))
                .set("pid", format!("{:#06x}", self.product))
                .set("config", self.config_value)
                .set("endpoints", endpoints.join(" "))
                .set("sent", self.sent)
                .set("received", String::from_utf8_lossy(&self.received).into_owned())
                .set("error", &self.error),
        )
    }
}

esp_part::export_part!(UsbHost, buffer = 4096);

#[cfg(test)]
mod tests {
    use super::*;

    fn result(id: u64, data: Vec<u8>) -> UsbResult {
        UsbResult { id, status: UsbStatus::Ok as i32, data, sent: 0 }
    }

    #[test]
    fn enumerates_then_exchanges_bulk() {
        let mut h = UsbHost::default();
        h.on_usb_link(&UsbLink { attached: true, speed: UsbSpeed::High as i32 }, 0);
        let msg = h.poll(0).expect("device descriptor request");
        match msg.payload {
            Some(Payload::UsbTransfer(t)) => {
                assert_eq!(t.endpoint, 0);
                assert_eq!(&t.setup[..4], &[0x80, GET_DESCRIPTOR, 0, DEVICE]);
            }
            other => panic!("{other:?}"),
        }
        let mut desc = vec![18, 1, 0, 2, 2, 0, 0, 64];
        desc.extend_from_slice(&[0x34, 0x12, 0x78, 0x56, 0, 0, 0, 0, 0, 1]);
        h.on_usb_result(&result(1, desc), 0);
        assert_eq!((h.vendor, h.product), (0x1234, 0x5678));
        h.poll(0).expect("set address");
        h.on_usb_result(&result(2, vec![]), 0);
        h.poll(0).expect("config head");
        h.on_usb_result(&result(3, vec![9, 2, 32, 0, 1, 1, 0, 0x80, 50]), 0);
        h.poll(0).expect("config full");
        let cfg = vec![
            9, 2, 32, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 2, 10, 0, 0, 0, 7, 5, 0x81, 2,
            0, 2, 0, 7, 5, 0x01, 2, 0, 2, 0,
        ];
        h.on_usb_result(&result(4, cfg), 0);
        assert_eq!((h.bulk_in, h.bulk_out), (Some(0x81), Some(0x01)));
        h.poll(0).expect("set config");
        h.on_usb_result(&result(5, vec![]), 0);
        match h.poll(0).expect("bulk out").payload {
            Some(Payload::UsbTransfer(t)) => {
                assert_eq!(t.endpoint, 0x01);
                assert_eq!(t.data, PING);
            }
            other => panic!("{other:?}"),
        }
        let mut r = result(6, vec![]);
        r.sent = PING.len() as u32;
        h.on_usb_result(&r, 0);
        match h.poll(0).expect("bulk in").payload {
            Some(Payload::UsbTransfer(t)) => assert_eq!(t.endpoint, 0x81),
            other => panic!("{other:?}"),
        }
        h.on_usb_result(&result(7, b"ping from the usb_host part\n".to_vec()), 0);
        assert_eq!(h.stage, Stage::Done);
        assert_eq!(h.received, PING);
    }
}
