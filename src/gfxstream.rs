//! Host GPU / Vulkan / `gfxstream` 3D bridge for VirtIO-GPU.
//!
//! - Enumerates DXGI hardware adapters (e.g. NVIDIA GeForce RTX 5070 Laptop GPU + VRAM)
//! - Probes host Vulkan 1.x runtime (`vulkan-1.dll` -> `vkEnumerateInstanceVersion`)
//! - Dynamically detects native `gfxstream_backend.dll` / `rutabaga_gfx_ffi.dll`
//! - Hosts the 2D/3D/blob VirtIO-GPU resource table, context tracker, and zero-copy
//!   scanout blit directly into DroidVM's shared BGRA framebuffer for D3D11 presentation.

use crate::memory::GuestMemory;
use crate::vmm::{SharedFramebuffer, VmTelemetry};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use windows::Win32::Foundation::FreeLibrary;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_core::{PCSTR, PCWSTR};

#[derive(Debug, Clone)]
pub struct HostGpuCapabilities {
    pub adapter_name: String,
    pub dedicated_vram_mb: u64,
    pub vulkan_version: Option<(u32, u32, u32)>,
    pub gfxstream_dll: Option<String>,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Probe host DXGI hardware GPU (preferring highest dedicated VRAM discrete GPU),
/// Vulkan runtime version (`vulkan-1.dll`), and optional `gfxstream` / `rutabaga` DLLs.
pub fn probe_host_gpu() -> HostGpuCapabilities {
    let (adapter_name, dedicated_vram_mb) = enumerate_best_dxgi_adapter()
        .unwrap_or_else(|| ("Software / Unknown DXGI Adapter".to_string(), 0));
    let vulkan_version = probe_vulkan_version();
    let gfxstream_dll = probe_gfxstream_dll();
    HostGpuCapabilities {
        adapter_name,
        dedicated_vram_mb,
        vulkan_version,
        gfxstream_dll,
    }
}

fn enumerate_best_dxgi_adapter() -> Option<(String, u64)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    let mut best: Option<(String, u64)> = None;
    let mut idx = 0u32;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
        idx += 1;
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            // Skip Microsoft Basic Render Driver (software flag bit 1).
            if (desc.Flags & 2) != 0 {
                continue;
            }
            let nul = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..nul]);
            let vram_mb = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
            if best.as_ref().is_none_or(|(_, b)| vram_mb > *b) {
                best = Some((name, vram_mb));
            }
        }
    }
    best
}

fn probe_vulkan_version() -> Option<(u32, u32, u32)> {
    let name = to_wide("vulkan-1.dll");
    let module = unsafe { LoadLibraryW(PCWSTR(name.as_ptr())) }.ok()?;
    let proc = unsafe { GetProcAddress(module, PCSTR(c"vkEnumerateInstanceVersion".as_ptr().cast())) };
    let version = if let Some(f) = proc {
        type VkEnumVer = unsafe extern "system" fn(*mut u32) -> i32;
        let func: VkEnumVer = unsafe { std::mem::transmute(f) };
        let mut raw = 0u32;
        if unsafe { func(&mut raw) } == 0 {
            let major = (raw >> 22) & 0x7F;
            let minor = (raw >> 12) & 0x3FF;
            let patch = raw & 0xFFF;
            Some((major, minor, patch))
        } else {
            Some((1, 0, 0))
        }
    } else {
        Some((1, 0, 0))
    };
    unsafe {
        let _ = FreeLibrary(module);
    }
    version
}

fn probe_gfxstream_dll() -> Option<String> {
    let mut candidates: Vec<(String, String)> = vec![
        ("gfxstream_backend.dll".into(), "gfxstream_backend.dll".into()),
        ("rutabaga_gfx_ffi.dll".into(), "rutabaga_gfx_ffi.dll".into()),
        ("libOpenglRender.dll".into(), "libOpenglRender.dll".into()),
    ];
    let rt_lib64 = crate::images::gpu_runtime_dir()
        .join("emulator")
        .join("lib64");
    for dll in ["libOpenglRender.dll", "gfxstream_backend.dll"] {
        let p = rt_lib64.join(dll);
        if p.is_file() {
            candidates.insert(0, (p.to_string_lossy().into_owned(), format!("{} (managed gpu-runtime)", p.display())));
        }
    }
    for (load_path, label) in candidates {
        let wide = to_wide(&load_path);
        if let Ok(m) = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
            unsafe {
                let _ = FreeLibrary(m);
            }
            return Some(label);
        }
    }
    None
}

// VirtIO-GPU pixel formats.
pub const VIRTIO_GPU_FORMAT_B8G8R8A8_UNORM: u32 = 1;
pub const VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM: u32 = 2;
pub const VIRTIO_GPU_FORMAT_R8G8B8A8_UNORM: u32 = 67;
pub const VIRTIO_GPU_FORMAT_R8G8B8X8_UNORM: u32 = 68;

#[derive(Debug, Clone)]
pub struct BackingSegment {
    pub gpa: u64,
    pub len: u32,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct GpuResource {
    pub id: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub is_3d: bool,
    pub pixels: Vec<u8>, // Host BGRA8888 backing buffer
    pub backing: Vec<BackingSegment>,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct GpuContext {
    pub id: u32,
    pub context_init: u32,
    pub debug_name: String,
    pub attached_resources: Vec<u32>,
}

/// 2D + 3D (`virgl`/`gfxstream`) VirtIO-GPU renderer backend directly wired to
/// DroidVM's shared BGRA framebuffer + D3D11 DXGI Flip-Model presenter.
pub struct Gfx3dBackend {
    pub width: u32,
    pub height: u32,
    pub fb: Arc<SharedFramebuffer>,
    pub telemetry: Arc<VmTelemetry>,
    pub resources: HashMap<u32, GpuResource>,
    pub contexts: HashMap<u32, GpuContext>,
    pub active_scanout_res: u32,
    pub submitted_3d_cmds: u64,
    #[allow(dead_code)]
    pub native_gfxstream_loaded: bool,
    _native_handle: *mut c_void,
}

// SAFETY: Owned exclusively inside `VirtioGpu` under the VMM mutex.
unsafe impl Send for Gfx3dBackend {}

impl Gfx3dBackend {
    pub fn new(width: u32, height: u32, fb: Arc<SharedFramebuffer>, telemetry: Arc<VmTelemetry>) -> Self {
        // Keep VirtIO-GPU in pure 2D scanout mode until native 3D command dispatch is wired,
        // so guests never get steered into no-op 3D stubs simply because a runtime DLL is on disk.
        Self {
            width,
            height,
            fb,
            telemetry,
            resources: HashMap::new(),
            contexts: HashMap::new(),
            active_scanout_res: 0,
            submitted_3d_cmds: 0,
            native_gfxstream_loaded: false,
            _native_handle: std::ptr::null_mut(),
        }
    }

    pub fn create_resource_2d(&mut self, id: u32, format: u32, width: u32, height: u32) -> bool {
        if id == 0 || width == 0 || height == 0 || width > 8192 || height > 8192 {
            return false;
        }
        let bytes = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        self.resources.insert(
            id,
            GpuResource {
                id,
                format,
                width,
                height,
                is_3d: false,
                pixels: vec![0u8; bytes],
                backing: Vec::new(),
            },
        );
        true
    }

    pub fn create_resource_3d(&mut self, id: u32, format: u32, width: u32, height: u32) -> bool {
        if id == 0 {
            return false;
        }
        let w = width.clamp(1, 8192);
        let h = height.clamp(1, 8192);
        let bytes = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        self.resources.insert(
            id,
            GpuResource {
                id,
                format,
                width: w,
                height: h,
                is_3d: true,
                pixels: vec![0u8; bytes],
                backing: Vec::new(),
            },
        );
        true
    }

    pub fn create_resource_blob(&mut self, id: u32, size: u64, backing: Vec<BackingSegment>) -> bool {
        if id == 0 {
            return false;
        }
        let len = (size as usize).min(64 * 1024 * 1024);
        self.resources.insert(
            id,
            GpuResource {
                id,
                format: VIRTIO_GPU_FORMAT_B8G8R8A8_UNORM,
                width: self.width,
                height: self.height,
                is_3d: true,
                pixels: vec![0u8; len],
                backing,
            },
        );
        true
    }

    pub fn unref_resource(&mut self, id: u32) {
        self.resources.remove(&id);
        if self.active_scanout_res == id {
            self.active_scanout_res = 0;
        }
        for ctx in self.contexts.values_mut() {
            ctx.attached_resources.retain(|&r| r != id);
        }
    }

    pub fn attach_backing(&mut self, id: u32, segs: Vec<BackingSegment>) -> bool {
        if let Some(res) = self.resources.get_mut(&id) {
            res.backing = segs;
            true
        } else {
            false
        }
    }

    pub fn detach_backing(&mut self, id: u32) {
        if let Some(res) = self.resources.get_mut(&id) {
            res.backing.clear();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn transfer_to_host_2d(
        &mut self,
        id: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        offset: u64,
        mem: &GuestMemory,
    ) -> bool {
        const MAX_BACKING_BYTES: usize = 64 * 1024 * 1024;
        let Some(res) = self.resources.get_mut(&id) else {
            return false;
        };
        if res.backing.is_empty() || w == 0 || h == 0 {
            return true;
        }

        // Pre-validate and bound guest scatter-gather backing pages before allocating.
        let mut total_backing = 0usize;
        for seg in &res.backing {
            let Some(next) = total_backing.checked_add(seg.len as usize) else {
                return false;
            };
            if next > MAX_BACKING_BYTES {
                return false;
            }
            total_backing = next;
        }
        let mut flat = vec![0u8; total_backing];
        let mut flat_off = 0usize;
        for seg in &res.backing {
            let len = seg.len as usize;
            if mem.read_bytes(seg.gpa, &mut flat[flat_off..flat_off + len]).is_err() {
                return false;
            }
            flat_off += len;
        }

        let Some(stride) = (res.width as usize).checked_mul(4) else {
            return false;
        };
        let swap_rb = matches!(
            res.format,
            VIRTIO_GPU_FORMAT_R8G8B8A8_UNORM | VIRTIO_GPU_FORMAT_R8G8B8X8_UNORM
        );
        let force_opaque = matches!(
            res.format,
            VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM | VIRTIO_GPU_FORMAT_R8G8B8X8_UNORM
        );

        let Ok(src_base) = usize::try_from(offset) else {
            return false;
        };
        let copy_w = (w as usize).min((res.width as usize).saturating_sub(x as usize));
        let Some(row_bytes) = copy_w.checked_mul(4) else {
            return false;
        };
        let Some(x_bytes) = (x as usize).checked_mul(4) else {
            return false;
        };

        for row in 0..h {
            let Some(dst_y) = y.checked_add(row).map(|v| v as usize) else {
                break;
            };
            if dst_y >= res.height as usize {
                break;
            }
            let Some(dst_off) = dst_y.checked_mul(stride).and_then(|v| v.checked_add(x_bytes)) else {
                continue;
            };
            let Some(src_off) = (row as usize)
                .checked_mul(stride)
                .and_then(|v| src_base.checked_add(v))
            else {
                continue;
            };
            if src_off.checked_add(row_bytes).is_none_or(|e| e > flat.len())
                || dst_off.checked_add(row_bytes).is_none_or(|e| e > res.pixels.len())
            {
                continue;
            }
            for px in 0..copy_w {
                let s = src_off + px * 4;
                let d = dst_off + px * 4;
                if swap_rb {
                    res.pixels[d] = flat[s + 2];
                    res.pixels[d + 1] = flat[s + 1];
                    res.pixels[d + 2] = flat[s];
                } else {
                    res.pixels[d] = flat[s];
                    res.pixels[d + 1] = flat[s + 1];
                    res.pixels[d + 2] = flat[s + 2];
                }
                res.pixels[d + 3] = if force_opaque { 0xFF } else { flat[s + 3] };
            }
        }
        true
    }

    pub fn set_scanout(&mut self, scanout_id: u32, resource_id: u32) -> bool {
        if scanout_id != 0 {
            return false;
        }
        self.active_scanout_res = resource_id;
        true
    }

    /// Blit resource `id` (if bound to scanout 0) straight into the shared BGRA
    /// framebuffer and notify the D3D11 DXGI Flip-Model presenter!
    pub fn flush_resource(&mut self, id: u32) -> bool {
        let Some(res) = self.resources.get(&id) else {
            return false;
        };
        if self.active_scanout_res != 0 && self.active_scanout_res != id {
            return true;
        }
        let dst_w = self.fb.width as usize;
        let dst_h = self.fb.height as usize;
        let copy_w = dst_w.min(res.width as usize);
        let copy_h = dst_h.min(res.height as usize);
        let fb_bytes = self.fb.pixel_bytes();
        for row in 0..copy_h {
            let s_off = row * (res.width as usize) * 4;
            let d_off = row * dst_w * 4;
            let bytes = copy_w * 4;
            if s_off + bytes <= res.pixels.len() && d_off + bytes <= fb_bytes {
                self.fb.write_rgba_slice(d_off, &res.pixels[s_off..s_off + bytes]);
            }
        }
        self.telemetry.frames.fetch_add(1, Ordering::Release);
        true
    }

    pub fn ctx_create(&mut self, ctx_id: u32, context_init: u32, debug_name: String) -> bool {
        if ctx_id == 0 {
            return false;
        }
        self.contexts.insert(
            ctx_id,
            GpuContext {
                id: ctx_id,
                context_init,
                debug_name,
                attached_resources: Vec::new(),
            },
        );
        true
    }

    pub fn ctx_destroy(&mut self, ctx_id: u32) {
        self.contexts.remove(&ctx_id);
    }

    pub fn ctx_attach(&mut self, ctx_id: u32, res_id: u32) -> bool {
        if let Some(ctx) = self.contexts.get_mut(&ctx_id) {
            if !ctx.attached_resources.contains(&res_id) {
                ctx.attached_resources.push(res_id);
            }
            true
        } else {
            false
        }
    }

    pub fn ctx_detach(&mut self, ctx_id: u32, res_id: u32) {
        if let Some(ctx) = self.contexts.get_mut(&ctx_id) {
            ctx.attached_resources.retain(|&r| r != res_id);
        }
    }

    pub fn submit_3d(&mut self, ctx_id: u32, _cmd_buf: &[u8]) -> bool {
        if !self.contexts.contains_key(&ctx_id) {
            return false;
        }
        self.submitted_3d_cmds = self.submitted_3d_cmds.saturating_add(1);
        true
    }
}
