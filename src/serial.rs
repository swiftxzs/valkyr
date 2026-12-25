//! 16550A-compatible COM1 UART (`0x3F8..=0x3FF`, IRQ 4) for Linux/Android GKI
//! kernel console (`console=ttyS0`), live interactive serial RX, and early boot logs.

use std::collections::VecDeque;

pub const COM1_BASE: u16 = 0x3F8;
pub const COM1_END: u16 = 0x3FF;
pub const COM1_IRQ: u8 = 4;

const IER_RDA: u8 = 0x01;
const IER_THRE: u8 = 0x02;

const IIR_NO_INT: u8 = 0x01;
const IIR_THRE: u8 = 0x02;
const IIR_RDA: u8 = 0x04;
const IIR_FIFO_ENABLED: u8 = 0xC0;

const LSR_DATA_READY: u8 = 0x01;
const LSR_TX_EMPTY: u8 = 0x20;
const LSR_TX_IDLE: u8 = 0x40;

pub struct Serial16550 {
    ier: u8,
    fcr: u8,
    lcr: u8,
    mcr: u8,
    scr: u8,
    dll: u8,
    dlh: u8,
    thre_pending: bool,
    rx: VecDeque<u8>,
    tx_log: Vec<u8>,
    echo_stdout: bool,
}

impl Serial16550 {
    pub fn new(echo_stdout: bool) -> Self {
        Self {
            ier: 0,
            fcr: 0,
            lcr: 0x03, // 8N1
            mcr: 0,
            scr: 0,
            dll: 0x0C,
            dlh: 0,
            thre_pending: false,
            rx: VecDeque::new(),
            tx_log: Vec::with_capacity(16 * 1024),
            echo_stdout,
        }
    }

    /// Enqueue host keyboard input bytes into COM1 RX; returns true if IRQ 4 should fire.
    pub fn push_input(&mut self, bytes: &[u8]) -> bool {
        self.rx.extend(bytes);
        self.irq_pending()
    }

    pub fn output_str(&self) -> String {
        String::from_utf8_lossy(&self.tx_log).into_owned()
    }

    /// True when COM1 currently has an active unmasked interrupt condition (RDA or THRE).
    pub fn irq_pending(&self) -> bool {
        let rda = (self.ier & IER_RDA) != 0 && !self.rx.is_empty();
        let thre = (self.ier & IER_THRE) != 0 && self.thre_pending;
        rda || thre
    }

    pub fn read(&mut self, port: u16) -> u8 {
        let reg = port - COM1_BASE;
        let dlab = (self.lcr & 0x80) != 0;
        match (reg, dlab) {
            (0, false) => self.rx.pop_front().unwrap_or(0),
            (0, true) => self.dll,
            (1, false) => self.ier,
            (1, true) => self.dlh,
            (2, _) => {
                let fifo = if (self.fcr & 0x01) != 0 {
                    IIR_FIFO_ENABLED
                } else {
                    0
                };
                if (self.ier & IER_RDA) != 0 && !self.rx.is_empty() {
                    fifo | IIR_RDA
                } else if (self.ier & IER_THRE) != 0 && self.thre_pending {
                    self.thre_pending = false;
                    fifo | IIR_THRE
                } else {
                    fifo | IIR_NO_INT
                }
            }
            (3, _) => self.lcr,
            (4, _) => self.mcr,
            (5, _) => {
                let mut lsr = LSR_TX_EMPTY | LSR_TX_IDLE;
                if !self.rx.is_empty() {
                    lsr |= LSR_DATA_READY;
                }
                lsr
            }
            (6, _) => {
                if (self.mcr & 0x10) != 0 {
                    // Loopback mode: mirror MCR control outputs onto MSR status bits:
                    // CTS (bit 4) <- RTS (bit 1), DSR (bit 5) <- DTR (bit 0),
                    // RI  (bit 6) <- OUT1 (bit 2), DCD (bit 7) <- OUT2 (bit 3).
                    let mut msr = 0u8;
                    if (self.mcr & 0x02) != 0 {
                        msr |= 0x10;
                    }
                    if (self.mcr & 0x01) != 0 {
                        msr |= 0x20;
                    }
                    if (self.mcr & 0x04) != 0 {
                        msr |= 0x40;
                    }
                    if (self.mcr & 0x08) != 0 {
                        msr |= 0x80;
                    }
                    msr
                } else {
                    0xB0 // DCD | DSR | CTS
                }
            }
            (7, _) => self.scr,
            _ => 0,
        }
    }

    /// Write a COM1 register; returns true if IRQ 4 should be asserted into the IOAPIC/PIC.
    pub fn write(&mut self, port: u16, val: u8) -> bool {
        let reg = port - COM1_BASE;
        let dlab = (self.lcr & 0x80) != 0;
        match (reg, dlab) {
            (0, false) => {
                if (self.mcr & 0x10) != 0 {
                    // Loopback mode (used by Linux 8250 autoconfig probe!).
                    self.rx.push_back(val);
                } else {
                    if self.tx_log.len() < 1024 * 1024 {
                        self.tx_log.push(val);
                    }
                    if self.echo_stdout {
                        use std::io::Write;
                        let _ = std::io::stdout().write_all(&[val]);
                        let _ = std::io::stdout().flush();
                    }
                }
                self.thre_pending = true;
            }
            (0, true) => self.dll = val,
            (1, false) => {
                let prev = self.ier;
                self.ier = val & 0x0F;
                if (prev & IER_THRE) == 0 && (self.ier & IER_THRE) != 0 {
                    self.thre_pending = true;
                }
            }
            (1, true) => self.dlh = val,
            (2, _) => {
                self.fcr = val;
                if (val & 0x02) != 0 {
                    self.rx.clear();
                }
            }
            (3, _) => self.lcr = val,
            (4, _) => self.mcr = val,
            (7, _) => self.scr = val,
            _ => {}
        }
        self.irq_pending()
    }
}
