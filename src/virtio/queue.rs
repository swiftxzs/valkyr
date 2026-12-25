//! Spec-compliant Split Virtqueue (`vring`) descriptor chain walker supporting
//! scatter-gather (`VIRTQ_DESC_F_NEXT`), device-writable (`VIRTQ_DESC_F_WRITE`),
//! and indirect descriptor tables (`VIRTQ_DESC_F_INDIRECT`).

use crate::memory::GuestMemory;
use std::sync::atomic::{Ordering, fence};

pub const VIRTQ_DESC_F_NEXT: u16 = 1;
pub const VIRTQ_DESC_F_WRITE: u16 = 2;
pub const VIRTQ_DESC_F_INDIRECT: u16 = 4;

const MAX_VIRTIO_READABLE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct Descriptor {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

impl Descriptor {
    #[inline]
    pub fn is_write_only(&self) -> bool {
        (self.flags & VIRTQ_DESC_F_WRITE) != 0
    }

    #[inline]
    pub fn has_next(&self) -> bool {
        (self.flags & VIRTQ_DESC_F_NEXT) != 0
    }

    #[inline]
    pub fn is_indirect(&self) -> bool {
        (self.flags & VIRTQ_DESC_F_INDIRECT) != 0
    }
}

/// Split VirtQueue state tracked per queue.
#[derive(Debug, Default, Clone)]
pub struct VirtQueue {
    pub max_size: u16,
    pub size: u16,
    pub ready: bool,
    pub desc_addr: u64,
    pub avail_addr: u64,
    pub used_addr: u64,
    pub last_avail_idx: u16,
    pub next_used_idx: u16,
}

impl VirtQueue {
    pub fn new(max_size: u16) -> Self {
        Self {
            max_size,
            ..Default::default()
        }
    }

    pub fn reset(&mut self) {
        self.size = 0;
        self.ready = false;
        self.desc_addr = 0;
        self.avail_addr = 0;
        self.used_addr = 0;
        self.last_avail_idx = 0;
        self.next_used_idx = 0;
    }

    /// Pop the next available descriptor head index from the guest's `avail` ring.
    pub fn pop_avail(&mut self, mem: &GuestMemory) -> Option<u16> {
        if !self.ready || self.size == 0 || !self.size.is_power_of_two() {
            return None;
        }
        fence(Ordering::Acquire);
        let avail_idx_gpa = self.avail_addr.checked_add(2)?;
        let avail_idx = mem.read_u16(avail_idx_gpa).ok()?;
        if self.last_avail_idx == avail_idx {
            return None;
        }
        let slot = (self.last_avail_idx % self.size) as u64;
        let ring_gpa = self.avail_addr.checked_add(4)?.checked_add(slot * 2)?;
        let head = mem.read_u16(ring_gpa).ok()?;
        self.last_avail_idx = self.last_avail_idx.wrapping_add(1);
        if head >= self.size {
            return None;
        }
        Some(head)
    }

    /// Walk the full descriptor chain starting at `head` (expanding indirect tables).
    pub fn read_chain(&self, head: u16, mem: &GuestMemory) -> Vec<Descriptor> {
        let mut out = Vec::with_capacity(8);
        if self.size == 0 || head >= self.size {
            return out;
        }
        let mut idx = head;
        let mut guard = 0usize;
        let max_steps = (self.size as usize).clamp(16, 1024);

        while guard < max_steps && idx < self.size && out.len() < 1024 {
            guard += 1;
            let Some(d) = read_desc_at(self.desc_addr, idx, mem) else {
                break;
            };
            if d.is_indirect() {
                let raw_count = (d.len / 16) as usize;
                let count = raw_count.min(1024);
                let mut i_idx = 0usize;
                let mut i_guard = 0usize;
                while i_idx < count && i_guard < 1024 && out.len() < 1024 {
                    i_guard += 1;
                    let Ok(i_u16) = u16::try_from(i_idx) else {
                        break;
                    };
                    let Some(id) = read_desc_at(d.addr, i_u16, mem) else {
                        break;
                    };
                    out.push(id);
                    if id.has_next() {
                        i_idx = id.next as usize;
                    } else {
                        break;
                    }
                }
            } else {
                out.push(d);
            }
            if d.has_next() {
                idx = d.next;
            } else {
                break;
            }
        }
        out
    }

    /// Push `(head, written_len)` into the guest's `used` ring with release barrier.
    pub fn push_used(&mut self, head: u16, written: u32, mem: &mut GuestMemory) {
        if !self.ready || self.size == 0 || !self.size.is_power_of_two() {
            return;
        }
        let slot = (self.next_used_idx % self.size) as u64;
        let Some(entry_gpa) = self.used_addr.checked_add(4).and_then(|a| a.checked_add(slot * 8)) else {
            return;
        };
        let Some(entry_len_gpa) = entry_gpa.checked_add(4) else {
            return;
        };
        let Some(used_idx_gpa) = self.used_addr.checked_add(2) else {
            return;
        };
        if mem.write_u32(entry_gpa, head as u32).is_err()
            || mem.write_u32(entry_len_gpa, written).is_err()
        {
            return;
        }
        fence(Ordering::Release);
        self.next_used_idx = self.next_used_idx.wrapping_add(1);
        let _ = mem.write_u16(used_idx_gpa, self.next_used_idx);
    }
}

fn read_desc_at(table_gpa: u64, index: u16, mem: &GuestMemory) -> Option<Descriptor> {
    let base = table_gpa.checked_add((index as u64) * 16)?;
    let len_gpa = base.checked_add(8)?;
    let flags_gpa = base.checked_add(12)?;
    let next_gpa = base.checked_add(14)?;
    Some(Descriptor {
        addr: mem.read_u64(base).ok()?,
        len: mem.read_u32(len_gpa).ok()?,
        flags: mem.read_u16(flags_gpa).ok()?,
        next: mem.read_u16(next_gpa).ok()?,
    })
}

/// Concatenate all readable (device-read / `!VIRTQ_DESC_F_WRITE`) descriptors in `chain`,
/// bounded to `MAX_VIRTIO_READABLE_BYTES` and pre-validated against guest RAM bounds.
pub fn collect_readable(chain: &[Descriptor], mem: &GuestMemory) -> Vec<u8> {
    let mem_len = mem.len() as u64;
    let mut total = 0usize;
    for d in chain.iter().filter(|d| !d.is_write_only()) {
        let len = d.len as usize;
        if d.addr
            .checked_add(u64::from(d.len))
            .is_none_or(|end| end > mem_len)
        {
            return Vec::new();
        }
        let Some(next_total) = total.checked_add(len) else {
            return Vec::new();
        };
        if next_total > MAX_VIRTIO_READABLE_BYTES {
            return Vec::new();
        }
        total = next_total;
    }
    let mut buf = vec![0u8; total];
    let mut off = 0usize;
    for d in chain.iter().filter(|d| !d.is_write_only()) {
        let len = d.len as usize;
        if mem.read_bytes(d.addr, &mut buf[off..off + len]).is_err() {
            break;
        }
        off += len;
    }
    buf.truncate(off);
    buf
}

/// Total capacity in bytes across all writable (`VIRTQ_DESC_F_WRITE`) descriptors in `chain`.
pub fn writable_capacity(chain: &[Descriptor]) -> usize {
    chain
        .iter()
        .filter(|d| d.is_write_only())
        .fold(0usize, |acc, d| acc.saturating_add(d.len as usize))
}

/// Scatter `data` across all writable (`VIRTQ_DESC_F_WRITE`) descriptors in `chain`.
/// Returns total bytes written.
pub fn write_to_writable(chain: &[Descriptor], data: &[u8], mem: &mut GuestMemory) -> u32 {
    let mut off = 0usize;
    for d in chain.iter().filter(|d| d.is_write_only()) {
        if off >= data.len() {
            break;
        }
        let n = (d.len as usize).min(data.len() - off);
        if mem.write_bytes(d.addr, &data[off..off + n]).is_err() {
            break;
        }
        off += n;
    }
    off as u32
}
