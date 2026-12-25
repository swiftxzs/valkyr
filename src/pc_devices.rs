//! PC platform chipset devices required for unmodified Linux 6.1+ and Android
//! 14/15 GKI `x86_64` kernels:
//! - 8254 PIT (`0x40..=0x43`) + Port `0x61` channel-2 gate/output
//! - 3.579545 MHz 32-bit ACPI PM Timer (`0x608`, declared in FADT)
//! - MC146818 CMOS/RTC (`0x70..=0x71`) backed by Windows `GetSystemTime`
//! - Fast A20 gate (`0x92`), POST port (`0x80`), i8042 reset (`0x64` -> `0xFE`)
//! - PCI Config Space (`0xCF8..=0xCFF`) returning `0xFFFF_FFFF` (VirtIO-MMIO only)

use crate::acpi::{ACPI_PM1A_CNT_PORT, ACPI_PM1A_EVT_PORT, ACPI_PM_TIMER_PORT};
use std::time::Instant;
use windows::Win32::System::SystemInformation::GetSystemTime;

const PIT_FREQ_HZ: u64 = 1_193_182;
const ACPI_PM_FREQ_HZ: u64 = 3_579_545;

pub struct PcPlatform {
    boot_time: Instant,
    // PIT channel 0 & channel 2 countdown state.
    pit_ch0_reload: u16,
    pit_ch0_write_hi: bool,
    pit_ch0_read_hi: bool,
    pit_ch0_start: Instant,
    pit_ch2_reload: u16,
    pit_ch2_latched: Option<u16>,
    pit_ch2_write_hi: bool,
    pit_ch2_read_hi: bool,
    pit_ch2_start: Instant,
    pm1a_cnt: u16,
    port61: u8,
    port92: u8,
    // CMOS RTC index register.
    cmos_idx: u8,
    // Set true if guest triggers i8042 CPU reset (`out 0x64, 0xFE`).
    pub reset_requested: bool,
}

impl PcPlatform {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            boot_time: now,
            pit_ch0_reload: 0xFFFF,
            pit_ch0_write_hi: false,
            pit_ch0_read_hi: false,
            pit_ch0_start: now,
            pit_ch2_reload: 0xFFFF,
            pit_ch2_latched: None,
            pit_ch2_write_hi: false,
            pit_ch2_read_hi: false,
            pit_ch2_start: now,
            pm1a_cnt: 0,
            port61: 0,
            port92: 0x02, // A20 enabled
            cmos_idx: 0,
            reset_requested: false,
        }
    }

    pub fn read_port(&mut self, port: u16) -> Option<u32> {
        match port {
            0x40 => {
                let rem = self.pit_remaining(self.pit_ch0_start, self.pit_ch0_reload);
                let val = if !self.pit_ch0_read_hi {
                    self.pit_ch0_read_hi = true;
                    (rem & 0xFF) as u32
                } else {
                    self.pit_ch0_read_hi = false;
                    ((rem >> 8) & 0xFF) as u32
                };
                Some(val)
            }
            0x42 => {
                let rem = self
                    .pit_ch2_latched
                    .unwrap_or_else(|| self.pit_remaining(self.pit_ch2_start, self.pit_ch2_reload));
                let val = if !self.pit_ch2_read_hi {
                    self.pit_ch2_read_hi = true;
                    (rem & 0xFF) as u32
                } else {
                    self.pit_ch2_read_hi = false;
                    self.pit_ch2_latched = None;
                    ((rem >> 8) & 0xFF) as u32
                };
                Some(val)
            }
            0x60 => Some(0x00), // i8042 data
            0x61 => {
                let expired = self.pit_ch2_expired();
                let mut v = self.port61 & !0x20;
                if expired {
                    v |= 0x20;
                }
                Some(v as u32)
            }
            0x64 => Some(0x00), // i8042 status: input buffer empty
            0x71 => Some(self.read_cmos() as u32),
            0x80 => Some(0x00),
            0x92 => Some(self.port92 as u32),
            // ACPI PM1a Event (0x600..0x603) and PM1a Control (0x604..0x605)
            p if (ACPI_PM1A_EVT_PORT..ACPI_PM1A_EVT_PORT + 4).contains(&p) => Some(0),
            p if p == ACPI_PM1A_CNT_PORT => Some(self.pm1a_cnt as u32),
            // 32-bit 3.579545 MHz ACPI PM Timer (FADT PM_TMR_BLK)
            p if p == ACPI_PM_TIMER_PORT => {
                Some(Self::acpi_pm_ticks_from_nanos(self.boot_time.elapsed().as_nanos()))
            }
            // COM2..COM4 absent
            0x2F8..=0x2FF | 0x3E8..=0x3EF | 0x2E8..=0x2EF => Some(0x00),
            _ => None,
        }
    }

    pub fn write_port(&mut self, port: u16, val: u32) -> bool {
        let b = (val & 0xFF) as u8;
        match port {
            0x40 => {
                if !self.pit_ch0_write_hi {
                    self.pit_ch0_reload = (self.pit_ch0_reload & 0xFF00) | (b as u16);
                    self.pit_ch0_write_hi = true;
                } else {
                    self.pit_ch0_reload = (self.pit_ch0_reload & 0x00FF) | ((b as u16) << 8);
                    self.pit_ch0_write_hi = false;
                    self.pit_ch0_start = Instant::now();
                }
                true
            }
            0x42 => {
                if !self.pit_ch2_write_hi {
                    self.pit_ch2_reload = (self.pit_ch2_reload & 0xFF00) | (b as u16);
                    self.pit_ch2_write_hi = true;
                } else {
                    self.pit_ch2_reload = (self.pit_ch2_reload & 0x00FF) | ((b as u16) << 8);
                    self.pit_ch2_write_hi = false;
                    self.pit_ch2_start = Instant::now();
                }
                true
            }
            0x43 => {
                let ch = b >> 6;
                let access = (b >> 4) & 0x03;
                match ch {
                    0 => {
                        self.pit_ch0_write_hi = false;
                        self.pit_ch0_read_hi = false;
                    }
                    2 => {
                        if access == 0 {
                            // Counter latch command for channel 2 (used by Linux quick_pit_calibrate!)
                            self.pit_ch2_latched =
                                Some(self.pit_remaining(self.pit_ch2_start, self.pit_ch2_reload));
                            self.pit_ch2_read_hi = false;
                        } else {
                            self.pit_ch2_latched = None;
                            self.pit_ch2_write_hi = false;
                            self.pit_ch2_read_hi = false;
                        }
                    }
                    _ => {}
                }
                true
            }
            0x60 => true,
            0x61 => {
                let prev_gate = (self.port61 & 0x01) != 0;
                let new_gate = (b & 0x01) != 0;
                self.port61 = b;
                if !prev_gate && new_gate {
                    self.pit_ch2_start = Instant::now();
                }
                true
            }
            0x64 => {
                if b == 0xFE {
                    self.reset_requested = true;
                }
                true
            }
            0x70 => {
                self.cmos_idx = b & 0x7F;
                true
            }
            0x92 => {
                if (b & 0x01) != 0 {
                    self.reset_requested = true;
                }
                self.port92 = b & !0x01;
                true
            }
            p if (ACPI_PM1A_EVT_PORT..ACPI_PM1A_EVT_PORT + 4).contains(&p) => true,
            p if p == ACPI_PM1A_CNT_PORT => {
                self.pm1a_cnt = (val & 0xFFFF) as u16;
                if (self.pm1a_cnt & (1 << 13)) != 0 {
                    self.reset_requested = true; // ACPI S5 SLP_EN shutdown
                }
                true
            }
            0x71 | 0x80 | 0x2F8..=0x2FF | 0x3E8..=0x3EF | 0x2E8..=0x2EF => true,
            _ => false,
        }
    }

    pub fn acpi_pm_ticks_from_nanos(nanos: u128) -> u32 {
        ((nanos.saturating_mul(u128::from(ACPI_PM_FREQ_HZ))) / 1_000_000_000) as u32
    }

    pub fn pit_ticks_from_nanos(nanos: u128) -> u64 {
        ((nanos.saturating_mul(u128::from(PIT_FREQ_HZ))) / 1_000_000_000) as u64
    }

    fn pit_ticks_elapsed(start: Instant) -> u64 {
        Self::pit_ticks_from_nanos(start.elapsed().as_nanos())
    }

    fn pit_ch2_expired(&self) -> bool {
        let reload = if self.pit_ch2_reload == 0 {
            65536
        } else {
            self.pit_ch2_reload as u64
        };
        Self::pit_ticks_elapsed(self.pit_ch2_start) >= reload
    }

    fn pit_remaining(&self, start: Instant, reload_reg: u16) -> u16 {
        let reload = if reload_reg == 0 {
            65536
        } else {
            reload_reg as u64
        };
        let elapsed = Self::pit_ticks_elapsed(start) % reload;
        reload.saturating_sub(elapsed).min(0xFFFF) as u16
    }

    fn read_cmos(&self) -> u8 {
        let st = unsafe { GetSystemTime() };
        let bcd = |v: u16| -> u8 { (((v / 10) as u8) << 4) | ((v % 10) as u8) };
        match self.cmos_idx {
            0x00 => bcd(st.wSecond),
            0x02 => bcd(st.wMinute),
            0x04 => bcd(st.wHour),
            0x06 => bcd(st.wDayOfWeek + 1),
            0x07 => bcd(st.wDay),
            0x08 => bcd(st.wMonth),
            0x09 => bcd(st.wYear % 100),
            0x0A => 0x26, // Status A: no UIP in progress
            0x0B => 0x02, // Status B: 24-hour BCD mode
            0x0C => 0x00,
            0x0D => 0x80, // Valid CMOS RAM/battery
            0x32 => bcd(st.wYear / 100),
            _ => 0x00,
        }
    }
}
