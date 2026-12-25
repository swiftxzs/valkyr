//! VirtIO-Console (`DeviceID = 3`, `/dev/hvc0`) for Android `VirtconsoleLogcat`
//! and high-throughput paravirtualized guest-to-host console streaming.

use super::queue::collect_readable;
use super::{DEVICE_ID_CONSOLE, VirtQueue, VirtioDevice};
use crate::memory::GuestMemory;
use std::io::Write;

const VIRTIO_CONSOLE_F_SIZE: u64 = 1 << 0;

pub struct VirtioConsole {
    echo_stdout: bool,
    log: Vec<u8>,
}

impl VirtioConsole {
    pub fn new(echo_stdout: bool) -> Self {
        Self {
            echo_stdout,
            log: Vec::with_capacity(8192),
        }
    }

    #[allow(dead_code)]
    pub fn output_str(&self) -> String {
        String::from_utf8_lossy(&self.log).into_owned()
    }
}

impl VirtioDevice for VirtioConsole {
    fn device_id(&self) -> u32 {
        DEVICE_ID_CONSOLE
    }

    fn features(&self) -> u64 {
        VIRTIO_CONSOLE_F_SIZE
    }

    fn read_config_bytes(&self, offset: u64, out: &mut [u8]) {
        // cols = 120 (u16), rows = 40 (u16)
        let mut cfg = [0u8; 8];
        cfg[0..2].copy_from_slice(&120u16.to_le_bytes());
        cfg[2..4].copy_from_slice(&40u16.to_le_bytes());
        let off = offset as usize;
        for (i, b) in out.iter_mut().enumerate() {
            *b = cfg.get(off + i).copied().unwrap_or(0);
        }
    }

    fn queue_notify(
        &mut self,
        queue_idx: usize,
        queue: &mut VirtQueue,
        mem: &mut GuestMemory,
    ) -> bool {
        // Queue 0 = receiveq (host->guest), Queue 1 = transmitq (guest->host).
        if queue_idx != 1 {
            return false;
        }
        let mut completed = false;
        while let Some(head) = queue.pop_avail(mem) {
            let chain = queue.read_chain(head, mem);
            let data = collect_readable(&chain, mem);
            if !data.is_empty() {
                if self.log.len() < 512 * 1024 {
                    self.log.extend_from_slice(&data);
                }
                if self.echo_stdout {
                    let _ = std::io::stdout().write_all(&data);
                    let _ = std::io::stdout().flush();
                }
            }
            queue.push_used(head, 0, mem);
            completed = true;
        }
        completed
    }
}
