//! Low-latency native Rust input bridge & External Keyboard Connector for Valkyr:
//! - Three live-toggleable input modes (`F8` in-game or 1-click in Valkyr Launcher):
//!   1. `Joystick` — 125 Hz 10-finger multi-touch keymapper (WASD joystick, RMB FPS mouse-look, hotkeys)
//!   2. `Manual`   — Direct touch + native physical keyboard with on-screen soft keyboard enabled
//!   3. `External` — Native Hardware External Keyboard mode: passes all physical keystrokes
//!      straight through to Qt `emulator.exe` (`hw.keyboard=yes` -> Android `/dev/input/*` `qwerty2`)
//!      with full N-key rollover, modifiers, symbols, clipboard shortcuts, and zero TCP latency,
//!      while hiding Android's soft IME (`show_ime_with_hard_keyboard=0`) like a real USB/BT keyboard.
//! - Scoped Win32 `WH_KEYBOARD_LL` hook (only intercepts while Android window is focused) prevents
//!   stray letter leaks in `Joystick` mode while leaving `External` and `Manual` 100% pass-through.
//! - Live `F9` hot-reload of `.cfg` profiles from `%LOCALAPPDATA%\Valkyr\keymaps\` without restart.

use crate::adb;
use crate::images::valkyr_data_dir;
use crate::overlay::{HudState, spawn_hud_overlay};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, HHOOK, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, SetCursorPos, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_QUIT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// Live-switchable input mode for a running Android instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InputMode {
    /// Virtual multi-touch joystick (WASD), mouse-look (RMB), and screen tap hotkeys.
    Joystick = 0,
    /// Direct manual mouse-as-touch mode (all virtual fingers & external keys released).
    Manual = 1,
    /// Laptop acts as a connected physical USB/Bluetooth external hardware keyboard (`EV_KEY`).
    External = 2,
}

impl InputMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Manual,
            2 => Self::External,
            _ => Self::Joystick,
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "joystick" | "keymap" | "touch" => Some(Self::Joystick),
            "manual" | "off" | "paused" => Some(Self::Manual),
            "external" | "keyboard" | "kb" | "hw" => Some(Self::External),
            _ => None,
        }
    }

    /// Cycle modes in-game on `F8`: Joystick -> External -> Manual -> Joystick.
    pub fn next(self) -> Self {
        match self {
            Self::Joystick => Self::External,
            Self::External => Self::Manual,
            Self::Manual => Self::Joystick,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Joystick => "Joystick",
            Self::Manual => "Manual",
            Self::External => "External KB",
        }
    }
}

/// Shared lock-free state read by the low-level Win32 keyboard & mouse hooks (<1 µs path).
struct HookShared {
    mode: AtomicU8,
    /// Console port (`5554`, `5556`, ...) of the currently focused emulator, or `0` if unfocused.
    focused_port: AtomicU32,
    cursor_lock: AtomicBool,
    lmb_down: AtomicBool,
    rmb_down: AtomicBool,
    /// Bitmask of Win32 VK codes (0..=255) intercepted in Joystick mode (WASD + profile taps).
    joystick_vks: Mutex<[u64; 4]>,
}

static HOOK_SHARED: OnceLock<HookShared> = OnceLock::new();

fn hook_shared() -> &'static HookShared {
    HOOK_SHARED.get_or_init(|| HookShared {
        mode: AtomicU8::new(InputMode::Joystick as u8),
        focused_port: AtomicU32::new(0),
        cursor_lock: AtomicBool::new(false),
        lmb_down: AtomicBool::new(false),
        rmb_down: AtomicBool::new(false),
        joystick_vks: Mutex::new([0; 4]),
    })
}

fn update_joystick_vk_mask(profile: &KeymapProfile) {
    let mut mask = [0u64; 4];
    for vk in [0x57i32, 0x41, 0x53, 0x44] {
        set_vk_bit(&mut mask, vk);
    }
    if profile.name.eq_ignore_ascii_case("runner") {
        // Runner mode uses arrow keys for lane-switch / jump / roll flick swipes.
        for vk in [0x25i32, 0x26, 0x27, 0x28] {
            set_vk_bit(&mut mask, vk);
        }
    }
    for tap in &profile.taps {
        // Don't swallow mouse buttons in the keyboard hook.
        if tap.vk >= 0x08 {
            set_vk_bit(&mut mask, tap.vk);
        }
    }
    if let Ok(mut g) = hook_shared().joystick_vks.lock() {
        *g = mask;
    }
}

fn set_vk_bit(mask: &mut [u64; 4], vk: i32) {
    if (0..256).contains(&vk) {
        let idx = (vk as usize) / 64;
        let bit = (vk as usize) % 64;
        mask[idx] |= 1u64 << bit;
    }
}

fn has_vk_bit(mask: &[u64; 4], vk: u32) -> bool {
    if vk < 256 {
        let idx = (vk as usize) / 64;
        let bit = (vk as usize) % 64;
        (mask[idx] & (1u64 << bit)) != 0
    } else {
        false
    }
}

/// Map a Windows Virtual-Key code (`VK_*`) to its standard Linux kernel `EV_KEY` scancode.
#[allow(dead_code)]
pub fn vk_to_linux_keycode(vk: u32) -> Option<u16> {
    Some(match vk {
        // Letters (QWERTY row order)
        0x51 => 16, // Q
        0x57 => 17, // W
        0x45 => 18, // E
        0x52 => 19, // R
        0x54 => 20, // T
        0x59 => 21, // Y
        0x55 => 22, // U
        0x49 => 23, // I
        0x4F => 24, // O
        0x50 => 25, // P
        0x41 => 30, // A
        0x53 => 31, // S
        0x44 => 32, // D
        0x46 => 33, // F
        0x47 => 34, // G
        0x48 => 35, // H
        0x4A => 36, // J
        0x4B => 37, // K
        0x4C => 38, // L
        0x5A => 44, // Z
        0x58 => 45, // X
        0x43 => 46, // C
        0x56 => 47, // V
        0x42 => 48, // B
        0x4E => 49, // N
        0x4D => 50, // M

        // Top number row
        0x31 => 2,  // 1
        0x32 => 3,  // 2
        0x33 => 4,  // 3
        0x34 => 5,  // 4
        0x35 => 6,  // 5
        0x36 => 7,  // 6
        0x37 => 8,  // 7
        0x38 => 9,  // 8
        0x39 => 10, // 9
        0x30 => 11, // 0

        // Core controls & punctuation
        0x1B => 1,  // ESC
        0xBD => 12, // -
        0xBB => 13, // =
        0x08 => 14, // BACKSPACE
        0x09 => 15, // TAB
        0xDB => 26, // [
        0xDD => 27, // ]
        0x0D => 28, // ENTER
        0xA2 | 0x11 => 29, // LCTRL
        0xA3 => 97, // RCTRL
        0xBA => 39, // ;
        0xDE => 40, // '
        0xC0 => 41, // `
        0xA0 | 0x10 => 42, // LSHIFT
        0xA1 => 54, // RSHIFT
        0xDC => 43, // \
        0xBC => 51, // ,
        0xBE => 52, // .
        0xBF => 53, // /
        0xA4 | 0x12 => 56, // LALT
        0xA5 => 100, // RALT
        0x20 => 57, // SPACE
        0x14 => 58, // CAPSLOCK

        // Function keys (F8=0x77 & F9=0x78 are reserved for Valkyr mode/reload hotkeys)
        0x70 => 59, // F1
        0x71 => 60, // F2
        0x72 => 61, // F3
        0x73 => 62, // F4
        0x74 => 63, // F5
        0x75 => 64, // F6
        0x76 => 65, // F7
        0x79 => 68, // F10
        0x7A => 87, // F11
        0x7B => 88, // F12

        // Navigation & arrows
        0x26 => 103, // UP
        0x28 => 108, // DOWN
        0x25 => 105, // LEFT
        0x27 => 106, // RIGHT
        0x24 => 102, // HOME
        0x23 => 107, // END
        0x21 => 104, // PAGEUP
        0x22 => 109, // PAGEDOWN
        0x2D => 110, // INSERT
        0x2E => 111, // DELETE

        // Numpad
        0x60 => 82, // NUM0
        0x61 => 79, // NUM1
        0x62 => 80, // NUM2
        0x63 => 81, // NUM3
        0x64 => 75, // NUM4
        0x65 => 76, // NUM5
        0x66 => 77, // NUM6
        0x67 => 71, // NUM7
        0x68 => 72, // NUM8
        0x69 => 73, // NUM9
        0x6A => 55, // NUM*
        0x6B => 78, // NUM+
        0x6D => 74, // NUM-
        0x6E => 83, // NUM.
        0x6F => 98, // NUM/
        _ => return None,
    })
}

/// Determine whether the low-level Win32 keyboard hook should swallow a key event from Qt.
///
/// - `External` & `Manual`: NEVER swallow keys. Google's Android Emulator (`hw.keyboard=yes`)
///   natively translates Windows key events into Linux `EV_KEY` scancodes on Android's `qwerty2`
///   device with full Shift/Ctrl/Alt modifiers, symbols (`@`, `.`), clipboard shortcuts, and
///   N-key rollover (whereas Ranchu's console `event send 1:<code>:<v>` silently drops `EV_KEY`).
/// - `Joystick`: swallow only mapped gaming keys (and `Esc` while FPS cursor-lock is active)
///   so WASD/hotkeys drive virtual touch without leaking stray letters into Android.
pub fn should_swallow_key(
    mode: InputMode,
    vk: u32,
    cursor_lock: bool,
    joystick_mask: &[u64; 4],
) -> bool {
    match mode {
        InputMode::External | InputMode::Manual => false,
        InputMode::Joystick => (vk == 0x1B && cursor_lock) || has_vk_bit(joystick_mask, vk),
    }
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let shared = hook_shared();
        if shared.focused_port.load(Ordering::Relaxed) != 0 {
            let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            let vk = kb.vkCode;
            let msg = wparam.0 as u32;
            let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;

            let mode = InputMode::from_u8(shared.mode.load(Ordering::Relaxed));
            // Always pass through Windows system keys & Valkyr's own F8/F9/F10/F11 controls!
            // Note: `~` (0xC0) is only reserved in Joystick mode so External KB can type backtick/tilde.
            let alt_held = (kb.flags.0 & 0x20) != 0;
            let ctrl_shift_esc = vk == 0x1B && is_key_down(0x11) && is_key_down(0x10);
            let is_system_combo = vk == 0x5B
                || vk == 0x5C
                || vk == 0x77 // F8
                || vk == 0x78 // F9
                || vk == 0x79 // F10
                || vk == 0x7A // F11 rotate
                || (vk == 0xC0 && mode == InputMode::Joystick) // ~ Cursor-Lock toggle
                || ctrl_shift_esc
                || (alt_held && (vk == 0x09 || vk == 0x73));

            if !is_system_combo
                && (is_down || is_up)
                && mode == InputMode::Joystick
            {
                let cursor_lock = shared.cursor_lock.load(Ordering::Relaxed);
                let mask = shared
                    .joystick_vks
                    .try_lock()
                    .map(|g| *g)
                    .unwrap_or([0; 4]);
                if should_swallow_key(mode, vk, cursor_lock, &mask) {
                    return LRESULT(1);
                }
            }
        }
    }
    unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) }
}

unsafe extern "system" fn ll_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let shared = hook_shared();
        if shared.focused_port.load(Ordering::Relaxed) != 0
            && shared.cursor_lock.load(Ordering::Relaxed)
            && InputMode::from_u8(shared.mode.load(Ordering::Relaxed)) == InputMode::Joystick
        {
            match wparam.0 as u32 {
                WM_LBUTTONDOWN => {
                    shared.lmb_down.store(true, Ordering::Release);
                    return LRESULT(1);
                }
                WM_LBUTTONUP => {
                    shared.lmb_down.store(false, Ordering::Release);
                    return LRESULT(1);
                }
                WM_RBUTTONDOWN => {
                    shared.rmb_down.store(true, Ordering::Release);
                    return LRESULT(1);
                }
                WM_RBUTTONUP => {
                    shared.rmb_down.store(false, Ordering::Release);
                    return LRESULT(1);
                }
                _ => {}
            }
        }
    }
    unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) }
}

/// Reference-counted lifecycle for the single shared `WH_KEYBOARD_LL` + `WH_MOUSE_LL` hook thread
/// so running multiple Android instances concurrently never installs duplicate hooks.
struct SharedHookGuard;

struct HookThreadSlot {
    refs: usize,
    tid: Arc<AtomicU32>,
    handle: Option<std::thread::JoinHandle<()>>,
}

static HOOK_THREAD_SLOT: OnceLock<Mutex<HookThreadSlot>> = OnceLock::new();

impl SharedHookGuard {
    fn acquire() -> Self {
        let m = HOOK_THREAD_SLOT.get_or_init(|| {
            Mutex::new(HookThreadSlot {
                refs: 0,
                tid: Arc::new(AtomicU32::new(0)),
                handle: None,
            })
        });
        if let Ok(mut slot) = m.lock() {
            if slot.refs == 0 {
                let tid = Arc::new(AtomicU32::new(0));
                let tid_cl = tid.clone();
                let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
                let handle = std::thread::Builder::new()
                    .name("valkyr-input-hooks".into())
                    .spawn(move || unsafe {
                        let my_tid = GetCurrentThreadId();
                        // Force Win32 message queue creation BEFORE signaling ready so
                        // PostThreadMessageW(WM_QUIT) from Drop can never race or fail.
                        let mut init_msg = MSG::default();
                        let _ = PeekMessageW(&mut init_msg, None, 0, 0, PM_NOREMOVE);
                        tid_cl.store(my_tid, Ordering::Release);

                        let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0).ok();
                        let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), None, 0).ok();
                        let _ = ready_tx.send(());
                        if kb.is_none() && ms.is_none() {
                            return;
                        }
                        let mut msg = MSG::default();
                        // Check `.0 > 0` (NOT `.as_bool()`) because GetMessageW returns -1 on error!
                        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
                        if let Some(h) = kb {
                            let _ = UnhookWindowsHookEx(h);
                        }
                        if let Some(h) = ms {
                            let _ = UnhookWindowsHookEx(h);
                        }
                    })
                    .ok();
                if handle.is_some() {
                    let _ = ready_rx.recv_timeout(Duration::from_millis(500));
                }
                slot.tid = tid;
                slot.handle = handle;
            }
            slot.refs += 1;
        }
        Self
    }
}

impl Drop for SharedHookGuard {
    fn drop(&mut self) {
        if let Some(m) = HOOK_THREAD_SLOT.get()
            && let Ok(mut slot) = m.lock()
        {
            slot.refs = slot.refs.saturating_sub(1);
            if slot.refs == 0 {
                hook_shared().focused_port.store(0, Ordering::Release);
                hook_shared().cursor_lock.store(false, Ordering::Release);
                let tid = slot.tid.load(Ordering::Acquire);
                if tid != 0 {
                    for _ in 0..5 {
                        if unsafe { PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok()
                        {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                if let Some(h) = slot.handle.take() {
                    let _ = h.join();
                }
            }
        }
    }
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Toggle Android's `show_ime_with_hard_keyboard` setting after Android finishes booting
/// so External Keyboard mode hides the on-screen touch keyboard while Manual/Joystick show it.
/// Uses a generation token so rapid mode switches before boot completes never race out-of-order.
fn sync_android_hard_kb_setting(
    console_port: u16,
    stop: Arc<AtomicBool>,
    sync_gen: Arc<AtomicU64>,
    external_connected: bool,
) {
    let my_gen = sync_gen.fetch_add(1, Ordering::AcqRel) + 1;
    let Some(adb_exe) = adb::find_adb() else {
        return;
    };
    let val = if external_connected { "0" } else { "1" };
    let serial = format!("emulator-{console_port}");
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(90);
        while !stop.load(Ordering::Acquire)
            && sync_gen.load(Ordering::Acquire) == my_gen
            && Instant::now() < deadline
        {
            if let Ok(out) = Command::new(&adb_exe)
                .creation_flags(CREATE_NO_WINDOW)
                .args(["-s", &serial, "shell", "getprop", "sys.boot_completed"])
                .output()
                && out.status.success()
                && String::from_utf8_lossy(&out.stdout).trim() == "1"
            {
                if sync_gen.load(Ordering::Acquire) == my_gen {
                    let _ = Command::new(&adb_exe)
                        .creation_flags(CREATE_NO_WINDOW)
                        .args([
                            "-s",
                            &serial,
                            "shell",
                            &format!("settings put secure show_ime_with_hard_keyboard {val}"),
                        ])
                        .output();
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(800));
        }
    });
}

// Linux evdev constants for Emulator Console `event send <type>:<code>:<value>`.
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
const BTN_TOUCH: u16 = 330;
const ABS_MT_SLOT: u16 = 47;
const ABS_MT_POSITION_X: u16 = 53;
const ABS_MT_POSITION_Y: u16 = 54;
const ABS_MT_TRACKING_ID: u16 = 57;

// Android Ranchu touchscreen evdev coordinate range (`0..=32767`).
const EVDEV_MAX: f32 = 32767.0;

#[derive(Debug, Clone)]
pub struct JoystickBinding {
    pub cx: f32,
    pub cy: f32,
    pub radius: f32,
}

#[derive(Debug, Clone)]
pub struct MouseLookBinding {
    pub enabled: bool,
    pub cx: f32,
    pub cy: f32,
    pub sensitivity: f32,
}

#[derive(Debug, Clone)]
pub struct TapBinding {
    pub name: String,
    pub vk: i32,
    pub x: f32,
    pub y: f32,
    /// When true, holding this key drags the touch finger outward toward the live mouse cursor (MOBA skill-shot).
    pub skill_shot: bool,
}

#[derive(Debug, Clone)]
pub struct KeymapProfile {
    pub name: String,
    pub joystick: JoystickBinding,
    pub mouse_look: MouseLookBinding,
    pub taps: Vec<TapBinding>,
}

impl KeymapProfile {
    /// Built-in gaming presets (`fps`, `moba`, `action`, `runner`).
    pub fn preset(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "runner" => Self {
                name: "runner".into(),
                joystick: JoystickBinding {
                    cx: 0.50,
                    cy: 0.55,
                    radius: 0.22,
                },
                mouse_look: MouseLookBinding {
                    enabled: false,
                    cx: 0.50,
                    cy: 0.50,
                    sensitivity: 1.0,
                },
                taps: vec![
                    TapBinding { name: "hoverboard".into(), vk: 0x20, x: 0.50, y: 0.55, skill_shot: false },
                ],
            },
            "moba" => Self {
                name: "moba".into(),
                joystick: JoystickBinding {
                    cx: 0.14,
                    cy: 0.74,
                    radius: 0.10,
                },
                mouse_look: MouseLookBinding {
                    enabled: false,
                    cx: 0.70,
                    cy: 0.50,
                    sensitivity: 1.0,
                },
                taps: vec![
                    TapBinding { name: "attack".into(), vk: 0x20, x: 0.89, y: 0.80, skill_shot: false },
                    TapBinding { name: "skill1".into(), vk: 0x51, x: 0.76, y: 0.84, skill_shot: true },
                    TapBinding { name: "skill2".into(), vk: 0x45, x: 0.81, y: 0.67, skill_shot: true },
                    TapBinding { name: "ult".into(), vk: 0x52, x: 0.90, y: 0.57, skill_shot: true },
                    TapBinding { name: "spell".into(), vk: 0x46, x: 0.68, y: 0.86, skill_shot: false },
                    TapBinding { name: "recall".into(), vk: 0x42, x: 0.54, y: 0.88, skill_shot: false },
                    TapBinding { name: "heal".into(), vk: 0x31, x: 0.61, y: 0.88, skill_shot: false },
                    TapBinding { name: "shop".into(), vk: 0x4D, x: 0.94, y: 0.18, skill_shot: false },
                ],
            },
            "action" => Self {
                name: "action".into(),
                joystick: JoystickBinding {
                    cx: 0.15,
                    cy: 0.75,
                    radius: 0.10,
                },
                mouse_look: MouseLookBinding {
                    enabled: true,
                    cx: 0.66,
                    cy: 0.45,
                    sensitivity: 1.15,
                },
                taps: vec![
                    TapBinding { name: "jump".into(), vk: 0x20, x: 0.88, y: 0.60, skill_shot: false },
                    TapBinding { name: "dash".into(), vk: 0x10, x: 0.78, y: 0.82, skill_shot: false },
                    TapBinding { name: "attack".into(), vk: 0x46, x: 0.86, y: 0.78, skill_shot: false },
                    TapBinding { name: "skill".into(), vk: 0x45, x: 0.76, y: 0.66, skill_shot: false },
                    TapBinding { name: "burst".into(), vk: 0x51, x: 0.69, y: 0.76, skill_shot: false },
                    TapBinding { name: "char1".into(), vk: 0x31, x: 0.93, y: 0.25, skill_shot: false },
                    TapBinding { name: "char2".into(), vk: 0x32, x: 0.93, y: 0.36, skill_shot: false },
                    TapBinding { name: "char3".into(), vk: 0x33, x: 0.93, y: 0.47, skill_shot: false },
                ],
            },
            _ => Self {
                name: "fps".into(),
                joystick: JoystickBinding {
                    cx: 0.15,
                    cy: 0.74,
                    radius: 0.11,
                },
                mouse_look: MouseLookBinding {
                    enabled: true,
                    cx: 0.65,
                    cy: 0.46,
                    sensitivity: 1.25,
                },
                taps: vec![
                    TapBinding { name: "jump".into(), vk: 0x20, x: 0.93, y: 0.62, skill_shot: false },
                    TapBinding { name: "crouch".into(), vk: 0x43, x: 0.86, y: 0.84, skill_shot: false },
                    TapBinding { name: "reload".into(), vk: 0x52, x: 0.78, y: 0.82, skill_shot: false },
                    TapBinding { name: "interact".into(), vk: 0x46, x: 0.72, y: 0.56, skill_shot: false },
                    TapBinding { name: "aim".into(), vk: 0x51, x: 0.92, y: 0.44, skill_shot: false },
                    TapBinding { name: "fire".into(), vk: 0x45, x: 0.85, y: 0.70, skill_shot: false },
                    TapBinding { name: "weapon1".into(), vk: 0x31, x: 0.44, y: 0.88, skill_shot: false },
                    TapBinding { name: "weapon2".into(), vk: 0x32, x: 0.56, y: 0.88, skill_shot: false },
                    TapBinding { name: "bag".into(), vk: 0x09, x: 0.08, y: 0.24, skill_shot: false },
                    TapBinding { name: "map".into(), vk: 0x4D, x: 0.91, y: 0.14, skill_shot: false },
                ],
            },
        }
    }

    pub fn serialize(&self) -> String {
        let mut s = format!(
            "# Valkyr Gaming Keymap Profile ({})\n\
             # Coordinates are normalized [0.0 .. 1.0] so profiles work at any resolution.\n\
             # F8 = cycle mode | F9 = hot-reload | ~ = FPS cursor-lock | F10 = toggle HUD.\n\
             joystick={:.3},{:.3},{:.3}\n\
             mouselook={},{:.3},{:.3},{:.2}\n",
            self.name,
            self.joystick.cx,
            self.joystick.cy,
            self.joystick.radius,
            self.mouse_look.enabled,
            self.mouse_look.cx,
            self.mouse_look.cy,
            self.mouse_look.sensitivity
        );
        if self.taps.is_empty() {
            s.push_str("taps=none\n");
        }
        for t in &self.taps {
            if let Some(kname) = vk_to_name(t.vk) {
                let prefix = if t.skill_shot { "skill" } else { "tap" };
                let safe_name = t.name.replace(['=', '\r', '\n'], "_");
                s.push_str(&format!("{prefix}.{safe_name}={kname},{:.3},{:.3}\n", t.x, t.y));
            }
        }
        s
    }

    pub fn parse(name: &str, text: &str) -> Self {
        let mut profile = Self::preset(name);
        let mut parsed_taps = Vec::new();
        let mut explicit_empty_taps = false;
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            if k == "taps" && v.eq_ignore_ascii_case("none") {
                explicit_empty_taps = true;
            } else if k == "joystick" {
                let parts: Vec<f32> = v.split(',').filter_map(|p| p.trim().parse().ok()).collect();
                if parts.len() == 3 {
                    profile.joystick = JoystickBinding {
                        cx: parts[0].clamp(0.02, 0.98),
                        cy: parts[1].clamp(0.02, 0.98),
                        radius: parts[2].clamp(0.02, 0.35),
                    };
                }
            } else if k == "mouselook" {
                let parts: Vec<&str> = v.split(',').map(str::trim).collect();
                if parts.len() == 4
                    && let (Ok(cx), Ok(cy), Ok(sens)) =
                        (parts[1].parse::<f32>(), parts[2].parse::<f32>(), parts[3].parse::<f32>())
                {
                    profile.mouse_look = MouseLookBinding {
                        enabled: parts[0].eq_ignore_ascii_case("true") || parts[0] == "1",
                        cx: cx.clamp(0.1, 0.9),
                        cy: cy.clamp(0.1, 0.9),
                        sensitivity: sens.clamp(0.2, 5.0),
                    };
                }
            } else if let Some((tname, skill_shot)) = k
                .strip_prefix("skill.")
                .map(|n| (n, true))
                .or_else(|| k.strip_prefix("tap.").map(|n| (n, false)))
            {
                let parts: Vec<&str> = v.split(',').map(str::trim).collect();
                if parts.len() == 3
                    && let (Some(vk), Ok(x), Ok(y)) = (
                        name_to_vk(parts[0]),
                        parts[1].parse::<f32>(),
                        parts[2].parse::<f32>(),
                    )
                {
                    parsed_taps.push(TapBinding {
                        name: tname.to_string(),
                        vk,
                        x: x.clamp(0.01, 0.99),
                        y: y.clamp(0.01, 0.99),
                        skill_shot,
                    });
                }
            }
        }
        if !parsed_taps.is_empty() || explicit_empty_taps {
            profile.taps = parsed_taps;
        }
        profile
    }
}

pub fn keymaps_dir() -> PathBuf {
    valkyr_data_dir().join("keymaps")
}

/// Load a named preset (`fps`/`moba`/`action`/`runner`) or explicit `.cfg` file, writing
/// default editable profiles into `%LOCALAPPDATA%\Valkyr\keymaps\` on first use.
pub fn load_or_create_profile(spec: &str) -> Result<(KeymapProfile, PathBuf), String> {
    let p = Path::new(spec);
    if p.is_file() {
        let txt = fs::read_to_string(p).map_err(|e| format!("Failed to read {}: {e}", p.display()))?;
        let name = p.file_stem().and_then(|s| s.to_str()).unwrap_or("custom");
        return Ok((KeymapProfile::parse(name, &txt), p.to_path_buf()));
    }
    let dir = keymaps_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    let cfg_path = dir.join(format!("{}.cfg", spec.to_ascii_lowercase()));
    if cfg_path.is_file() {
        let txt = fs::read_to_string(&cfg_path)
            .map_err(|e| format!("Failed to read {}: {e}", cfg_path.display()))?;
        Ok((KeymapProfile::parse(spec, &txt), cfg_path))
    } else {
        let prof = KeymapProfile::preset(spec);
        let _ = fs::write(&cfg_path, prof.serialize());
        Ok((prof, cfg_path))
    }
}

pub fn save_profile(profile: &KeymapProfile, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    fs::write(path, profile.serialize())
        .map_err(|e| format!("Failed to save {}: {e}", path.display()))
}

pub fn name_to_vk(name: &str) -> Option<i32> {
    let up = name.trim().to_ascii_uppercase();
    if up.len() == 1 {
        let b = up.as_bytes()[0];
        if b.is_ascii_alphanumeric() {
            return Some(b as i32);
        }
    }
    Some(match up.as_str() {
        "SPACE" => 0x20,
        "SHIFT" | "LSHIFT" => 0x10,
        "CTRL" | "LCTRL" => 0x11,
        "ALT" | "LALT" => 0x12,
        "TAB" => 0x09,
        "ENTER" => 0x0D,
        "ESC" => 0x1B,
        "LMB" => 0x01,
        "RMB" => 0x02,
        _ => return None,
    })
}

pub fn vk_to_name(vk: i32) -> Option<String> {
    match vk {
        0x20 => Some("SPACE".into()),
        0x10 => Some("SHIFT".into()),
        0x11 => Some("CTRL".into()),
        0x12 => Some("ALT".into()),
        0x09 => Some("TAB".into()),
        0x0D => Some("ENTER".into()),
        0x1B => Some("ESC".into()),
        0x01 => Some("LMB".into()),
        0x02 => Some("RMB".into()),
        0x30..=0x39 | 0x41..=0x5A => Some((vk as u8 as char).to_string()),
        _ => None,
    }
}

fn is_key_down(vk: i32) -> bool {
    (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0
}

struct FocusInfo {
    rect: RECT,
    cx: i32,
    cy: i32,
    landscape: bool,
}

/// Detect whether the target Android Emulator window is currently focused.
/// Strictly excludes our own Valkyr Launcher PID and browser windows so typing
/// in the Launcher or GitHub is NEVER hijacked!
fn focused_emulator_info(console_port: u16, expected_pid: Option<u32>) -> Option<FocusInfo> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut fg_pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut fg_pid));
    }
    if fg_pid == std::process::id() {
        return None;
    }
    let mut title = [0u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut title) } as usize;
    let s = String::from_utf16_lossy(&title[..len]);

    let port_suffix = format!(":{console_port}");
    let is_match = if let Some(pid) = expected_pid {
        fg_pid == pid || (s.contains("Android Emulator") && s.contains(&port_suffix))
    } else {
        s.contains("Android Emulator") && (s.contains(&port_suffix) || console_port == 5554)
    };
    if !is_match {
        return None;
    }
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        Some(FocusInfo {
            rect: rc,
            cx: (rc.left + rc.right) / 2,
            cy: (rc.top + rc.bottom) / 2,
            landscape: w > h,
        })
    } else {
        None
    }
}

/// Dynamic multi-touch slot allocator for slots `2..=9` (slots 0 & 1 reserved for WASD & Mouse-Look).
pub struct TapSlotPool {
    tap_to_slot: HashMap<usize, u8>,
    used_mask: u16,
}

impl TapSlotPool {
    pub fn new() -> Self {
        Self {
            tap_to_slot: HashMap::new(),
            used_mask: 0,
        }
    }

    pub fn acquire(&mut self, tap_idx: usize) -> Option<u8> {
        if let Some(&s) = self.tap_to_slot.get(&tap_idx) {
            return Some(s);
        }
        // Slots 0=WASD, 1=Look, 2..=7=Hotkeys/Skill-Shots, 8=LMB Fire, 9=RMB Aim.
        for slot in 2u8..=7 {
            if (self.used_mask & (1u16 << slot)) == 0 {
                self.used_mask |= 1u16 << slot;
                self.tap_to_slot.insert(tap_idx, slot);
                return Some(slot);
            }
        }
        None
    }

    pub fn get(&self, tap_idx: usize) -> Option<u8> {
        self.tap_to_slot.get(&tap_idx).copied()
    }

    pub fn release(&mut self, tap_idx: usize) -> Option<u8> {
        let slot = self.tap_to_slot.remove(&tap_idx)?;
        self.used_mask &= !(1u16 << slot);
        Some(slot)
    }

    pub fn is_active(&self, tap_idx: usize) -> bool {
        self.tap_to_slot.contains_key(&tap_idx)
    }

    pub fn release_all(&mut self) -> Vec<u8> {
        let slots: Vec<u8> = self.tap_to_slot.values().copied().collect();
        self.tap_to_slot.clear();
        self.used_mask = 0;
        slots
    }
}

/// Persistent TCP client to the Android Emulator Console (`127.0.0.1:<port>`)
/// using single-line batched `event send` + non-blocking RX drain to prevent
/// TCP receive-buffer stalls during long gaming sessions.
struct ConsoleTouchClient {
    stream: TcpStream,
    rx_drain: TcpStream,
    active_slots: u32,
    next_tracking_id: i32,
}

impl ConsoleTouchClient {
    fn connect(port: u16) -> Option<Self> {
        let stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

        let mut needs_auth = false;
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut line = String::new();
        for _ in 0..16 {
            line.clear();
            if reader.read_line(&mut line).ok()? == 0 {
                return None;
            }
            if line.contains("Authentication required") {
                needs_auth = true;
            }
            if line.trim() == "OK" {
                break;
            }
        }

        if needs_auth {
            let profile = std::env::var("USERPROFILE").ok()?;
            let tok_path = PathBuf::from(profile).join(".emulator_console_auth_token");
            let tok = fs::read_to_string(tok_path).ok()?;
            let mut w = stream.try_clone().ok()?;
            writeln!(w, "auth {}", tok.trim()).ok()?;
            w.flush().ok()?;
            let mut authed = false;
            for _ in 0..8 {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim();
                if trimmed == "OK" {
                    authed = true;
                    break;
                }
                if trimmed.starts_with("KO:") {
                    return None;
                }
            }
            if !authed {
                return None;
            }
        }

        let rx_drain = stream.try_clone().ok()?;
        let _ = rx_drain.set_nonblocking(true);

        Some(Self {
            stream,
            rx_drain,
            active_slots: 0,
            next_tracking_id: 100,
        })
    }

    /// Drain pending `"OK\r\n"` replies non-blocking so the TCP receive window never fills up.
    fn drain_replies(&mut self) {
        let mut trash = [0u8; 2048];
        loop {
            match self.rx_drain.read(&mut trash) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }

    fn send_line(&mut self, cmd: &str) -> bool {
        self.drain_replies();
        self.stream.write_all(cmd.as_bytes()).is_ok() && self.stream.flush().is_ok()
    }

    /// Map normalized visual screen coords `(nx, ny)` in `[0..1]` to evdev `0..=32767`.
    fn norm_to_evdev(nx: f32, ny: f32, landscape: bool) -> (i32, i32) {
        let (px, py) = if landscape { (ny, 1.0 - nx) } else { (nx, ny) };
        (
            (px.clamp(0.0, 1.0) * EVDEV_MAX).round() as i32,
            (py.clamp(0.0, 1.0) * EVDEV_MAX).round() as i32,
        )
    }

    fn finger_down(&mut self, slot: u8, nx: f32, ny: f32, landscape: bool) -> bool {
        let (x, y) = Self::norm_to_evdev(nx, ny, landscape);
        let tid = self.next_tracking_id;
        self.next_tracking_id = self.next_tracking_id.wrapping_add(1).max(100);
        let was_empty = self.active_slots == 0;
        self.active_slots |= 1u32 << slot;

        // Single batched command line (6x fewer console replies than 6 separate lines!)
        let cmd = if was_empty {
            format!(
                "event send {EV_ABS}:{ABS_MT_SLOT}:{slot} {EV_ABS}:{ABS_MT_TRACKING_ID}:{tid} \
                 {EV_ABS}:{ABS_MT_POSITION_X}:{x} {EV_ABS}:{ABS_MT_POSITION_Y}:{y} \
                 {EV_KEY}:{BTN_TOUCH}:1 {EV_SYN}:{SYN_REPORT}:0\n"
            )
        } else {
            format!(
                "event send {EV_ABS}:{ABS_MT_SLOT}:{slot} {EV_ABS}:{ABS_MT_TRACKING_ID}:{tid} \
                 {EV_ABS}:{ABS_MT_POSITION_X}:{x} {EV_ABS}:{ABS_MT_POSITION_Y}:{y} \
                 {EV_SYN}:{SYN_REPORT}:0\n"
            )
        };
        self.send_line(&cmd)
    }

    fn finger_move(&mut self, slot: u8, nx: f32, ny: f32, landscape: bool) -> bool {
        let (x, y) = Self::norm_to_evdev(nx, ny, landscape);
        let cmd = format!(
            "event send {EV_ABS}:{ABS_MT_SLOT}:{slot} {EV_ABS}:{ABS_MT_POSITION_X}:{x} \
             {EV_ABS}:{ABS_MT_POSITION_Y}:{y} {EV_SYN}:{SYN_REPORT}:0\n"
        );
        self.send_line(&cmd)
    }

    fn finger_up(&mut self, slot: u8) -> bool {
        self.active_slots &= !(1u32 << slot);
        let now_empty = self.active_slots == 0;
        let cmd = if now_empty {
            format!(
                "event send {EV_ABS}:{ABS_MT_SLOT}:{slot} {EV_ABS}:{ABS_MT_TRACKING_ID}:-1 \
                 {EV_KEY}:{BTN_TOUCH}:0 {EV_SYN}:{SYN_REPORT}:0\n"
            )
        } else {
            format!(
                "event send {EV_ABS}:{ABS_MT_SLOT}:{slot} {EV_ABS}:{ABS_MT_TRACKING_ID}:-1 \
                 {EV_SYN}:{SYN_REPORT}:0\n"
            )
        };
        self.send_line(&cmd)
    }
    fn swipe(&mut self, slot: u8, x0: f32, y0: f32, x1: f32, y1: f32, landscape: bool) -> bool {
        if !self.finger_down(slot, x0, y0, landscape) {
            return false;
        }
        // Crisp 3-step 24ms flick swipe for runner games (Subway Surfers, Temple Run)!
        for step in 1..=3 {
            std::thread::sleep(Duration::from_millis(8));
            let t = step as f32 / 3.0;
            let nx = x0 + (x1 - x0) * t;
            let ny = y0 + (y1 - y0) * t;
            if !self.finger_move(slot, nx, ny, landscape) {
                return false;
            }
        }
        self.finger_up(slot)
    }
}

pub struct InputBridgeConfig {
    pub profile: KeymapProfile,
    pub cfg_path: PathBuf,
    pub console_port: u16,
    pub emulator_pid: Option<u32>,
    pub mode: Arc<AtomicU8>,
    pub hud_enabled: Arc<AtomicBool>,
    pub reload_signal: Arc<AtomicBool>,
    pub swap_profile: Arc<Mutex<Option<(KeymapProfile, PathBuf)>>>,
    pub stop: Arc<AtomicBool>,
}

/// Spawn the background 125 Hz input bridge, FPS cursor-lock, MOBA skill-shot aimer,
/// External Keyboard Connector, and transparent in-game HUD overlay for one Android instance.
pub fn spawn_keymapper(cfg: InputBridgeConfig) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name(format!("valkyr-input-{}", cfg.console_port))
        .spawn(move || run_keymapper_loop(cfg))
        .expect("spawn input bridge thread")
}

fn release_all(
    client: &mut ConsoleTouchClient,
    joy_active: &mut bool,
    look_active: &mut bool,
    lmb_fire_slot: &mut Option<u8>,
    rmb_aim_slot: &mut Option<u8>,
    taps: &mut TapSlotPool,
) {
    if *joy_active {
        let _ = client.finger_up(0);
        *joy_active = false;
    }
    if *look_active {
        let _ = client.finger_up(1);
        *look_active = false;
    }
    if let Some(s) = lmb_fire_slot.take() {
        let _ = client.finger_up(s);
    }
    if let Some(s) = rmb_aim_slot.take() {
        let _ = client.finger_up(s);
    }
    for slot in taps.release_all() {
        let _ = client.finger_up(slot);
    }
}

fn find_button_pos(profile: &KeymapProfile, name: &str, fallback: (f32, f32)) -> (f32, f32) {
    profile
        .taps
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(name))
        .map(|t| (t.x, t.y))
        .unwrap_or(fallback)
}

fn run_keymapper_loop(cfg: InputBridgeConfig) {
    let mut profile = cfg.profile;
    let mut cfg_path = cfg.cfg_path;
    let console_port = cfg.console_port;
    let emulator_pid = cfg.emulator_pid;
    let shared_mode = cfg.mode;
    let hud_enabled = cfg.hud_enabled;
    let reload_signal = cfg.reload_signal;
    let swap_profile = cfg.swap_profile;
    let stop = cfg.stop;

    let mut branded_hwnd: isize = 0;
    let mut client = None;
    while !stop.load(Ordering::Acquire) {
        if branded_hwnd == 0
            && let Some(hwnd) = crate::taskbar::find_emulator_hwnd(console_port)
            && crate::taskbar::apply_to_window(hwnd, true)
        {
            branded_hwnd = hwnd.0 as isize;
        }
        if let Some(c) = ConsoleTouchClient::connect(console_port) {
            client = Some(c);
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let Some(mut client) = client else {
        return;
    };

    let init_mode = InputMode::from_u8(shared_mode.load(Ordering::Acquire));
    let kb_sync_gen = Arc::new(AtomicU64::new(0));
    update_joystick_vk_mask(&profile);
    hook_shared().mode.store(init_mode as u8, Ordering::Release);
    sync_android_hard_kb_setting(
        console_port,
        stop.clone(),
        kb_sync_gen.clone(),
        init_mode == InputMode::External,
    );

    let _hook_guard = SharedHookGuard::acquire();
    let hud_stop = Arc::new(AtomicBool::new(false));
    let hud_state = Arc::new(Mutex::new(HudState::hidden(profile.clone())));
    let hud_thread = spawn_hud_overlay(hud_state.clone(), hud_stop.clone());

    println!(
        "[input-bridge] Active '{}' on console {} | mode={} | F8 mode | ~ aim-lock | F9 reload | F10 HUD",
        profile.name,
        console_port,
        init_mode.label()
    );

    let mut active_mode = init_mode;
    let mut cursor_lock = false;
    let mut prev_f8 = false;
    let mut prev_f9 = false;
    let mut prev_f10 = false;
    let mut prev_f11 = false;
    let mut prev_tilde = false;
    let mut prev_swipe_w = false;
    let mut prev_swipe_s = false;
    let mut prev_swipe_a = false;
    let mut prev_swipe_d = false;

    let mut joy_active = false;
    let mut last_joy_pos = (profile.joystick.cx, profile.joystick.cy);
    let mut look_active = false;
    let mut look_pos = (profile.mouse_look.cx, profile.mouse_look.cy);
    let mut lmb_fire_slot: Option<u8> = None;
    let mut rmb_aim_slot: Option<u8> = None;
    let mut tap_slots = TapSlotPool::new();
    let mut last_hud_rect = RECT::default();
    let mut hud_ver: u64 = 1;
    let mut brand_tick: u32 = 0;

    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(8)); // ~125 Hz poll

        // Keep the child Android Emulator window bound to Valkyr's unified taskbar icon/AUMID.
        brand_tick = brand_tick.wrapping_add(1);
        if ((branded_hwnd == 0 && brand_tick.is_multiple_of(16))
            || brand_tick.is_multiple_of(250))
            && let Some(hwnd) = crate::taskbar::find_emulator_hwnd(console_port)
        {
            let raw = hwnd.0 as isize;
            if raw != branded_hwnd && crate::taskbar::apply_to_window(hwnd, true) {
                branded_hwnd = raw;
            }
        }

        let focus_opt = focused_emulator_info(console_port, emulator_pid);
        let is_focused = focus_opt.is_some();

        // Update shared focused port without clobbering another active instance!
        if is_focused {
            hook_shared()
                .focused_port
                .store(console_port as u32, Ordering::Relaxed);
            hook_shared().mode.store(active_mode as u8, Ordering::Relaxed);
            hook_shared()
                .cursor_lock
                .store(cursor_lock, Ordering::Relaxed);
        } else {
            let _ = hook_shared().focused_port.compare_exchange(
                console_port as u32,
                0,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }

        // 1. Live mode switch from Valkyr Launcher UI
        let requested_mode = InputMode::from_u8(shared_mode.load(Ordering::Acquire));
        if requested_mode != active_mode {
            cursor_lock = false;
            hook_shared().cursor_lock.store(false, Ordering::Release);
            release_all(
                &mut client,
                &mut joy_active,
                &mut look_active,
                &mut lmb_fire_slot,
                &mut rmb_aim_slot,
                &mut tap_slots,
            );
            active_mode = requested_mode;
            hook_shared().mode.store(active_mode as u8, Ordering::Release);
            sync_android_hard_kb_setting(
                console_port,
                stop.clone(),
                kb_sync_gen.clone(),
                active_mode == InputMode::External,
            );
            hud_ver += 1;
            println!("[input-bridge:{console_port}] Mode -> {}", active_mode.label());
        }

        // 2a. Live preset hot-swap triggered when user switches FPS/MOBA/Action in Launcher!
        if let Ok(mut pending_swap) = swap_profile.lock()
            && let Some((new_prof, new_path)) = pending_swap.take()
        {
            release_all(
                &mut client,
                &mut joy_active,
                &mut look_active,
                &mut lmb_fire_slot,
                &mut rmb_aim_slot,
                &mut tap_slots,
            );
            profile = new_prof;
            cfg_path = new_path;
            update_joystick_vk_mask(&profile);
            hud_ver += 1;
            println!(
                "[input-bridge:{console_port}] Swapped live preset -> '{}' ({} buttons)",
                profile.name,
                profile.taps.len()
            );
        }

        // 2b. Instant hot-reload triggered by clicking "Save Profile" in Keymap Studio!
        if reload_signal.swap(false, Ordering::AcqRel) {
            release_all(
                &mut client,
                &mut joy_active,
                &mut look_active,
                &mut lmb_fire_slot,
                &mut rmb_aim_slot,
                &mut tap_slots,
            );
            if let Ok(txt) = fs::read_to_string(&cfg_path) {
                profile = KeymapProfile::parse(&profile.name, &txt);
                update_joystick_vk_mask(&profile);
                hud_ver += 1;
                println!(
                    "[input-bridge:{console_port}] Live-reloaded '{}' ({} buttons) from Keymap Studio",
                    profile.name,
                    profile.taps.len()
                );
            }
        }

        // Only process hotkeys when THIS emulator instance is focused!
        if is_focused {
            // F8 (0x77): cycle Joystick -> External KB -> Manual
            let f8 = is_key_down(0x77);
            if f8 && !prev_f8 {
                cursor_lock = false;
                hook_shared().cursor_lock.store(false, Ordering::Release);
                release_all(
                    &mut client,
                    &mut joy_active,
                    &mut look_active,
                    &mut lmb_fire_slot,
                    &mut rmb_aim_slot,
                    &mut tap_slots,
                );
                active_mode = active_mode.next();
                shared_mode.store(active_mode as u8, Ordering::Release);
                hook_shared().mode.store(active_mode as u8, Ordering::Release);
                sync_android_hard_kb_setting(
                    console_port,
                    stop.clone(),
                    kb_sync_gen.clone(),
                    active_mode == InputMode::External,
                );
                hud_ver += 1;
                println!("[input-bridge:{console_port}] F8 -> Mode: {}", active_mode.label());
            }
            prev_f8 = f8;

            // F9 (0x78): hot-reload `.cfg` file from disk
            let f9 = is_key_down(0x78);
            if f9 && !prev_f9 {
                release_all(
                    &mut client,
                    &mut joy_active,
                    &mut look_active,
                    &mut lmb_fire_slot,
                    &mut rmb_aim_slot,
                    &mut tap_slots,
                );
                if let Ok(txt) = fs::read_to_string(&cfg_path) {
                    profile = KeymapProfile::parse(&profile.name, &txt);
                    update_joystick_vk_mask(&profile);
                    hud_ver += 1;
                    println!(
                        "[input-bridge:{console_port}] F9 hot-reloaded '{}' ({} buttons)",
                        profile.name,
                        profile.taps.len()
                    );
                }
            }
            prev_f9 = f9;

            // F10 (0x79): toggle transparent click-through in-game HUD overlay
            let f10 = is_key_down(0x79);
            if f10 && !prev_f10 {
                let next = !hud_enabled.load(Ordering::Acquire);
                hud_enabled.store(next, Ordering::Release);
                hud_ver += 1;
                println!(
                    "[input-bridge:{console_port}] F10 -> HUD Overlay {}",
                    if next { "ON" } else { "OFF" }
                );
            }
            prev_f10 = f10;

            // F11 (0x7A): live rotate Android between Portrait and Landscape!
            let f11 = is_key_down(0x7A);
            if f11 && !prev_f11 {
                let next_land = focus_opt.as_ref().is_none_or(|f| !f.landscape);
                std::thread::spawn(move || {
                    let _ = adb::set_live_orientation(console_port, next_land);
                });
                hud_ver += 1;
                println!(
                    "[input-bridge:{console_port}] F11 -> Rotate to {}",
                    if next_land { "Landscape" } else { "Portrait" }
                );
            }
            prev_f11 = f11;

            // `~` (0xC0): toggle true FPS Cursor-Lock + Left-Click Fire in Joystick mode!
            let tilde = is_key_down(0xC0);
            if tilde && !prev_tilde && active_mode == InputMode::Joystick && profile.mouse_look.enabled {
                cursor_lock = !cursor_lock;
                hook_shared().cursor_lock.store(cursor_lock, Ordering::Release);
                hook_shared().lmb_down.store(false, Ordering::Release);
                hook_shared().rmb_down.store(false, Ordering::Release);
                if !cursor_lock {
                    if look_active {
                        let _ = client.finger_up(1);
                        look_active = false;
                    }
                    if let Some(s) = lmb_fire_slot.take() {
                        let _ = client.finger_up(s);
                    }
                    if let Some(s) = rmb_aim_slot.take() {
                        let _ = client.finger_up(s);
                    }
                }
                hud_ver += 1;
                println!(
                    "[input-bridge:{console_port}] ~ -> FPS Cursor-Lock {}",
                    if cursor_lock { "ON (LMB=Fire, RMB=Aim)" } else { "OFF" }
                );
            }
            prev_tilde = tilde;

            // Escape releases FPS cursor-lock immediately for menus/looting
            if cursor_lock && is_key_down(0x1B) {
                cursor_lock = false;
                hook_shared().cursor_lock.store(false, Ordering::Release);
                if look_active {
                    let _ = client.finger_up(1);
                    look_active = false;
                }
                if let Some(s) = lmb_fire_slot.take() {
                    let _ = client.finger_up(s);
                }
                if let Some(s) = rmb_aim_slot.take() {
                    let _ = client.finger_up(s);
                }
                hud_ver += 1;
            }
        }

        // Sync transparent HUD overlay state
        let show_hud = is_focused && hud_enabled.load(Ordering::Acquire);
        if let Some(ref f) = focus_opt
            && (f.rect.left != last_hud_rect.left
                || f.rect.top != last_hud_rect.top
                || f.rect.right != last_hud_rect.right
                || f.rect.bottom != last_hud_rect.bottom)
        {
            last_hud_rect = f.rect;
            hud_ver += 1;
        }
        if let Ok(mut hs) = hud_state.lock()
            && (hs.visible != show_hud || hs.version != hud_ver)
        {
            hs.visible = show_hud;
            if let Some(ref f) = focus_opt {
                hs.target_rect = f.rect;
            }
            hs.mode = active_mode;
            hs.cursor_lock = cursor_lock;
            hs.profile = profile.clone();
            hs.version = hud_ver;
        }

        let Some(focus) = focus_opt else {
            if cursor_lock {
                cursor_lock = false;
                hook_shared().cursor_lock.store(false, Ordering::Release);
            }
            release_all(
                &mut client,
                &mut joy_active,
                &mut look_active,
                &mut lmb_fire_slot,
                &mut rmb_aim_slot,
                &mut tap_slots,
            );
            continue;
        };

        // --- Mode Branching ---
        // In both `Manual` and `External` modes, physical keyboard input passes natively through
        // Qt `emulator.exe` (`hw.keyboard=yes`) into Android's `qwerty2` device with zero hook
        // interception. `External` hides the on-screen soft IME; `Manual` shows it.
        if active_mode != InputMode::Joystick {
            continue;
        }

        // --- Joystick Mode: 1. WASD (Instant Flick Swipes in `runner` preset, or Analog Joystick) ---
        if profile.name.eq_ignore_ascii_case("runner") {
            let sw = is_key_down(0x57) || is_key_down(0x26); // W / Up -> Jump swipe
            let ss = is_key_down(0x53) || is_key_down(0x28); // S / Down -> Roll swipe
            let sa = is_key_down(0x41) || is_key_down(0x25); // A / Left -> Left lane
            let sd = is_key_down(0x44) || is_key_down(0x27); // D / Right -> Right lane
            let (cx, cy, r) = (profile.joystick.cx, profile.joystick.cy, profile.joystick.radius);
            if sw && !prev_swipe_w {
                let _ = client.swipe(0, cx, cy, cx, (cy - r).max(0.10), focus.landscape);
            }
            if ss && !prev_swipe_s {
                let _ = client.swipe(0, cx, cy, cx, (cy + r).min(0.90), focus.landscape);
            }
            if sa && !prev_swipe_a {
                let _ = client.swipe(0, cx, cy, (cx - r).max(0.10), cy, focus.landscape);
            }
            if sd && !prev_swipe_d {
                let _ = client.swipe(0, cx, cy, (cx + r).min(0.90), cy, focus.landscape);
            }
            prev_swipe_w = sw;
            prev_swipe_s = ss;
            prev_swipe_a = sa;
            prev_swipe_d = sd;
        } else {
            let mut dx = 0.0f32;
            let mut dy = 0.0f32;
            if is_key_down(0x57) { dy -= 1.0; }
            if is_key_down(0x53) { dy += 1.0; }
            if is_key_down(0x41) { dx -= 1.0; }
            if is_key_down(0x44) { dx += 1.0; }

            let mag = (dx * dx + dy * dy).sqrt();
            if mag > 0.01 {
                let nx = profile.joystick.cx + (dx / mag) * profile.joystick.radius;
                let ny = profile.joystick.cy + (dy / mag) * profile.joystick.radius;
                if !joy_active {
                    if !client.finger_down(0, profile.joystick.cx, profile.joystick.cy, focus.landscape)
                    {
                        break;
                    }
                    let _ = client.finger_move(0, nx, ny, focus.landscape);
                    joy_active = true;
                    last_joy_pos = (nx, ny);
                } else if (nx - last_joy_pos.0).abs() > 0.002 || (ny - last_joy_pos.1).abs() > 0.002 {
                    if !client.finger_move(0, nx, ny, focus.landscape) {
                        break;
                    }
                    last_joy_pos = (nx, ny);
                }
            } else if joy_active {
                let _ = client.finger_up(0);
                joy_active = false;
            }
        }

        // --- Joystick Mode: 2. FPS Mouse-Look (Continuous when Cursor-Lock ON, or RMB-Hold when OFF) ---
        if profile.mouse_look.enabled {
            let pan_active = cursor_lock || is_key_down(0x02);
            if pan_active {
                let mut pt = POINT::default();
                if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                    if !look_active {
                        look_pos = (profile.mouse_look.cx, profile.mouse_look.cy);
                        let _ = client.finger_down(1, look_pos.0, look_pos.1, focus.landscape);
                        let _ = unsafe { SetCursorPos(focus.cx, focus.cy) };
                        look_active = true;
                    } else {
                        let dmx = (pt.x - focus.cx) as f32;
                        let dmy = (pt.y - focus.cy) as f32;
                        if dmx.abs() > 0.5 || dmy.abs() > 0.5 {
                            let scale = 0.00055 * profile.mouse_look.sensitivity;
                            look_pos.0 += dmx * scale;
                            look_pos.1 += dmy * scale;
                            if !(0.35..=0.95).contains(&look_pos.0)
                                || !(0.12..=0.88).contains(&look_pos.1)
                            {
                                let _ = client.finger_up(1);
                                look_pos = (profile.mouse_look.cx, profile.mouse_look.cy);
                                let _ =
                                    client.finger_down(1, look_pos.0, look_pos.1, focus.landscape);
                            } else {
                                let _ =
                                    client.finger_move(1, look_pos.0, look_pos.1, focus.landscape);
                            }
                            let _ = unsafe { SetCursorPos(focus.cx, focus.cy) };
                        }
                    }
                }
            } else if look_active {
                let _ = client.finger_up(1);
                look_active = false;
            }

            // When FPS Cursor-Lock is ON: Left-Click = Fire (slot 8), Right-Click = Aim (slot 9)!
            if cursor_lock {
                let fire_down = hook_shared().lmb_down.load(Ordering::Acquire);
                if fire_down && lmb_fire_slot.is_none() {
                    let (fx, fy) = find_button_pos(&profile, "fire", (0.85, 0.70));
                    if client.finger_down(8, fx, fy, focus.landscape) {
                        lmb_fire_slot = Some(8);
                    }
                } else if !fire_down && let Some(s) = lmb_fire_slot.take() {
                    let _ = client.finger_up(s);
                }

                let aim_down = hook_shared().rmb_down.load(Ordering::Acquire);
                if aim_down && rmb_aim_slot.is_none() {
                    let (ax, ay) = find_button_pos(&profile, "aim", (0.92, 0.44));
                    if client.finger_down(9, ax, ay, focus.landscape) {
                        rmb_aim_slot = Some(9);
                    }
                } else if !aim_down && let Some(s) = rmb_aim_slot.take() {
                    let _ = client.finger_up(s);
                }
            }
        }

        // --- Joystick Mode: 3. Instant Hotkeys + MOBA Directional Skill-Shot Aiming ---
        let cursor_pt = {
            let mut pt = POINT::default();
            unsafe { GetCursorPos(&mut pt) }.ok().map(|()| pt)
        };

        for (idx, tap) in profile.taps.iter().enumerate() {
            let down = is_key_down(tap.vk);
            let active = tap_slots.is_active(idx);
            if down && !active {
                if let Some(slot) = tap_slots.acquire(idx)
                    && !client.finger_down(slot, tap.x, tap.y, focus.landscape)
                {
                    if let Some(reconn) = ConsoleTouchClient::connect(console_port) {
                        client = reconn;
                    } else {
                        stop.store(true, Ordering::Release);
                    }
                    break;
                }
            } else if down && active && tap.skill_shot {
                // MOBA Smart Skill-Shot: drag skill pad outward in live cursor direction!
                if let (Some(slot), Some(pt)) = (tap_slots.get(idx), cursor_pt) {
                    let vx = (pt.x - focus.cx) as f32;
                    let vy = (pt.y - focus.cy) as f32;
                    let dist = (vx * vx + vy * vy).sqrt();
                    if dist > 12.0 {
                        let reach = (dist / 220.0).clamp(0.25, 1.0) * 0.085;
                        let sx = (tap.x + (vx / dist) * reach).clamp(0.02, 0.98);
                        let sy = (tap.y + (vy / dist) * reach).clamp(0.02, 0.98);
                        let _ = client.finger_move(slot, sx, sy, focus.landscape);
                    }
                }
            } else if !down
                && active
                && let Some(slot) = tap_slots.release(idx)
            {
                let _ = client.finger_up(slot);
            }
        }
    }

    release_all(
        &mut client,
        &mut joy_active,
        &mut look_active,
        &mut lmb_fire_slot,
        &mut rmb_aim_slot,
        &mut tap_slots,
    );
    hud_stop.store(true, Ordering::Release);
    let _ = hud_thread.join();
}
