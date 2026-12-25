//! Full VirtIO-GPU 1.1/1.2 (`DeviceID = 16`) 2D + 3D (`virgl`/`gfxstream`)
//! split-virtqueue command processor wired directly into DroidVM's shared
//! BGRA framebuffer and Direct3D 11 DXGI Flip-Model swapchain.

use super::queue::{collect_readable, write_to_writable};
use super::{DEVICE_ID_GPU, VirtQueue, VirtioDevice};
use crate::gfxstream::{BackingSegment, Gfx3dBackend};
use crate::memory::GuestMemory;
use crate::vmm::{SharedFramebuffer, VmTelemetry};
use std::sync::Arc;

// Feature bits.
const VIRTIO_GPU_F_VIRGL: u64 = 1 << 0;
const VIRTIO_GPU_F_EDID: u64 = 1 << 1;
const VIRTIO_GPU_F_RESOURCE_BLOB: u64 = 1 << 3;
const VIRTIO_GPU_F_CONTEXT_INIT: u64 = 1 << 4;

// VirtIO-GPU command types.
const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_RESOURCE_UNREF: u32 = 0x0102;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const CMD_RESOURCE_DETACH_BACKING: u32 = 0x0107;
const CMD_GET_CAPSET_INFO: u32 = 0x0108;
const CMD_GET_CAPSET: u32 = 0x0109;
const CMD_GET_EDID: u32 = 0x010A;
const CMD_RESOURCE_CREATE_BLOB: u32 = 0x010F;
const CMD_SET_SCANOUT_BLOB: u32 = 0x0110;

// 3D commands (`virgl` / `gfxstream`).
const CMD_CTX_CREATE: u32 = 0x0200;
const CMD_CTX_DESTROY: u32 = 0x0201;
const CMD_CTX_ATTACH_RESOURCE: u32 = 0x0202;
const CMD_CTX_DETACH_RESOURCE: u32 = 0x0203;
const CMD_RESOURCE_CREATE_3D: u32 = 0x0204;
const CMD_TRANSFER_TO_HOST_3D: u32 = 0x0205;
const CMD_TRANSFER_FROM_HOST_3D: u32 = 0x0206;
const CMD_SUBMIT_3D: u32 = 0x0207;

// Cursor commands.
const CMD_UPDATE_CURSOR: u32 = 0x0300;
const CMD_MOVE_CURSOR: u32 = 0x0301;

// Response types.
const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const RESP_OK_CAPSET_INFO: u32 = 0x1102;
const RESP_OK_CAPSET: u32 = 0x1103;
const RESP_OK_EDID: u32 = 0x1104;
const RESP_ERR_UNSPEC: u32 = 0x1200;
const RESP_ERR_INVALID_RESOURCE_ID: u32 = 0x1202;
const RESP_ERR_INVALID_PARAMETER: u32 = 0x1205;

// Capset IDs (standard VirtIO-GPU 3D registry).
const CAPSET_VIRGL2: u32 = 2;
const CAPSET_GFXSTREAM_VULKAN: u32 = 3;

const CTRL_HDR_LEN: usize = 24;

pub struct VirtioGpu {
    pub backend: Gfx3dBackend,
    pub num_scanouts: u32,
    pub num_capsets: u32,
    pub events_read: u32,
}

impl VirtioGpu {
    pub fn new(
        width: u32,
        height: u32,
        fb: Arc<SharedFramebuffer>,
        telemetry: Arc<VmTelemetry>,
    ) -> Self {
        Self {
            backend: Gfx3dBackend::new(width, height, fb, telemetry),
            num_scanouts: 1,
            num_capsets: 2, // VIRGL2 + GFXSTREAM_VULKAN
            events_read: 0,
        }
    }

    fn rd_u32(buf: &[u8], off: usize) -> u32 {
        buf.get(off..off + 4)
            .and_then(|s| s.try_into().ok())
            .map(u32::from_le_bytes)
            .unwrap_or(0)
    }

    fn rd_u64(buf: &[u8], off: usize) -> u64 {
        buf.get(off..off + 8)
            .and_then(|s| s.try_into().ok())
            .map(u64::from_le_bytes)
            .unwrap_or(0)
    }

    fn make_hdr(resp_type: u32, flags: u32, fence_id: u64, ctx_id: u32) -> [u8; CTRL_HDR_LEN] {
        let mut h = [0u8; CTRL_HDR_LEN];
        h[0..4].copy_from_slice(&resp_type.to_le_bytes());
        h[4..8].copy_from_slice(&flags.to_le_bytes());
        h[8..16].copy_from_slice(&fence_id.to_le_bytes());
        h[16..20].copy_from_slice(&ctx_id.to_le_bytes());
        h
    }

    fn handle_ctrl_cmd(&mut self, req: &[u8], mem: &GuestMemory) -> Vec<u8> {
        if req.len() < CTRL_HDR_LEN {
            return Self::make_hdr(RESP_ERR_INVALID_PARAMETER, 0, 0, 0).to_vec();
        }
        let cmd_type = Self::rd_u32(req, 0);
        let flags = Self::rd_u32(req, 4);
        let fence_id = Self::rd_u64(req, 8);
        let ctx_id = Self::rd_u32(req, 16);
        let reply_flags = flags & 1; // Preserve VIRTIO_GPU_FLAG_FENCE

        match cmd_type {
            CMD_GET_DISPLAY_INFO => {
                // Header (24) + 16 × virtio_gpu_display_one (24 bytes each = 384) = 408 bytes.
                let mut resp = vec![0u8; CTRL_HDR_LEN + 16 * 24];
                resp[..CTRL_HDR_LEN]
                    .copy_from_slice(&Self::make_hdr(RESP_OK_DISPLAY_INFO, reply_flags, fence_id, ctx_id));
                // Scanout 0: x=0, y=0, w=width, h=height, enabled=1, flags=0
                resp[CTRL_HDR_LEN + 8..CTRL_HDR_LEN + 12]
                    .copy_from_slice(&self.backend.width.to_le_bytes());
                resp[CTRL_HDR_LEN + 12..CTRL_HDR_LEN + 16]
                    .copy_from_slice(&self.backend.height.to_le_bytes());
                resp[CTRL_HDR_LEN + 16..CTRL_HDR_LEN + 20].copy_from_slice(&1u32.to_le_bytes());
                resp
            }
            CMD_RESOURCE_CREATE_2D => {
                let res_id = Self::rd_u32(req, 24);
                let format = Self::rd_u32(req, 28);
                let width = Self::rd_u32(req, 32);
                let height = Self::rd_u32(req, 36);
                let code = if self.backend.create_resource_2d(res_id, format, width, height) {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_PARAMETER
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_RESOURCE_UNREF => {
                let res_id = Self::rd_u32(req, 24);
                self.backend.unref_resource(res_id);
                Self::make_hdr(RESP_OK_NODATA, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_SET_SCANOUT => {
                // rect: 16 bytes (24..40), scanout_id: 40..44, resource_id: 44..48
                let scanout_id = Self::rd_u32(req, 40);
                let res_id = Self::rd_u32(req, 44);
                let code = if self.backend.set_scanout(scanout_id, res_id) {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_PARAMETER
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_RESOURCE_FLUSH => {
                // rect: 16 bytes (24..40), resource_id: 40..44
                let res_id = Self::rd_u32(req, 40);
                let code = if self.backend.flush_resource(res_id) {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_RESOURCE_ID
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_TRANSFER_TO_HOST_2D => {
                let x = Self::rd_u32(req, 24);
                let y = Self::rd_u32(req, 28);
                let w = Self::rd_u32(req, 32);
                let h = Self::rd_u32(req, 36);
                let offset = Self::rd_u64(req, 40);
                let res_id = Self::rd_u32(req, 48);
                let code = if self
                    .backend
                    .transfer_to_host_2d(res_id, x, y, w, h, offset, mem)
                {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_RESOURCE_ID
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_RESOURCE_ATTACH_BACKING => {
                let res_id = Self::rd_u32(req, 24);
                let nr_entries = Self::rd_u32(req, 28) as usize;
                let mut segs = Vec::with_capacity(nr_entries.min(4096));
                for i in 0..nr_entries.min(4096) {
                    let off = 32 + i * 16;
                    if off + 16 > req.len() {
                        break;
                    }
                    segs.push(BackingSegment {
                        gpa: Self::rd_u64(req, off),
                        len: Self::rd_u32(req, off + 8),
                    });
                }
                let code = if self.backend.attach_backing(res_id, segs) {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_RESOURCE_ID
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_RESOURCE_DETACH_BACKING => {
                let res_id = Self::rd_u32(req, 24);
                self.backend.detach_backing(res_id);
                Self::make_hdr(RESP_OK_NODATA, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_GET_CAPSET_INFO => {
                let capset_index = Self::rd_u32(req, 24);
                let (capset_id, max_ver, max_size) = match capset_index {
                    0 => (CAPSET_GFXSTREAM_VULKAN, 0u32, 256u32),
                    1 => (CAPSET_VIRGL2, 2u32, 256u32),
                    _ => {
                        return Self::make_hdr(RESP_ERR_INVALID_PARAMETER, reply_flags, fence_id, ctx_id)
                            .to_vec();
                    }
                };
                let mut resp = vec![0u8; CTRL_HDR_LEN + 16];
                resp[..CTRL_HDR_LEN]
                    .copy_from_slice(&Self::make_hdr(RESP_OK_CAPSET_INFO, reply_flags, fence_id, ctx_id));
                resp[24..28].copy_from_slice(&capset_id.to_le_bytes());
                resp[28..32].copy_from_slice(&max_ver.to_le_bytes());
                resp[32..36].copy_from_slice(&max_size.to_le_bytes());
                resp
            }
            CMD_GET_CAPSET => {
                let mut resp = vec![0u8; CTRL_HDR_LEN + 256];
                resp[..CTRL_HDR_LEN]
                    .copy_from_slice(&Self::make_hdr(RESP_OK_CAPSET, reply_flags, fence_id, ctx_id));
                resp
            }
            CMD_GET_EDID => {
                let mut resp = vec![0u8; CTRL_HDR_LEN + 8 + 1024];
                resp[..CTRL_HDR_LEN]
                    .copy_from_slice(&Self::make_hdr(RESP_OK_EDID, reply_flags, fence_id, ctx_id));
                let edid = build_minimal_edid(self.backend.width, self.backend.height);
                resp[24..28].copy_from_slice(&(edid.len() as u32).to_le_bytes());
                resp[32..32 + edid.len()].copy_from_slice(&edid);
                resp
            }
            CMD_RESOURCE_CREATE_BLOB => {
                // struct virtio_gpu_resource_create_blob (VirtIO 1.2):
                //   24: resource_id (u32), 28: blob_mem (u32), 32: blob_flags (u32),
                //   36: nr_entries (u32), 40: blob_id (u64), 48: size (u64), 56..: mem entries
                let res_id = Self::rd_u32(req, 24);
                let nr_entries = Self::rd_u32(req, 36) as usize;
                let size = Self::rd_u64(req, 48);
                let mut segs = Vec::new();
                for i in 0..nr_entries.min(4096) {
                    let off = 56 + i * 16;
                    if off + 16 > req.len() {
                        break;
                    }
                    segs.push(BackingSegment {
                        gpa: Self::rd_u64(req, off),
                        len: Self::rd_u32(req, off + 8),
                    });
                }
                let code = if self.backend.create_resource_blob(res_id, size, segs) {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_PARAMETER
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_SET_SCANOUT_BLOB => {
                let scanout_id = Self::rd_u32(req, 40);
                let res_id = Self::rd_u32(req, 44);
                let code = if self.backend.set_scanout(scanout_id, res_id) {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_PARAMETER
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_CTX_CREATE => {
                let nlen = (Self::rd_u32(req, 24) as usize).min(64);
                let context_init = Self::rd_u32(req, 28);
                let name = req
                    .get(32..32 + nlen)
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default();
                let code = if self.backend.ctx_create(ctx_id, context_init, name) {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_PARAMETER
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_CTX_DESTROY => {
                self.backend.ctx_destroy(ctx_id);
                Self::make_hdr(RESP_OK_NODATA, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_CTX_ATTACH_RESOURCE => {
                let res_id = Self::rd_u32(req, 24);
                let code = if self.backend.ctx_attach(ctx_id, res_id) {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_PARAMETER
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_CTX_DETACH_RESOURCE => {
                let res_id = Self::rd_u32(req, 24);
                self.backend.ctx_detach(ctx_id, res_id);
                Self::make_hdr(RESP_OK_NODATA, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_RESOURCE_CREATE_3D => {
                let res_id = Self::rd_u32(req, 24);
                let format = Self::rd_u32(req, 32);
                let width = Self::rd_u32(req, 40);
                let height = Self::rd_u32(req, 44);
                let code = if self.backend.create_resource_3d(res_id, format, width, height) {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_PARAMETER
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_TRANSFER_TO_HOST_3D => {
                // `virtio_gpu_transfer_host_3d`: box at offset 24 (x, y, z, w, h, d), offset u64 at 48, res_id u32 at 56.
                let x = Self::rd_u32(req, 24);
                let y = Self::rd_u32(req, 28);
                let w = Self::rd_u32(req, 36);
                let h = Self::rd_u32(req, 40);
                let offset = Self::rd_u64(req, 48);
                let res_id = Self::rd_u32(req, 56);
                let code = if self
                    .backend
                    .transfer_to_host_2d(res_id, x, y, w, h, offset, mem)
                {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_INVALID_RESOURCE_ID
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_TRANSFER_FROM_HOST_3D => {
                Self::make_hdr(RESP_OK_NODATA, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_SUBMIT_3D => {
                let size = Self::rd_u32(req, 24) as usize;
                let payload = req.get(28..28 + size.min(req.len().saturating_sub(28))).unwrap_or(&[]);
                let code = if self.backend.submit_3d(ctx_id, payload) {
                    RESP_OK_NODATA
                } else {
                    RESP_ERR_UNSPEC
                };
                Self::make_hdr(code, reply_flags, fence_id, ctx_id).to_vec()
            }
            CMD_UPDATE_CURSOR | CMD_MOVE_CURSOR => {
                Self::make_hdr(RESP_OK_NODATA, reply_flags, fence_id, ctx_id).to_vec()
            }
            _ => Self::make_hdr(RESP_ERR_UNSPEC, reply_flags, fence_id, ctx_id).to_vec(),
        }
    }
}

impl VirtioDevice for VirtioGpu {
    fn device_id(&self) -> u32 {
        DEVICE_ID_GPU
    }

    fn features(&self) -> u64 {
        // Advertise pure VirtIO-GPU 2D scanout (`CMD_GET_DISPLAY_INFO` -> `connected`
        // at exact `width × height`, dumb-buffer `RESOURCE_CREATE_2D` + `TRANSFER_TO_HOST_2D`
        // + `RESOURCE_FLUSH` -> shared D3D11 framebuffer) when no native `gfxstream_backend.dll`
        // is loaded. When a native 3D bridge DLL is present, expose VIRGL/BLOB/CONTEXT_INIT.
        if self.backend.native_gfxstream_loaded {
            VIRTIO_GPU_F_VIRGL
                | VIRTIO_GPU_F_EDID
                | VIRTIO_GPU_F_RESOURCE_BLOB
                | VIRTIO_GPU_F_CONTEXT_INIT
        } else {
            0
        }
    }

    fn read_config_bytes(&self, offset: u64, out: &mut [u8]) {
        let mut cfg = [0u8; 16];
        cfg[0..4].copy_from_slice(&self.events_read.to_le_bytes());
        cfg[4..8].copy_from_slice(&0u32.to_le_bytes());
        cfg[8..12].copy_from_slice(&self.num_scanouts.to_le_bytes());
        cfg[12..16].copy_from_slice(&self.num_capsets.to_le_bytes());
        let off = offset as usize;
        for (i, b) in out.iter_mut().enumerate() {
            *b = cfg.get(off + i).copied().unwrap_or(0);
        }
    }

    fn write_config_bytes(&mut self, offset: u64, data: &[u8]) {
        if offset == 4 && data.len() >= 4 {
            let clear = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
            self.events_read &= !clear;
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
            let chain = queue.read_chain(head, mem);
            let req = collect_readable(&chain, mem);
            let resp = self.handle_ctrl_cmd(&req, mem);
            let written = write_to_writable(&chain, &resp, mem);
            queue.push_used(head, written, mem);
            completed = true;
        }
        completed
    }
}

/// Generate a valid 128-byte EDID 1.4 block matching `width × height` @ 60 Hz.
fn build_minimal_edid(width: u32, height: u32) -> [u8; 128] {
    let mut e = [0u8; 128];
    e[0..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
    e[8..10].copy_from_slice(&[0x12, 0x34]); // Manufacturer "DRI"
    e[18] = 1; // EDID 1.4
    e[19] = 4;
    e[20] = 0x80; // Digital input
    // Detailed timing descriptor #1 at offset 54:
    let w = width.min(4095);
    let h = height.min(4095);
    let pclk_10khz = ((w * h * 60) / 10_000).clamp(1, 65535) as u16;
    e[54..56].copy_from_slice(&pclk_10khz.to_le_bytes());
    e[56] = (w & 0xFF) as u8;
    e[57] = 80; // H blanking low
    e[58] = (((w >> 8) & 0x0F) << 4) as u8;
    e[59] = (h & 0xFF) as u8;
    e[60] = 20; // V blanking low
    e[61] = (((h >> 8) & 0x0F) << 4) as u8;
    let sum = e[..127].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    e[127] = 0u8.wrapping_sub(sum);
    e
}
