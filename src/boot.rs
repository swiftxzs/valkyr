//! x86_64 64-bit Long Mode setup (with GDT/TSS/4-level identity page tables),
//! ACPI 2.0+ table wiring, Linux/Android GKI `bzImage` loader (`pref_address` +
//! `init_size`-safe initrd placement), and built-in bare-metal WHPX verification guest.

use crate::acpi::{RSDP_GPA, write_acpi_tables};
use crate::memory::{FRAMEBUFFER_GPA, GuestMemory, VIRTIO_MMIO_BASE};
use crate::whpx::{Vcpu, reg64, seg_reg, table_reg};
use windows::Win32::System::Hypervisor::{
    WHV_REGISTER_NAME, WHvX64RegisterCr0, WHvX64RegisterCr3, WHvX64RegisterCr4, WHvX64RegisterCs,
    WHvX64RegisterDs, WHvX64RegisterEfer, WHvX64RegisterEs, WHvX64RegisterFs, WHvX64RegisterGdtr,
    WHvX64RegisterGs, WHvX64RegisterIdtr, WHvX64RegisterRflags, WHvX64RegisterRip,
    WHvX64RegisterRsi, WHvX64RegisterRsp, WHvX64RegisterSs, WHvX64RegisterTr,
};

// Fixed low-memory guest layout (standard Linux x86_64 boot protocol addresses).
pub const GDT_GPA: u64 = 0x0000_0500;
pub const TSS_GPA: u64 = 0x0000_0600;
pub const BOOT_PARAMS_GPA: u64 = 0x0000_7000;
pub const PML4_GPA: u64 = 0x0000_9000;
pub const PDPT_GPA: u64 = 0x0000_A000;
pub const PD_BASE_GPA: u64 = 0x0000_B000; // 4 × 4 KiB PDs -> identity-maps 0..4 GiB via 2 MiB pages
pub const CMDLINE_GPA: u64 = 0x0002_0000;
pub const STACK_TOP_GPA: u64 = 0x0008_F000;
pub const KERNEL_LOAD_GPA: u64 = 0x0010_0000; // 1 MiB fallback

// Control I/O ports exposed by our VMM for zero-overhead guest signaling.
pub const PORT_PRESENT: u16 = 0xF4; // Guest writes frame counter to notify DXGI presenter
pub const PORT_SHUTDOWN: u16 = 0xF5; // Guest writes exit code to halt VM cleanly

// MMIO telemetry registers for interactive cursor/touch in built-in demo guest.
pub const DEMO_INPUT_MMIO_GPA: u64 = VIRTIO_MMIO_BASE + 0x2100;

/// Write a valid 64-bit GDT at `GDT_GPA` (null, 64-bit code `0x08`, data `0x10`,
/// 64-bit busy TSS `0x18..0x27`) so Linux `startup_64` can reload segments safely.
pub fn setup_gdt(mem: &mut GuestMemory) -> Result<(), String> {
    let mut gdt = [0u64; 5];
    gdt[0] = 0x0000_0000_0000_0000; // 0x00: Null
    gdt[1] = 0x00AF_9B00_0000_FFFF; // 0x08: 64-bit Code (L=1, G=1, P=1, S=1, Type=0xB)
    gdt[2] = 0x00CF_9300_0000_FFFF; // 0x10: Flat Data (D/B=1, G=1, P=1, S=1, Type=0x3)
    // 0x18: 16-byte 64-bit TSS descriptor pointing at TSS_GPA (limit = 0x67)
    let base = TSS_GPA;
    let limit = 0x67u64;
    gdt[3] = (limit & 0xFFFF)
        | ((base & 0x00FF_FFFF) << 16)
        | (0x008Bu64 << 40)
        | (((limit >> 16) & 0xF) << 48)
        | (((base >> 24) & 0xFF) << 56);
    gdt[4] = base >> 32;

    for (i, entry) in gdt.iter().enumerate() {
        mem.write_u64(GDT_GPA + (i as u64) * 8, *entry)?;
    }
    Ok(())
}

/// Build 4-level identity page tables mapping `0x0000_0000 .. 0x1_0000_0000` (4 GiB)
/// using 2 MiB huge pages so RAM, VirtIO-MMIO (`0xD000_0000`), shared framebuffer
/// (`0xE000_0000`), IOAPIC (`0xFEC0_0000`), and LAPIC (`0xFEE0_0000`) are all
/// directly addressable in 64-bit Long Mode.
pub fn setup_long_mode_page_tables(mem: &mut GuestMemory) -> Result<(), String> {
    const PRESENT_RW: u64 = 0x03;
    const PRESENT_RW_PS: u64 = 0x83; // 2 MiB page

    mem.write_u64(PML4_GPA, PDPT_GPA | PRESENT_RW)?;

    for gi in 0u64..4 {
        let pd_gpa = PD_BASE_GPA + gi * 0x1000;
        mem.write_u64(PDPT_GPA + gi * 8, pd_gpa | PRESENT_RW)?;
        for mi in 0u64..512 {
            let phys = (gi * 512 + mi) * 0x0020_0000;
            mem.write_u64(pd_gpa + mi * 8, phys | PRESENT_RW_PS)?;
        }
    }
    Ok(())
}

/// Configure a vCPU into 64-bit Long Mode (`CR0.PE|PG`, `CR4.PAE`, `EFER.LME|LMA`)
/// ready to execute directly at `entry_rip` with `rsi = boot_params_gpa`.
pub fn configure_vcpu_long_mode(
    vcpu: &Vcpu<'_>,
    entry_rip: u64,
    rsi: u64,
) -> Result<(), String> {
    let cs = seg_reg(0, 0xFFFF_FFFF, 0x08, 0xA09B);
    let ds = seg_reg(0, 0xFFFF_FFFF, 0x10, 0xC093);
    let tr = seg_reg(TSS_GPA, 0x0067, 0x18, 0x008B);
    let gdtr = table_reg(GDT_GPA, 39);
    let idtr = table_reg(0, 0);

    let names: [WHV_REGISTER_NAME; 17] = [
        WHvX64RegisterCr0,
        WHvX64RegisterCr3,
        WHvX64RegisterCr4,
        WHvX64RegisterEfer,
        WHvX64RegisterCs,
        WHvX64RegisterDs,
        WHvX64RegisterEs,
        WHvX64RegisterFs,
        WHvX64RegisterGs,
        WHvX64RegisterSs,
        WHvX64RegisterTr,
        WHvX64RegisterGdtr,
        WHvX64RegisterIdtr,
        WHvX64RegisterRip,
        WHvX64RegisterRsp,
        WHvX64RegisterRsi,
        WHvX64RegisterRflags,
    ];
    let values = [
        reg64(0x8005_0033), // CR0: PG | AM | WP | NE | ET | MP | PE
        reg64(PML4_GPA),    // CR3
        reg64(0x0000_0620), // CR4: PAE | OSFXSR | OSXMMEXCPT
        reg64(0x0000_0D01), // EFER: NXE | LMA | LME | SCE
        cs,
        ds,
        ds,
        ds,
        ds,
        ds,
        tr,
        gdtr,
        idtr,
        reg64(entry_rip),
        reg64(STACK_TOP_GPA),
        reg64(rsi),
        reg64(0x2), // RFLAGS reserved bit 1
    ];
    vcpu.set_registers(&names, &values)
}

/// Load a standard Linux x86_64 `bzImage` (including Android 14/15 GKI `kernel-ranchu`)
/// and optional `initrd` into guest RAM, writing ACPI 2.0+ tables and an accurate
/// E820 map. Returns the 64-bit entry `RIP` (`startup_64`).
pub fn load_linux_bzimage(
    mem: &mut GuestMemory,
    bzimage: &[u8],
    initrd: Option<&[u8]>,
    cmdline: &str,
    vcpus: u32,
) -> Result<u64, String> {
    if bzimage.len() < 0x268 {
        return Err("bzImage too small (< 0x268 bytes)".into());
    }
    if &bzimage[0x202..0x206] != b"HdrS" {
        return Err("Invalid Linux bzImage: missing 'HdrS' magic at 0x202".into());
    }
    let setup_sects = match bzimage[0x1F1] {
        0 => 4usize,
        n => n as usize,
    };
    let setup_bytes = (setup_sects + 1) * 512;
    if setup_bytes >= bzimage.len() {
        return Err("bzImage setup_sects exceeds file length".into());
    }

    let relocatable = bzimage[0x234] != 0;
    let pref_address = u64::from_le_bytes(bzimage[0x258..0x260].try_into().unwrap());
    let init_size = u32::from_le_bytes(bzimage[0x260..0x264].try_into().unwrap()) as u64;
    let initrd_max = u32::from_le_bytes(bzimage[0x22C..0x230].try_into().unwrap()) as u64;

    let ram_len = mem.len() as u64;
    let low_ram_top = ram_len.min(0xC000_0000);
    let kernel_footprint = init_size.max(bzimage.len() as u64);
    let kernel_load_gpa = if relocatable
        && pref_address >= KERNEL_LOAD_GPA
        && pref_address
            .checked_add(kernel_footprint)
            .and_then(|v| v.checked_add(0x0100_0000))
            .is_some_and(|end| end < low_ram_top)
    {
        pref_address
    } else {
        KERNEL_LOAD_GPA
    };

    // Copy setup_header (0x1F1..min(setup_bytes, 0x290)) into zero-page at BOOT_PARAMS_GPA.
    let hdr_end = setup_bytes.min(0x290);
    mem.write_bytes(BOOT_PARAMS_GPA + 0x1F1, &bzimage[0x1F1..hdr_end])?;

    // Copy protected-mode / 64-bit kernel payload to kernel_load_gpa.
    let payload = &bzimage[setup_bytes..];
    mem.write_bytes(kernel_load_gpa, payload)?;

    // Write kernel command line (NUL-terminated).
    let mut cmd_bytes = cmdline.as_bytes().to_vec();
    cmd_bytes.push(0);
    mem.write_bytes(CMDLINE_GPA, &cmd_bytes)?;

    // Write ACPI 2.0+ tables (RSDP, XSDT, FADT, MADT, DSDT) in E820-reserved BIOS space.
    write_acpi_tables(mem, vcpus)?;

    // Populate boot_params fields.
    mem.write_u64(BOOT_PARAMS_GPA + 0x070, RSDP_GPA)?; // acpi_rsdp_addr (Linux 4.19+/6.1+)
    mem.write_u32(BOOT_PARAMS_GPA + 0x0C8, 0)?; // ext_cmd_line_ptr (high 32 bits of cmdline)
    mem.write_bytes(BOOT_PARAMS_GPA + 0x210, &[0xFF])?; // type_of_loader = custom
    mem.write_bytes(BOOT_PARAMS_GPA + 0x211, &[0x81])?; // loadflags: LOADED_HIGH | CAN_USE_HEAP
    mem.write_u16(BOOT_PARAMS_GPA + 0x224, 0xFE00)?; // heap_end_ptr
    mem.write_u32(BOOT_PARAMS_GPA + 0x228, CMDLINE_GPA as u32)?; // cmd_line_ptr

    // Place initrd safely above the decompressed kernel footprint (`kernel_load_gpa + init_size`).
    if let Some(rd) = initrd {
        let min_rd_gpa = kernel_load_gpa
            .checked_add(init_size.max(payload.len() as u64))
            .and_then(|v| v.checked_add(0x0020_0000))
            .and_then(|v| v.checked_next_multiple_of(0x1000))
            .ok_or_else(|| "initrd base address overflow".to_string())?;
        let initrd_limit = if initrd_max == 0 {
            0x37FF_FFFF
        } else {
            initrd_max
        };
        let max_top = low_ram_top.min(initrd_limit).min(0xBFFF_0000);
        let rd_len = rd.len() as u64;
        if min_rd_gpa.checked_add(rd_len).is_none_or(|end| end > max_top) {
            return Err(format!(
                "Insufficient guest RAM ({} MiB) for kernel init_size ({:#x}) + initrd ({} bytes); use --ram-mb 512 or higher",
                ram_len / (1024 * 1024),
                init_size,
                rd_len
            ));
        }
        let initrd_gpa = ((max_top - rd_len) & !0xFFF).max(min_rd_gpa);
        mem.write_bytes(initrd_gpa, rd)?;
        mem.write_u32(BOOT_PARAMS_GPA + 0x218, initrd_gpa as u32)?; // ramdisk_image
        mem.write_u32(BOOT_PARAMS_GPA + 0x21C, rd_len as u32)?; // ramdisk_size
    }

    // Write 3-entry E820 memory map at boot_params + 0x2D0:
    //   0: 0x0000_0000 .. 0x0009_FC00  (usable low RAM)
    //   1: 0x0009_FC00 .. 0x0010_0000  (reserved EBDA + ACPI BIOS ROM 0xE0000..0xFFFFF)
    //   2: 0x0010_0000 .. min(ram, 3G) (usable high RAM below MMIO hole 0xC000_0000)
    mem.write_bytes(BOOT_PARAMS_GPA + 0x1E8, &[3])?; // e820_entries = 3
    // Entry 0
    mem.write_u64(BOOT_PARAMS_GPA + 0x2D0, 0)?;
    mem.write_u64(BOOT_PARAMS_GPA + 0x2D8, 0x9_FC00)?;
    mem.write_u32(BOOT_PARAMS_GPA + 0x2E0, 1)?;
    // Entry 1 (reserved ACPI/EBDA)
    mem.write_u64(BOOT_PARAMS_GPA + 0x2E4, 0x9_FC00)?;
    mem.write_u64(BOOT_PARAMS_GPA + 0x2EC, 0x0010_0000 - 0x9_FC00)?;
    mem.write_u32(BOOT_PARAMS_GPA + 0x2F4, 2)?;
    // Entry 2 (main RAM)
    let high_size = low_ram_top.saturating_sub(KERNEL_LOAD_GPA);
    mem.write_u64(BOOT_PARAMS_GPA + 0x2F8, KERNEL_LOAD_GPA)?;
    mem.write_u64(BOOT_PARAMS_GPA + 0x300, high_size)?;
    mem.write_u32(BOOT_PARAMS_GPA + 0x308, 1)?;

    setup_gdt(mem)?;
    setup_long_mode_page_tables(mem)?;

    // Linux x86_64 64-bit entry point (`startup_64`) is at `kernel_load_gpa + 0x200`.
    Ok(kernel_load_gpa + 0x200)
}

/// Load a real 64-bit x86_64 guest kernel directly into guest RAM that:
/// 1. Prints a boot message over `COM1` (`0x3F8`) verifying hardware WHPX execution.
/// 2. Probes VirtIO-MMIO magic at `0xD000_0000` (`0x74726976`).
/// 3. Continuously renders a live `width × height` BGRA32 test pattern + interactive
///    cursor/touch crosshair directly into guest framebuffer GPA `0xE000_0000`,
///    signaling `OUT 0xF4, AL` after every frame (or exits after `max_frames` if > 0).
pub fn load_builtin_whpx_guest(
    mem: &mut GuestMemory,
    width: u32,
    height: u32,
    max_frames: u32,
) -> Result<u64, String> {
    setup_gdt(mem)?;
    setup_long_mode_page_tables(mem)?;

    const MSG_GPA: u64 = 0x0010_2000;
    let banner = b"[valkyr-guest] x86_64 WHPX Long Mode active | VirtIO-MMIO ready | Direct FB 0xE0000000\r\n\0";
    mem.write_bytes(MSG_GPA, banner)?;

    let mut code: Vec<u8> = Vec::with_capacity(512);

    // --- 1. Print NUL-terminated banner at MSG_GPA to COM1 (port 0x3F8) ---
    code.extend_from_slice(&[0x48, 0xBE]);
    code.extend_from_slice(&MSG_GPA.to_le_bytes());
    code.extend_from_slice(&[0x66, 0xBA, 0xF8, 0x03]);
    let print_loop = code.len();
    code.push(0xAC); // lodsb
    code.extend_from_slice(&[0x84, 0xC0]); // test al, al
    code.extend_from_slice(&[0x74, 0x00]); // jz print_done
    let jz_print_done_patch = code.len() - 1;
    code.push(0xEE); // out dx, al
    let rel_back = (print_loop as isize) - ((code.len() + 2) as isize);
    code.extend_from_slice(&[0xEB, rel_back as i8 as u8]);
    let print_done = code.len();
    code[jz_print_done_patch] = (print_done - (jz_print_done_patch + 1)) as u8;

    // --- 2. Probe VirtIO-MMIO magic at 0xD000_0000 ---
    code.extend_from_slice(&[0x48, 0xBB]);
    code.extend_from_slice(&VIRTIO_MMIO_BASE.to_le_bytes());
    code.extend_from_slice(&[0x8B, 0x03]); // mov eax, [rbx]

    // --- 3. Live framebuffer render loop ---
    code.extend_from_slice(&[0x45, 0x31, 0xC0]); // xor r8d, r8d
    code.extend_from_slice(&[0x41, 0xB9]); // mov r9d, width
    code.extend_from_slice(&width.to_le_bytes());
    code.extend_from_slice(&[0x41, 0xBA]); // mov r10d, height
    code.extend_from_slice(&height.to_le_bytes());
    code.extend_from_slice(&[0x49, 0xBB]); // mov r11, FRAMEBUFFER_GPA
    code.extend_from_slice(&FRAMEBUFFER_GPA.to_le_bytes());
    code.extend_from_slice(&[0x49, 0xBC]); // mov r12, DEMO_INPUT_MMIO_GPA
    code.extend_from_slice(&DEMO_INPUT_MMIO_GPA.to_le_bytes());
    code.extend_from_slice(&[0x41, 0xBF]); // mov r15d, max_frames
    code.extend_from_slice(&max_frames.to_le_bytes());

    let frame_loop = code.len();
    code.extend_from_slice(&[0x45, 0x8B, 0x2C, 0x24]); // mov r13d, [r12]
    code.extend_from_slice(&[0x4C, 0x89, 0xDF]); // mov rdi, r11
    code.extend_from_slice(&[0x31, 0xC9]); // xor ecx, ecx

    let y_loop = code.len();
    code.extend_from_slice(&[0x31, 0xD2]); // xor edx, edx

    let x_loop = code.len();
    code.extend_from_slice(&[0x89, 0xD0]); // mov eax, edx
    code.extend_from_slice(&[0x31, 0xC8]); // xor eax, ecx
    code.extend_from_slice(&[0x44, 0x01, 0xC0]); // add eax, r8d
    code.extend_from_slice(&[0x25, 0x7F, 0x00, 0x00, 0x00]); // and eax, 0x7F
    code.extend_from_slice(&[0xC1, 0xE0, 0x10]); // shl eax, 16
    code.extend_from_slice(&[0x0D, 0x00, 0x00, 0x00, 0xFF]); // or eax, 0xFF000000

    code.extend_from_slice(&[0x89, 0xCE]);
    code.extend_from_slice(&[0x44, 0x01, 0xC6]);
    code.extend_from_slice(&[0x81, 0xE6, 0xFF, 0x00, 0x00, 0x00]);
    code.extend_from_slice(&[0xC1, 0xE6, 0x08]);
    code.extend_from_slice(&[0x09, 0xF0]);

    code.extend_from_slice(&[0x89, 0xD6]);
    code.extend_from_slice(&[0x44, 0x01, 0xC6]);
    code.extend_from_slice(&[0x44, 0x01, 0xC6]);
    code.extend_from_slice(&[0x81, 0xE6, 0xFF, 0x00, 0x00, 0x00]);
    code.extend_from_slice(&[0x09, 0xF0]);

    // Draw signal yellow crosshair at cursor/touch coords from r13d
    code.extend_from_slice(&[0x45, 0x89, 0xEE]);
    code.extend_from_slice(&[0x41, 0x81, 0xE6, 0xFF, 0xFF, 0x00, 0x00]);
    code.extend_from_slice(&[0x41, 0x29, 0xD6]);
    code.extend_from_slice(&[0x41, 0x83, 0xFE, 0x02]);
    code.extend_from_slice(&[0x76, 0x0E]);

    code.extend_from_slice(&[0x45, 0x89, 0xEE]);
    code.extend_from_slice(&[0x41, 0xC1, 0xEE, 0x10]);
    code.extend_from_slice(&[0x41, 0x29, 0xCE]);
    code.extend_from_slice(&[0x41, 0x83, 0xFE, 0x02]);
    code.extend_from_slice(&[0x77, 0x05]);

    code.extend_from_slice(&[0xB8, 0x00, 0xC4, 0xF5, 0xFF]);
    code.push(0xAB); // stosd

    code.extend_from_slice(&[0xFF, 0xC2]);
    code.extend_from_slice(&[0x44, 0x39, 0xCA]);
    let rel_x = (x_loop as isize) - ((code.len() + 6) as isize);
    code.extend_from_slice(&[0x0F, 0x82]);
    code.extend_from_slice(&(rel_x as i32).to_le_bytes());

    code.extend_from_slice(&[0xFF, 0xC1]);
    code.extend_from_slice(&[0x44, 0x39, 0xD1]);
    let rel_y = (y_loop as isize) - ((code.len() + 6) as isize);
    code.extend_from_slice(&[0x0F, 0x82]);
    code.extend_from_slice(&(rel_y as i32).to_le_bytes());

    // Signal host DXGI presenter via OUT PORT_PRESENT, AL
    code.extend_from_slice(&[0x44, 0x89, 0xC0]);
    code.extend_from_slice(&[0xE6, PORT_PRESENT as u8]);
    code.extend_from_slice(&[0x41, 0xFF, 0xC0]);

    code.extend_from_slice(&[0x45, 0x85, 0xFF]);
    let jz_loop_pos = code.len();
    code.extend_from_slice(&[0x0F, 0x84, 0, 0, 0, 0]);
    code.extend_from_slice(&[0x45, 0x39, 0xF8]);
    let jb_loop_pos = code.len();
    code.extend_from_slice(&[0x0F, 0x82, 0, 0, 0, 0]);

    code.extend_from_slice(&[0x31, 0xC0, 0xE6, PORT_SHUTDOWN as u8, 0xF4]);

    let rel_jz = (frame_loop as isize) - ((jz_loop_pos + 6) as isize);
    code[jz_loop_pos + 2..jz_loop_pos + 6].copy_from_slice(&(rel_jz as i32).to_le_bytes());
    let rel_jb = (frame_loop as isize) - ((jb_loop_pos + 6) as isize);
    code[jb_loop_pos + 2..jb_loop_pos + 6].copy_from_slice(&(rel_jb as i32).to_le_bytes());

    mem.write_bytes(KERNEL_LOAD_GPA, &code)?;
    Ok(KERNEL_LOAD_GPA)
}
