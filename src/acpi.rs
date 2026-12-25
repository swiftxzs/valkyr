//! Minimal ACPI 2.0+ table generator (RSDP, XSDT, FADT, MADT, DSDT) placed in
//! the E820-reserved BIOS region (`0x000E_0000 .. 0x000F_FFFF`) so unmodified
//! Linux 6.1+ and Android 14/15 GKI `x86_64` kernels discover Local APIC,
//! IOAPIC (`0xFEC0_0000`), SMP vCPUs, and the 3.58 MHz ACPI PM Timer (`0x608`).

use crate::boot::PORT_SHUTDOWN;
use crate::memory::GuestMemory;

pub const RSDP_GPA: u64 = 0x000E_0000;
const XSDT_GPA: u64 = 0x000E_0100;
const FADT_GPA: u64 = 0x000E_0200;
const MADT_GPA: u64 = 0x000E_0400;
const DSDT_GPA: u64 = 0x000E_0800;

pub const IOAPIC_GPA: u64 = 0xFEC0_0000;
pub const LAPIC_GPA: u64 = 0xFEE0_0000;
pub const ACPI_PM1A_EVT_PORT: u16 = 0x0600;
pub const ACPI_PM1A_CNT_PORT: u16 = 0x0604;
pub const ACPI_PM_TIMER_PORT: u16 = 0x0608;

fn acpi_checksum(data: &[u8]) -> u8 {
    let sum = data.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    0u8.wrapping_sub(sum)
}

fn fill_sdt_header(
    buf: &mut [u8],
    sig: &[u8; 4],
    rev: u8,
    oem_id: &[u8; 6],
    oem_table_id: &[u8; 8],
) {
    let len = buf.len() as u32;
    buf[0..4].copy_from_slice(sig);
    buf[4..8].copy_from_slice(&len.to_le_bytes());
    buf[8] = rev;
    buf[9] = 0; // checksum filled last
    buf[10..16].copy_from_slice(oem_id);
    buf[16..24].copy_from_slice(oem_table_id);
    buf[24..28].copy_from_slice(&1u32.to_le_bytes()); // OEM revision
    buf[28..32].copy_from_slice(b"DRVM"); // Creator ID
    buf[32..36].copy_from_slice(&1u32.to_le_bytes()); // Creator revision
}

fn finalize_sdt(buf: &mut [u8]) {
    buf[9] = 0;
    buf[9] = acpi_checksum(buf);
}

/// Encode an AML `PkgLength` prefix for a body of `body_len` bytes.
fn aml_pkg_len(body_len: usize) -> Vec<u8> {
    if body_len + 1 < 64 {
        vec![(body_len + 1) as u8]
    } else if body_len + 2 < 4096 {
        let total = body_len + 2;
        vec![(0x40 | (total & 0x0F)) as u8, ((total >> 4) & 0xFF) as u8]
    } else {
        let total = body_len + 3;
        vec![
            (0x80 | (total & 0x0F)) as u8,
            ((total >> 4) & 0xFF) as u8,
            ((total >> 12) & 0xFF) as u8,
        ]
    }
}

fn aml_package(num_elements: u8, elements: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(1 + elements.len());
    body.push(num_elements);
    body.extend_from_slice(elements);
    let mut out = vec![0x12]; // PackageOp
    out.extend_from_slice(&aml_pkg_len(body.len()));
    out.extend_from_slice(&body);
    out
}

fn aml_buffer(bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(3 + bytes.len());
    if bytes.len() <= 0xFF {
        body.push(0x0A); // BytePrefix
        body.push(bytes.len() as u8);
    } else {
        body.push(0x0B); // WordPrefix
        body.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    }
    body.extend_from_slice(bytes);
    let mut out = vec![0x11]; // BufferOp
    out.extend_from_slice(&aml_pkg_len(body.len()));
    out.extend_from_slice(&body);
    out
}

/// Build an ACPI 2.0+ DSDT declaring `\_SB.PCI0` (`PNP0A03` host bridge, Bus 0,
/// 256 MiB MMIO aperture `0xC000_0000..0xCFFF_FFFF`, and `_PRT` INTx -> IOAPIC GSI
/// routing for VirtIO-PCI devices on slots `1..=8`).
fn build_dsdt_with_pci0() -> Vec<u8> {
    let mut pci_body: Vec<u8> = Vec::with_capacity(512);

    // Name (_HID, EisaId ("PNP0A03")) -> 0x030AD041
    pci_body.push(0x08); // NameOp
    pci_body.extend_from_slice(b"_HID");
    pci_body.push(0x0C); // DWordPrefix
    pci_body.extend_from_slice(&0x030A_D041u32.to_le_bytes());

    // Name (_UID, Zero)
    pci_body.push(0x08);
    pci_body.extend_from_slice(b"_UID");
    pci_body.push(0x00);

    // Name (_BBN, Zero)
    pci_body.push(0x08);
    pci_body.extend_from_slice(b"_BBN");
    pci_body.push(0x00);

    // Name (_ADR, Zero)
    pci_body.push(0x08);
    pci_body.extend_from_slice(b"_ADR");
    pci_body.push(0x00);

    // Name (_CRS, ResourceTemplate() { Bus 0..0, I/O 0..0xCF7, I/O 0xD00..0xFFFF, Mem 0xC0000000..0xCFFFFFFF })
    let mut crs: Vec<u8> = Vec::with_capacity(96);
    // Word Bus Number Descriptor (Bus 0..0, len 1)
    crs.extend_from_slice(&[
        0x88, 0x0D, 0x00, // Word Address Space Descriptor, len 13
        0x02, // Resource Type: Bus Number Range
        0x0C, // General Flags: MinFixed | MaxFixed
        0x00, // Type Specific Flags
        0x00, 0x00, // Granularity
        0x00, 0x00, // Min = 0
        0x00, 0x00, // Max = 0
        0x00, 0x00, // Translation
        0x01, 0x00, // Length = 1
    ]);
    // Word I/O Range: 0x0000..0x0CF7
    crs.extend_from_slice(&[
        0x88, 0x0D, 0x00, 0x01, 0x0C, 0x03, 0x00, 0x00, 0x00, 0x00, 0xF7, 0x0C, 0x00, 0x00, 0xF8,
        0x0C,
    ]);
    // Word I/O Range: 0x0D00..0xFFFF
    crs.extend_from_slice(&[
        0x88, 0x0D, 0x00, 0x01, 0x0C, 0x03, 0x00, 0x00, 0x00, 0x0D, 0xFF, 0xFF, 0x00, 0x00, 0x00,
        0xF3,
    ]);
    // DWord Memory Range: 0xC000_0000..0xCFFF_FFFF (256 MiB PCI MMIO window)
    crs.extend_from_slice(&[
        0x87, 0x17, 0x00, // DWord Address Space Descriptor, len 23
        0x00, // Memory Range
        0x0C, // MinFixed | MaxFixed
        0x01, // Read/Write
    ]);
    crs.extend_from_slice(&0u32.to_le_bytes()); // Granularity
    crs.extend_from_slice(&0xC000_0000u32.to_le_bytes()); // Min
    crs.extend_from_slice(&0xCFFF_FFFFu32.to_le_bytes()); // Max
    crs.extend_from_slice(&0u32.to_le_bytes()); // Translation
    crs.extend_from_slice(&0x1000_0000u32.to_le_bytes()); // Length
    // End Tag
    crs.extend_from_slice(&[0x79, 0x00]);

    pci_body.push(0x08);
    pci_body.extend_from_slice(b"_CRS");
    pci_body.extend_from_slice(&aml_buffer(&crs));

    // Name (_PRT, Package() { ... }) mapping PCI slots (dev, INTA) -> IOAPIC GSI:
    //   00:01.0 -> GSI 10 (virtio-gpu)
    //   00:02.0 -> GSI 11 (virtio-input)
    //   00:03.0 -> GSI 12 (virtio-console)
    //   00:04.0 -> GSI 13 (virtio-blk system)
    //   00:06.0 -> GSI 14 (virtio-blk metadata)
    //   00:07.0 -> GSI 15 (virtio-blk userdata)
    //   00:08.0 -> GSI 16 (virtio-blk vendor)
    let routes: &[(u32, u8)] = &[
        (1, 10),
        (2, 11),
        (3, 12),
        (4, 13),
        (5, 17),
        (6, 14),
        (7, 15),
        (8, 16),
    ];
    let mut prt_elems = Vec::new();
    for &(dev, gsi) in routes {
        let mut entry = Vec::with_capacity(12);
        entry.push(0x0C); // DWordPrefix: (dev << 16) | 0xFFFF
        entry.extend_from_slice(&((dev << 16) | 0xFFFF).to_le_bytes());
        entry.push(0x00); // Pin 0 (INTA#)
        entry.push(0x00); // Source = 0 (direct GSI)
        entry.push(0x0A); // BytePrefix
        entry.push(gsi);
        prt_elems.extend_from_slice(&aml_package(4, &entry));
    }
    pci_body.push(0x08);
    pci_body.extend_from_slice(b"_PRT");
    pci_body.extend_from_slice(&aml_package(routes.len() as u8, &prt_elems));

    // Device (PCI0) { pci_body }
    let mut dev_inner = Vec::with_capacity(4 + pci_body.len());
    dev_inner.extend_from_slice(b"PCI0");
    dev_inner.extend_from_slice(&pci_body);
    let mut dev_op = vec![0x5B, 0x82]; // ExtOpPrefix + DeviceOp
    dev_op.extend_from_slice(&aml_pkg_len(dev_inner.len()));
    dev_op.extend_from_slice(&dev_inner);

    // Scope (\_SB) { Device (PCI0) { ... } }
    let mut sb_inner = Vec::with_capacity(5 + dev_op.len());
    sb_inner.push(0x5C); // RootChar '\'
    sb_inner.extend_from_slice(b"_SB_");
    sb_inner.extend_from_slice(&dev_op);
    let mut scope_op = vec![0x10]; // ScopeOp
    scope_op.extend_from_slice(&aml_pkg_len(sb_inner.len()));
    scope_op.extend_from_slice(&sb_inner);

    let mut dsdt = vec![0u8; 36 + scope_op.len()];
    dsdt[36..].copy_from_slice(&scope_op);
    fill_sdt_header(&mut dsdt, b"DSDT", 2, b"DROIDV", b"DROIDDSD");
    finalize_sdt(&mut dsdt);
    dsdt
}

/// Write RSDP, XSDT, FADT, MADT, and DSDT into guest memory for `vcpus` processors.
pub fn write_acpi_tables(mem: &mut GuestMemory, vcpus: u32) -> Result<u64, String> {
    let vcpus = vcpus.clamp(1, 64);

    // 1. DSDT declaring `\_SB.PCI0` (`PNP0A03`) + `_CRS` + `_PRT` IRQ routing.
    let dsdt = build_dsdt_with_pci0();
    mem.write_bytes(DSDT_GPA, &dsdt)?;

    // 2. FADT (FACP, rev 6, 276 bytes) with ACPI PM Timer at 0x608 + Reset Reg at PORT_SHUTDOWN.
    let mut fadt = [0u8; 276];
    fill_sdt_header(&mut fadt, b"FACP", 6, b"DROIDV", b"DROIDFAD");
    // Offset 40: 32-bit DSDT pointer
    fadt[40..44].copy_from_slice(&(DSDT_GPA as u32).to_le_bytes());
    // Offset 45: Preferred_PM_Profile = 0 (Unspecified)
    // Offset 46..48: SCI_INT = 9
    fadt[46..48].copy_from_slice(&9u16.to_le_bytes());
    // Offset 56..60: PM1a_EVT_BLK (0x600)
    fadt[56..60].copy_from_slice(&(ACPI_PM1A_EVT_PORT as u32).to_le_bytes());
    // Offset 64..68: PM1a_CNT_BLK (0x604)
    fadt[64..68].copy_from_slice(&(ACPI_PM1A_CNT_PORT as u32).to_le_bytes());
    // Offset 76..80: PM_TMR_BLK (0x608)
    fadt[76..80].copy_from_slice(&(ACPI_PM_TIMER_PORT as u32).to_le_bytes());
    // Offset 88: PM1_EVT_LEN = 4, Offset 89: PM1_CNT_LEN = 2, Offset 91: PM_TMR_LEN = 4
    fadt[88] = 4;
    fadt[89] = 2;
    fadt[91] = 4;
    // Offset 109..111: IAPC_BOOT_ARCH = 0 (no legacy 8042 / no VGA probing needed)
    // Offset 112..116: Flags:
    //   bit 4 (PWR_BUTTON) | bit 5 (SLP_BUTTON) | bit 8 (TMR_VAL_EXT = 32-bit PM timer) | bit 10 (RESET_REG_SUP)
    let fadt_flags: u32 = (1 << 4) | (1 << 5) | (1 << 8) | (1 << 10);
    fadt[112..116].copy_from_slice(&fadt_flags.to_le_bytes());
    // Offset 116..128: RESET_REG (GAS: System I/O = 1, 8-bit width, offset 0, byte access = 1, addr = PORT_SHUTDOWN)
    fadt[116] = 1; // AddressSpaceID = System I/O
    fadt[117] = 8; // BitWidth
    fadt[118] = 0; // BitOffset
    fadt[119] = 1; // AccessSize = Byte
    fadt[120..128].copy_from_slice(&(PORT_SHUTDOWN as u64).to_le_bytes());
    // Offset 128: RESET_VALUE = 1
    fadt[128] = 1;
    // Offset 140..148: X_DSDT (64-bit)
    fadt[140..148].copy_from_slice(&DSDT_GPA.to_le_bytes());
    // Offset 148..160: X_PM1a_EVT_BLK (GAS: System I/O, 32-bit, addr = 0x600)
    fadt[148] = 1;
    fadt[149] = 32;
    fadt[151] = 2;
    fadt[152..160].copy_from_slice(&(ACPI_PM1A_EVT_PORT as u64).to_le_bytes());
    // Offset 172..184: X_PM1a_CNT_BLK (GAS: System I/O, 16-bit, addr = 0x604)
    fadt[172] = 1;
    fadt[173] = 16;
    fadt[175] = 2;
    fadt[176..184].copy_from_slice(&(ACPI_PM1A_CNT_PORT as u64).to_le_bytes());
    // Offset 208..220: X_PM_TMR_BLK (GAS: System I/O = 1, 32-bit, addr = ACPI_PM_TIMER_PORT)
    fadt[208] = 1;
    fadt[209] = 32;
    fadt[210] = 0;
    fadt[211] = 3; // Dword access
    fadt[212..220].copy_from_slice(&(ACPI_PM_TIMER_PORT as u64).to_le_bytes());
    finalize_sdt(&mut fadt);
    mem.write_bytes(FADT_GPA, &fadt)?;

    // 3. MADT (APIC): LAPIC + vCPU entries + IOAPIC + IRQ0->GSI2 override.
    let mut madt = Vec::with_capacity(128 + (vcpus as usize) * 8);
    madt.resize(44, 0);
    // Offset 36..40: Local Interrupt Controller Address
    madt[36..40].copy_from_slice(&(LAPIC_GPA as u32).to_le_bytes());
    // Offset 40..44: Flags (bit 0 = PCAT_COMPAT, dual 8259 PICs present)
    madt[40..44].copy_from_slice(&1u32.to_le_bytes());

    // Processor Local APIC entries (Type 0, Length 8)
    for cpu in 0..vcpus {
        madt.extend_from_slice(&[
            0,          // Type: Processor Local APIC
            8,          // Length
            cpu as u8,  // ACPI Processor UID
            cpu as u8,  // APIC ID
            1, 0, 0, 0, // Flags: Enabled
        ]);
    }

    // I/O APIC entry (Type 1, Length 12)
    let mut ioapic = [0u8; 12];
    ioapic[0] = 1; // Type: I/O APIC
    ioapic[1] = 12;
    ioapic[2] = 0; // I/O APIC ID
    ioapic[4..8].copy_from_slice(&(IOAPIC_GPA as u32).to_le_bytes());
    ioapic[8..12].copy_from_slice(&0u32.to_le_bytes()); // GSI base = 0
    madt.extend_from_slice(&ioapic);

    // Interrupt Source Override: ISA IRQ 0 -> GSI 2 (Type 2, Length 10)
    let mut iso0 = [0u8; 10];
    iso0[0] = 2;
    iso0[1] = 10;
    iso0[2] = 0; // Bus: ISA
    iso0[3] = 0; // Source IRQ 0
    iso0[4..8].copy_from_slice(&2u32.to_le_bytes()); // GSI 2
    iso0[8..10].copy_from_slice(&0u16.to_le_bytes()); // Conforms to bus spec
    madt.extend_from_slice(&iso0);

    fill_sdt_header(&mut madt, b"APIC", 3, b"DROIDV", b"DROIDMAD");
    finalize_sdt(&mut madt);
    mem.write_bytes(MADT_GPA, &madt)?;

    // 4. XSDT pointing to FADT and MADT.
    let mut xsdt = [0u8; 36 + 16];
    fill_sdt_header(&mut xsdt, b"XSDT", 1, b"DROIDV", b"DROIDXSD");
    xsdt[36..44].copy_from_slice(&FADT_GPA.to_le_bytes());
    xsdt[44..52].copy_from_slice(&MADT_GPA.to_le_bytes());
    finalize_sdt(&mut xsdt);
    mem.write_bytes(XSDT_GPA, &xsdt)?;

    // 5. RSDP v2 at 0x000E_0000.
    let mut rsdp = [0u8; 36];
    rsdp[0..8].copy_from_slice(b"RSD PTR ");
    rsdp[9..15].copy_from_slice(b"DROIDV");
    rsdp[15] = 2; // Revision 2 (ACPI 2.0+)
    rsdp[20..24].copy_from_slice(&36u32.to_le_bytes()); // Length
    rsdp[24..32].copy_from_slice(&XSDT_GPA.to_le_bytes()); // XsdtAddress
    rsdp[8] = acpi_checksum(&rsdp[..20]); // ACPI 1.0 checksum
    rsdp[32] = acpi_checksum(&rsdp); // Extended checksum
    mem.write_bytes(RSDP_GPA, &rsdp)?;

    Ok(RSDP_GPA)
}
