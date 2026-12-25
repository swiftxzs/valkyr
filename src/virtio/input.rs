//! VirtIO-Input (`DeviceID = 18`) multi-touchscreen + keyboard evdev device
//! with full VirtIO 1.1 config-space capability reporting (`ID_NAME`, `EV_BITS`,
//! `ABS_INFO`) and lock-free + queued Win32 -> Linux evdev input forwarding.

use super::{DEVICE_ID_INPUT, VirtQueue, VirtioDevice};
use crate::memory::GuestMemory;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

// Linux evdev event types.
pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;

// Linux evdev codes.
pub const SYN_REPORT: u16 = 0x00;
pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_MT_SLOT: u16 = 0x2F;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;
pub const BTN_TOUCH: u16 = 0x14A;

// Android / Linux standard navigation & hardware keys.
pub const KEY_ESC: u16 = 1;
pub const KEY_BACKSPACE: u16 = 14;
pub const KEY_TAB: u16 = 15;
pub const KEY_ENTER: u16 = 28;
pub const KEY_SPACE: u16 = 57;
pub const KEY_HOME: u16 = 102;
pub const KEY_UP: u16 = 103;
pub const KEY_LEFT: u16 = 105;
pub const KEY_RIGHT: u16 = 106;
pub const KEY_DOWN: u16 = 108;
pub const KEY_VOLUMEDOWN: u16 = 114;
pub const KEY_VOLUMEUP: u16 = 115;
pub const KEY_POWER: u16 = 116;
pub const KEY_APPSELECT: u16 = 580;
pub const KEY_BACK: u16 = 158;

// VirtIO-Input config select constants.
const VIRTIO_INPUT_CFG_UNSET: u8 = 0x00;
const VIRTIO_INPUT_CFG_ID_NAME: u8 = 0x01;
const VIRTIO_INPUT_CFG_ID_SERIAL: u8 = 0x02;
const VIRTIO_INPUT_CFG_ID_DEVIDS: u8 = 0x03;
const VIRTIO_INPUT_CFG_PROP_BITS: u8 = 0x10;
const VIRTIO_INPUT_CFG_EV_BITS: u8 = 0x11;
const VIRTIO_INPUT_CFG_ABS_INFO: u8 = 0x12;

/// Linux evdev-compatible input event (`struct virtio_input_event`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputEvent {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

/// Shared lock-free cursor atomics + thread-safe evdev & serial RX queues
/// written by the Win32 UI thread and drained by the WHPX VMM.
pub struct SharedInput {
    packed_cursor: AtomicU32,
    buttons: AtomicU32,
    evdev_queue: Mutex<VecDeque<InputEvent>>,
    serial_rx: Mutex<VecDeque<u8>>,
    pub max_x: u32,
    pub max_y: u32,
}

impl SharedInput {
    pub fn new(initial_x: u16, initial_y: u16, max_x: u32, max_y: u32) -> Arc<Self> {
        let packed = (initial_x as u32) | ((initial_y as u32) << 16);
        Arc::new(Self {
            packed_cursor: AtomicU32::new(packed),
            buttons: AtomicU32::new(0),
            evdev_queue: Mutex::new(VecDeque::with_capacity(256)),
            serial_rx: Mutex::new(VecDeque::with_capacity(256)),
            max_x: max_x.max(1),
            max_y: max_y.max(1),
        })
    }

    pub fn set_cursor(&self, x: u16, y: u16) {
        let packed = (x as u32) | ((y as u32) << 16);
        self.packed_cursor.store(packed, Ordering::Relaxed);
    }

    pub fn set_buttons(&self, mask: u32) {
        self.buttons.store(mask, Ordering::Relaxed);
    }

    #[inline]
    pub fn packed_cursor(&self) -> u32 {
        self.packed_cursor.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn buttons(&self) -> u32 {
        self.buttons.load(Ordering::Relaxed)
    }

    /// Drop complete `SYN_REPORT`-delimited frames from the front until queue length <= `target`.
    fn drain_whole_frames(q: &mut VecDeque<InputEvent>, target: usize) {
        while q.len() > target {
            if let Some(pos) = q.iter().position(|e| e.kind == EV_SYN && e.code == SYN_REPORT) {
                q.drain(..=pos);
            } else {
                q.clear();
                break;
            }
        }
    }

    /// Push a touch/pointer sample into both fast cursor register and evdev multitouch stream.
    pub fn push_touch(&self, x: u16, y: u16, down: bool, pressed_changed: bool) {
        self.set_cursor(x, y);
        self.set_buttons(u32::from(down));
        if let Ok(mut q) = self.evdev_queue.lock() {
            if q.len() > 512 {
                Self::drain_whole_frames(&mut q, 384);
            }
            if pressed_changed {
                q.push_back(InputEvent {
                    kind: EV_ABS,
                    code: ABS_MT_SLOT,
                    value: 0,
                });
                q.push_back(InputEvent {
                    kind: EV_ABS,
                    code: ABS_MT_TRACKING_ID,
                    value: if down { 1 } else { -1 },
                });
                q.push_back(InputEvent {
                    kind: EV_KEY,
                    code: BTN_TOUCH,
                    value: i32::from(down),
                });
            }
            if down {
                q.push_back(InputEvent {
                    kind: EV_ABS,
                    code: ABS_X,
                    value: x as i32,
                });
                q.push_back(InputEvent {
                    kind: EV_ABS,
                    code: ABS_Y,
                    value: y as i32,
                });
                q.push_back(InputEvent {
                    kind: EV_ABS,
                    code: ABS_MT_POSITION_X,
                    value: x as i32,
                });
                q.push_back(InputEvent {
                    kind: EV_ABS,
                    code: ABS_MT_POSITION_Y,
                    value: y as i32,
                });
            }
            q.push_back(InputEvent {
                kind: EV_SYN,
                code: SYN_REPORT,
                value: 0,
            });
        }
    }

    /// Push a Linux evdev key press/release pair or single transition.
    pub fn push_key(&self, linux_code: u16, down: bool) {
        if let Ok(mut q) = self.evdev_queue.lock() {
            if q.len() > 512 {
                Self::drain_whole_frames(&mut q, 384);
            }
            q.push_back(InputEvent {
                kind: EV_KEY,
                code: linux_code,
                value: i32::from(down),
            });
            q.push_back(InputEvent {
                kind: EV_SYN,
                code: SYN_REPORT,
                value: 0,
            });
        }
    }

    /// Convenience tap (down + up) for toolbar Android hardware buttons (Back, Home, Recents, Power, Vol).
    pub fn tap_key(&self, linux_code: u16) {
        self.push_key(linux_code, true);
        self.push_key(linux_code, false);
    }

    pub fn push_serial_byte(&self, b: u8) {
        if let Ok(mut q) = self.serial_rx.lock()
            && q.len() < 1024
        {
            q.push_back(b);
        }
    }

    pub fn drain_serial_rx(&self) -> Vec<u8> {
        if let Ok(mut q) = self.serial_rx.lock() {
            q.drain(..).collect()
        } else {
            Vec::new()
        }
    }

    pub fn pop_event(&self) -> Option<InputEvent> {
        self.evdev_queue.lock().ok()?.pop_front()
    }

    pub fn push_event_front(&self, ev: InputEvent) {
        if let Ok(mut q) = self.evdev_queue.lock() {
            q.push_front(ev);
        }
    }

    #[allow(dead_code)]
    pub fn has_pending_events(&self) -> bool {
        self.evdev_queue
            .lock()
            .map(|q| !q.is_empty())
            .unwrap_or(false)
    }
}

/// Translate Win32 virtual-key code (`WPARAM`) into a Linux evdev keycode.
pub fn win32_vk_to_linux_key(vk: u32) -> Option<u16> {
    Some(match vk {
        0x1B => KEY_BACK, // Escape -> Android Back
        0x08 => KEY_BACKSPACE,
        0x09 => KEY_TAB,
        0x0D => KEY_ENTER,
        0x20 => KEY_SPACE,
        0x24 => KEY_HOME,
        0x25 => KEY_LEFT,
        0x26 => KEY_UP,
        0x27 => KEY_RIGHT,
        0x28 => KEY_DOWN,
        0x30 => 11, // '0'
        0x31..=0x39 => (vk - 0x31 + 2) as u16, // '1'..'9' -> KEY_1..KEY_9
        0x41 => 30, // A
        0x42 => 48, // B
        0x43 => 46, // C
        0x44 => 32, // D
        0x45 => 18, // E
        0x46 => 33, // F
        0x47 => 34, // G
        0x48 => 35, // H
        0x49 => 23, // I
        0x4A => 36, // J
        0x4B => 37, // K
        0x4C => 38, // L
        0x4D => 50, // M
        0x4E => 49, // N
        0x4F => 24, // O
        0x50 => 25, // P
        0x51 => 16, // Q
        0x52 => 19, // R
        0x53 => 31, // S
        0x54 => 20, // T
        0x55 => 22, // U
        0x56 => 47, // V
        0x57 => 17, // W
        0x58 => 45, // X
        0x59 => 21, // Y
        0x5A => 44, // Z
        0x70 => KEY_HOME,        // F1 -> Home
        0x71 => KEY_BACK,        // F2 -> Back
        0x72 => KEY_APPSELECT,   // F3 -> Recents
        0x73 => KEY_POWER,       // F4 -> Power
        0x74 => KEY_VOLUMEDOWN,  // F5 -> Vol-
        0x75 => KEY_VOLUMEUP,    // F6 -> Vol+
        _ => return None,
    })
}

pub struct VirtioInput {
    shared: Arc<SharedInput>,
    select: u8,
    subsel: u8,
    demo_cursor_compat: bool,
}

impl VirtioInput {
    pub fn new(shared: Arc<SharedInput>) -> Self {
        Self {
            shared,
            select: VIRTIO_INPUT_CFG_UNSET,
            subsel: 0,
            demo_cursor_compat: true,
        }
    }

    /// PCI VirtIO-Input constructor for real Linux/Android guests where `VIRTIO_INPUT_CFG_UNSET`
    /// must report `size = 0` (`cfg[2] == 0`) cleanly.
    pub fn new_pci(shared: Arc<SharedInput>) -> Self {
        Self {
            shared,
            select: VIRTIO_INPUT_CFG_UNSET,
            subsel: 0,
            demo_cursor_compat: false,
        }
    }

    #[allow(dead_code)]
    pub fn has_pending_events(&self) -> bool {
        self.shared.has_pending_events()
    }

    fn build_config_page(&self) -> [u8; 136] {
        let mut cfg = [0u8; 136];
        cfg[0] = self.select;
        cfg[1] = self.subsel;

        match self.select {
            VIRTIO_INPUT_CFG_UNSET => {
                if self.demo_cursor_compat {
                    // Fast direct cursor/touch register at MMIO + 0x100 when select == UNSET
                    // (preserves zero-overhead bare-metal demo guest compatibility).
                    cfg[0..4].copy_from_slice(&self.shared.packed_cursor().to_le_bytes());
                    cfg[4..8].copy_from_slice(&self.shared.buttons().to_le_bytes());
                }
            }
            VIRTIO_INPUT_CFG_ID_NAME => {
                let name = b"DroidVM Multi-Touch & Keyboard";
                cfg[2] = name.len() as u8;
                cfg[8..8 + name.len()].copy_from_slice(name);
            }
            VIRTIO_INPUT_CFG_ID_SERIAL => {
                let ser = b"droidvm-input-0";
                cfg[2] = ser.len() as u8;
                cfg[8..8 + ser.len()].copy_from_slice(ser);
            }
            VIRTIO_INPUT_CFG_ID_DEVIDS => {
                cfg[2] = 8;
                cfg[8..10].copy_from_slice(&0x0006u16.to_le_bytes()); // BUS_VIRTUAL
                cfg[10..12].copy_from_slice(&0x1AF4u16.to_le_bytes()); // vendor
                cfg[12..14].copy_from_slice(&0x0001u16.to_le_bytes()); // product
                cfg[14..16].copy_from_slice(&0x0001u16.to_le_bytes()); // version
            }
            VIRTIO_INPUT_CFG_PROP_BITS => {
                // INPUT_PROP_DIRECT (bit 1) for touchscreen direct coordinates.
                cfg[2] = 1;
                cfg[8] = 1 << 1;
            }
            VIRTIO_INPUT_CFG_EV_BITS => {
                let mut set_bit = |bit: u16| {
                    let idx = (bit / 8) as usize;
                    if idx < 128 {
                        cfg[8 + idx] |= 1 << (bit % 8);
                    }
                };
                match self.subsel as u16 {
                    EV_KEY => {
                        for k in [
                            KEY_ESC,
                            KEY_BACKSPACE,
                            KEY_TAB,
                            KEY_ENTER,
                            KEY_SPACE,
                            KEY_HOME,
                            KEY_UP,
                            KEY_LEFT,
                            KEY_RIGHT,
                            KEY_DOWN,
                            KEY_VOLUMEDOWN,
                            KEY_VOLUMEUP,
                            KEY_POWER,
                            KEY_BACK,
                            BTN_TOUCH,
                            KEY_APPSELECT,
                        ] {
                            set_bit(k);
                        }
                        for k in 2..=57 {
                            set_bit(k);
                        }
                        cfg[2] = 96;
                    }
                    EV_ABS => {
                        for a in [
                            ABS_X,
                            ABS_Y,
                            ABS_MT_SLOT,
                            ABS_MT_POSITION_X,
                            ABS_MT_POSITION_Y,
                            ABS_MT_TRACKING_ID,
                        ] {
                            set_bit(a);
                        }
                        cfg[2] = 8;
                    }
                    _ => {
                        cfg[2] = 0;
                    }
                }
            }
            VIRTIO_INPUT_CFG_ABS_INFO => {
                let max = match self.subsel as u16 {
                    ABS_X | ABS_MT_POSITION_X => self.shared.max_x.saturating_sub(1),
                    ABS_Y | ABS_MT_POSITION_Y => self.shared.max_y.saturating_sub(1),
                    ABS_MT_SLOT => 4,
                    ABS_MT_TRACKING_ID => 65535,
                    _ => 0,
                };
                if max > 0 {
                    cfg[2] = 20;
                    cfg[8..12].copy_from_slice(&0u32.to_le_bytes()); // min
                    cfg[12..16].copy_from_slice(&max.to_le_bytes()); // max
                    cfg[16..20].copy_from_slice(&0u32.to_le_bytes()); // fuzz
                    cfg[20..24].copy_from_slice(&0u32.to_le_bytes()); // flat
                    cfg[24..28].copy_from_slice(&1u32.to_le_bytes()); // res
                }
            }
            _ => {}
        }
        cfg
    }
}

impl VirtioDevice for VirtioInput {
    fn device_id(&self) -> u32 {
        DEVICE_ID_INPUT
    }

    fn features(&self) -> u64 {
        0
    }

    fn read_config_bytes(&self, offset: u64, out: &mut [u8]) {
        let cfg = self.build_config_page();
        let off = offset as usize;
        for (i, b) in out.iter_mut().enumerate() {
            *b = cfg.get(off + i).copied().unwrap_or(0);
        }
    }

    fn write_config_bytes(&mut self, offset: u64, data: &[u8]) {
        for (i, &b) in data.iter().enumerate() {
            match offset + (i as u64) {
                0 => self.select = b,
                1 => self.subsel = b,
                _ => {}
            }
        }
    }

    fn queue_notify(
        &mut self,
        queue_idx: usize,
        queue: &mut VirtQueue,
        mem: &mut GuestMemory,
    ) -> bool {
        // Queue 0 = eventq (device -> guest), Queue 1 = statusq (guest -> device LEDs).
        if queue_idx == 1 {
            let mut acked = false;
            while let Some(head) = queue.pop_avail(mem) {
                queue.push_used(head, 0, mem);
                acked = true;
            }
            return acked;
        }

        let mut completed = false;
        while let Some(ev) = self.shared.pop_event() {
            let Some(head) = queue.pop_avail(mem) else {
                self.shared.push_event_front(ev);
                break;
            };
            let chain = queue.read_chain(head, mem);
            let mut pkt = [0u8; 8];
            pkt[0..2].copy_from_slice(&ev.kind.to_le_bytes());
            pkt[2..4].copy_from_slice(&ev.code.to_le_bytes());
            pkt[4..8].copy_from_slice(&ev.value.to_le_bytes());
            let written = super::queue::write_to_writable(&chain, &pkt, mem);
            queue.push_used(head, written, mem);
            completed = true;
        }
        completed
    }
}
