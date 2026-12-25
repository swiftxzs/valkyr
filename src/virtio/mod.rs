//! VirtIO-MMIO v2 transport (`MagicValue = 0x74726976` "virt", `Version = 2`)
//! shared by `virtio-blk`, `virtio-gpu`, `virtio-input`, and `virtio-console`,
//! with byte-accurate config space access (`1/2/4/8` byte reads/writes).

pub mod blk;
pub mod console;
pub mod gpu;
pub mod input;
pub mod queue;
pub mod vsock;

use crate::memory::GuestMemory;
pub use queue::VirtQueue;

pub const VIRTIO_MMIO_MAGIC: u32 = 0x7472_6976; // "virt"
pub const VIRTIO_MMIO_VERSION: u32 = 2;
pub const VIRTIO_VENDOR_ID: u32 = 0x554D_4551;

// Standard VirtIO Device IDs.
pub const DEVICE_ID_BLK: u32 = 2;
pub const DEVICE_ID_CONSOLE: u32 = 3;
pub const DEVICE_ID_GPU: u32 = 16;
pub const DEVICE_ID_INPUT: u32 = 18;
pub const DEVICE_ID_VSOCK: u32 = 19;

// VirtIO-MMIO v2 register offsets.
const REG_MAGIC: u64 = 0x000;
const REG_VERSION: u64 = 0x004;
const REG_DEVICE_ID: u64 = 0x008;
const REG_VENDOR_ID: u64 = 0x00C;
const REG_DEVICE_FEATURES: u64 = 0x010;
const REG_DEVICE_FEATURES_SEL: u64 = 0x014;
const REG_DRIVER_FEATURES: u64 = 0x020;
const REG_DRIVER_FEATURES_SEL: u64 = 0x024;
const REG_QUEUE_SEL: u64 = 0x030;
const REG_QUEUE_NUM_MAX: u64 = 0x034;
const REG_QUEUE_NUM: u64 = 0x038;
const REG_QUEUE_READY: u64 = 0x044;
const REG_QUEUE_NOTIFY: u64 = 0x050;
const REG_INTERRUPT_STATUS: u64 = 0x060;
const REG_INTERRUPT_ACK: u64 = 0x064;
const REG_STATUS: u64 = 0x070;
const REG_QUEUE_DESC_LOW: u64 = 0x080;
const REG_QUEUE_DESC_HIGH: u64 = 0x084;
const REG_QUEUE_AVAIL_LOW: u64 = 0x090;
const REG_QUEUE_AVAIL_HIGH: u64 = 0x094;
const REG_QUEUE_USED_LOW: u64 = 0x0A0;
const REG_QUEUE_USED_HIGH: u64 = 0x0A4;
const REG_CONFIG_GENERATION: u64 = 0x0FC;
const REG_CONFIG_BASE: u64 = 0x100;

/// Trait implemented by concrete VirtIO devices (`blk`, `console`, `gpu`, `input`).
pub trait VirtioDevice: Send {
    fn device_id(&self) -> u32;
    fn features(&self) -> u64;
    fn read_config_bytes(&self, offset: u64, out: &mut [u8]);
    fn write_config_bytes(&mut self, _offset: u64, _data: &[u8]) {}
    /// Process newly available buffers on `queue_idx`. Returns true if any used buffer was pushed.
    fn queue_notify(
        &mut self,
        queue_idx: usize,
        queue: &mut VirtQueue,
        mem: &mut GuestMemory,
    ) -> bool;
}

/// Generic VirtIO-MMIO v2 transport wrapping any [`VirtioDevice`].
pub struct VirtioMmio<D: VirtioDevice> {
    pub device: D,
    device_features_sel: u32,
    driver_features_sel: u32,
    driver_features: u64,
    queue_sel: usize,
    queues: Vec<VirtQueue>,
    interrupt_status: u32,
    status: u32,
}

impl<D: VirtioDevice> VirtioMmio<D> {
    pub fn new(device: D, num_queues: usize) -> Self {
        Self {
            device,
            device_features_sel: 0,
            driver_features_sel: 0,
            driver_features: 0,
            queue_sel: 0,
            queues: (0..num_queues).map(|_| VirtQueue::new(256)).collect(),
            interrupt_status: 0,
            status: 0,
        }
    }

    pub fn read_bytes(&self, offset: u64, out: &mut [u8]) {
        if offset >= REG_CONFIG_BASE {
            self.device.read_config_bytes(offset - REG_CONFIG_BASE, out);
            return;
        }
        let val = self.read(offset).to_le_bytes();
        let n = out.len().min(4);
        out[..n].copy_from_slice(&val[..n]);
    }

    pub fn write_bytes(&mut self, offset: u64, data: &[u8], mem: &mut GuestMemory) -> bool {
        if offset >= REG_CONFIG_BASE {
            self.device
                .write_config_bytes(offset - REG_CONFIG_BASE, data);
            return false;
        }
        let mut raw = [0u8; 4];
        let n = data.len().min(4);
        raw[..n].copy_from_slice(&data[..n]);
        self.write(offset, u32::from_le_bytes(raw), mem)
    }

    pub fn read(&self, offset: u64) -> u32 {
        if offset >= REG_CONFIG_BASE {
            let mut buf = [0u8; 4];
            self.device
                .read_config_bytes(offset - REG_CONFIG_BASE, &mut buf);
            return u32::from_le_bytes(buf);
        }
        match offset {
            REG_MAGIC => VIRTIO_MMIO_MAGIC,
            REG_VERSION => VIRTIO_MMIO_VERSION,
            REG_DEVICE_ID => self.device.device_id(),
            REG_VENDOR_ID => VIRTIO_VENDOR_ID,
            REG_DEVICE_FEATURES => {
                let feats = self.device.features() | (1u64 << 32); // VIRTIO_F_VERSION_1
                if self.device_features_sel == 0 {
                    feats as u32
                } else {
                    (feats >> 32) as u32
                }
            }
            REG_QUEUE_NUM_MAX => self
                .queues
                .get(self.queue_sel)
                .map_or(0, |q| q.max_size as u32),
            REG_QUEUE_READY => self
                .queues
                .get(self.queue_sel)
                .map_or(0, |q| u32::from(q.ready)),
            REG_INTERRUPT_STATUS => self.interrupt_status,
            REG_STATUS => self.status,
            REG_CONFIG_GENERATION => 0,
            _ => 0,
        }
    }

    /// Write a 32-bit transport register; returns true if the device raised a new IRQ.
    pub fn write(&mut self, offset: u64, val: u32, mem: &mut GuestMemory) -> bool {
        if offset >= REG_CONFIG_BASE {
            self.device
                .write_config_bytes(offset - REG_CONFIG_BASE, &val.to_le_bytes());
            return false;
        }
        match offset {
            REG_DEVICE_FEATURES_SEL => self.device_features_sel = val,
            REG_DRIVER_FEATURES => {
                if self.driver_features_sel == 0 {
                    self.driver_features =
                        (self.driver_features & 0xFFFF_FFFF_0000_0000) | (val as u64);
                } else {
                    self.driver_features =
                        (self.driver_features & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            REG_DRIVER_FEATURES_SEL => self.driver_features_sel = val,
            REG_QUEUE_SEL => self.queue_sel = val as usize,
            REG_QUEUE_NUM => {
                if let Some(q) = self.queues.get_mut(self.queue_sel)
                    && val <= q.max_size as u32
                    && (val == 0 || val.is_power_of_two())
                {
                    q.size = val as u16;
                }
            }
            REG_QUEUE_READY => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    if val != 0 {
                        if q.size == 0 {
                            q.size = q.max_size;
                        }
                        q.ready = q.size > 0 && q.size.is_power_of_two();
                    } else {
                        q.ready = false;
                    }
                }
            }
            REG_QUEUE_NOTIFY => {
                let idx = val as usize;
                if let Some(q) = self.queues.get_mut(idx)
                    && q.ready
                    && self.device.queue_notify(idx, q, mem)
                {
                    self.interrupt_status |= 1;
                    return true;
                }
            }
            REG_INTERRUPT_ACK => self.interrupt_status &= !val,
            REG_STATUS => {
                self.status = val;
                if val == 0 {
                    self.device_features_sel = 0;
                    self.driver_features_sel = 0;
                    self.driver_features = 0;
                    self.queue_sel = 0;
                    self.interrupt_status = 0;
                    for q in &mut self.queues {
                        q.reset();
                    }
                }
            }
            REG_QUEUE_DESC_LOW => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.desc_addr = (q.desc_addr & 0xFFFF_FFFF_0000_0000) | (val as u64);
                }
            }
            REG_QUEUE_DESC_HIGH => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.desc_addr = (q.desc_addr & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            REG_QUEUE_AVAIL_LOW => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.avail_addr = (q.avail_addr & 0xFFFF_FFFF_0000_0000) | (val as u64);
                }
            }
            REG_QUEUE_AVAIL_HIGH => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.avail_addr = (q.avail_addr & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            REG_QUEUE_USED_LOW => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.used_addr = (q.used_addr & 0xFFFF_FFFF_0000_0000) | (val as u64);
                }
            }
            REG_QUEUE_USED_HIGH => {
                if let Some(q) = self.queues.get_mut(self.queue_sel) {
                    q.used_addr = (q.used_addr & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            _ => {}
        }
        false
    }

    /// Proactively pump queue `queue_idx` (e.g., when host pushes new input/console events).
    /// Returns true if buffers were completed and an IRQ should be injected.
    #[allow(dead_code)]
    pub fn pump_queue(&mut self, queue_idx: usize, mem: &mut GuestMemory) -> bool {
        if let Some(q) = self.queues.get_mut(queue_idx)
            && q.ready
            && self.device.queue_notify(queue_idx, q, mem)
        {
            self.interrupt_status |= 1;
            return true;
        }
        false
    }
}
