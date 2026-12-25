//! VirtIO-BLK (`DeviceID = 2`) scatter-gather disk backend for Android
//! `system.img`, `vendor.img`, and `userdata.img` supporting arbitrary
//! multi-descriptor chains, `IN`/`OUT`/`FLUSH`/`GET_ID`.

use super::{DEVICE_ID_BLK, VirtQueue, VirtioDevice};
use crate::memory::GuestMemory;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const SECTOR_SIZE: u64 = 512;

const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_T_FLUSH: u32 = 4;
const VIRTIO_BLK_T_GET_ID: u32 = 8;

const VIRTIO_BLK_S_OK: u8 = 0;
const VIRTIO_BLK_S_IOERR: u8 = 1;
const VIRTIO_BLK_S_UNSUPP: u8 = 2;

const VIRTIO_BLK_F_SEG_MAX: u64 = 1 << 2;
const VIRTIO_BLK_F_RO: u64 = 1 << 5;
const VIRTIO_BLK_F_BLK_SIZE: u64 = 1 << 6;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;

pub struct VirtioBlk {
    file: Option<File>,
    capacity_sectors: u64,
    read_only: bool,
    serial_id: [u8; 20],
}

impl VirtioBlk {
    pub fn empty() -> Self {
        let mut serial_id = [0u8; 20];
        serial_id[..12].copy_from_slice(b"DROIDVM-NONE");
        Self {
            file: None,
            capacity_sectors: 0,
            read_only: true,
            serial_id,
        }
    }

    pub fn open(path: &Path, read_only: bool, label: &str) -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(!read_only)
            .open(path)
            .map_err(|e| format!("Failed to open disk image {}: {e}", path.display()))?;
        let len = file
            .metadata()
            .map_err(|e| format!("metadata failed: {e}"))?
            .len();
        let mut serial_id = [0u8; 20];
        let src = label.as_bytes();
        let n = src.len().min(20);
        serial_id[..n].copy_from_slice(&src[..n]);
        Ok(Self {
            file: Some(file),
            capacity_sectors: len / SECTOR_SIZE,
            read_only,
            serial_id,
        })
    }

    fn build_config_space(&self) -> [u8; 32] {
        let mut cfg = [0u8; 32];
        // 0..8: capacity (in 512-byte sectors)
        cfg[0..8].copy_from_slice(&self.capacity_sectors.to_le_bytes());
        // 8..12: size_max
        cfg[8..12].copy_from_slice(&0u32.to_le_bytes());
        // 12..16: seg_max = 126
        cfg[12..16].copy_from_slice(&126u32.to_le_bytes());
        // 20..24: blk_size = 512
        cfg[20..24].copy_from_slice(&512u32.to_le_bytes());
        cfg
    }
}

impl VirtioDevice for VirtioBlk {
    fn device_id(&self) -> u32 {
        DEVICE_ID_BLK
    }

    fn features(&self) -> u64 {
        let mut f = VIRTIO_BLK_F_SEG_MAX | VIRTIO_BLK_F_BLK_SIZE | VIRTIO_BLK_F_FLUSH;
        if self.read_only {
            f |= VIRTIO_BLK_F_RO;
        }
        f
    }

    fn read_config_bytes(&self, offset: u64, out: &mut [u8]) {
        let cfg = self.build_config_space();
        let off = offset as usize;
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = cfg.get(off + i).copied().unwrap_or(0);
        }
    }

    fn queue_notify(
        &mut self,
        _queue_idx: usize,
        queue: &mut VirtQueue,
        mem: &mut GuestMemory,
    ) -> bool {
        let mut completed = false;
        while let Some(head) = queue.pop_avail(mem) {
            let written = self.process_chain(head, queue, mem);
            queue.push_used(head, written, mem);
            completed = true;
        }
        completed
    }
}

impl VirtioBlk {
    fn process_chain(&mut self, head: u16, queue: &VirtQueue, mem: &mut GuestMemory) -> u32 {
        let chain = queue.read_chain(head, mem);
        if chain.len() < 2 {
            return 0;
        }
        // First descriptor: 16-byte virtio_blk_outhdr (type: u32, reserved: u32, sector: u64).
        let hdr_desc = chain[0];
        if hdr_desc.len < 16 {
            return 0;
        }
        let (Ok(req_type), Ok(sector)) = (
            mem.read_u32(hdr_desc.addr),
            mem.read_u64(hdr_desc.addr + 8),
        ) else {
            return 0;
        };

        // Last descriptor: 1-byte device-writable status byte.
        let status_desc = *chain.last().unwrap();
        let data_descs = &chain[1..chain.len() - 1];

        let mut status = VIRTIO_BLK_S_IOERR;
        let mut bytes_written = 1u32;

        match req_type {
            VIRTIO_BLK_T_IN => {
                if let Some(ref mut file) = self.file {
                    let byte_off = sector.saturating_mul(SECTOR_SIZE);
                    if file.seek(SeekFrom::Start(byte_off)).is_ok() {
                        let mut ok = true;
                        let mut total = 0u32;
                        for d in data_descs {
                            let mut buf = vec![0u8; d.len as usize];
                            if file.read_exact(&mut buf).is_err()
                                || mem.write_bytes(d.addr, &buf).is_err()
                            {
                                ok = false;
                                break;
                            }
                            total = total.saturating_add(d.len);
                        }
                        if ok {
                            status = VIRTIO_BLK_S_OK;
                            bytes_written = total.saturating_add(1);
                        }
                    }
                }
            }
            VIRTIO_BLK_T_OUT => {
                if self.read_only {
                    status = VIRTIO_BLK_S_IOERR;
                } else if let Some(ref mut file) = self.file {
                    let byte_off = sector.saturating_mul(SECTOR_SIZE);
                    if file.seek(SeekFrom::Start(byte_off)).is_ok() {
                        let mut ok = true;
                        for d in data_descs {
                            let mut buf = vec![0u8; d.len as usize];
                            if mem.read_bytes(d.addr, &mut buf).is_err()
                                || file.write_all(&buf).is_err()
                            {
                                ok = false;
                                break;
                            }
                        }
                        if ok {
                            status = VIRTIO_BLK_S_OK;
                        }
                    }
                }
            }
            VIRTIO_BLK_T_FLUSH => {
                if let Some(ref mut file) = self.file {
                    if file.flush().is_ok() {
                        status = VIRTIO_BLK_S_OK;
                    }
                } else {
                    status = VIRTIO_BLK_S_OK;
                }
            }
            VIRTIO_BLK_T_GET_ID => {
                if let Some(d) = data_descs.first() {
                    let n = (d.len as usize).min(self.serial_id.len());
                    if mem.write_bytes(d.addr, &self.serial_id[..n]).is_ok() {
                        status = VIRTIO_BLK_S_OK;
                        bytes_written = (n as u32) + 1;
                    }
                }
            }
            _ => {
                status = VIRTIO_BLK_S_UNSUPP;
            }
        }

        let _ = mem.write_bytes(status_desc.addr, &[status]);
        bytes_written
    }
}
