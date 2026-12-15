/*
 * SPDX-FileCopyrightText: 2026 Espressif Systems (Shanghai) CO LTD
 *
 * SPDX-License-Identifier: Apache-2.0
 */

//! The host processor at the other end of an SDIO link where the
//! chip is the slave function (an ESP-Hosted-style co-processor
//! board): it identifies the card, enables function 1, sends one
//! packet into the slave FIFO, waits for DAT1, and reads the
//! firmware's echo packet back. README.md says what it models.

use esp_part::prelude::*;

/// The packet sent to the firmware and expected back as the echo.
const PACKET: &[u8] = b"hello from the sdio_host part!!!";
/// Function 1's packet FIFO window ends here; a packet of `len`
/// bytes is addressed at `FIFO_END - len`.
const FIFO_END: u32 = 0x1_f800;
/// SLCHOST INT_RAW / PKT_LEN / INT_CLR, function 1 addresses.
const INT_RAW: u32 = 0x50;
const INT_CLR: u32 = 0xd4;
const NEW_PACKET: u32 = 1 << 23;
/// How long between identification retries while the firmware
/// has not set IOREADY1 yet, ns of guest time.
const RETRY_NS: u64 = 10_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Cccr,
    Enable,
    Ready,
    Interrupts,
    ScratchWrite,
    ScratchRead,
    SendPacket,
    WaitInterrupt,
    ReadStatus,
    ReadPacket,
    ClearInterrupt(u32),
    Done,
}

struct SdioHost {
    stage: Stage,
    next_id: u64,
    in_flight: Option<u64>,
    next_poll_ns: u64,
    dat1: bool,
    cccr: u8,
    ready: u8,
    scratch: u8,
    int_raw: u32,
    pkt_len: u32,
    echo: Vec<u8>,
    commands: u32,
    retries: u32,
}

impl Default for SdioHost {
    fn default() -> Self {
        SdioHost {
            stage: Stage::Cccr,
            next_id: 1,
            in_flight: None,
            next_poll_ns: 0,
            dat1: false,
            cccr: 0,
            ready: 0,
            scratch: 0,
            int_raw: 0,
            pkt_len: 0,
            echo: Vec::new(),
            commands: 0,
            retries: 0,
        }
    }
}

impl SdioHost {
    fn cmd52(
        &mut self,
        function: u32,
        address: u32,
        write: bool,
        data: u8,
        now_ns: u64,
    ) -> EmulatorMessage {
        self.command(
            SdioTransfer {
                function,
                address,
                write,
                data: vec![data],
                ..Default::default()
            },
            now_ns,
        )
    }

    fn command(&mut self, transfer: SdioTransfer, now_ns: u64) -> EmulatorMessage {
        let id = self.next_id;
        self.next_id += 1;
        self.in_flight = Some(id);
        self.commands += 1;
        sdio_host_transfer(
            SdioHostTransfer {
                id,
                transfer: Some(transfer),
            },
            now_ns,
        )
    }
}

impl Device for SdioHost {
    const NAME: &'static str = "sdio_host";
    const ON_MESSAGE: bool = true;

    fn configure(&mut self, _config: &PartConfig) {}

    fn claims(&self) -> Vec<Claim> {
        vec![sdio_host()]
    }

    fn poll(&mut self, now_ns: u64) -> Option<EmulatorMessage> {
        if self.in_flight.is_some() || now_ns < self.next_poll_ns {
            return None;
        }
        Some(match self.stage {
            Stage::Cccr => self.cmd52(0, 0x00, false, 0, now_ns),
            Stage::Enable => self.cmd52(0, 0x02, true, 0x02, now_ns), // IOE1
            Stage::Ready => self.cmd52(0, 0x03, false, 0, now_ns),    // IOR
            Stage::Interrupts => self.cmd52(0, 0x04, true, 0x03, now_ns), // IENM + IEN1
            Stage::ScratchWrite => self.cmd52(1, 0x6c, true, 0x5a, now_ns), // CONF_W0
            Stage::ScratchRead => self.cmd52(1, 0x6c, false, 0, now_ns),
            Stage::SendPacket => self.command(
                SdioTransfer {
                    function: 1,
                    address: FIFO_END - PACKET.len() as u32,
                    extended: true,
                    write: true,
                    incrementing: true,
                    data: PACKET.to_vec(),
                    ..Default::default()
                },
                now_ns,
            ),
            Stage::WaitInterrupt => return None, // DAT1 drives the next step
            Stage::ReadStatus => self.command(
                SdioTransfer {
                    function: 1,
                    address: INT_RAW,
                    extended: true,
                    incrementing: true,
                    read_len: 20, // INT_RAW .. PKT_LEN
                    ..Default::default()
                },
                now_ns,
            ),
            Stage::ReadPacket => self.command(
                SdioTransfer {
                    function: 1,
                    address: FIFO_END - PACKET.len() as u32,
                    extended: true,
                    incrementing: true,
                    read_len: PACKET.len() as u32,
                    ..Default::default()
                },
                now_ns,
            ),
            Stage::ClearInterrupt(i) => {
                let byte = (NEW_PACKET | 1).to_le_bytes()[i as usize];
                self.cmd52(1, INT_CLR + i, true, byte, now_ns)
            }
            Stage::Done => return None,
        })
    }

    fn on_sdio_host_result(&mut self, result: &SdioHostResult, at_ns: u64) {
        if self.in_flight != Some(result.id) {
            return;
        }
        self.in_flight = None;
        if !result.responded {
            // EN low, a reset, or no slave on this chip: retry
            // identification from the top after a pause.
            self.stage = Stage::Cccr;
            self.retries += 1;
            self.next_poll_ns = at_ns + RETRY_NS;
            return;
        }
        let byte = result.data.first().copied().unwrap_or(0);
        self.stage = match self.stage {
            Stage::Cccr => {
                self.cccr = byte;
                Stage::Enable
            }
            Stage::Enable => Stage::Ready,
            Stage::Ready => {
                self.ready = byte;
                if byte & 0x02 != 0 {
                    Stage::Interrupts
                } else {
                    // The firmware has not set IOREADY1 yet.
                    self.retries += 1;
                    self.next_poll_ns = at_ns + RETRY_NS;
                    Stage::Ready
                }
            }
            Stage::Interrupts => Stage::ScratchWrite,
            Stage::ScratchWrite => Stage::ScratchRead,
            Stage::ScratchRead => {
                self.scratch = byte;
                Stage::SendPacket
            }
            Stage::SendPacket => {
                if self.dat1 {
                    Stage::ReadStatus
                } else {
                    Stage::WaitInterrupt
                }
            }
            Stage::ReadStatus => {
                if result.data.len() >= 20 {
                    self.int_raw = u32::from_le_bytes(result.data[0..4].try_into().unwrap());
                    self.pkt_len = u32::from_le_bytes(result.data[16..20].try_into().unwrap());
                }
                Stage::ReadPacket
            }
            Stage::ReadPacket => {
                self.echo = result.data.clone();
                Stage::ClearInterrupt(0)
            }
            Stage::ClearInterrupt(3) => Stage::Done,
            Stage::ClearInterrupt(i) => Stage::ClearInterrupt(i + 1),
            other => other,
        };
    }

    fn on_sdio_interrupt(&mut self, asserted: bool, _at_ns: u64) {
        self.dat1 = asserted;
        if asserted && self.stage == Stage::WaitInterrupt {
            self.stage = Stage::ReadStatus;
        }
    }

    fn on_input(&mut self, name: &str) {
        if name == "start" {
            *self = SdioHost::default();
        }
    }

    fn state(&self) -> Option<State> {
        Some(
            State::new()
                .set("stage", format!("{:?}", self.stage))
                .set("cccr", self.cccr)
                .set("ready", self.ready)
                .set("scratch", self.scratch)
                .set("dat1", self.dat1)
                .set("int_raw", self.int_raw)
                .set("pkt_len", self.pkt_len)
                .set("echo_ok", self.echo == PACKET)
                .set("echo", String::from_utf8_lossy(&self.echo).into_owned())
                .set("commands", self.commands)
                .set("retries", self.retries),
        )
    }
}

esp_part::export_part!(SdioHost, buffer = 4096);

#[cfg(test)]
mod tests {
    use super::*;

    /// Drive one poll and answer it as the bridge would.
    fn step(host: &mut SdioHost, now_ns: u64, data: Vec<u8>) -> SdioTransfer {
        let msg = host.poll(now_ns).expect("a command is due");
        let Some(Payload::SdioHostTransfer(t)) = msg.payload else {
            panic!("not an SdioHostTransfer")
        };
        let transfer = t.transfer.clone().unwrap();
        host.on_sdio_host_result(
            &SdioHostResult {
                id: t.id,
                responded: true,
                data,
            },
            now_ns,
        );
        transfer
    }

    #[test]
    fn identifies_sends_waits_for_dat1_and_reads_the_echo() {
        let mut host = SdioHost::default();
        assert_eq!(host.claims().len(), 1);
        let t = step(&mut host, 0, vec![0x32]);
        assert_eq!(
            (t.function, t.address, t.extended),
            (0, 0x00, false),
            "CCCR"
        );
        assert_eq!(host.cccr, 0x32);
        let t = step(&mut host, 0, vec![0x02]);
        assert_eq!(
            (t.address, t.write, t.data),
            (0x02, true, vec![0x02]),
            "IOE1"
        );
        // Not ready yet: IOR without IOREADY1 retries after a pause.
        step(&mut host, 0, vec![0x00]);
        assert_eq!(host.stage, Stage::Ready);
        assert!(host.poll(1).is_none(), "retry is paced");
        let t = step(&mut host, RETRY_NS, vec![0x02]);
        assert_eq!(t.address, 0x03, "IOR");
        let t = step(&mut host, RETRY_NS, vec![0x03]);
        assert_eq!((t.address, t.data), (0x04, vec![0x03]), "IENM + IEN1");
        step(&mut host, RETRY_NS, vec![0x5a]); // CONF_W0 write
        step(&mut host, RETRY_NS, vec![0x5a]); // CONF_W0 read back
        assert_eq!(host.scratch, 0x5a);
        let t = step(&mut host, RETRY_NS, vec![]);
        assert!(t.extended && t.write, "CMD53 packet write");
        assert_eq!(t.address, FIFO_END - PACKET.len() as u32);
        assert_eq!(t.data, PACKET);
        assert_eq!(host.stage, Stage::WaitInterrupt);
        assert!(host.poll(RETRY_NS).is_none(), "waits for DAT1");
        host.on_sdio_interrupt(true, RETRY_NS);
        let mut regs = vec![0u8; 20];
        regs[0..4].copy_from_slice(&(NEW_PACKET | 1).to_le_bytes());
        regs[16..20].copy_from_slice(&(PACKET.len() as u32).to_le_bytes());
        let t = step(&mut host, RETRY_NS, regs);
        assert_eq!((t.address, t.read_len), (INT_RAW, 20), "INT_RAW..PKT_LEN");
        assert_eq!(host.pkt_len, PACKET.len() as u32);
        let t = step(&mut host, RETRY_NS, PACKET.to_vec());
        assert!(t.extended && !t.write, "CMD53 packet read");
        assert_eq!(host.echo, PACKET);
        for i in 0..4 {
            let t = step(&mut host, RETRY_NS, vec![0]);
            assert_eq!(t.address, INT_CLR + i, "INT_CLR byte {i}");
        }
        assert_eq!(host.stage, Stage::Done);
        assert!(host.poll(RETRY_NS).is_none());
    }

    #[test]
    fn no_response_retries_identification() {
        let mut host = SdioHost::default();
        let msg = host.poll(0).unwrap();
        let Some(Payload::SdioHostTransfer(t)) = msg.payload else {
            panic!()
        };
        host.on_sdio_host_result(
            &SdioHostResult {
                id: t.id,
                responded: false,
                data: vec![],
            },
            0,
        );
        assert_eq!(host.stage, Stage::Cccr);
        assert_eq!(host.retries, 1);
        assert!(host.poll(1).is_none(), "paced retry");
        assert!(host.poll(RETRY_NS).is_some());
    }
}
