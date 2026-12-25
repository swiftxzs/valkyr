//! Low-latency native Rust gaming keymapper for DroidVM & Android Emulator:
//! - True 10-finger simultaneous multi-touch via Emulator Console evdev TCP (`127.0.0.1:<console_port>`)
//!   with single-line batched `event send` commands & non-blocking RX draining (zero buffer stall!)
//! - Dynamic free-slot allocation (`slots 2..=9`) supporting unlimited hotkeys with zero collisions
//! - Automatic live portrait/landscape tracking from the foreground emulator window rect
//! - WASD 8-way analog-feel virtual joystick (slot 0) + Right-Click 360° FPS mouse-look (slot 1)
//! - Clean finger release on `F8` pause, Alt-Tab focus loss, and shutdown
//! - Live `F9` hot-reload of `.cfg` profiles from `%LOCALAPPDATA%\DroidVM\keymaps\` without restart

use crate::images::droidvm_data_dir;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowTextW, SetCursorPos,
};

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
}

#[derive(Debug, Clone)]
pub struct KeymapProfile {
    pub name: String,
    pub joystick: JoystickBinding,
    pub mouse_look: MouseLookBinding,
    pub taps: Vec<TapBinding>,
}

impl KeymapProfile {
    /// Built-in gaming presets (`fps`, `moba`, `action`).
    pub fn preset(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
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
                    TapBinding { name: "attack".into(), vk: 0x20, x: 0.89, y: 0.80 },
                    TapBinding { name: "skill1".into(), vk: 0x51, x: 0.76, y: 0.84 },
                    TapBinding { name: "skill2".into(), vk: 0x45, x: 0.81, y: 0.67 },
                    TapBinding { name: "ult".into(), vk: 0x52, x: 0.90, y: 0.57 },
                    TapBinding { name: "spell".into(), vk: 0x46, x: 0.68, y: 0.86 },
                    TapBinding { name: "recall".into(), vk: 0x42, x: 0.54, y: 0.88 },
                    TapBinding { name: "heal".into(), vk: 0x31, x: 0.61, y: 0.88 },
                    TapBinding { name: "shop".into(), vk: 0x4D, x: 0.94, y: 0.18 },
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
                    TapBinding { name: "jump".into(), vk: 0x20, x: 0.88, y: 0.60 },
                    TapBinding { name: "dash".into(), vk: 0x10, x: 0.78, y: 0.82 },
                    TapBinding { name: "attack".into(), vk: 0x46, x: 0.86, y: 0.78 },
                    TapBinding { name: "skill".into(), vk: 0x45, x: 0.76, y: 0.66 },
                    TapBinding { name: "burst".into(), vk: 0x51, x: 0.69, y: 0.76 },
                    TapBinding { name: "char1".into(), vk: 0x31, x: 0.93, y: 0.25 },
                    TapBinding { name: "char2".into(), vk: 0x32, x: 0.93, y: 0.36 },
                    TapBinding { name: "char3".into(), vk: 0x33, x: 0.93, y: 0.47 },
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
                    TapBinding { name: "jump".into(), vk: 0x20, x: 0.93, y: 0.62 },
                    TapBinding { name: "crouch".into(), vk: 0x43, x: 0.86, y: 0.84 },
                    TapBinding { name: "reload".into(), vk: 0x52, x: 0.78, y: 0.82 },
                    TapBinding { name: "interact".into(), vk: 0x46, x: 0.72, y: 0.56 },
                    TapBinding { name: "aim".into(), vk: 0x51, x: 0.92, y: 0.44 },
                    TapBinding { name: "fire".into(), vk: 0x45, x: 0.85, y: 0.70 },
                    TapBinding { name: "weapon1".into(), vk: 0x31, x: 0.44, y: 0.88 },
                    TapBinding { name: "weapon2".into(), vk: 0x32, x: 0.56, y: 0.88 },
                    TapBinding { name: "bag".into(), vk: 0x09, x: 0.08, y: 0.86 },
                    TapBinding { name: "map".into(), vk: 0x4D, x: 0.91, y: 0.14 },
                ],
            },
        }
    }

    pub fn serialize(&self) -> String {
        let mut s = format!(
            "# DroidVM Gaming Keymap Profile ({})\n\
             # Coordinates are normalized [0.0 .. 1.0] so profiles work at any resolution.\n\
             # F8 = pause/resume keymapper | F9 = hot-reload this file | Right-Click = FPS mouse-look.\n\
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
        for t in &self.taps {
            if let Some(kname) = vk_to_name(t.vk) {
                s.push_str(&format!("tap.{}={},{:.3},{:.3}\n", t.name, kname, t.x, t.y));
            }
        }
        s
    }

    pub fn parse(name: &str, text: &str) -> Self {
        let mut profile = Self::preset(name);
        let mut parsed_taps = Vec::new();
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
            if k == "joystick" {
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
            } else if let Some(tname) = k.strip_prefix("tap.") {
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
                    });
                }
            }
        }
        if !parsed_taps.is_empty() {
            profile.taps = parsed_taps;
        }
        profile
    }
}

pub fn keymaps_dir() -> PathBuf {
    droidvm_data_dir().join("keymaps")
}

/// Load a named preset (`fps`/`moba`/`action`) or explicit `.cfg` file, writing
/// default editable profiles into `%LOCALAPPDATA%\DroidVM\keymaps\` on first use.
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
    cx: i32,
    cy: i32,
    landscape: bool,
}

/// Detect whether an Android Emulator / DroidVM window is currently focused,
/// returning its screen center and live orientation (`width > height`).
fn focused_emulator_info() -> Option<FocusInfo> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut title = [0u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut title) } as usize;
    let s = String::from_utf16_lossy(&title[..len]);
    if !s.contains("Android Emulator") && !s.contains("DroidVM") && !s.contains("droidvm") {
        return None;
    }
    let mut rc = windows::Win32::Foundation::RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        Some(FocusInfo {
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
        for slot in 2u8..=9 {
            if (self.used_mask & (1u16 << slot)) == 0 {
                self.used_mask |= 1u16 << slot;
                self.tap_to_slot.insert(tap_idx, slot);
                return Some(slot);
            }
        }
        None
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

        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut line = String::new();
        for _ in 0..16 {
            line.clear();
            if reader.read_line(&mut line).ok()? == 0 || line.trim() == "OK" {
                break;
            }
        }

        if let Ok(profile) = std::env::var("USERPROFILE") {
            let tok_path = PathBuf::from(profile).join(".emulator_console_auth_token");
            if let Ok(tok) = fs::read_to_string(tok_path) {
                let mut w = stream.try_clone().ok()?;
                let _ = writeln!(w, "auth {}", tok.trim());
                let _ = w.flush();
                for _ in 0..8 {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim() == "OK" {
                        break;
                    }
                }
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
}

/// Spawn the background 125 Hz multi-touch gaming keymapper thread targeting `console_port`.
pub fn spawn_keymapper(
    profile: KeymapProfile,
    cfg_path: PathBuf,
    console_port: u16,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("droidvm-keymapper".into())
        .spawn(move || run_keymapper_loop(profile, cfg_path, console_port, stop))
        .expect("spawn keymapper thread")
}

fn release_all(
    client: &mut ConsoleTouchClient,
    joy_active: &mut bool,
    look_active: &mut bool,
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
    for slot in taps.release_all() {
        let _ = client.finger_up(slot);
    }
}

fn run_keymapper_loop(
    mut profile: KeymapProfile,
    cfg_path: PathBuf,
    console_port: u16,
    stop: Arc<AtomicBool>,
) {
    let mut client = None;
    while !stop.load(Ordering::Acquire) {
        if let Some(c) = ConsoleTouchClient::connect(console_port) {
            client = Some(c);
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let Some(mut client) = client else {
        return;
    };

    println!(
        "[keymapper] Active '{}' on console {} (WASD + {} hotkeys{} | F8 toggle | F9 hot-reload)",
        profile.name,
        console_port,
        profile.taps.len(),
        if profile.mouse_look.enabled {
            " + Right-Click Mouse-Look"
        } else {
            ""
        }
    );

    let mut enabled = true;
    let mut prev_f8 = false;
    let mut prev_f9 = false;

    let mut joy_active = false;
    let mut last_joy_pos = (profile.joystick.cx, profile.joystick.cy);
    let mut look_active = false;
    let mut look_pos = (profile.mouse_look.cx, profile.mouse_look.cy);
    let mut tap_slots = TapSlotPool::new();

    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(8)); // ~125 Hz poll

        // F8 (0x77) toggles keymapper on/off.
        let f8 = is_key_down(0x77);
        if f8 && !prev_f8 {
            enabled = !enabled;
            println!(
                "[keymapper] {}",
                if enabled { "ENABLED" } else { "PAUSED (press F8 to resume)" }
            );
            if !enabled {
                release_all(&mut client, &mut joy_active, &mut look_active, &mut tap_slots);
            }
        }
        prev_f8 = f8;

        // F9 (0x78) hot-reloads the `.cfg` keymap file live without restarting Android!
        let f9 = is_key_down(0x78);
        if f9 && !prev_f9 {
            release_all(&mut client, &mut joy_active, &mut look_active, &mut tap_slots);
            if let Ok(txt) = fs::read_to_string(&cfg_path) {
                profile = KeymapProfile::parse(&profile.name, &txt);
                println!(
                    "[keymapper] Hot-reloaded '{}' ({} hotkeys) from {}",
                    profile.name,
                    profile.taps.len(),
                    cfg_path.display()
                );
            }
        }
        prev_f9 = f9;

        if !enabled {
            continue;
        }

        let Some(focus) = focused_emulator_info() else {
            // Release ALL virtual fingers (joystick + mouse-look + hotkeys!) when unfocused.
            release_all(&mut client, &mut joy_active, &mut look_active, &mut tap_slots);
            continue;
        };

        // --- 1. WASD Virtual Joystick (Slot 0) ---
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

        // --- 2. Right-Click FPS Mouse-Look / Camera Pan (Slot 1) ---
        if profile.mouse_look.enabled {
            let rmb = is_key_down(0x02);
            if rmb {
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
        }

        // --- 3. Instant Tap / Hold Hotkeys (Dynamic Slots 2..=9, zero collisions) ---
        for (idx, tap) in profile.taps.iter().enumerate() {
            let down = is_key_down(tap.vk);
            let active = tap_slots.is_active(idx);
            if down && !active {
                if let Some(slot) = tap_slots.acquire(idx)
                    && !client.finger_down(slot, tap.x, tap.y, focus.landscape)
                {
                    release_all(&mut client, &mut joy_active, &mut look_active, &mut tap_slots);
                    return;
                }
            } else if !down
                && active
                && let Some(slot) = tap_slots.release(idx)
            {
                let _ = client.finger_up(slot);
            }
        }
    }

    release_all(&mut client, &mut joy_active, &mut look_active, &mut tap_slots);
}
