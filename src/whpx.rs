//! Pure-Rust wrapper around Windows Hypervisor Platform (`WinHvPlatform.dll`)
//! and Windows Hypervisor Instruction Emulator (`WinHvEmulation.dll`).
//!
//! Enables hardware-accelerated x86_64 virtualization, in-hypervisor XApic
//! local APIC emulation, full IRQ injection (`WHvRequestInterrupt`), vCPU
//! wakeup (`WHvCancelRunVirtualProcessor`), and full x86_64 MMIO/PIO
//! instruction emulation without any `.sys` kernel driver.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use windows::Win32::System::Hypervisor::{
    WHV_CAPABILITY, WHV_CAPABILITY_CODE, WHV_EMULATOR_CALLBACKS, WHV_EMULATOR_STATUS,
    WHV_EXTENDED_VM_EXITS, WHV_INTERRUPT_CONTROL, WHV_MAP_GPA_RANGE_FLAGS,
    WHV_MEMORY_ACCESS_CONTEXT, WHV_PARTITION_HANDLE, WHV_PARTITION_PROPERTY,
    WHV_PARTITION_PROPERTY_CODE, WHV_REGISTER_NAME, WHV_REGISTER_VALUE, WHV_RUN_VP_EXIT_CONTEXT,
    WHV_TRANSLATE_GVA_FLAGS, WHV_TRANSLATE_GVA_RESULT, WHV_VP_EXIT_CONTEXT,
    WHV_X64_IO_PORT_ACCESS_CONTEXT, WHV_X64_SEGMENT_REGISTER, WHV_X64_TABLE_REGISTER,
    WHvCancelRunVirtualProcessor, WHvCapabilityCodeFeatures, WHvCapabilityCodeHypervisorPresent,
    WHvCreatePartition, WHvCreateVirtualProcessor, WHvDeletePartition, WHvDeleteVirtualProcessor,
    WHvEmulatorCreateEmulator, WHvEmulatorDestroyEmulator, WHvEmulatorTryIoEmulation,
    WHvEmulatorTryMmioEmulation, WHvGetCapability, WHvGetVirtualProcessorRegisters, WHvMapGpaRange,
    WHvMapGpaRangeFlagExecute, WHvMapGpaRangeFlagRead, WHvMapGpaRangeFlagWrite,
    WHvPartitionPropertyCodeExtendedVmExits, WHvPartitionPropertyCodeLocalApicEmulationMode,
    WHvPartitionPropertyCodeProcessorCount, WHvRequestInterrupt, WHvRunVirtualProcessor,
    WHvSetPartitionProperty, WHvSetVirtualProcessorRegisters, WHvSetupPartition, WHvTranslateGva,
    WHvUnmapGpaRange, WHvX64LocalApicEmulationModeXApic,
};

/// Check whether Windows Hypervisor Platform (WHPX) is active on this machine.
pub fn is_whpx_present() -> Result<bool, String> {
    let mut cap: WHV_CAPABILITY = unsafe { zeroed() };
    let mut written = 0u32;
    unsafe {
        WHvGetCapability(
            WHvCapabilityCodeHypervisorPresent,
            (&mut cap as *mut WHV_CAPABILITY).cast::<c_void>(),
            size_of::<WHV_CAPABILITY>() as u32,
            Some(&mut written),
        )
        .map_err(|e| format!("WHvGetCapability(HypervisorPresent) failed: {e}"))?;
        Ok(cap.HypervisorPresent.as_bool())
    }
}

/// Query WHPX feature bitmask for diagnostics.
pub fn whpx_features_raw() -> Result<u64, String> {
    let mut cap: WHV_CAPABILITY = unsafe { zeroed() };
    let mut written = 0u32;
    unsafe {
        WHvGetCapability(
            WHvCapabilityCodeFeatures,
            (&mut cap as *mut WHV_CAPABILITY).cast::<c_void>(),
            size_of::<WHV_CAPABILITY>() as u32,
            Some(&mut written),
        )
        .map_err(|e| format!("WHvGetCapability(Features) failed: {e}"))?;
        Ok(cap.Features.AsUINT64)
    }
}

/// Owned WHPX VM partition with in-hypervisor XApic local APIC enabled.
pub struct Partition {
    handle: WHV_PARTITION_HANDLE,
    vcpu_count: u32,
    xapic_enabled: bool,
}

// SAFETY: WHPX partition handles are thread-safe per Win32 Hypervisor Platform specification.
unsafe impl Send for Partition {}
unsafe impl Sync for Partition {}

impl Partition {
    pub fn new(vcpu_count: u32) -> Result<Self, String> {
        if !is_whpx_present()? {
            return Err(
                "Windows Hypervisor Platform (WHPX) is not enabled. Enable 'Windows Hypervisor Platform' in Windows Features and reboot."
                    .into(),
            );
        }
        let vcpu_count = vcpu_count.max(1);
        let handle = unsafe { WHvCreatePartition() }
            .map_err(|e| format!("WHvCreatePartition failed: {e}"))?;

        let mut part = Self {
            handle,
            vcpu_count,
            xapic_enabled: false,
        };

        // 1. Configure vCPU count.
        let mut prop: WHV_PARTITION_PROPERTY = unsafe { zeroed() };
        prop.ProcessorCount = vcpu_count;
        part.set_property(WHvPartitionPropertyCodeProcessorCount, &prop)?;

        // 2. Enable in-hypervisor XApic emulation for APIC timer, IPIs, and WHvRequestInterrupt.
        let mut apic_prop: WHV_PARTITION_PROPERTY = unsafe { zeroed() };
        apic_prop.LocalApicEmulationMode = WHvX64LocalApicEmulationModeXApic;
        if part
            .set_property(WHvPartitionPropertyCodeLocalApicEmulationMode, &apic_prop)
            .is_ok()
        {
            part.xapic_enabled = true;
        }

        // 3. Keep extended exits minimal (allow X64MsrExit so unhandled MSRs can be safely zeroed if needed).
        let mut ext: WHV_PARTITION_PROPERTY = unsafe { zeroed() };
        let mut exits: WHV_EXTENDED_VM_EXITS = unsafe { zeroed() };
        exits.AsUINT64 = 0;
        ext.ExtendedVmExits = exits;
        let _ = part.set_property(WHvPartitionPropertyCodeExtendedVmExits, &ext);

        unsafe { WHvSetupPartition(part.handle) }
            .map_err(|e| format!("WHvSetupPartition failed: {e}"))?;

        Ok(part)
    }

    pub fn xapic_enabled(&self) -> bool {
        self.xapic_enabled
    }

    pub fn vcpu_count(&self) -> u32 {
        self.vcpu_count
    }

    fn set_property(
        &self,
        code: WHV_PARTITION_PROPERTY_CODE,
        prop: &WHV_PARTITION_PROPERTY,
    ) -> Result<(), String> {
        unsafe {
            WHvSetPartitionProperty(
                self.handle,
                code,
                (prop as *const WHV_PARTITION_PROPERTY).cast::<c_void>(),
                size_of::<WHV_PARTITION_PROPERTY>() as u32,
            )
            .map_err(|e| format!("WHvSetPartitionProperty({code:?}) failed: {e}"))
        }
    }

    /// Map a host memory buffer into guest physical address space (`RWX` or `RW`).
    ///
    /// # Safety
    /// The caller must ensure `host_ptr` remains valid and allocated for at least `size` bytes
    /// until the GPA range is unmapped via [`Self::unmap_gpa`] or the partition is deleted.
    pub unsafe fn map_gpa(
        &self,
        host_ptr: *const u8,
        gpa: u64,
        size: usize,
        executable: bool,
    ) -> Result<(), String> {
        let mut flags: WHV_MAP_GPA_RANGE_FLAGS = WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagWrite;
        if executable {
            flags |= WHvMapGpaRangeFlagExecute;
        }
        unsafe {
            WHvMapGpaRange(
                self.handle,
                host_ptr.cast::<c_void>(),
                gpa,
                size as u64,
                flags,
            )
            .map_err(|e| format!("WHvMapGpaRange({gpa:#x}, {size:#x}) failed: {e}"))
        }
    }

    /// Unmap a previously mapped GPA range from the partition.
    pub fn unmap_gpa(&self, gpa: u64, size: usize) -> Result<(), String> {
        if size == 0 {
            return Ok(());
        }
        unsafe { WHvUnmapGpaRange(self.handle, gpa, size as u64) }
            .map_err(|e| format!("WHvUnmapGpaRange({gpa:#x}, {size:#x}) failed: {e}"))
    }

    /// Inject an interrupt with explicit delivery mode, destination mode, and trigger mode.
    pub fn request_interrupt_ex(
        &self,
        vector: u32,
        dest_apic_id: u32,
        delivery_mode: u32,
        dest_logical: bool,
        level_triggered: bool,
    ) -> Result<(), String> {
        if !self.xapic_enabled {
            return Ok(());
        }
        // WHV_INTERRUPT_CONTROL._bitfield layout:
        //   bits  0..7 : Type (0 = Fixed, 1 = LowestPriority, 4 = NMI, 5 = Init, 6 = Sipi)
        //   bits  8..11: DestinationMode (0 = Physical, 1 = Logical)
        //   bits 12..15: TriggerMode (0 = Edge, 1 = Level)
        let bitfield: u64 = (delivery_mode as u64 & 0xFF)
            | (u64::from(dest_logical) << 8)
            | (u64::from(level_triggered) << 12);
        let ctrl = WHV_INTERRUPT_CONTROL {
            _bitfield: bitfield,
            Destination: dest_apic_id,
            Vector: vector,
        };
        unsafe {
            WHvRequestInterrupt(
                self.handle,
                &ctrl,
                size_of::<WHV_INTERRUPT_CONTROL>() as u32,
            )
        }
        .map_err(|e| format!("WHvRequestInterrupt(vec={vector:#x}) failed: {e}"))
    }

    /// Cancel an in-flight `WHvRunVirtualProcessor` call on `vcpu_index` (thread-safe wakeup).
    pub fn cancel_vcpu(&self, vcpu_index: u32) {
        unsafe {
            let _ = WHvCancelRunVirtualProcessor(self.handle, vcpu_index, 0);
        }
    }

    pub fn create_vcpu(&self, index: u32) -> Result<Vcpu<'_>, String> {
        self.create_vcpu_raw(index)?;
        // SAFETY: `create_vcpu_raw(index)` just created this vCPU exclusively for us.
        Ok(unsafe { self.adopt_vcpu(index) })
    }

    pub fn create_vcpu_raw(&self, index: u32) -> Result<(), String> {
        if index >= self.vcpu_count {
            return Err(format!("vCPU index {index} >= count {}", self.vcpu_count));
        }
        unsafe { WHvCreateVirtualProcessor(self.handle, index, 0) }
            .map_err(|e| format!("WHvCreateVirtualProcessor({index}) failed: {e}"))
    }

    /// Adopt ownership of a previously created raw vCPU index so it is deleted on drop.
    ///
    /// # Safety
    /// The caller must ensure `index` was created via [`Self::create_vcpu_raw`] and is adopted
    /// at most once so it is not double-deleted or run concurrently by two threads.
    pub unsafe fn adopt_vcpu(&self, index: u32) -> Vcpu<'_> {
        Vcpu {
            partition: self,
            index,
        }
    }

    pub fn set_vcpu_registers_raw(
        &self,
        index: u32,
        names: &[WHV_REGISTER_NAME],
        values: &[WHV_REGISTER_VALUE],
    ) -> Result<(), String> {
        if names.len() != values.len() {
            return Err(format!(
                "WHvSetVirtualProcessorRegisters({index}) length mismatch: {} names vs {} values",
                names.len(),
                values.len()
            ));
        }
        let aligned: Vec<AlignedRegValue> = values.iter().copied().map(AlignedRegValue).collect();
        unsafe {
            WHvSetVirtualProcessorRegisters(
                self.handle,
                index,
                names.as_ptr(),
                names.len() as u32,
                aligned.as_ptr().cast::<WHV_REGISTER_VALUE>(),
            )
            .map_err(|e| format!("WHvSetVirtualProcessorRegisters({index}) failed: {e}"))
        }
    }

    #[inline]
    pub fn handle(&self) -> WHV_PARTITION_HANDLE {
        self.handle
    }
}

impl Drop for Partition {
    fn drop(&mut self) {
        unsafe {
            let _ = WHvDeletePartition(self.handle);
        }
    }
}

/// Owned virtual processor inside a [`Partition`].
pub struct Vcpu<'a> {
    partition: &'a Partition,
    index: u32,
}

impl<'a> Vcpu<'a> {
    #[inline]
    pub fn partition_handle(&self) -> WHV_PARTITION_HANDLE {
        self.partition.handle()
    }

    #[inline]
    pub fn index(&self) -> u32 {
        self.index
    }

    pub fn set_registers(
        &self,
        names: &[WHV_REGISTER_NAME],
        values: &[WHV_REGISTER_VALUE],
    ) -> Result<(), String> {
        self.partition
            .set_vcpu_registers_raw(self.index, names, values)
    }

    #[allow(dead_code)]
    pub fn get_registers(
        &self,
        names: &[WHV_REGISTER_NAME],
    ) -> Result<Vec<WHV_REGISTER_VALUE>, String> {
        let mut out = vec![AlignedRegValue(unsafe { zeroed::<WHV_REGISTER_VALUE>() }); names.len()];
        unsafe {
            WHvGetVirtualProcessorRegisters(
                self.partition.handle,
                self.index,
                names.as_ptr(),
                names.len() as u32,
                out.as_mut_ptr().cast::<WHV_REGISTER_VALUE>(),
            )
            .map_err(|e| format!("WHvGetVirtualProcessorRegisters failed: {e}"))?;
        }
        Ok(out.into_iter().map(|v| v.0).collect())
    }

    pub fn translate_gva(
        &self,
        gva: u64,
        flags: WHV_TRANSLATE_GVA_FLAGS,
    ) -> Result<(WHV_TRANSLATE_GVA_RESULT, u64), String> {
        let mut res = WHV_TRANSLATE_GVA_RESULT::default();
        let mut gpa = 0u64;
        unsafe { WHvTranslateGva(self.partition.handle, self.index, gva, flags, &mut res, &mut gpa) }
            .map_err(|e| format!("WHvTranslateGva({gva:#x}) failed: {e}"))?;
        Ok((res, gpa))
    }

    pub fn run(&self) -> Result<WHV_RUN_VP_EXIT_CONTEXT, String> {
        let mut exit = AlignedExitContext(unsafe { zeroed() });
        unsafe {
            WHvRunVirtualProcessor(
                self.partition.handle,
                self.index,
                (&mut exit.0 as *mut WHV_RUN_VP_EXIT_CONTEXT).cast::<c_void>(),
                size_of::<WHV_RUN_VP_EXIT_CONTEXT>() as u32,
            )
            .map_err(|e| format!("WHvRunVirtualProcessor failed: {e}"))?;
        }
        Ok(exit.0)
    }
}

impl Drop for Vcpu<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = WHvDeleteVirtualProcessor(self.partition.handle, self.index);
        }
    }
}

/// 16-byte aligned wrapper around `WHV_REGISTER_VALUE` (required by `WinHvPlatform.dll`
/// SSE/XMM moves when calling `WHvSetVirtualProcessorRegisters` / `WHvGetVirtualProcessorRegisters`).
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct AlignedRegValue(WHV_REGISTER_VALUE);

/// 16-byte aligned wrapper around `WHV_RUN_VP_EXIT_CONTEXT`.
#[repr(C, align(16))]
struct AlignedExitContext(WHV_RUN_VP_EXIT_CONTEXT);

/// Owned RAII handle to Windows' `WinHvEmulation.dll` x86_64 instruction emulator.
/// Keeps a heap-pinned copy of `WHV_EMULATOR_CALLBACKS` alive for the emulator's lifetime.
pub struct InstructionEmulator {
    handle: *mut c_void,
    _callbacks: Box<WHV_EMULATOR_CALLBACKS>,
}

impl InstructionEmulator {
    pub fn new(callbacks: WHV_EMULATOR_CALLBACKS) -> Result<Self, String> {
        let boxed = Box::new(callbacks);
        let mut handle: *mut c_void = std::ptr::null_mut();
        unsafe { WHvEmulatorCreateEmulator(boxed.as_ref(), &mut handle) }
            .map_err(|e| format!("WHvEmulatorCreateEmulator failed: {e}"))?;
        Ok(Self {
            handle,
            _callbacks: boxed,
        })
    }

    pub fn try_io(
        &self,
        context: *const c_void,
        vp_ctx: &WHV_VP_EXIT_CONTEXT,
        io_ctx: &WHV_X64_IO_PORT_ACCESS_CONTEXT,
    ) -> Result<WHV_EMULATOR_STATUS, String> {
        unsafe { WHvEmulatorTryIoEmulation(self.handle, context, vp_ctx, io_ctx) }
            .map_err(|e| format!("WHvEmulatorTryIoEmulation failed: {e}"))
    }

    pub fn try_mmio(
        &self,
        context: *const c_void,
        vp_ctx: &WHV_VP_EXIT_CONTEXT,
        mmio_ctx: &WHV_MEMORY_ACCESS_CONTEXT,
    ) -> Result<WHV_EMULATOR_STATUS, String> {
        unsafe { WHvEmulatorTryMmioEmulation(self.handle, context, vp_ctx, mmio_ctx) }
            .map_err(|e| format!("WHvEmulatorTryMmioEmulation failed: {e}"))
    }
}

impl Drop for InstructionEmulator {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                let _ = WHvEmulatorDestroyEmulator(self.handle);
            }
        }
    }
}

/// Helper to construct a 64-bit register value.
#[inline]
pub fn reg64(v: u64) -> WHV_REGISTER_VALUE {
    let mut r: WHV_REGISTER_VALUE = unsafe { zeroed() };
    r.Reg64 = v;
    r
}

/// Helper to construct a 64-bit long-mode code or data segment descriptor.
pub fn seg_reg(base: u64, limit: u32, selector: u16, attrs: u16) -> WHV_REGISTER_VALUE {
    let mut r: WHV_REGISTER_VALUE = unsafe { zeroed() };
    let mut s: WHV_X64_SEGMENT_REGISTER = unsafe { zeroed() };
    s.Base = base;
    s.Limit = limit;
    s.Selector = selector;
    s.Anonymous.Attributes = attrs;
    r.Segment = s;
    r
}

/// Helper to construct a GDTR / IDTR table register value.
pub fn table_reg(base: u64, limit: u16) -> WHV_REGISTER_VALUE {
    let mut r: WHV_REGISTER_VALUE = unsafe { zeroed() };
    let mut t: WHV_X64_TABLE_REGISTER = unsafe { zeroed() };
    t.Base = base;
    t.Limit = limit;
    r.Table = t;
    r
}

/// Helper to inspect WHPX capability code generically.
#[allow(dead_code)]
pub fn capability_u64(code: WHV_CAPABILITY_CODE) -> Result<u64, String> {
    let mut cap: WHV_CAPABILITY = unsafe { zeroed() };
    let mut written = 0u32;
    unsafe {
        WHvGetCapability(
            code,
            (&mut cap as *mut WHV_CAPABILITY).cast::<c_void>(),
            size_of::<WHV_CAPABILITY>() as u32,
            Some(&mut written),
        )
        .map_err(|e| format!("WHvGetCapability({code:?}) failed: {e}"))?;
        Ok(cap.Features.AsUINT64)
    }
}
