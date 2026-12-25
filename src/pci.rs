//! VirtIO-PCI Modern (VirtIO 1.1+) host bridge and device transport:
//! - PCI Type-1 Configuration Space (`0xCF8` address, `0xCFC..=0xCFF` data)
//! - Intel i440FX-compatible Host Bridge at `00:00.0` (`8086:1237`)
//! - Generic `VirtioPciDevice<D: VirtioDevice>` with 64-bit BAR0 (`64 KiB`),
//!   5 VirtIO-PCI Modern Capabilities (`COMMON_CFG`, `NOTIFY_CFG`, `ISR_CFG`,
//!   `DEVICE_CFG`), read-to-clear ISR, and INTx -> IOAPIC GSI routing.

use crate::memory::GuestMemory;
use crate::virtio::{VirtQueue, VirtioDevice};

/// Base GPA for PCI BAR0 MMIO apertures (`0xC000_0000 .. 0xC100_0000`, 64 KiB per device).
pub const PCI_MMIO_BASE: u64 = 0xC000_0000;
pub const PCI_BAR0_SIZE: u64 = 0x0001_0000; // 64 KiB

// BAR0 sub-region layout advertised by VirtIO-PCI Modern capabilities.
const BAR_COMMON_OFF: u64 = 0x0000;
const BAR_NOTIFY_OFF: u64 = 0x1000;
const BAR_ISR_OFF: u64 = 0x2000;
const BAR_DEVICE_OFF: u64 = 0x3000;
const NOTIFY_OFF_MULTIPLIER: u32 = 4;

// VirtIO-PCI capability types.
const VIRTIO_PCI_CAP_COMMON_CFG: u8 = 1;
const VIRTIO_PCI_CAP_NOTIFY_CFG: u8 = 2;
const VIRTIO_PCI_CAP_ISR_CFG: u8 = 3;
const VIRTIO_PCI_CAP_DEVICE_CFG: u8 = 4;

/// PCI device trait implemented by the Host Bridge and every `VirtioPciDevice<D>`.
pub trait PciFunction: Send {
    fn dev_num(&self) -> u8;
    fn read_config(&self, reg: u8, out: &mut [u8]);
    fn write_config(&mut self, reg: u8, data: &[u8]);
    fn bar0_range(&self) -> Option<(u64, u64)> {
        None
    }
    fn read_bar0(&mut self, _offset: u64, _out: &mut [u8]) {}
    /// Write to BAR0; returns `Some(gsi)` if the device raised an interrupt.
    fn write_bar0(&mut self, _offset: u64, _data: &[u8], _mem: &mut GuestMemory) -> Option<u8> {
        None
    }
    /// Optional periodic host-side pump (e.g., `virtio-input`); returns `Some(gsi)` if IRQ raised.
    fn pump(&mut self, _mem: &mut GuestMemory) -> Option<u8> {
        None
    }
    /// Returns `Some(gsi)` while this PCI function's level-triggered INTx line (`isr_status != 0`) is asserted.
    fn pending_irq(&self) -> Option<u8> {
        None
    }
}

/// Minimal PCI Host Bridge at `00:00.0` (`8086:1237`) so Linux `pci_check_type1`
/// detects PCI Bus 0 immediately.
pub struct PciHostBridge {
    config: [u8; 256],
}

impl PciHostBridge {
    pub fn new() -> Self {
        let mut c = [0u8; 256];
        c[0x00..0x02].copy_from_slice(&0x8086u16.to_le_bytes()); // Vendor: Intel
        c[0x02..0x04].copy_from_slice(&0x1237u16.to_le_bytes()); // Device: 440FX
        c[0x04..0x06].copy_from_slice(&0x0006u16.to_le_bytes()); // Command: Mem + BusMaster
        c[0x08] = 0x02; // Revision
        c[0x0A] = 0x00; // Subclass: Host bridge
        c[0x0B] = 0x06; // Class: Bridge
        c[0x0E] = 0x00; // Header type: single-function
        Self { config: c }
    }
}

impl PciFunction for PciHostBridge {
    fn dev_num(&self) -> u8 {
        0
    }

    fn read_config(&self, reg: u8, out: &mut [u8]) {
        let start = reg as usize;
        for (i, b) in out.iter_mut().enumerate() {
            *b = self.config.get(start + i).copied().unwrap_or(0);
        }
    }

    fn write_config(&mut self, reg: u8, data: &[u8]) {
        for (i, &b) in data.iter().enumerate() {
            let off = (reg as usize) + i;
            if off == 0x04 || off == 0x05 {
                self.config[off] = b;
            }
        }
    }
}

/// Generic VirtIO-PCI Modern (`VirtIO 1.1+`) transport wrapping any [`VirtioDevice`].
pub struct VirtioPciDevice<D: VirtioDevice> {
    dev_num: u8,
    gsi: u8,
    pub device: D,
    config: [u8; 256],
    bar0_base: u64,
    bar0_sizing_lo: bool,
    bar0_sizing_hi: bool,
    // Common configuration registers
    device_feature_sel: u32,
    driver_feature_sel: u32,
    driver_features: u64,
    status: u8,
    queue_sel: u16,
    queues: Vec<VirtQueue>,
    isr_status: u8,
    has_pump: bool,
}

impl<D: VirtioDevice> VirtioPciDevice<D> {
    pub fn new(
        dev_num: u8,
        gsi: u8,
        class_code: u32,
        num_queues: usize,
        device: D,
        has_pump: bool,
    ) -> Self {
        let bar0_base = PCI_MMIO_BASE + (dev_num as u64) * PCI_BAR0_SIZE;
        let virtio_id = device.device_id() as u16;
        let pci_dev_id = 0x1040u16.wrapping_add(virtio_id);

        let mut c = [0u8; 256];
        c[0x00..0x02].copy_from_slice(&0x1AF4u16.to_le_bytes()); // Vendor: Red Hat / VirtIO
        c[0x02..0x04].copy_from_slice(&pci_dev_id.to_le_bytes()); // Modern VirtIO PCI ID
        c[0x04..0x06].copy_from_slice(&0x0006u16.to_le_bytes()); // Command: Mem + BusMaster
        c[0x06..0x08].copy_from_slice(&0x0010u16.to_le_bytes()); // Status: Capabilities List
        c[0x08] = 0x01; // Revision ID = 1 (required for VirtIO 1.0+ modern)
        c[0x09] = (class_code & 0xFF) as u8; // Prog IF
        c[0x0A] = ((class_code >> 8) & 0xFF) as u8; // Subclass
        c[0x0B] = ((class_code >> 16) & 0xFF) as u8; // Base class
        c[0x0E] = 0x00; // Header type 0
        // BAR0: 64-bit memory BAR (type bits 2..1 = 0b10 -> 0x04)
        let bar0_lo = ((bar0_base as u32) & !0xF) | 0x04;
        let bar0_hi = (bar0_base >> 32) as u32;
        c[0x10..0x14].copy_from_slice(&bar0_lo.to_le_bytes());
        c[0x14..0x18].copy_from_slice(&bar0_hi.to_le_bytes());
        // Subsystem Vendor & Device ID
        c[0x2C..0x2E].copy_from_slice(&0x1AF4u16.to_le_bytes());
        c[0x2E..0x30].copy_from_slice(&virtio_id.to_le_bytes());
        // Capabilities pointer -> 0x40
        c[0x34] = 0x40;
        // Interrupt Line (GSI) & Interrupt Pin (INTA# = 1)
        c[0x3C] = gsi;
        c[0x3D] = 1;

        // Build VirtIO-PCI Modern capability chain at 0x40..0x84:
        // 1) COMMON_CFG at 0x40 (16 bytes, next 0x50)
        write_virtio_cap(&mut c, 0x40, 0x50, 16, VIRTIO_PCI_CAP_COMMON_CFG, 0, BAR_COMMON_OFF as u32, 0x1000);
        // 2) NOTIFY_CFG at 0x50 (20 bytes, next 0x64)
        write_virtio_cap(&mut c, 0x50, 0x64, 20, VIRTIO_PCI_CAP_NOTIFY_CFG, 0, BAR_NOTIFY_OFF as u32, 0x1000);
        c[0x60..0x64].copy_from_slice(&NOTIFY_OFF_MULTIPLIER.to_le_bytes());
        // 3) ISR_CFG at 0x64 (16 bytes, next 0x74)
        write_virtio_cap(&mut c, 0x64, 0x74, 16, VIRTIO_PCI_CAP_ISR_CFG, 0, BAR_ISR_OFF as u32, 0x1000);
        // 4) DEVICE_CFG at 0x74 (16 bytes, next 0x00)
        write_virtio_cap(&mut c, 0x74, 0x00, 16, VIRTIO_PCI_CAP_DEVICE_CFG, 0, BAR_DEVICE_OFF as u32, 0x1000);

        Self {
            dev_num,
            gsi,
            device,
            config: c,
            bar0_base,
            bar0_sizing_lo: false,
            bar0_sizing_hi: false,
            device_feature_sel: 0,
            driver_feature_sel: 0,
            driver_features: 0,
            status: 0,
            queue_sel: 0,
            queues: (0..num_queues).map(|_| VirtQueue::new(256)).collect(),
            isr_status: 0,
            has_pump,
        }
    }

    #[inline]
    fn mem_space_enabled(&self) -> bool {
        (self.config[0x04] & 0x02) != 0
    }

    #[inline]
    fn intx_disabled(&self) -> bool {
        (u16::from_le_bytes([self.config[0x04], self.config[0x05]]) & (1 << 10)) != 0
    }

    fn reset_device(&mut self) {
        self.device_feature_sel = 0;
        self.driver_feature_sel = 0;
        self.driver_features = 0;
        self.queue_sel = 0;
        self.isr_status = 0;
        for q in &mut self.queues {
            q.reset();
        }
    }

    fn read_common_u32(&self, off: u64) -> u32 {
        match off {
            0x00 => self.device_feature_sel,
            0x04 => {
                let feats = self.device.features() | (1u64 << 32); // VIRTIO_F_VERSION_1
                if self.device_feature_sel == 0 {
                    feats as u32
                } else {
                    (feats >> 32) as u32
                }
            }
            0x08 => self.driver_feature_sel,
            0x0C => {
                if self.driver_feature_sel == 0 {
                    self.driver_features as u32
                } else {
                    (self.driver_features >> 32) as u32
                }
            }
            0x10 => {
                // u16 msix_config (0xFFFF) | u16 num_queues
                0xFFFFu32 | ((self.queues.len() as u32) << 16)
            }
            0x14 => {
                // u8 status | u8 config_gen | u16 queue_select
                (self.status as u32) | ((self.queue_sel as u32) << 16)
            }
            0x18 => {
                // u16 queue_size | u16 queue_msix_vector (0xFFFF)
                let qsz = self
                    .queues
                    .get(self.queue_sel as usize)
                    .map_or(0, |q| if q.size != 0 { q.size } else { q.max_size });
                (qsz as u32) | (0xFFFFu32 << 16)
            }
            0x1C => {
                // u16 queue_enable | u16 queue_notify_off (= queue_sel)
                let en = self
                    .queues
                    .get(self.queue_sel as usize)
                    .map_or(0u32, |q| u32::from(q.ready));
                en | ((self.queue_sel as u32) << 16)
            }
            0x20 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| q.desc_addr as u32),
            0x24 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| (q.desc_addr >> 32) as u32),
            0x28 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| q.avail_addr as u32),
            0x2C => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| (q.avail_addr >> 32) as u32),
            0x30 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| q.used_addr as u32),
            0x34 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| (q.used_addr >> 32) as u32),
            _ => 0,
        }
    }

    fn read_common_bytes(&self, off: u64, out: &mut [u8]) {
        let aligned = off & !3;
        let shift = ((off & 3) * 8) as u32;
        let val = self.read_common_u32(aligned) >> shift;
        let bytes = val.to_le_bytes();
        let n = out.len().min(4 - (off & 3) as usize);
        out[..n].copy_from_slice(&bytes[..n]);
        if out.len() > n {
            // Handle 8-byte reads across two adjacent dwords (e.g. queue_desc u64).
            let hi = self.read_common_u32(aligned + 4).to_le_bytes();
            let rem = (out.len() - n).min(4);
            out[n..n + rem].copy_from_slice(&hi[..rem]);
        }
    }

    fn write_common_bytes(&mut self, off: u64, data: &[u8]) {
        let read_u16 = |b: &[u8]| -> u16 {
            let mut tmp = [0u8; 2];
            tmp[..b.len().min(2)].copy_from_slice(&b[..b.len().min(2)]);
            u16::from_le_bytes(tmp)
        };
        let read_u32 = |b: &[u8]| -> u32 {
            let mut tmp = [0u8; 4];
            tmp[..b.len().min(4)].copy_from_slice(&b[..b.len().min(4)]);
            u32::from_le_bytes(tmp)
        };
        let read_u64 = |b: &[u8]| -> u64 {
            let mut tmp = [0u8; 8];
            tmp[..b.len().min(8)].copy_from_slice(&b[..b.len().min(8)]);
            u64::from_le_bytes(tmp)
        };

        match off {
            0x00 => self.device_feature_sel = read_u32(data),
            0x08 => self.driver_feature_sel = read_u32(data),
            0x0C => {
                let v = read_u32(data) as u64;
                if self.driver_feature_sel == 0 {
                    self.driver_features = (self.driver_features & 0xFFFF_FFFF_0000_0000) | v;
                } else {
                    self.driver_features =
                        (self.driver_features & 0x0000_0000_FFFF_FFFF) | (v << 32);
                }
            }
            0x14 => {
                if !data.is_empty() {
                    let v = data[0];
                    self.status = v;
                    if v == 0 {
                        self.reset_device();
                    }
                }
                // Handle 32-bit writes covering both status (0x14), config_gen (0x15),
                // and queue_select (0x16..0x18).
                if data.len() >= 4 {
                    self.queue_sel = u16::from_le_bytes([data[2], data[3]]);
                }
            }
            0x16 => self.queue_sel = read_u16(data),
            0x18 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    let sz = read_u16(data);
                    if sz == 0 || (sz <= q.max_size && sz.is_power_of_two()) {
                        q.size = sz;
                    }
                }
            }
            0x1C => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    let enable = read_u16(data) != 0;
                    if enable {
                        if q.size == 0 {
                            q.size = q.max_size;
                        }
                        q.ready = q.size > 0 && q.size.is_power_of_two();
                    } else {
                        q.ready = false;
                    }
                }
            }
            0x20 if data.len() == 8 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.desc_addr = read_u64(data);
                }
            }
            0x20 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.desc_addr =
                        (q.desc_addr & 0xFFFF_FFFF_0000_0000) | (read_u32(data) as u64);
                }
            }
            0x24 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.desc_addr =
                        (q.desc_addr & 0x0000_0000_FFFF_FFFF) | ((read_u32(data) as u64) << 32);
                }
            }
            0x28 if data.len() == 8 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.avail_addr = read_u64(data);
                }
            }
            0x28 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.avail_addr =
                        (q.avail_addr & 0xFFFF_FFFF_0000_0000) | (read_u32(data) as u64);
                }
            }
            0x2C => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.avail_addr =
                        (q.avail_addr & 0x0000_0000_FFFF_FFFF) | ((read_u32(data) as u64) << 32);
                }
            }
            0x30 if data.len() == 8 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.used_addr = read_u64(data);
                }
            }
            0x30 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.used_addr =
                        (q.used_addr & 0xFFFF_FFFF_0000_0000) | (read_u32(data) as u64);
                }
            }
            0x34 => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.used_addr =
                        (q.used_addr & 0x0000_0000_FFFF_FFFF) | ((read_u32(data) as u64) << 32);
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn write_virtio_cap(
    cfg: &mut [u8; 256],
    pos: usize,
    next: u8,
    cap_len: u8,
    cfg_type: u8,
    bar: u8,
    offset: u32,
    length: u32,
) {
    cfg[pos] = 0x09; // PCI_CAP_ID_VNDR
    cfg[pos + 1] = next;
    cfg[pos + 2] = cap_len;
    cfg[pos + 3] = cfg_type;
    cfg[pos + 4] = bar;
    cfg[pos + 8..pos + 12].copy_from_slice(&offset.to_le_bytes());
    cfg[pos + 12..pos + 16].copy_from_slice(&length.to_le_bytes());
}

impl<D: VirtioDevice> PciFunction for VirtioPciDevice<D> {
    fn dev_num(&self) -> u8 {
        self.dev_num
    }

    fn read_config(&self, reg: u8, out: &mut [u8]) {
        if reg == 0x10 && out.len() == 4 && self.bar0_sizing_lo {
            let mask = (!(PCI_BAR0_SIZE as u32 - 1)) | 0x04;
            out.copy_from_slice(&mask.to_le_bytes());
            return;
        }
        if reg == 0x14 && out.len() == 4 && self.bar0_sizing_hi {
            out.copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            return;
        }
        let start = reg as usize;
        for (i, b) in out.iter_mut().enumerate() {
            *b = self.config.get(start + i).copied().unwrap_or(0);
        }
    }

    fn write_config(&mut self, reg: u8, data: &[u8]) {
        match reg {
            0x04 | 0x05 => {
                for (i, &b) in data.iter().enumerate() {
                    let off = (reg as usize) + i;
                    if off == 0x04 || off == 0x05 {
                        self.config[off] = b;
                    }
                }
            }
            0x10 if data.len() == 4 => {
                let val = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                if val == 0xFFFF_FFFF {
                    self.bar0_sizing_lo = true;
                } else {
                    self.bar0_sizing_lo = false;
                    let aligned = (val & !(PCI_BAR0_SIZE as u32 - 1)) as u64;
                    self.bar0_base = (self.bar0_base & 0xFFFF_FFFF_0000_0000) | aligned;
                    let lo = ((self.bar0_base as u32) & !0xF) | 0x04;
                    self.config[0x10..0x14].copy_from_slice(&lo.to_le_bytes());
                }
            }
            0x14 if data.len() == 4 => {
                let val = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                if val == 0xFFFF_FFFF {
                    self.bar0_sizing_hi = true;
                } else {
                    self.bar0_sizing_hi = false;
                    self.bar0_base = (self.bar0_base & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                    let hi = (self.bar0_base >> 32) as u32;
                    self.config[0x14..0x18].copy_from_slice(&hi.to_le_bytes());
                }
            }
            0x3C if !data.is_empty() => {
                self.config[0x3C] = data[0];
            }
            _ => {}
        }
    }

    fn bar0_range(&self) -> Option<(u64, u64)> {
        if self.bar0_base == 0 || !self.mem_space_enabled() {
            return None;
        }
        let end = self.bar0_base.checked_add(PCI_BAR0_SIZE)?;
        Some((self.bar0_base, end))
    }

    fn read_bar0(&mut self, offset: u64, out: &mut [u8]) {
        if offset < BAR_NOTIFY_OFF {
            self.read_common_bytes(offset - BAR_COMMON_OFF, out);
        } else if (BAR_ISR_OFF..BAR_DEVICE_OFF).contains(&offset) {
            // Read-to-clear VirtIO-PCI ISR register.
            if !out.is_empty() {
                out[0] = self.isr_status;
                for b in &mut out[1..] {
                    *b = 0;
                }
            }
            self.isr_status = 0;
        } else if offset >= BAR_DEVICE_OFF {
            self.device.read_config_bytes(offset - BAR_DEVICE_OFF, out);
        } else {
            out.fill(0);
        }
    }

    fn write_bar0(&mut self, offset: u64, data: &[u8], mem: &mut GuestMemory) -> Option<u8> {
        if offset < BAR_NOTIFY_OFF {
            self.write_common_bytes(offset - BAR_COMMON_OFF, data);
            None
        } else if (BAR_NOTIFY_OFF..BAR_ISR_OFF).contains(&offset) {
            let q_idx = if data.len() >= 2 {
                u16::from_le_bytes([data[0], data[1]]) as usize
            } else {
                ((offset - BAR_NOTIFY_OFF) / (NOTIFY_OFF_MULTIPLIER as u64)) as usize
            };
            let mut raised = false;
            if let Some(q) = self.queues.get_mut(q_idx)
                && q.ready
                && self.device.queue_notify(q_idx, q, mem)
            {
                raised = true;
            }
            // For bidirectional devices (e.g., virtio-vsock where TX immediately enqueues RX replies),
            // flush queue 0 right away so the guest receives responses with zero timer delay.
            if self.has_pump
                && q_idx != 0
                && let Some(q0) = self.queues.get_mut(0)
                && q0.ready
                && self.device.queue_notify(0, q0, mem)
            {
                raised = true;
            }
            if raised {
                self.isr_status |= 1;
                return (!self.intx_disabled()).then_some(self.gsi);
            }
            None
        } else if offset >= BAR_DEVICE_OFF {
            self.device
                .write_config_bytes(offset - BAR_DEVICE_OFF, data);
            None
        } else {
            None
        }
    }

    fn pump(&mut self, mem: &mut GuestMemory) -> Option<u8> {
        if !self.has_pump {
            return None;
        }
        if let Some(q) = self.queues.get_mut(0)
            && q.ready
            && self.device.queue_notify(0, q, mem)
        {
            self.isr_status |= 1;
            return (!self.intx_disabled()).then_some(self.gsi);
        }
        None
    }

    fn pending_irq(&self) -> Option<u8> {
        (self.isr_status != 0 && !self.intx_disabled()).then_some(self.gsi)
    }
}

/// PCI Bus 0 Type-1 Controller (`0xCF8`/`0xCFC..=0xCFF`) + BAR0 MMIO router.
pub struct PciBus {
    config_addr: u32,
    devices: Vec<Box<dyn PciFunction>>,
}

impl PciBus {
    pub fn new() -> Self {
        let mut bus = Self {
            config_addr: 0,
            devices: Vec::with_capacity(12),
        };
        bus.add_device(Box::new(PciHostBridge::new()));
        bus
    }

    pub fn add_device(&mut self, dev: Box<dyn PciFunction>) {
        self.devices.push(dev);
    }

    pub fn read_port(&self, port: u16, size: usize) -> Option<u32> {
        match port {
            0xCF8 => Some(self.config_addr),
            0xCFC..=0xCFF => {
                if (self.config_addr & 0x8000_0000) == 0 {
                    return Some(0xFFFF_FFFF);
                }
                let bus = ((self.config_addr >> 16) & 0xFF) as u8;
                let dev = ((self.config_addr >> 11) & 0x1F) as u8;
                let func = ((self.config_addr >> 8) & 0x07) as u8;
                let reg = ((self.config_addr & 0xFC) as u8) + ((port - 0xCFC) as u8);
                if bus != 0 || func != 0 {
                    return Some(0xFFFF_FFFF);
                }
                let Some(f) = self.devices.iter().find(|d| d.dev_num() == dev) else {
                    return Some(0xFFFF_FFFF);
                };
                let mut buf = [0u8; 4];
                let n = size.clamp(1, 4);
                f.read_config(reg, &mut buf[..n]);
                Some(u32::from_le_bytes(buf))
            }
            _ => None,
        }
    }

    pub fn write_port(&mut self, port: u16, size: usize, val: u32) -> bool {
        match port {
            0xCF8 => {
                self.config_addr = val;
                true
            }
            0xCFC..=0xCFF => {
                if (self.config_addr & 0x8000_0000) == 0 {
                    return true;
                }
                let bus = ((self.config_addr >> 16) & 0xFF) as u8;
                let dev = ((self.config_addr >> 11) & 0x1F) as u8;
                let func = ((self.config_addr >> 8) & 0x07) as u8;
                let reg = ((self.config_addr & 0xFC) as u8) + ((port - 0xCFC) as u8);
                if bus == 0
                    && func == 0
                    && let Some(f) = self.devices.iter_mut().find(|d| d.dev_num() == dev)
                {
                    let bytes = val.to_le_bytes();
                    let n = size.clamp(1, 4);
                    f.write_config(reg, &bytes[..n]);
                }
                true
            }
            _ => false,
        }
    }

    pub fn handles_mmio(&self, gpa: u64) -> bool {
        self.devices
            .iter()
            .any(|dev| dev.bar0_range().is_some_and(|(s, e)| (s..e).contains(&gpa)))
    }

    pub fn read_mmio(&mut self, gpa: u64, out: &mut [u8]) -> bool {
        for dev in &mut self.devices {
            if let Some((start, end)) = dev.bar0_range()
                && (start..end).contains(&gpa)
            {
                dev.read_bar0(gpa - start, out);
                return true;
            }
        }
        false
    }

    pub fn write_mmio(&mut self, gpa: u64, data: &[u8], mem: &mut GuestMemory) -> (bool, Option<u8>) {
        for dev in &mut self.devices {
            if let Some((start, end)) = dev.bar0_range()
                && (start..end).contains(&gpa)
            {
                let gsi = dev.write_bar0(gpa - start, data, mem);
                return (true, gsi);
            }
        }
        (false, None)
    }

    pub fn pump_all(&mut self, mem: &mut GuestMemory) -> Vec<u8> {
        let mut gsis = Vec::new();
        for dev in &mut self.devices {
            if let Some(gsi) = dev.pump(mem)
                && !gsis.contains(&gsi)
            {
                gsis.push(gsi);
            }
            // Re-assert any unacknowledged level-triggered PCI INTx line (`isr_status != 0`).
            if let Some(gsi) = dev.pending_irq()
                && !gsis.contains(&gsi)
            {
                gsis.push(gsi);
            }
        }
        gsis
    }

    pub fn pending_irqs(&self) -> Vec<u8> {
        let mut gsis = Vec::new();
        for dev in &self.devices {
            if let Some(gsi) = dev.pending_irq()
                && !gsis.contains(&gsi)
            {
                gsis.push(gsi);
            }
        }
        gsis
    }
}
