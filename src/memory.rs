//! Page-aligned guest physical memory backed by Win32 `VirtualAlloc`.
//!
//! Guest physical address space layout:
//! - `0x0000_0000 .. ram_size`   : Main guest RAM (mapped RWX into WHPX)
//! - `0xD000_0000 .. 0xD000_4000`: VirtIO-MMIO device slots (4 × 4 KiB: blk, gpu, input, console)
//! - `0xE000_0000 .. +fb_size`   : Direct shared linear RGBA framebuffer (zero-copy to D3D11 upload)

use std::ptr::NonNull;
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

pub const PAGE_SIZE: usize = 4096;

/// Base guest physical address for VirtIO-MMIO devices (4 KiB per device).
pub const VIRTIO_MMIO_BASE: u64 = 0xD000_0000;
pub const VIRTIO_MMIO_STRIDE: u64 = 0x1000;

/// Base guest physical address for the shared 32-bit RGBA linear framebuffer.
pub const FRAMEBUFFER_GPA: u64 = 0xE000_0000;

/// Owned page-aligned memory region suitable for `WHvMapGpaRange`.
pub struct GuestMemory {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: GuestMemory owns an exclusive VirtualAlloc region; concurrent guest/host
// access is synchronized via atomic fences or explicit frame swap barriers.
unsafe impl Send for GuestMemory {}
unsafe impl Sync for GuestMemory {}

impl GuestMemory {
    /// Allocate `size` bytes (rounded up to 4 KiB page boundary), zero-initialized by Windows.
    pub fn new(size: usize) -> Result<Self, String> {
        let aligned = size.max(PAGE_SIZE).div_ceil(PAGE_SIZE) * PAGE_SIZE;
        // SAFETY: VirtualAlloc with null address reserves and commits fresh zeroed pages.
        let raw = unsafe { VirtualAlloc(None, aligned, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        let ptr = NonNull::new(raw.cast::<u8>())
            .ok_or_else(|| format!("VirtualAlloc({aligned} bytes) failed"))?;
        Ok(Self { ptr, len: aligned })
    }

    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    #[allow(dead_code)]
    #[inline]
    pub fn as_mut_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[allow(dead_code)]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `ptr` is valid for `len` bytes for the lifetime of `self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` is valid and exclusively borrowed.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    pub fn write_bytes(&mut self, gpa: u64, data: &[u8]) -> Result<(), String> {
        let off = usize::try_from(gpa).map_err(|_| "GPA overflow".to_string())?;
        let end = off
            .checked_add(data.len())
            .ok_or_else(|| "GPA range overflow".to_string())?;
        if end > self.len {
            return Err(format!(
                "write {gpa:#x}..{end:#x} exceeds guest memory ({:#x})",
                self.len
            ));
        }
        self.as_mut_slice()[off..end].copy_from_slice(data);
        Ok(())
    }

    pub fn read_bytes(&self, gpa: u64, out: &mut [u8]) -> Result<(), String> {
        let off = usize::try_from(gpa).map_err(|_| "GPA overflow".to_string())?;
        let end = off
            .checked_add(out.len())
            .ok_or_else(|| "GPA range overflow".to_string())?;
        if end > self.len {
            return Err(format!(
                "read {gpa:#x}..{end:#x} exceeds guest memory ({:#x})",
                self.len
            ));
        }
        out.copy_from_slice(&self.as_slice()[off..end]);
        Ok(())
    }

    pub fn write_u64(&mut self, gpa: u64, val: u64) -> Result<(), String> {
        self.write_bytes(gpa, &val.to_le_bytes())
    }

    pub fn write_u32(&mut self, gpa: u64, val: u32) -> Result<(), String> {
        self.write_bytes(gpa, &val.to_le_bytes())
    }

    pub fn write_u16(&mut self, gpa: u64, val: u16) -> Result<(), String> {
        self.write_bytes(gpa, &val.to_le_bytes())
    }

    pub fn read_u32(&self, gpa: u64) -> Result<u32, String> {
        let mut buf = [0u8; 4];
        self.read_bytes(gpa, &mut buf)?;
        Ok(u32::from_le_bytes(buf))
    }

    pub fn read_u16(&self, gpa: u64) -> Result<u16, String> {
        let mut buf = [0u8; 2];
        self.read_bytes(gpa, &mut buf)?;
        Ok(u16::from_le_bytes(buf))
    }

    pub fn read_u64(&self, gpa: u64) -> Result<u64, String> {
        let mut buf = [0u8; 8];
        self.read_bytes(gpa, &mut buf)?;
        Ok(u64::from_le_bytes(buf))
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        // SAFETY: `ptr` was allocated with `VirtualAlloc` and is freed once here.
        unsafe {
            let _ = VirtualFree(self.ptr.as_ptr().cast(), 0, MEM_RELEASE);
        }
    }
}
