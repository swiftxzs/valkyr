//! Interrupt controllers for real x86_64 Linux / Android GKI kernels:
//! - Intel 82093AA I/O APIC at `0xFEC0_0000` (24 GSI redirection entries)
//! - Dual 8259A legacy PIC stubs (`0x20/0x21`, `0xA0/0xA1`, `0x4D0/0x4D1`)
//!
//! Translates GSI assertions from COM1 UART, PIT/timer, and VirtIO-MMIO devices
//! into WHPX XApic `WHvRequestInterrupt` calls with exact vector, destination
//! APIC ID, delivery mode, and trigger mode programmed by the guest OS.

use crate::acpi::IOAPIC_GPA;
use crate::whpx::Partition;

pub const IOAPIC_END: u64 = IOAPIC_GPA + 0x1000;
const IOAPIC_NUM_PINS: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IrqDelivery {
    pub vector: u32,
    pub dest_apic_id: u32,
    pub delivery_mode: u32,
    pub dest_logical: bool,
    pub level_triggered: bool,
}

/// Intel 82093AA-compatible I/O APIC (`0xFEC0_0000`).
pub struct IoApic {
    ioregsel: u32,
    id: u32,
    redtbl: [u64; IOAPIC_NUM_PINS],
}

impl IoApic {
    pub fn new() -> Self {
        // All 24 redirection entries start masked (bit 16 = 1).
        Self {
            ioregsel: 0,
            id: 0,
            redtbl: [1u64 << 16; IOAPIC_NUM_PINS],
        }
    }

    pub fn read(&self, offset: u64) -> u32 {
        match offset {
            0x00 => self.ioregsel,
            0x10 => self.read_reg(self.ioregsel),
            _ => 0,
        }
    }

    pub fn write(&mut self, offset: u64, val: u32) {
        match offset {
            0x00 => self.ioregsel = val & 0xFF,
            0x10 => self.write_reg(self.ioregsel, val),
            _ => {}
        }
    }

    fn read_reg(&self, reg: u32) -> u32 {
        match reg {
            0x00 => self.id,
            // Max Redirection Entry = 23 (24 pins), Version = 0x11
            0x01 => (((IOAPIC_NUM_PINS as u32) - 1) << 16) | 0x11,
            0x02 => 0, // Arbitration ID
            0x10..=0x3F => {
                let idx = ((reg - 0x10) / 2) as usize;
                if idx < IOAPIC_NUM_PINS {
                    if (reg & 1) == 0 {
                        self.redtbl[idx] as u32
                    } else {
                        (self.redtbl[idx] >> 32) as u32
                    }
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    fn write_reg(&mut self, reg: u32, val: u32) {
        match reg {
            0x00 => self.id = val & 0x0F00_0000,
            0x10..=0x3F => {
                let idx = ((reg - 0x10) / 2) as usize;
                if idx < IOAPIC_NUM_PINS {
                    if (reg & 1) == 0 {
                        // Preserve read-only delivery status (bit 12) and remote IRR (bit 14).
                        let ro_mask = (1u64 << 12) | (1u64 << 14);
                        self.redtbl[idx] = (self.redtbl[idx] & (0xFFFF_FFFF_0000_0000 | ro_mask))
                            | ((val as u64) & !ro_mask);
                    } else {
                        self.redtbl[idx] =
                            (self.redtbl[idx] & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                    }
                }
            }
            _ => {}
        }
    }

    /// Resolve a GSI through the IOAPIC redirection table if unmasked and programmed.
    pub fn route(&self, gsi: u8) -> Option<IrqDelivery> {
        let entry = *self.redtbl.get(gsi as usize)?;
        let masked = ((entry >> 16) & 1) != 0;
        let vector = (entry & 0xFF) as u32;
        if masked || vector < 0x10 {
            return None;
        }
        let delivery_mode = ((entry >> 8) & 0x7) as u32;
        let dest_logical = ((entry >> 11) & 1) != 0;
        let level_triggered = ((entry >> 15) & 1) != 0;
        let dest_apic_id = ((entry >> 56) & 0xFF) as u32;
        Some(IrqDelivery {
            vector,
            dest_apic_id,
            delivery_mode,
            dest_logical,
            level_triggered,
        })
    }
}

/// Minimal 8259A PIC chip state (master or slave).
struct PicChip {
    vector_offset: u8,
    imr: u8,
    icw_expect: u8,
    icw_step: u8,
    read_isr: bool,
}

impl PicChip {
    fn new(vector_offset: u8) -> Self {
        Self {
            vector_offset,
            imr: 0xFF, // Masked by default until OS unmasks
            icw_expect: 0,
            icw_step: 0,
            read_isr: false,
        }
    }

    fn write_cmd(&mut self, val: u8) {
        if (val & 0x10) != 0 {
            // ICW1: start initialization sequence
            self.icw_step = 1;
            self.icw_expect = if (val & 0x01) != 0 { 4 } else { 3 };
            self.imr = 0;
        } else if (val & 0x18) == 0x08 {
            // OCW3: read IRR / ISR select
            if (val & 0x02) != 0 {
                self.read_isr = (val & 0x01) != 0;
            }
        }
        // OCW2 (EOI = 0x20 / 0x60..0x67): accepted silently
    }

    fn write_data(&mut self, val: u8) {
        if self.icw_step > 0 {
            match self.icw_step {
                1 => self.vector_offset = val & 0xF8,
                2 | 3 => {}
                _ => {}
            }
            self.icw_step += 1;
            if self.icw_step >= self.icw_expect {
                self.icw_step = 0;
            }
        } else {
            self.imr = val;
        }
    }

    fn read_cmd(&self) -> u8 {
        let _ = self.read_isr;
        0
    }

    fn read_data(&self) -> u8 {
        self.imr
    }
}

/// Unified Interrupt Controller owning both the 24-pin IOAPIC and dual 8259 PICs.
pub struct IrqController {
    pub ioapic: IoApic,
    pic_master: PicChip,
    pic_slave: PicChip,
    elcr: [u8; 2],
}

impl IrqController {
    pub fn new() -> Self {
        Self {
            ioapic: IoApic::new(),
            pic_master: PicChip::new(0x08),
            pic_slave: PicChip::new(0x70),
            elcr: [0, 0],
        }
    }

    pub fn read_pic_port(&self, port: u16) -> Option<u32> {
        match port {
            0x20 => Some(self.pic_master.read_cmd() as u32),
            0x21 => Some(self.pic_master.read_data() as u32),
            0xA0 => Some(self.pic_slave.read_cmd() as u32),
            0xA1 => Some(self.pic_slave.read_data() as u32),
            0x4D0 => Some(self.elcr[0] as u32),
            0x4D1 => Some(self.elcr[1] as u32),
            _ => None,
        }
    }

    pub fn write_pic_port(&mut self, port: u16, val: u8) -> bool {
        match port {
            0x20 => self.pic_master.write_cmd(val),
            0x21 => self.pic_master.write_data(val),
            0xA0 => self.pic_slave.write_cmd(val),
            0xA1 => self.pic_slave.write_data(val),
            0x4D0 => self.elcr[0] = val,
            0x4D1 => self.elcr[1] = val,
            _ => return false,
        }
        true
    }

    /// Resolve a GSI via IOAPIC first, falling back to 8259 PIC if unmasked.
    pub fn resolve_gsi(&self, gsi: u8) -> Option<IrqDelivery> {
        if let Some(d) = self.ioapic.route(gsi) {
            return Some(d);
        }
        // Fallback to legacy 8259 PIC if OS unmasked that line (early boot).
        if gsi < 8 && (self.pic_master.imr & (1 << gsi)) == 0 {
            return Some(IrqDelivery {
                vector: (self.pic_master.vector_offset + gsi) as u32,
                dest_apic_id: 0,
                delivery_mode: 0,
                dest_logical: false,
                level_triggered: false,
            });
        }
        if (8..16).contains(&gsi) && (self.pic_slave.imr & (1 << (gsi - 8))) == 0 {
            return Some(IrqDelivery {
                vector: (self.pic_slave.vector_offset + (gsi - 8)) as u32,
                dest_apic_id: 0,
                delivery_mode: 0,
                dest_logical: false,
                level_triggered: false,
            });
        }
        None
    }

    /// Deliver `gsi` into the WHPX partition via XApic (`WHvRequestInterrupt`).
    pub fn inject_gsi(&self, partition: &Partition, gsi: u8) -> bool {
        if let Some(d) = self.resolve_gsi(gsi) {
            return partition
                .request_interrupt_ex(
                    d.vector,
                    d.dest_apic_id,
                    d.delivery_mode,
                    d.dest_logical,
                    d.level_triggered,
                )
                .is_ok();
        }
        false
    }
}
