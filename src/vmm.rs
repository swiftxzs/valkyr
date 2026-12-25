//! Multi-vCPU SMP WHPX Virtual Machine Monitor (VMM):
//! - Hardware virtualization via `WinHvPlatform.dll` + in-hypervisor `XApic`
//! - Full x86_64 MMIO/PIO emulation via Microsoft `WinHvEmulation.dll`
//! - ACPI 2.0+ (RSDP/XSDT/FADT/MADT/DSDT) + 24-pin IOAPIC (`0xFEC0_0000`) + Dual 8259 PIC
//! - VirtIO-MMIO v2 bus: `virtio-blk` (system + vendor), `virtio-gpu` (2D + 3D `virgl`/`gfxstream`),
//!   `virtio-input` (multi-touch + keyboard), `virtio-console` (`/dev/hvc0`)
//! - 16550A COM1 UART (`0x3F8`, IRQ 4) + PC chipset (PIT, ACPI PM Timer, CMOS/RTC)

use crate::acpi::IOAPIC_GPA;
use crate::boot::{
    BOOT_PARAMS_GPA, PORT_PRESENT, PORT_SHUTDOWN, configure_vcpu_long_mode,
    load_builtin_whpx_guest, load_linux_bzimage,
};
use crate::irq::{IOAPIC_END, IrqController};
use crate::memory::{FRAMEBUFFER_GPA, GuestMemory, VIRTIO_MMIO_BASE, VIRTIO_MMIO_STRIDE};
use crate::pc_devices::PcPlatform;
use crate::pci::{PciBus, VirtioPciDevice};
use crate::serial::{COM1_BASE, COM1_END, COM1_IRQ, Serial16550};
use crate::virtio::VirtioMmio;
use crate::virtio::blk::VirtioBlk;
use crate::virtio::console::VirtioConsole;
use crate::virtio::gpu::VirtioGpu;
use crate::virtio::input::{SharedInput, VirtioInput};
use crate::virtio::vsock::VirtioVsock;
use crate::whpx::{InstructionEmulator, Partition, Vcpu, reg64};
use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::S_OK;
use windows::Win32::System::Hypervisor::{
    WHV_EMULATOR_CALLBACKS, WHV_EMULATOR_IO_ACCESS_INFO, WHV_EMULATOR_MEMORY_ACCESS_INFO,
    WHV_REGISTER_NAME, WHV_REGISTER_VALUE, WHV_TRANSLATE_GVA_FLAGS, WHV_TRANSLATE_GVA_RESULT_CODE,
    WHvGetVirtualProcessorRegisters, WHvRegisterInternalActivityState, WHvRunVpExitReasonCanceled,
    WHvRunVpExitReasonMemoryAccess, WHvRunVpExitReasonUnrecoverableException,
    WHvRunVpExitReasonX64ApicEoi, WHvRunVpExitReasonX64Cpuid, WHvRunVpExitReasonX64Halt,
    WHvRunVpExitReasonX64IoPortAccess, WHvRunVpExitReasonX64MsrAccess,
    WHvSetVirtualProcessorRegisters, WHvX64RegisterRax, WHvX64RegisterRbx, WHvX64RegisterRcx,
    WHvX64RegisterRdx, WHvX64RegisterRip,
};
use windows_core::HRESULT;

// VirtIO-MMIO slot GSIs wired through IOAPIC (`0xFEC0_0000`) -> WHPX XApic.
// Note: GSI 9 is reserved for ACPI FADT `SCI_INT = 9`, so blk1 uses GSI 18.
pub const VIRTIO_BLK0_GSI: u8 = 5;
pub const VIRTIO_GPU_GSI: u8 = 6;
pub const VIRTIO_INPUT_GSI: u8 = 7;
pub const VIRTIO_CONSOLE_GSI: u8 = 8;
pub const VIRTIO_BLK1_GSI: u8 = 18;
const VIRTIO_SLOTS: u64 = 5;

pub struct VmConfig {
    pub ram_mb: usize,
    pub vcpus: u32,
    pub width: u32,
    pub height: u32,
    pub kernel_path: Option<PathBuf>,
    pub initrd_path: Option<PathBuf>,
    pub disk_path: Option<PathBuf>,
    pub metadata_disk_path: Option<PathBuf>,
    pub userdata_disk_path: Option<PathBuf>,
    pub vendor_disk_path: Option<PathBuf>,
    pub cmdline: String,
    pub max_frames: u32,
    pub timeout_secs: u64,
    pub adb_port: u16,
    pub echo_serial: bool,
}

impl Default for VmConfig {
    fn default() -> Self {
        Self {
            ram_mb: 128,
            vcpus: 2,
            width: 960,
            height: 540,
            kernel_path: None,
            initrd_path: None,
            disk_path: None,
            metadata_disk_path: None,
            userdata_disk_path: None,
            vendor_disk_path: None,
            cmdline: default_linux_cmdline(false, &[]),
            max_frames: 0,
            timeout_secs: 0,
            adb_port: 5555,
            echo_serial: true,
        }
    }
}

/// Build an optimal Linux/Android GKI `x86_64` kernel command line wiring COM1
/// earlycon/console, VirtIO-MMIO slots (`blk`, `gpu`, `input`, `console`, optional `vendor`),
/// and Android boot properties.
pub fn default_linux_cmdline(has_vendor_blk: bool, extra_params: &[String]) -> String {
    let mut cmd = format!(
        "console=ttyS0,115200n8 earlycon=uart8250,io,0x3f8,115200n8 \
         nokaslr no_timer_check reboot=t pci=conf1 \
         virtio_mmio.device=4K@{:#x}:{} \
         virtio_mmio.device=4K@{:#x}:{} \
         virtio_mmio.device=4K@{:#x}:{} \
         virtio_mmio.device=4K@{:#x}:{}",
        VIRTIO_MMIO_BASE,
        VIRTIO_BLK0_GSI,
        VIRTIO_MMIO_BASE + VIRTIO_MMIO_STRIDE,
        VIRTIO_GPU_GSI,
        VIRTIO_MMIO_BASE + VIRTIO_MMIO_STRIDE * 2,
        VIRTIO_INPUT_GSI,
        VIRTIO_MMIO_BASE + VIRTIO_MMIO_STRIDE * 3,
        VIRTIO_CONSOLE_GSI,
    );
    if has_vendor_blk {
        cmd.push_str(&format!(
            " virtio_mmio.device=4K@{:#x}:{}",
            VIRTIO_MMIO_BASE + VIRTIO_MMIO_STRIDE * 4,
            VIRTIO_BLK1_GSI
        ));
    }
    for p in extra_params {
        cmd.push(' ');
        cmd.push_str(p);
    }
    cmd
}

/// Live atomic telemetry shared between the VMM threads and the DXGI presenter window.
pub struct VmTelemetry {
    pub frames: AtomicU64,
    pub vm_exits: AtomicU64,
    pub mmio_exits: AtomicU64,
    pub pio_exits: AtomicU64,
    pub irqs_injected: AtomicU64,
    pub running: AtomicBool,
    pub stop_requested: AtomicBool,
}

impl VmTelemetry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            frames: AtomicU64::new(0),
            vm_exits: AtomicU64::new(0),
            mmio_exits: AtomicU64::new(0),
            pio_exits: AtomicU64::new(0),
            irqs_injected: AtomicU64::new(0),
            running: AtomicBool::new(false),
            stop_requested: AtomicBool::new(false),
        })
    }
}

/// Shared zero-copy linear BGRA framebuffer mapped into both WHPX guest GPA
/// (`0xE000_0000`) and host VirtIO-GPU / D3D11 staging upload.
pub struct SharedFramebuffer {
    mem: GuestMemory,
    pub width: u32,
    pub height: u32,
}

impl SharedFramebuffer {
    pub fn new(width: u32, height: u32) -> Result<Arc<Self>, String> {
        if width == 0 || height == 0 {
            return Err(format!("Invalid framebuffer dimensions: {width}x{height}"));
        }
        let bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| format!("Framebuffer size overflow for {width}x{height}"))?;
        let mem = GuestMemory::new(bytes)?;
        Ok(Arc::new(Self { mem, width, height }))
    }

    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.mem.as_ptr()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.mem.len()
    }

    #[inline]
    pub fn pixel_bytes(&self) -> usize {
        (self.width as usize) * (self.height as usize) * 4
    }

    /// Copy the current framebuffer into `dst` via raw pointer read (no `&[u8]` aliasing UB).
    pub fn copy_pixels_into(&self, dst: &mut Vec<u8>) {
        let len = self.pixel_bytes();
        dst.resize(len, 0);
        let _ = self.mem.read_bytes(0, dst);
    }

    /// Return a freshly copied snapshot of the framebuffer pixels.
    pub fn pixels_copy(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixel_bytes());
        self.copy_pixels_into(&mut out);
        out
    }

    /// Read raw bytes at `offset` within the framebuffer backing memory.
    pub fn read_raw_at(&self, offset: u64, out: &mut [u8]) -> bool {
        self.mem.read_bytes(offset, out).is_ok()
    }

    /// Write raw RGBA/BGRA bytes at `offset` via raw pointer copy (no `&mut [u8]` aliasing UB).
    pub fn write_rgba_slice(&self, offset: usize, src: &[u8]) {
        let _ = self.mem.write_bytes_shared(offset as u64, src);
    }
}

/// Thread-safe handle allowing the Win32 UI to immediately wake/cancel all vCPUs on exit.
#[derive(Clone)]
pub struct VmControl {
    partition: Arc<Partition>,
    vcpus: u32,
}

impl VmControl {
    pub fn cancel_all(&self) {
        for i in 0..self.vcpus {
            self.partition.cancel_vcpu(i);
        }
    }
}

pub struct VmRunSummary {
    pub frames: u64,
    pub vm_exits: u64,
    pub mmio_exits: u64,
    pub pio_exits: u64,
    pub irqs_injected: u64,
    pub xapic_enabled: bool,
    pub vcpus: u32,
    pub elapsed_ms: u128,
    #[allow(dead_code)]
    pub serial_output: String,
    pub exit_reason: String,
}

struct VmDevices {
    ram: GuestMemory,
    low_map: usize,
    fb: Arc<SharedFramebuffer>,
    serial: Serial16550,
    pc: PcPlatform,
    irq: IrqController,
    pci: PciBus,
    blk0: VirtioMmio<VirtioBlk>,
    blk1: VirtioMmio<VirtioBlk>,
    gpu: VirtioMmio<VirtioGpu>,
    input: VirtioMmio<VirtioInput>,
    console: VirtioMmio<VirtioConsole>,
    shared_input: Arc<SharedInput>,
    telemetry: Arc<VmTelemetry>,
    guest_shutdown: bool,
    pending_gsis: Vec<u8>,
}

/// Context passed into `WinHvEmulation.dll` callbacks during a single VM-exit.
struct EmuCtx<'a> {
    vcpu: &'a Vcpu<'a>,
    devices: &'a Mutex<VmDevices>,
}

pub struct WhpxVm {
    partition: Arc<Partition>,
    fb: Arc<SharedFramebuffer>,
    low_map: usize,
    devices: Arc<Mutex<VmDevices>>,
    entry_rip: u64,
    boot_rsi: u64,
    is_linux_kernel: bool,
    timeout_secs: u64,
}

impl Drop for WhpxVm {
    fn drop(&mut self) {
        // Explicitly unmap GPA ranges before `GuestMemory` / `SharedFramebuffer` VirtualFree runs.
        let _ = self.partition.unmap_gpa(0, self.low_map);
        let _ = self.partition.unmap_gpa(FRAMEBUFFER_GPA, self.fb.len());
    }
}

impl WhpxVm {
    pub fn create(
        cfg: &VmConfig,
        fb: Arc<SharedFramebuffer>,
        shared_input: Arc<SharedInput>,
        telemetry: Arc<VmTelemetry>,
    ) -> Result<Self, String> {
        // Clamp pure-Rust guest RAM to the 3 GiB low-RAM window below the PCI MMIO hole (`0xC000_0000`)
        // so host memory above 3 GiB is never allocated and left unmapped.
        let ram_bytes = cfg
            .ram_mb
            .max(16)
            .checked_mul(1024 * 1024)
            .ok_or_else(|| format!("RAM size overflow ({} MiB)", cfg.ram_mb))?
            .min(0xC000_0000);
        let mut ram = GuestMemory::new(ram_bytes)?;

        // For built-in bare-metal demo, 1 vCPU is optimal; for Linux/Android GKI, use full SMP.
        let is_linux_kernel = cfg.kernel_path.is_some();
        let vcpu_count = if is_linux_kernel {
            cfg.vcpus.clamp(1, 16)
        } else {
            1
        };

        let partition = Arc::new(Partition::new(vcpu_count)?);
        let low_map = ram.len().min(0xC000_0000);
        // SAFETY: `ram` and `fb` are kept alive inside `WhpxVm` and explicitly unmapped in `Drop`.
        unsafe {
            partition.map_gpa(ram.as_ptr(), 0, low_map, true)?;
            partition.map_gpa(fb.as_ptr(), FRAMEBUFFER_GPA, fb.len(), false)?;
        }

        let (entry_rip, boot_rsi) = if let Some(ref kpath) = cfg.kernel_path {
            let bz = std::fs::read(kpath)
                .map_err(|e| format!("Failed to read kernel {}: {e}", kpath.display()))?;
            let rd = match cfg.initrd_path {
                Some(ref p) => Some(
                    std::fs::read(p)
                        .map_err(|e| format!("Failed to read initrd {}: {e}", p.display()))?,
                ),
                None => None,
            };
            let rip = load_linux_bzimage(&mut ram, &bz, rd.as_deref(), &cfg.cmdline, vcpu_count)?;
            (rip, BOOT_PARAMS_GPA)
        } else {
            let rip = load_builtin_whpx_guest(&mut ram, cfg.width, cfg.height, cfg.max_frames)?;
            (rip, 0)
        };

        let blk0_dev = match cfg.disk_path {
            Some(ref p) => VirtioBlk::open(p, true, "VALKYR-SYSTEM")?,
            None => VirtioBlk::empty(),
        };
        let blk1_dev = match cfg.vendor_disk_path {
            Some(ref p) => VirtioBlk::open(p, true, "VALKYR-VENDOR")?,
            None => VirtioBlk::empty(),
        };

        // Populate VirtIO-PCI Modern bus matching Android 14 `fstab.ranchu` slot layout:
        //   00:00.0 -> Host Bridge (8086:1237)
        //   00:01.0 -> virtio-gpu (GSI 10)
        //   00:02.0 -> virtio-input (GSI 11)
        //   00:03.0 -> virtio-console (GSI 12)
        //   00:04.0 -> virtio-blk vda: system.img (vbmeta + super, GSI 13)
        //   00:06.0 -> virtio-blk vdb: metadata (encryptionkey.img, exact PCI 0000:00:06.0, GSI 14)
        //   00:07.0 -> virtio-blk vdc: userdata (/data, writable, GSI 15)
        //   00:08.0 -> virtio-blk vdd: vendor.img (GSI 16)
        let mut pci = PciBus::new();
        pci.add_device(Box::new(VirtioPciDevice::new(
            1,
            10,
            0x03_00_00, // Display / VGA
            2,
            VirtioGpu::new(cfg.width, cfg.height, fb.clone(), telemetry.clone()),
            false,
        )));
        pci.add_device(Box::new(VirtioPciDevice::new(
            2,
            11,
            0x09_80_00, // Input controller
            2,
            VirtioInput::new_pci(shared_input.clone()),
            true,
        )));
        pci.add_device(Box::new(VirtioPciDevice::new(
            3,
            12,
            0x07_80_00, // Communication controller
            2,
            VirtioConsole::new(cfg.echo_serial),
            false,
        )));
        if let Some(ref p) = cfg.disk_path {
            pci.add_device(Box::new(VirtioPciDevice::new(
                4,
                13,
                0x01_00_00,
                1,
                VirtioBlk::open(p, true, "VALKYR-SYSTEM")?,
                false,
            )));
        }
        // 00:05.0 -> virtio-vsock (GSI 17): qemu-props + adbd <-> host 127.0.0.1:<adb_port>
        if is_linux_kernel {
            pci.add_device(Box::new(VirtioPciDevice::new(
                5,
                17,
                0x02_80_00, // Network / other comm controller
                3,
                VirtioVsock::new(cfg.adb_port, cfg.width, cfg.height),
                true,
            )));
        }
        if let Some(ref p) = cfg.metadata_disk_path {
            pci.add_device(Box::new(VirtioPciDevice::new(
                6,
                14,
                0x01_00_00,
                1,
                VirtioBlk::open(p, false, "VALKYR-METADATA")?,
                false,
            )));
        }
        if let Some(ref p) = cfg.userdata_disk_path {
            pci.add_device(Box::new(VirtioPciDevice::new(
                7,
                15,
                0x01_00_00,
                1,
                VirtioBlk::open(p, false, "VALKYR-USERDATA")?,
                false,
            )));
        }
        if let Some(ref p) = cfg.vendor_disk_path {
            pci.add_device(Box::new(VirtioPciDevice::new(
                8,
                16,
                0x01_00_00,
                1,
                VirtioBlk::open(p, true, "VALKYR-VENDOR")?,
                false,
            )));
        }

        let devices = Arc::new(Mutex::new(VmDevices {
            ram,
            low_map,
            fb: fb.clone(),
            serial: Serial16550::new(cfg.echo_serial),
            pc: PcPlatform::new(),
            irq: IrqController::new(),
            pci,
            blk0: VirtioMmio::new(blk0_dev, 1),
            blk1: VirtioMmio::new(blk1_dev, 1),
            gpu: VirtioMmio::new(
                VirtioGpu::new(cfg.width, cfg.height, fb.clone(), telemetry.clone()),
                2,
            ),
            input: VirtioMmio::new(VirtioInput::new(shared_input.clone()), 2),
            console: VirtioMmio::new(VirtioConsole::new(cfg.echo_serial), 2),
            shared_input,
            telemetry,
            guest_shutdown: false,
            pending_gsis: Vec::with_capacity(16),
        }));

        Ok(Self {
            partition,
            fb,
            low_map,
            devices,
            entry_rip,
            boot_rsi,
            is_linux_kernel,
            timeout_secs: cfg.timeout_secs,
        })
    }

    pub fn control(&self) -> VmControl {
        VmControl {
            partition: self.partition.clone(),
            vcpus: self.partition.vcpu_count(),
        }
    }

    #[allow(dead_code)]
    pub fn xapic_enabled(&self) -> bool {
        self.partition.xapic_enabled()
    }

    /// Run BSP (vCPU 0) and any SMP AP threads (`1..vcpus`) until shutdown,
    /// timeout, or `telemetry.stop_requested`.
    pub fn run(self) -> Result<VmRunSummary, String> {
        let vcpu_count = self.partition.vcpu_count();
        let xapic = self.partition.xapic_enabled();
        let telemetry = {
            let d = self.devices.lock().unwrap();
            d.telemetry.running.store(true, Ordering::Release);
            d.telemetry.clone()
        };

        let started = Instant::now();
        let timeout = if self.timeout_secs > 0 {
            Some(Duration::from_secs(self.timeout_secs))
        } else {
            None
        };

        // RAII guard ensures all background vCPU, timer, and watchdog threads are stopped and joined
        // even if vCPU creation or execution exits early with `?`, before `WhpxVm::drop` unmaps GPAs.
        struct RunCleanupGuard {
            timer_stop: Arc<AtomicBool>,
            watchdog_stop: Arc<AtomicBool>,
            telemetry: Arc<VmTelemetry>,
            ctrl: VmControl,
            ap_handles: Vec<std::thread::JoinHandle<Result<String, String>>>,
            timer_thread: Option<std::thread::JoinHandle<()>>,
            watchdog: Option<std::thread::JoinHandle<()>>,
        }
        impl Drop for RunCleanupGuard {
            fn drop(&mut self) {
                self.timer_stop.store(true, Ordering::Release);
                self.watchdog_stop.store(true, Ordering::Release);
                self.telemetry.stop_requested.store(true, Ordering::Release);
                self.ctrl.cancel_all();
                for h in self.ap_handles.drain(..) {
                    let _ = h.join();
                }
                if let Some(t) = self.timer_thread.take() {
                    let _ = t.join();
                }
                if let Some(w) = self.watchdog.take() {
                    let _ = w.join();
                }
                self.telemetry.running.store(false, Ordering::Release);
            }
        }

        // Optional watchdog thread to enforce `--timeout-secs` cleanly via `WHvCancelRunVirtualProcessor`.
        let watchdog_stop = Arc::new(AtomicBool::new(false));
        let timer_stop = Arc::new(AtomicBool::new(false));
        let mut cleanup = RunCleanupGuard {
            timer_stop: timer_stop.clone(),
            watchdog_stop: watchdog_stop.clone(),
            telemetry: telemetry.clone(),
            ctrl: self.control(),
            ap_handles: Vec::new(),
            timer_thread: None,
            watchdog: None,
        };

        cleanup.watchdog = timeout.map(|dur| {
            let ctrl = self.control();
            let tel = telemetry.clone();
            let stop_flag = watchdog_stop.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + dur;
                while !stop_flag.load(Ordering::Acquire) {
                    if Instant::now() >= deadline {
                        tel.stop_requested.store(true, Ordering::Release);
                        ctrl.cancel_all();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            })
        });

        // For real Linux/Android kernels, spawn a 250 Hz PIT IRQ0 (GSI 2) + input/serial pump thread
        // so Linux calibrates APIC/jiffies timers cleanly and wakes from HLT on host input.
        cleanup.timer_thread = if self.is_linux_kernel {
            let part = self.partition.clone();
            let devs = self.devices.clone();
            let tel = telemetry.clone();
            let stop_flag = timer_stop.clone();
            Some(
                std::thread::Builder::new()
                    .name("valkyr-pit-irq".into())
                    .spawn(move || {
                        while !stop_flag.load(Ordering::Acquire)
                            && !tel.stop_requested.load(Ordering::Acquire)
                        {
                            std::thread::sleep(Duration::from_millis(4));
                            if let Ok(mut d) = devs.lock() {
                                // Inject PIT IRQ 0 -> IOAPIC GSI 2 whenever unmasked by the OS.
                                if d.irq.inject_gsi(&part, 2) {
                                    tel.irqs_injected.fetch_add(1, Ordering::Relaxed);
                                }
                                // Pump host serial RX & VirtIO-PCI devices (vsock ADB + PCI input).
                                // On Linux kernels, PCI `virtio-input` owns `SharedInput` exclusively
                                // so events are not split with the legacy MMIO demo slot.
                                let rx = d.shared_input.drain_serial_rx();
                                if !rx.is_empty()
                                    && d.serial.push_input(&rx)
                                    && d.irq.inject_gsi(&part, COM1_IRQ)
                                {
                                    tel.irqs_injected.fetch_add(1, Ordering::Relaxed);
                                }
                                let pci_gsis = {
                                    let VmDevices {
                                        ref mut pci,
                                        ref mut ram,
                                        ..
                                    } = *d;
                                    pci.pump_all(ram)
                                };
                                for gsi in pci_gsis {
                                    if d.irq.inject_gsi(&part, gsi) {
                                        tel.irqs_injected.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                    })
                    .map_err(|e| format!("Failed to spawn PIT IRQ thread: {e}"))?,
            )
        } else {
            None
        };

        // Pre-create all vCPUs before starting concurrent execution (WHPX requires
        // vCPU creation not to race with vCPU execution or INIT/SIPI delivery).
        let emu_lock = Arc::new(Mutex::new(()));
        let bsp_vcpu = self.partition.create_vcpu(0)?;
        configure_vcpu_long_mode(&bsp_vcpu, self.entry_rip, self.boot_rsi)?;

        // Create AP vCPUs upfront via raw index registration, then hand off to threads.
        let mut ap_ready = Vec::new();
        for ap_idx in 1..vcpu_count {
            self.partition.create_vcpu_raw(ap_idx)?;
            let mut act: WHV_REGISTER_VALUE = unsafe { std::mem::zeroed() };
            act.InternalActivity.AsUINT64 = 1u64 << 0; // StartupSuspend (Wait-for-SIPI)
            self.partition
                .set_vcpu_registers_raw(ap_idx, &[WHvRegisterInternalActivityState], &[act])?;
            ap_ready.push(ap_idx);
        }

        for ap_idx in ap_ready {
            let part = self.partition.clone();
            let devs = self.devices.clone();
            let tel = telemetry.clone();
            let lock = emu_lock.clone();
            let handle = std::thread::Builder::new()
                .name(format!("valkyr-whpx-vcpu{ap_idx}"))
                .spawn(move || {
                    // SAFETY: `ap_idx` was created above and is adopted exclusively by this thread.
                    let vcpu = unsafe { part.adopt_vcpu(ap_idx) };
                    run_vcpu_loop(&part, &vcpu, &devs, &tel, &lock, true)
                })
                .map_err(|e| format!("Failed to spawn AP vCPU {ap_idx}: {e}"))?;
            cleanup.ap_handles.push(handle);
        }

        // Run Bootstrap Processor (vCPU 0) on current thread.
        let mut exit_reason = run_vcpu_loop(
            &self.partition,
            &bsp_vcpu,
            &self.devices,
            &telemetry,
            &emu_lock,
            self.is_linux_kernel,
        )?;

        if timeout.is_some()
            && telemetry.stop_requested.load(Ordering::Acquire)
            && exit_reason == "stopped"
        {
            exit_reason = "timeout".into();
        }

        drop(cleanup);
        let d = self.devices.lock().unwrap();
        Ok(VmRunSummary {
            frames: telemetry.frames.load(Ordering::Relaxed),
            vm_exits: telemetry.vm_exits.load(Ordering::Relaxed),
            mmio_exits: telemetry.mmio_exits.load(Ordering::Relaxed),
            pio_exits: telemetry.pio_exits.load(Ordering::Relaxed),
            irqs_injected: telemetry.irqs_injected.load(Ordering::Relaxed),
            xapic_enabled: xapic,
            vcpus: vcpu_count,
            elapsed_ms: started.elapsed().as_millis(),
            serial_output: d.serial.output_str(),
            exit_reason,
        })
    }
}

fn run_vcpu_loop(
    partition: &Partition,
    vcpu: &Vcpu<'_>,
    devices: &Mutex<VmDevices>,
    telemetry: &VmTelemetry,
    emu_lock: &Mutex<()>,
    is_linux_kernel: bool,
) -> Result<String, String> {
    let vcpu_index = vcpu.index();
    let callbacks = WHV_EMULATOR_CALLBACKS {
        Size: size_of::<WHV_EMULATOR_CALLBACKS>() as u32,
        Reserved: 0,
        WHvEmulatorIoPortCallback: Some(emu_io_cb),
        WHvEmulatorMemoryCallback: Some(emu_mmio_cb),
        WHvEmulatorGetVirtualProcessorRegisters: Some(emu_get_regs_cb),
        WHvEmulatorSetVirtualProcessorRegisters: Some(emu_set_regs_cb),
        WHvEmulatorTranslateGvaPage: Some(emu_translate_gva_cb),
    };
    let emu = {
        let _g = emu_lock.lock().unwrap();
        InstructionEmulator::new(callbacks)?
    };

    let mut exit_reason = String::from("stopped");

    while !telemetry.stop_requested.load(Ordering::Acquire) {
        // Flush any pending device GSIs into WHPX XApic before entering guest.
        if vcpu_index == 0 {
            let mut d = devices.lock().unwrap();
            let gsis = std::mem::take(&mut d.pending_gsis);
            for gsi in gsis {
                if d.irq.inject_gsi(partition, gsi) {
                    telemetry.irqs_injected.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        let exit = vcpu.run()?;
        telemetry.vm_exits.fetch_add(1, Ordering::Relaxed);

        #[allow(non_upper_case_globals)]
        match exit.ExitReason {
            WHvRunVpExitReasonX64IoPortAccess => {
                telemetry.pio_exits.fetch_add(1, Ordering::Relaxed);
                let io_ctx = unsafe { exit.Anonymous.IoPortAccess };
                let mut ctx = EmuCtx { vcpu, devices };
                let status = {
                    let _g = emu_lock.lock().unwrap();
                    emu.try_io(
                        (&mut ctx as *mut EmuCtx<'_>).cast::<c_void>(),
                        &exit.VpContext,
                        &io_ctx,
                    )?
                };
                if (unsafe { status.AsUINT32 } & 1) == 0 {
                    exit_reason = format!(
                        "pio_emu_failed_status={:#x}_port={:#x}",
                        unsafe { status.AsUINT32 },
                        io_ctx.PortNumber
                    );
                    break;
                }
                let mut d = devices.lock().unwrap();
                let gsis = std::mem::take(&mut d.pending_gsis);
                for gsi in gsis {
                    if d.irq.inject_gsi(partition, gsi) {
                        telemetry.irqs_injected.fetch_add(1, Ordering::Relaxed);
                    }
                }
                if d.guest_shutdown || d.pc.reset_requested {
                    exit_reason = "guest_shutdown".into();
                    break;
                }
            }
            WHvRunVpExitReasonMemoryAccess => {
                telemetry.mmio_exits.fetch_add(1, Ordering::Relaxed);
                let mem_ctx = unsafe { exit.Anonymous.MemoryAccess };
                let mut ctx = EmuCtx { vcpu, devices };
                let status = {
                    let _g = emu_lock.lock().unwrap();
                    emu.try_mmio(
                        (&mut ctx as *mut EmuCtx<'_>).cast::<c_void>(),
                        &exit.VpContext,
                        &mem_ctx,
                    )?
                };
                if (unsafe { status.AsUINT32 } & 1) == 0 {
                    exit_reason = format!(
                        "mmio_emu_failed_status={:#x}_gpa={:#x}_rip={:#x}",
                        unsafe { status.AsUINT32 },
                        mem_ctx.Gpa,
                        exit.VpContext.Rip
                    );
                    break;
                }
                let mut d = devices.lock().unwrap();
                let gsis = std::mem::take(&mut d.pending_gsis);
                for gsi in gsis {
                    if d.irq.inject_gsi(partition, gsi) {
                        telemetry.irqs_injected.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            WHvRunVpExitReasonX64MsrAccess => {
                // Gracefully handle unsupported MSR reads (return 0) / writes (ignore) and advance RIP.
                let msr = unsafe { exit.Anonymous.MsrAccess };
                let is_write = (unsafe { msr.AccessInfo.AsUINT32 } & 1) != 0;
                let next_rip = exit
                    .VpContext
                    .Rip
                    .wrapping_add((exit.VpContext._bitfield & 0xF) as u64);
                if is_write {
                    let _ = vcpu.set_registers(&[WHvX64RegisterRip], &[reg64(next_rip)]);
                } else {
                    let _ = vcpu.set_registers(
                        &[WHvX64RegisterRax, WHvX64RegisterRdx, WHvX64RegisterRip],
                        &[reg64(0), reg64(0), reg64(next_rip)],
                    );
                }
            }
            WHvRunVpExitReasonX64Cpuid => {
                let cpuid = unsafe { exit.Anonymous.CpuidAccess };
                let next_rip = exit
                    .VpContext
                    .Rip
                    .wrapping_add((exit.VpContext._bitfield & 0xF) as u64);
                let _ = vcpu.set_registers(
                    &[
                        WHvX64RegisterRax,
                        WHvX64RegisterRbx,
                        WHvX64RegisterRcx,
                        WHvX64RegisterRdx,
                        WHvX64RegisterRip,
                    ],
                    &[
                        reg64(cpuid.DefaultResultRax),
                        reg64(cpuid.DefaultResultRbx),
                        reg64(cpuid.DefaultResultRcx),
                        reg64(cpuid.DefaultResultRdx),
                        reg64(next_rip),
                    ],
                );
            }
            WHvRunVpExitReasonX64ApicEoi => {
                // Level-triggered IOAPIC interrupt acknowledged by guest LAPIC EOI.
                // Re-inject only asserted lines whose routed vector matches the EOI vector.
                let eoi_vec = unsafe { exit.Anonymous.ApicEoi.InterruptVector } as u8;
                if let Ok(d) = devices.lock() {
                    for gsi in d.pci.pending_irqs() {
                        if d.irq.gsi_matches_vector(gsi, eoi_vec) && d.irq.inject_gsi(partition, gsi)
                        {
                            telemetry.irqs_injected.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    if d.serial.irq_pending()
                        && d.irq.gsi_matches_vector(COM1_IRQ, eoi_vec)
                        && d.irq.inject_gsi(partition, COM1_IRQ)
                    {
                        telemetry.irqs_injected.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            WHvRunVpExitReasonX64Halt => {
                if !is_linux_kernel {
                    exit_reason = "hlt".into();
                    break;
                }
                // For real Linux/Android kernels, HLT means idle wait-for-interrupt!
                std::thread::sleep(Duration::from_millis(1));
            }
            WHvRunVpExitReasonCanceled => {
                if telemetry.stop_requested.load(Ordering::Acquire) {
                    exit_reason = "stopped".into();
                    break;
                }
            }
            WHvRunVpExitReasonUnrecoverableException => {
                exit_reason = "guest_reset".into();
                break;
            }
            other => {
                exit_reason = format!("exit_{other:?}_rip={:#x}", exit.VpContext.Rip);
                break;
            }
        }
    }

    Ok(exit_reason)
}

impl VmDevices {
    fn queue_gsi(&mut self, gsi: u8) {
        if !self.pending_gsis.contains(&gsi) {
            self.pending_gsis.push(gsi);
        }
    }

    fn handle_pio(&mut self, io: &mut WHV_EMULATOR_IO_ACCESS_INFO) {
        let port = io.Port;
        let size = (io.AccessSize as usize).clamp(1, 4);
        let is_write = io.Direction != 0;
        if is_write {
            match port {
                COM1_BASE..=COM1_END => {
                    if self.serial.write(port, (io.Data & 0xFF) as u8) {
                        self.queue_gsi(COM1_IRQ);
                    }
                }
                PORT_PRESENT => {
                    self.telemetry.frames.fetch_add(1, Ordering::Release);
                }
                PORT_SHUTDOWN => {
                    self.guest_shutdown = true;
                }
                _ => {
                    if !self.pci.write_port(port, size, io.Data)
                        && !self.irq.write_pic_port(port, (io.Data & 0xFF) as u8)
                    {
                        let _ = self.pc.write_port(port, io.Data);
                    }
                }
            }
        } else {
            io.Data = match port {
                COM1_BASE..=COM1_END => self.serial.read(port) as u32,
                _ => self
                    .pci
                    .read_port(port, size)
                    .or_else(|| self.irq.read_pic_port(port))
                    .or_else(|| self.pc.read_port(port))
                    .unwrap_or(0xFFFF_FFFF),
            };
        }
    }

    fn handle_mmio(&mut self, mem: &mut WHV_EMULATOR_MEMORY_ACCESS_INFO) {
        let gpa = mem.GpaAddress;
        let is_write = mem.Direction != 0;
        let size = (mem.AccessSize as usize).clamp(1, 8);

        // Guest RAM (`0..low_map`) — required when WinHvEmulation emulates string PIO (`rep ins/outs`)
        // or MMIO-to-RAM instructions (`rep movs`).
        if gpa
            .checked_add(size as u64)
            .is_some_and(|end| end <= self.low_map as u64)
        {
            if is_write {
                let _ = self.ram.write_bytes(gpa, &mem.Data[..size]);
            } else {
                mem.Data = [0u8; 8];
                let _ = self.ram.read_bytes(gpa, &mut mem.Data[..size]);
            }
            return;
        }

        // Direct shared framebuffer (`FRAMEBUFFER_GPA .. +fb.len()`).
        let fb_end = FRAMEBUFFER_GPA.saturating_add(self.fb.len() as u64);
        if gpa >= FRAMEBUFFER_GPA
            && gpa
                .checked_add(size as u64)
                .is_some_and(|end| end <= fb_end)
        {
            let off = gpa - FRAMEBUFFER_GPA;
            if is_write {
                self.fb.write_rgba_slice(off as usize, &mem.Data[..size]);
            } else {
                mem.Data = [0u8; 8];
                let _ = self.fb.read_raw_at(off, &mut mem.Data[..size]);
            }
            return;
        }

        // VirtIO-PCI Modern BAR0 MMIO apertures (`0xC000_0000 ..`).
        if self.pci.handles_mmio(gpa) {
            if is_write {
                let data = &mem.Data[..size];
                let VmDevices {
                    ref mut pci,
                    ref mut ram,
                    ..
                } = *self;
                let (handled, gsi) = pci.write_mmio(gpa, data, ram);
                if let Some(g) = gsi {
                    self.queue_gsi(g);
                }
                if handled {
                    return;
                }
            } else {
                mem.Data = [0u8; 8];
                if self.pci.read_mmio(gpa, &mut mem.Data[..size]) {
                    return;
                }
            }
        }

        // IOAPIC (`0xFEC0_0000 .. 0xFEC0_1000`).
        if (IOAPIC_GPA..IOAPIC_END).contains(&gpa) {
            let off = gpa - IOAPIC_GPA;
            if is_write {
                let mut raw = [0u8; 4];
                let n = size.min(4);
                raw[..n].copy_from_slice(&mem.Data[..n]);
                self.irq.ioapic.write(off, u32::from_le_bytes(raw));
            } else {
                let val = self.irq.ioapic.read(off).to_le_bytes();
                mem.Data = [0u8; 8];
                let n = size.min(4);
                mem.Data[..n].copy_from_slice(&val[..n]);
            }
            return;
        }

        // VirtIO-MMIO slots (`0xD000_0000 .. +5 * 4 KiB`).
        if (VIRTIO_MMIO_BASE..VIRTIO_MMIO_BASE + VIRTIO_MMIO_STRIDE * VIRTIO_SLOTS).contains(&gpa) {
            let slot = (gpa - VIRTIO_MMIO_BASE) / VIRTIO_MMIO_STRIDE;
            let off = (gpa - VIRTIO_MMIO_BASE) % VIRTIO_MMIO_STRIDE;
            if is_write {
                let data = &mem.Data[..size];
                let raised = match slot {
                    0 => {
                        let VmDevices {
                            ref mut blk0,
                            ref mut ram,
                            ..
                        } = *self;
                        blk0.write_bytes(off, data, ram)
                            .then_some(VIRTIO_BLK0_GSI)
                    }
                    1 => {
                        let VmDevices {
                            ref mut gpu,
                            ref mut ram,
                            ..
                        } = *self;
                        gpu.write_bytes(off, data, ram)
                            .then_some(VIRTIO_GPU_GSI)
                    }
                    2 => {
                        let VmDevices {
                            ref mut input,
                            ref mut ram,
                            ..
                        } = *self;
                        input
                            .write_bytes(off, data, ram)
                            .then_some(VIRTIO_INPUT_GSI)
                    }
                    3 => {
                        let VmDevices {
                            ref mut console,
                            ref mut ram,
                            ..
                        } = *self;
                        console
                            .write_bytes(off, data, ram)
                            .then_some(VIRTIO_CONSOLE_GSI)
                    }
                    4 => {
                        let VmDevices {
                            ref mut blk1,
                            ref mut ram,
                            ..
                        } = *self;
                        blk1.write_bytes(off, data, ram)
                            .then_some(VIRTIO_BLK1_GSI)
                    }
                    _ => None,
                };
                if let Some(gsi) = raised {
                    self.queue_gsi(gsi);
                }
            } else {
                mem.Data = [0u8; 8];
                let out = &mut mem.Data[..size];
                match slot {
                    0 => self.blk0.read_bytes(off, out),
                    1 => self.gpu.read_bytes(off, out),
                    2 => self.input.read_bytes(off, out),
                    3 => self.console.read_bytes(off, out),
                    4 => self.blk1.read_bytes(off, out),
                    _ => {}
                }
            }
            return;
        }

        // Unmapped MMIO reads return 0xFF..FF cleanly (standard PCI/x86 bus behavior).
        if !is_write {
            mem.Data = [0xFF; 8];
        }
    }
}

// --- WinHvEmulation.dll C ABI Callbacks ---

unsafe extern "system" fn emu_io_cb(
    context: *const c_void,
    io_access: *mut WHV_EMULATOR_IO_ACCESS_INFO,
) -> HRESULT {
    let ctx = unsafe { &mut *(context as *mut EmuCtx<'_>) };
    let io = unsafe { &mut *io_access };
    if let Ok(mut devs) = ctx.devices.lock() {
        devs.handle_pio(io);
    }
    S_OK
}

unsafe extern "system" fn emu_mmio_cb(
    context: *const c_void,
    mem_access: *mut WHV_EMULATOR_MEMORY_ACCESS_INFO,
) -> HRESULT {
    let ctx = unsafe { &mut *(context as *mut EmuCtx<'_>) };
    let mem = unsafe { &mut *mem_access };
    if let Ok(mut devs) = ctx.devices.lock() {
        devs.handle_mmio(mem);
    }
    S_OK
}

unsafe extern "system" fn emu_get_regs_cb(
    context: *const c_void,
    names: *const WHV_REGISTER_NAME,
    count: u32,
    values: *mut WHV_REGISTER_VALUE,
) -> HRESULT {
    let ctx = unsafe { &*(context as *const EmuCtx<'_>) };
    match unsafe {
        WHvGetVirtualProcessorRegisters(
            ctx.vcpu.partition_handle(),
            ctx.vcpu.index(),
            names,
            count,
            values,
        )
    } {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

unsafe extern "system" fn emu_set_regs_cb(
    context: *const c_void,
    names: *const WHV_REGISTER_NAME,
    count: u32,
    values: *const WHV_REGISTER_VALUE,
) -> HRESULT {
    let ctx = unsafe { &*(context as *const EmuCtx<'_>) };
    match unsafe {
        WHvSetVirtualProcessorRegisters(
            ctx.vcpu.partition_handle(),
            ctx.vcpu.index(),
            names,
            count,
            values,
        )
    } {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

unsafe extern "system" fn emu_translate_gva_cb(
    context: *const c_void,
    gva: u64,
    flags: WHV_TRANSLATE_GVA_FLAGS,
    result_code: *mut WHV_TRANSLATE_GVA_RESULT_CODE,
    gpa: *mut u64,
) -> HRESULT {
    let ctx = unsafe { &*(context as *const EmuCtx<'_>) };
    match ctx.vcpu.translate_gva(gva, flags) {
        Ok((res, out_gpa)) => {
            unsafe {
                *result_code = res.ResultCode;
                *gpa = out_gpa;
            }
            S_OK
        }
        Err(_) => HRESULT(-1),
    }
}
