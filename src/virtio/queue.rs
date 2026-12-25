//! Spec-compliant Split Virtqueue (`vring`) descriptor chain walker supporting
//! scatter-gather (`VIRTQ_DESC_F_NEXT`), device-writable (`VIRTQ_DESC_F_WRITE`),
//! and indirect descriptor tables (`VIRTQ_DESC_F_INDIRECT`).

use crate::memory::GuestMemory;
use std::sync::atomic::{Ordering, fence};

pub const VIRTQ_DESC_F_NEXT: u16 = 1;
pub const VIRTQ_DESC_F_WRITE: u16 = 2;
pub const VIRTQ_DESC_F_INDIRECT: u16 = 4;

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
}

impl VirtQueue {
    pub fn new(max_size: u16) -> Self {
        Self {
            max_size,
            ..Default::default()
        }
    }

    /// Pop the next available descriptor head index from the guest's `avail` ring.
    pub fn pop_avail(&mut self, mem: &GuestMemory) -> Option<u16> {
        if !self.ready || self.size == 0 {
            return None;
        }
        fence(Ordering::Acquire);
        let avail_idx = mem.read_u16(self.avail_addr + 2).ok()?;
        if self.last_avail_idx == avail_idx {
            return None;
        }
        let slot = (self.last_avail_idx % self.size) as u64;
        let head = mem.read_u16(self.avail_addr + 4 + slot * 2).ok()?;
        self.last_avail_idx = self.last_avail_idx.wrapping_add(1);
        Some(head)
    }

    /// Walk the full descriptor chain starting at `head` (expanding indirect tables).
    pub fn read_chain(&self, head: u16, mem: &GuestMemory) -> Vec<Descriptor> {
        let mut out = Vec::with_capacity(8);
        let mut idx = head;
        let mut guard = 0usize;
        let max_steps = (self.size as usize).clamp(16, 1024);

        while guard < max_steps {
            guard += 1;
            let Some(d) = read_desc_at(self.desc_addr, idx, mem) else {
                break;
            };
            if d.is_indirect() {
                let count = (d.len / 16) as u16;
                let mut i_idx = 0u16;
                let mut i_guard = 0usize;
                while i_idx < count && i_guard < 1024 {
                    i_guard += 1;
                    let Some(id) = read_desc_at(d.addr, i_idx, mem) else {
                        break;
                    };
                    out.push(id);
                    if id.has_next() {
                        i_idx = id.next;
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
    pub fn push_used(&self, head: u16, written: u32, mem: &mut GuestMemory) {
        if !self.ready || self.size == 0 {
            return;
        }
        if let Ok(used_idx) = mem.read_u16(self.used_addr + 2) {
            let slot = (used_idx % self.size) as u64;
            let entry_gpa = self.used_addr + 4 + slot * 8;
            let _ = mem.write_u32(entry_gpa, head as u32);
            let _ = mem.write_u32(entry_gpa + 4, written);
            fence(Ordering::Release);
            let _ = mem.write_u16(self.used_addr + 2, used_idx.wrapping_add(1));
        }
    }
}

fn read_desc_at(table_gpa: u64, index: u16, mem: &GuestMemory) -> Option<Descriptor> {
    let base = table_gpa.checked_add((index as u64) * 16)?;
    Some(Descriptor {
        addr: mem.read_u64(base).ok()?,
        len: mem.read_u32(base + 8).ok()?,
        flags: mem.read_u16(base + 12).ok()?,
        next: mem.read_u16(base + 14).ok()?,
    })
}

/// Concatenate all readable (device-read / `!VIRTQ_DESC_F_WRITE`) descriptors in `chain`.
pub fn collect_readable(chain: &[Descriptor], mem: &GuestMemory) -> Vec<u8> {
    let total: usize = chain
        .iter()
        .filter(|d| !d.is_write_only())
        .map(|d| d.len as usize)
        .sum();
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
