/*
 * SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
 *
 * SPDX-License-Identifier: Apache-2.0
 */

//! An SDIO function on the chip's SD/MMC host, as a Wi-Fi
//! co-processor card presents: function 1 is a small register
//! file with an echo scratch buffer and an interrupt the firmware
//! can trigger and clear. Identification and function 0
//! (CCCR/FBR/CIS) are the bridge's card shell; CMD52/CMD53 to
//! function 1 arrive here. README.md says the register map.

use esp_part::prelude::*;

/// Scratch window: CMD53 writes land here, reads return them.
const SCRATCH: u32 = 0x100;
const SCRATCH_LEN: usize = 512;

struct SdioFunction {
    scratch: [u8; SCRATCH_LEN],
    /// Interrupt pending, as DAT1 and register 0x02 report it.
    irq: bool,
    /// DAT1 level last sent to the host, so poll sends changes.
    irq_sent: bool,
    cmd52: u32,
    cmd53_reads: u32,
    cmd53_writes: u32,
    bytes: u32,
}

impl Default for SdioFunction {
    fn default() -> Self {
        SdioFunction {
            scratch: [0; SCRATCH_LEN],
            irq: false,
            irq_sent: false,
            cmd52: 0,
            cmd53_reads: 0,
            cmd53_writes: 0,
            bytes: 0,
        }
    }
}

impl SdioFunction {
    fn read_reg(&self, addr: u32) -> u8 {
        match addr {
            0x00 => b'S', // ID
            0x01 => 1,    // version
            0x02 => self.irq as u8,
            a if (SCRATCH..SCRATCH + SCRATCH_LEN as u32).contains(&a) => {
                self.scratch[(a - SCRATCH) as usize]
            }
            _ => 0,
        }
    }

    fn write_reg(&mut self, addr: u32, v: u8) {
        match addr {
            // 0x03: write 1 to raise the interrupt, 0 to clear it.
            0x03 => self.irq = v != 0,
            a if (SCRATCH..SCRATCH + SCRATCH_LEN as u32).contains(&a) => {
                self.scratch[(a - SCRATCH) as usize] = v;
            }
            _ => {}
        }
    }
}

impl Device for SdioFunction {
    const NAME: &'static str = "sdio_function";
    const ON_BUS: bool = true;

    fn configure(&mut self, _config: &PartConfig) {}

    fn claims(&self) -> Vec<Claim> {
        vec![sdio()]
    }

    fn on_bus(&mut self, request: &BusRequest) -> Option<BusReply> {
        let Some(bus_request::Op::Sdio(t)) = &request.op else {
            return None;
        };
        let reply = |ack: bool, data: Vec<u8>| {
            Some(BusReply {
                correlation_id: request.correlation_id,
                ack,
                data,
                op: BusOp::Sdio as i32,
            })
        };
        if t.function != 1 {
            return reply(false, Vec::new());
        }
        if !t.extended {
            self.cmd52 += 1;
            if t.write {
                let v = t.data.first().copied().unwrap_or(0);
                self.write_reg(t.address, v);
                let out = if t.read_after_write {
                    self.read_reg(t.address)
                } else {
                    v
                };
                reply(true, vec![out])
            } else {
                reply(true, vec![self.read_reg(t.address)])
            }
        } else if t.write {
            self.cmd53_writes += 1;
            self.bytes += t.data.len() as u32;
            for (i, b) in t.data.iter().enumerate() {
                let a = if t.incrementing {
                    t.address + i as u32
                } else {
                    t.address
                };
                self.write_reg(a, *b);
            }
            reply(true, Vec::new())
        } else {
            self.cmd53_reads += 1;
            self.bytes += t.read_len;
            let data = (0..t.read_len)
                .map(|i| {
                    let a = if t.incrementing {
                        t.address + i
                    } else {
                        t.address
                    };
                    self.read_reg(a)
                })
                .collect();
            reply(true, data)
        }
    }

    fn poll(&mut self, now_ns: u64) -> Option<EmulatorMessage> {
        if self.irq == self.irq_sent {
            return None;
        }
        self.irq_sent = self.irq;
        Some(sdio_interrupt(self.irq, now_ns))
    }

    fn on_input(&mut self, name: &str) {
        if name == "interrupt" {
            self.irq = true;
        }
    }

    fn state(&self) -> Option<State> {
        Some(
            State::new()
                .set("cmd52", self.cmd52)
                .set("cmd53_reads", self.cmd53_reads)
                .set("cmd53_writes", self.cmd53_writes)
                .set("bytes", self.bytes)
                .set("irq", self.irq),
        )
    }
}

// Buffer holds a 512-byte block CMD53 plus the proto framing.
esp_part::export_part!(SdioFunction, buffer = 4096);

#[cfg(test)]
mod tests {
    use super::*;

    fn req(t: SdioTransfer) -> BusRequest {
        BusRequest {
            correlation_id: 7,
            op: Some(bus_request::Op::Sdio(t)),
        }
    }

    #[test]
    fn cmd52_id_and_interrupt_register() {
        let mut f = SdioFunction::default();
        let r = f
            .on_bus(&req(SdioTransfer {
                function: 1,
                address: 0,
                ..Default::default()
            }))
            .unwrap();
        assert_eq!((r.ack, r.data), (true, vec![b'S']));
        f.on_bus(&req(SdioTransfer {
            function: 1,
            address: 3,
            write: true,
            data: vec![1],
            ..Default::default()
        }));
        assert!(f.irq);
        assert!(f.poll(0).is_some(), "DAT1 assert goes out");
        assert!(f.poll(0).is_none(), "once");
    }

    #[test]
    fn cmd53_scratch_echoes() {
        let mut f = SdioFunction::default();
        let data: Vec<u8> = (0..64u8).collect();
        f.on_bus(&req(SdioTransfer {
            function: 1,
            address: SCRATCH,
            extended: true,
            write: true,
            incrementing: true,
            data: data.clone(),
            ..Default::default()
        }));
        let r = f
            .on_bus(&req(SdioTransfer {
                function: 1,
                address: SCRATCH,
                extended: true,
                incrementing: true,
                read_len: 64,
                ..Default::default()
            }))
            .unwrap();
        assert_eq!(r.data, data);
    }
}
