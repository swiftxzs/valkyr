//! Valkyr Native Rust Android Emulator (`eframe`/`egui`).
//!
//! Powered by Google's official Android Emulator (WHPX + Vulkan 1.4 `gfxstream`):
//! - Multi-version Android switcher (11 / 12L / 13 / 14 / 15 / 16 · Google Play + ARM64)
//! - Live Portrait / Landscape rotation (`F11` or 1-click button)
//! - Automatic NVIDIA/dGPU high-performance preference + P-core priority + 120 Hz fixed perf mode
//! - 3-mode live input bridge (`Joystick`, `External KB`, `Manual`), FPS Cursor-Lock (`~`),
//!   MOBA directional skill-shots, and Runner flick-swipes (Subway Surfers)
//! - Phone Model Spoofer, 1-click Gaming Debloat, Multi-Instance Manager & Drag-and-Drop APK

use crate::adb;
use crate::android::{
    DeviceProfile, ExternalVmm, GfxstreamAvdOptions, avd_name_for, detect_external_vmm,
    remove_avd_files,
};
use crate::gfxstream::{HostGpuCapabilities, probe_host_gpu};
use crate::images::{
    ImageFlavor, dir_size_bytes, download_and_extract_cancellable, find_installed_gpu_runtime,
    find_installed_image_flavor, image_dir_for, install_gpu_runtime_cancellable,
    remove_installed_image, valkyr_data_dir,
};
use crate::keymapper::{
    InputBridgeConfig, InputMode, KeymapProfile, TapBinding, load_or_create_profile, name_to_vk,
    save_profile, spawn_keymapper, vk_to_name,
};
use crate::magisk::{self, RootStatus};
use crate::updater::{self, CURRENT_VERSION, ReleaseInfo, UpdateCheck};
use crate::whpx;
use eframe::egui::{
    self, Align, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId,
    Frame, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, GetWindowRect, IsWindowVisible};
use windows_core::BOOL;

/// Embedded 64×64 RGBA Valkyr 3D Titanium Crest icon (zero runtime decoder overhead).
const VALKYR_ICON_RGBA: &[u8] = include_bytes!("../assets/valkyr_64.rgba");

// --- Design Tokens (Precision Carbon & Signal Emerald · DESIGN.md) ---
fn bg_app() -> Color32 {
    Color32::from_rgb(10, 12, 16)
}

fn bg_rail() -> Color32 {
    Color32::from_rgb(13, 16, 22)
}

fn bg_roster() -> Color32 {
    Color32::from_rgb(15, 19, 26)
}

fn bg_footer() -> Color32 {
    Color32::from_rgb(12, 15, 20)
}

fn bg_surface() -> Color32 {
    Color32::from_rgb(18, 22, 31)
}

fn bg_surface_2() -> Color32 {
    Color32::from_rgb(24, 29, 40)
}

fn bg_surface_hover() -> Color32 {
    Color32::from_rgb(31, 38, 52)
}

fn bg_seg_active() -> Color32 {
    Color32::from_rgb(42, 51, 68)
}

fn bg_nav_active() -> Color32 {
    Color32::from_rgb(20, 29, 34)
}

fn border_hairline() -> Color32 {
    Color32::from_rgb(30, 36, 49)
}

fn border_control() -> Color32 {
    Color32::from_rgb(44, 53, 71)
}

fn border_seg_active() -> Color32 {
    Color32::from_rgb(68, 82, 108)
}

const TEXT_PRIMARY: Color32 = Color32::from_rgb(244, 246, 250);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(168, 178, 197);
const TEXT_MUTED: Color32 = Color32::from_rgb(122, 134, 156);

const ACCENT: Color32 = Color32::from_rgb(16, 185, 129);
const ACCENT_HOVER: Color32 = Color32::from_rgb(26, 204, 144);
const ACCENT_TINT: Color32 = Color32::from_rgb(14, 38, 31);
const ACCENT_BORDER: Color32 = Color32::from_rgb(24, 92, 69);
const ACCENT_TEXT_SOFT: Color32 = Color32::from_rgb(184, 232, 215);

const SEMANTIC_AMBER: Color32 = Color32::from_rgb(235, 170, 52);
const SEMANTIC_AMBER_TINT: Color32 = Color32::from_rgb(42, 32, 16);
const SEMANTIC_RED: Color32 = Color32::from_rgb(229, 72, 77);
const SEMANTIC_RED_HOVER: Color32 = Color32::from_rgb(242, 92, 97);
const SEMANTIC_RED_TINT: Color32 = Color32::from_rgb(46, 20, 23);

fn bold_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

fn body_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

fn mono_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavTab {
    Instances,
    Keymaps,
    Hardware,
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstancePane {
    Inspector(u32),
    CreateNew,
    Storage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeymapChoice {
    Fps,
    Moba,
    Action,
    Runner,
}

impl KeymapChoice {
    fn label(self) -> &'static str {
        match self {
            Self::Fps => "FPS",
            Self::Moba => "MOBA",
            Self::Action => "Action",
            Self::Runner => "Runner",
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Self::Fps => "fps",
            Self::Moba => "moba",
            Self::Action => "action",
            Self::Runner => "runner",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolutionPreset {
    Hd720,
    Hd900,
    Fhd1080,
    Qhd1440,
    Uhd4k,
}

impl ResolutionPreset {
    fn dims(self, landscape: bool) -> (u32, u32) {
        let (w, h) = match self {
            Self::Hd720 => (1280, 720),
            Self::Hd900 => (1600, 900),
            Self::Fhd1080 => (1920, 1080),
            Self::Qhd1440 => (2560, 1440),
            Self::Uhd4k => (3840, 2160),
        };
        if landscape { (w, h) } else { (h, w) }
    }

    fn short_label(self) -> &'static str {
        match self {
            Self::Hd720 => "720p",
            Self::Hd900 => "900p",
            Self::Fhd1080 => "1080p",
            Self::Qhd1440 => "1440p",
            Self::Uhd4k => "4K",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragTarget {
    Joystick,
    MouseLook,
    Tap(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IconKind {
    Instances,
    Keymap,
    Hardware,
    Play,
    Stop,
    Download,
    Tune,
    Terminal,
    Package,
    Save,
    Reset,
    Info,
    Plus,
    Trash,
    Drive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BtnStyle {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

struct DownloadState {
    active: bool,
    cancellable: bool,
    label: String,
    phase: String,
    done_bytes: u64,
    total_bytes: u64,
    speed_bps: f64,
    last_sample_bytes: u64,
    last_sample_at: Option<std::time::Instant>,
    error: Option<String>,
}

impl DownloadState {
    fn reset_progress(&mut self, label: impl Into<String>, phase: impl Into<String>, cancellable: bool) {
        self.active = true;
        self.cancellable = cancellable;
        self.label = label.into();
        self.phase = phase.into();
        self.done_bytes = 0;
        self.total_bytes = 1;
        self.speed_bps = 0.0;
        self.last_sample_bytes = 0;
        self.last_sample_at = Some(std::time::Instant::now());
        self.error = None;
    }

    fn update_progress(&mut self, done: u64, total: u64, phase: &str) {
        let now = std::time::Instant::now();
        if let Some(prev) = self.last_sample_at {
            let dt = now.duration_since(prev).as_secs_f64();
            if dt >= 0.4 {
                if done >= self.last_sample_bytes {
                    let inst_bps = (done - self.last_sample_bytes) as f64 / dt;
                    self.speed_bps = if self.speed_bps <= 1.0 {
                        inst_bps
                    } else {
                        self.speed_bps * 0.65 + inst_bps * 0.35
                    };
                }
                self.last_sample_bytes = done;
                self.last_sample_at = Some(now);
            }
        } else {
            self.last_sample_bytes = done;
            self.last_sample_at = Some(now);
        }
        if phase.contains("stalled") || phase.contains("Extracting") || phase.contains("Fetching") {
            self.speed_bps = 0.0;
        }
        self.done_bytes = done;
        self.total_bytes = total.max(1);
        self.phase = phase.to_string();
    }
}

struct UpdateUiState {
    checking: bool,
    last_check: Option<UpdateCheck>,
    error: Option<String>,
    banner_dismissed: bool,
}

/// User-configured persistent Android instance saved in `%LOCALAPPDATA%\Valkyr\instances.cfg`.
#[derive(Debug, Clone)]
pub(crate) struct SavedInstance {
    pub id: u32,
    pub name: String,
    pub api_level: u32,
    pub flavor: ImageFlavor,
    pub avd_slot: u32,
    pub cpus: u32,
    pub ram_gb: u32,
    pub fps: u32,
    pub resolution: ResolutionPreset,
    pub landscape: bool,
    pub quick_boot: bool,
    pub device_profile: DeviceProfile,
    pub input_mode: InputMode,
    pub keymap_choice: KeymapChoice,
    pub hud_overlay: bool,
}

impl SavedInstance {
    fn default_name(api: u32, flavor: ImageFlavor, avd_slot: u32) -> String {
        let ver = api_to_android_ver(api);
        let base = match flavor {
            ImageFlavor::PlayStore => format!("Android {ver}"),
            ImageFlavor::GoogleApis => format!("Android {ver} · Clean"),
        };
        if avd_slot <= 1 {
            base
        } else {
            format!("{base} #{avd_slot}")
        }
    }

    fn avd_name(&self) -> String {
        avd_name_for(self.api_level, self.flavor, self.avd_slot)
    }
}

pub(crate) fn serialize_instances(list: &[SavedInstance]) -> String {
    let mut out = String::new();
    for inst in list {
        let res_slug = match inst.resolution {
            ResolutionPreset::Hd720 => "720",
            ResolutionPreset::Hd900 => "900",
            ResolutionPreset::Fhd1080 => "1080",
            ResolutionPreset::Qhd1440 => "1440",
            ResolutionPreset::Uhd4k => "2160",
        };
        let mode_slug = match inst.input_mode {
            InputMode::Joystick => "joystick",
            InputMode::Manual => "manual",
            InputMode::External => "external",
        };
        let clean_name: String = inst
            .name
            .chars()
            .filter(|&c| c != '\r' && c != '\n')
            .take(48)
            .collect();
        out.push_str(&format!(
            "[instance]\n\
             id={}\n\
             name={}\n\
             api={}\n\
             flavor={}\n\
             avd_slot={}\n\
             cpus={}\n\
             ram_gb={}\n\
             fps={}\n\
             resolution={res_slug}\n\
             landscape={}\n\
             quick_boot={}\n\
             device_profile={}\n\
             input_mode={mode_slug}\n\
             keymap={}\n\
             hud_overlay={}\n\n",
            inst.id,
            clean_name.trim(),
            inst.api_level,
            inst.flavor.avd_slug(),
            inst.avd_slot.max(1),
            inst.cpus,
            inst.ram_gb,
            inst.fps,
            inst.landscape,
            inst.quick_boot,
            inst.device_profile.slug(),
            inst.keymap_choice.slug(),
            inst.hud_overlay,
        ));
    }
    out
}

pub(crate) fn parse_instances(txt: &str) -> Vec<SavedInstance> {
    let mut out = Vec::new();
    let mut cur: Option<SavedInstance> = None;
    let flush = |cur: &mut Option<SavedInstance>, out: &mut Vec<SavedInstance>| {
        if let Some(mut inst) = cur.take() {
            if ![30, 32, 33, 34, 35, 36].contains(&inst.api_level) {
                inst.api_level = 34;
            }
            if inst.avd_slot == 0 {
                inst.avd_slot = 1;
            }
            if inst.name.trim().is_empty() {
                inst.name = SavedInstance::default_name(inst.api_level, inst.flavor, inst.avd_slot);
            }
            out.push(inst);
        }
    };
    for raw in txt.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[instance]" {
            flush(&mut cur, &mut out);
            let next_id = out.iter().map(|i| i.id).max().unwrap_or(0) + 1;
            cur = Some(SavedInstance {
                id: next_id,
                name: String::new(),
                api_level: 34,
                flavor: ImageFlavor::PlayStore,
                avd_slot: 1,
                cpus: 6,
                ram_gb: 4,
                fps: 120,
                resolution: ResolutionPreset::Hd900,
                landscape: true,
                quick_boot: true,
                device_profile: DeviceProfile::RogPhone8,
                input_mode: InputMode::Joystick,
                keymap_choice: KeymapChoice::Fps,
                hud_overlay: false,
            });
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let Some(ref mut inst) = cur else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "id" => {
                if let Ok(id) = v.parse::<u32>()
                    && id > 0
                {
                    inst.id = id;
                }
            }
            "name" => inst.name = v.chars().take(48).collect(),
            "api" => {
                if let Ok(a) = v.parse::<u32>()
                    && [30, 32, 33, 34, 35, 36].contains(&a)
                {
                    inst.api_level = a;
                }
            }
            "flavor" => {
                if let Some(f) = ImageFlavor::parse_str(v) {
                    inst.flavor = f;
                }
            }
            "avd_slot" => {
                if let Ok(s) = v.parse::<u32>()
                    && s >= 1
                {
                    inst.avd_slot = s;
                }
            }
            "cpus" => {
                if let Ok(c) = v.parse::<u32>()
                    && [2, 4, 6, 8].contains(&c)
                {
                    inst.cpus = c;
                }
            }
            "ram_gb" => {
                if let Ok(r) = v.parse::<u32>()
                    && [2, 4, 6, 8].contains(&r)
                {
                    inst.ram_gb = r;
                }
            }
            "fps" => {
                if let Ok(f) = v.parse::<u32>()
                    && [60, 120, 165, 240].contains(&f)
                {
                    inst.fps = f;
                }
            }
            "resolution" => {
                inst.resolution = match v.to_ascii_lowercase().as_str() {
                    "720" => ResolutionPreset::Hd720,
                    "1080" => ResolutionPreset::Fhd1080,
                    "1440" | "2k" | "qhd" => ResolutionPreset::Qhd1440,
                    "2160" | "4k" | "uhd" => ResolutionPreset::Uhd4k,
                    _ => ResolutionPreset::Hd900,
                };
            }
            "landscape" => inst.landscape = v != "false" && v != "0",
            "quick_boot" => inst.quick_boot = v != "false" && v != "0",
            "device_profile" => {
                if let Some(dp) = DeviceProfile::parse_str(v) {
                    inst.device_profile = dp;
                }
            }
            "input_mode" => {
                if let Some(m) = InputMode::parse_str(v) {
                    inst.input_mode = m;
                }
            }
            "keymap" => {
                inst.keymap_choice = match v {
                    "moba" => KeymapChoice::Moba,
                    "action" => KeymapChoice::Action,
                    "runner" => KeymapChoice::Runner,
                    _ => KeymapChoice::Fps,
                };
            }
            "hud_overlay" => inst.hud_overlay = v != "false" && v != "0",
            _ => {}
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn format_bytes_human(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= GIB {
        format!("{:.2} GB", bytes as f64 / GIB)
    } else if bytes as f64 >= MIB {
        format!("{:.0} MB", bytes as f64 / MIB)
    } else if bytes == 0 {
        "0 MB".into()
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

struct RunningInstance {
    saved_id: u32,
    name: String,
    api_level: u32,
    flavor: ImageFlavor,
    console_port: u16,
    child: Option<Child>,
    stop_done: Option<Arc<AtomicBool>>,
    km_stop: Arc<AtomicBool>,
    km_mode: Arc<AtomicU8>,
    km_hud: Arc<AtomicBool>,
    km_landscape: Arc<AtomicBool>,
    km_reload: Arc<AtomicBool>,
    km_swap: Arc<Mutex<Option<(KeymapProfile, PathBuf)>>>,
    km_handle: Option<JoinHandle<()>>,
}

impl RunningInstance {
    fn is_stopping(&self) -> bool {
        self.stop_done.is_some()
    }
}

/// Cached local image/root/size inventory so the UI never stats the filesystem every frame.
struct ImageCacheEntry {
    api_level: u32,
    flavor: ImageFlavor,
    installed: bool,
    size_bytes: u64,
    root_state: RootStatus,
}

struct ImageInventoryCache {
    entries: Vec<ImageCacheEntry>,
    last_refresh: std::time::Instant,
}

impl ImageInventoryCache {
    fn refresh_now() -> Self {
        let mut entries = Vec::with_capacity(12);
        for flavor in [ImageFlavor::PlayStore, ImageFlavor::GoogleApis] {
            for api in [30u32, 32, 33, 34, 35, 36] {
                let img = find_installed_image_flavor(api, flavor);
                let installed = img.is_some();
                let size_bytes = if installed {
                    dir_size_bytes(&image_dir_for(api, flavor))
                } else {
                    0
                };
                let root_state = img
                    .as_ref()
                    .map(|i| magisk::root_status(&i.dir))
                    .unwrap_or(RootStatus::Stock);
                entries.push(ImageCacheEntry {
                    api_level: api,
                    flavor,
                    installed,
                    size_bytes,
                    root_state,
                });
            }
        }
        Self {
            entries,
            last_refresh: std::time::Instant::now(),
        }
    }

    fn force_refresh(&mut self) {
        *self = Self::refresh_now();
    }

    fn maybe_refresh(&mut self) {
        if self.last_refresh.elapsed() < std::time::Duration::from_secs(2) {
            return;
        }
        for e in &mut self.entries {
            let img = find_installed_image_flavor(e.api_level, e.flavor);
            let now_installed = img.is_some();
            if now_installed && (!e.installed || e.size_bytes == 0) {
                e.size_bytes = dir_size_bytes(&image_dir_for(e.api_level, e.flavor));
            } else if !now_installed {
                e.size_bytes = 0;
            }
            e.installed = now_installed;
            e.root_state = img
                .as_ref()
                .map(|i| magisk::root_status(&i.dir))
                .unwrap_or(RootStatus::Stock);
        }
        self.last_refresh = std::time::Instant::now();
    }

    fn is_installed(&self, api: u32, flavor: ImageFlavor) -> bool {
        self.entries
            .iter()
            .find(|e| e.api_level == api && e.flavor == flavor)
            .is_some_and(|e| e.installed)
    }

    fn root_status(&self, api: u32, flavor: ImageFlavor) -> RootStatus {
        self.entries
            .iter()
            .find(|e| e.api_level == api && e.flavor == flavor)
            .map(|e| e.root_state)
            .unwrap_or(RootStatus::Stock)
    }

    fn installed_entries(&self) -> Vec<(u32, ImageFlavor, u64)> {
        self.entries
            .iter()
            .filter(|e| e.installed)
            .map(|e| (e.api_level, e.flavor, e.size_bytes))
            .collect()
    }
}

struct HardwareSnapshot {
    whpx_ok: bool,
    xapic_ok: bool,
    gpu: HostGpuCapabilities,
    adb_path: Option<PathBuf>,
    gpu_runtime_path: Option<PathBuf>,
}

impl HardwareSnapshot {
    fn probe() -> Self {
        let whpx_ok = whpx::is_whpx_present().unwrap_or(false);
        let xapic_ok = whpx::Partition::new(1)
            .map(|p| p.xapic_enabled())
            .unwrap_or(false);
        let gpu = probe_host_gpu();
        let adb_path = adb::find_adb();
        let gpu_runtime_path = find_installed_gpu_runtime();
        Self {
            whpx_ok,
            xapic_ok,
            gpu,
            adb_path,
            gpu_runtime_path,
        }
    }
}

struct ValkyrLauncher {
    tab: NavTab,
    // Persistent user-created Android instances (Master-Detail Multi-Instance Manager)
    saved_instances: Vec<SavedInstance>,
    instance_pane: InstancePane,
    new_inst_name: String,
    new_inst_api: u32,
    new_inst_flavor: ImageFlavor,
    confirm_delete_instance: Option<u32>,
    confirm_remove_image: Option<(u32, ImageFlavor)>,
    // Default template settings (loaded from legacy settings.cfg for newly created instances)
    default_cpus: u32,
    default_ram_gb: u32,
    default_fps: u32,
    default_resolution: ResolutionPreset,
    default_landscape: bool,
    default_quick_boot: bool,
    default_device_profile: DeviceProfile,
    default_hud_overlay: bool,
    default_input_mode: InputMode,
    default_keymap_choice: KeymapChoice,
    // Running Android instances (multi-instance capable)
    instances: Vec<RunningInstance>,
    // Background download status & cancel signal
    download: Arc<Mutex<DownloadState>>,
    download_cancel: Arc<AtomicBool>,
    prev_dl_active: bool,
    // Auto-updater state & post-update quit trigger
    auto_update: bool,
    updater_state: Arc<Mutex<UpdateUiState>>,
    pending_quit: Arc<AtomicBool>,
    // Interactive keymap studio state
    editor_preset: String,
    editor_profile: KeymapProfile,
    editor_path: PathBuf,
    editor_dirty: bool,
    pending_preset_switch: Option<String>,
    dragging: Option<DragTarget>,
    selected_tap: Option<usize>,
    awaiting_rebind: bool,
    // Hardware probe, cached image inventory, logs & toggleable emulator console output
    hw: HardwareSnapshot,
    inv_cache: ImageInventoryCache,
    apk_picker_busy: Arc<AtomicBool>,
    logs: Arc<Mutex<Vec<String>>>,
    emu_console: Arc<Mutex<Vec<String>>>,
    show_console: bool,
    opt_busy: Arc<AtomicBool>,
    root_busy: Arc<AtomicBool>,
    // Native Win11 dark titlebar chrome & sidebar Valkyr crest texture
    dark_chrome_applied: bool,
    logo_tex: Option<egui::TextureHandle>,
}

impl ValkyrLauncher {
    fn new() -> Self {
        let hw = HardwareSnapshot::probe();
        let (editor_profile, editor_path) = load_or_create_profile("fps")
            .unwrap_or_else(|_| (KeymapProfile::preset("fps"), PathBuf::from("fps.cfg")));

        let init_logs = vec![format!(
            "Ready · {} ({} MiB VRAM) · WHPX {} · XApic {}",
            short_gpu_name(&hw.gpu.adapter_name),
            hw.gpu.dedicated_vram_mb,
            if hw.whpx_ok { "active" } else { "off" },
            if hw.xapic_ok { "on" } else { "off" }
        )];

        let mut app = Self {
            tab: NavTab::Instances,
            saved_instances: Vec::new(),
            instance_pane: InstancePane::CreateNew,
            new_inst_name: String::new(),
            new_inst_api: 34,
            new_inst_flavor: ImageFlavor::GoogleApis,
            confirm_delete_instance: None,
            confirm_remove_image: None,
            default_cpus: 6,
            default_ram_gb: 4,
            default_fps: 120,
            default_resolution: ResolutionPreset::Hd900,
            default_landscape: true,
            default_quick_boot: true,
            default_device_profile: DeviceProfile::RogPhone8,
            default_hud_overlay: false,
            default_input_mode: InputMode::Joystick,
            default_keymap_choice: KeymapChoice::Fps,
            instances: Vec::new(),
            download: Arc::new(Mutex::new(DownloadState {
                active: false,
                cancellable: false,
                label: String::new(),
                phase: String::new(),
                done_bytes: 0,
                total_bytes: 1,
                speed_bps: 0.0,
                last_sample_bytes: 0,
                last_sample_at: None,
                error: None,
            })),
            download_cancel: Arc::new(AtomicBool::new(false)),
            prev_dl_active: false,
            auto_update: true,
            updater_state: Arc::new(Mutex::new(UpdateUiState {
                checking: false,
                last_check: None,
                error: None,
                banner_dismissed: false,
            })),
            pending_quit: Arc::new(AtomicBool::new(false)),
            editor_preset: "fps".into(),
            editor_profile,
            editor_path,
            editor_dirty: false,
            pending_preset_switch: None,
            dragging: None,
            selected_tap: Some(0),
            awaiting_rebind: false,
            hw,
            inv_cache: ImageInventoryCache::refresh_now(),
            apk_picker_busy: Arc::new(AtomicBool::new(false)),
            logs: Arc::new(Mutex::new(init_logs)),
            emu_console: Arc::new(Mutex::new(Vec::new())),
            show_console: false,
            opt_busy: Arc::new(AtomicBool::new(false)),
            root_busy: Arc::new(AtomicBool::new(false)),
            dark_chrome_applied: false,
            logo_tex: None,
        };
        app.load_settings();
        app.load_or_migrate_instances();
        updater::cleanup_old_updater_files();
        if app.auto_update {
            app.start_check_updates(true);
        }
        app
    }

    fn settings_path() -> PathBuf {
        valkyr_data_dir().join("settings.cfg")
    }

    fn instances_path() -> PathBuf {
        valkyr_data_dir().join("instances.cfg")
    }

    fn load_settings(&mut self) {
        let Ok(txt) = std::fs::read_to_string(Self::settings_path()) else {
            return;
        };
        for raw in txt.lines() {
            let Some((k, v)) = raw.trim().split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "cpus" => {
                    if let Ok(c) = v.parse::<u32>()
                        && [2, 4, 6, 8].contains(&c)
                    {
                        self.default_cpus = c;
                    }
                }
                "ram_gb" => {
                    if let Ok(r) = v.parse::<u32>()
                        && [2, 4, 6, 8].contains(&r)
                    {
                        self.default_ram_gb = r;
                    }
                }
                "fps" => {
                    if let Ok(f) = v.parse::<u32>()
                        && [60, 120, 165, 240].contains(&f)
                    {
                        self.default_fps = f;
                    }
                }
                "resolution" => {
                    self.default_resolution = match v.to_ascii_lowercase().as_str() {
                        "720" => ResolutionPreset::Hd720,
                        "1080" => ResolutionPreset::Fhd1080,
                        "1440" | "2k" | "qhd" => ResolutionPreset::Qhd1440,
                        "2160" | "4k" | "uhd" => ResolutionPreset::Uhd4k,
                        _ => ResolutionPreset::Hd900,
                    };
                }
                "landscape" => self.default_landscape = v != "false" && v != "0",
                "quick_boot" => self.default_quick_boot = v != "false" && v != "0",
                "hud_overlay" => self.default_hud_overlay = v != "false" && v != "0",
                "device_profile" => {
                    if let Some(dp) = DeviceProfile::parse_str(v) {
                        self.default_device_profile = dp;
                    }
                }
                "input_mode" => {
                    if let Some(m) = InputMode::parse_str(v) {
                        self.default_input_mode = m;
                    }
                }
                "keymap" => {
                    self.default_keymap_choice = match v {
                        "moba" => KeymapChoice::Moba,
                        "action" => KeymapChoice::Action,
                        "runner" => KeymapChoice::Runner,
                        _ => KeymapChoice::Fps,
                    };
                }
                "auto_update" => self.auto_update = v != "false" && v != "0",
                _ => {}
            }
        }
    }

    fn load_or_migrate_instances(&mut self) {
        let p = Self::instances_path();
        if let Ok(txt) = std::fs::read_to_string(&p) {
            let parsed = parse_instances(&txt);
            if !parsed.is_empty() {
                let first_id = parsed[0].id;
                self.saved_instances = parsed;
                self.instance_pane = InstancePane::Inspector(first_id);
                return;
            }
        }
        // First run on Multi-Instance Manager: seed instances from any already-downloaded
        // images so existing Play Store logins, games, and AVD slots stay 100% intact.
        let mut seeded = Vec::new();
        let mut next_id = 1u32;
        for flavor in [ImageFlavor::PlayStore, ImageFlavor::GoogleApis] {
            for api in [34u32, 30, 32, 33, 35, 36] {
                if self.inv_cache.is_installed(api, flavor) {
                    seeded.push(SavedInstance {
                        id: next_id,
                        name: SavedInstance::default_name(api, flavor, 1),
                        api_level: api,
                        flavor,
                        avd_slot: 1,
                        cpus: self.default_cpus,
                        ram_gb: self.default_ram_gb,
                        fps: self.default_fps,
                        resolution: self.default_resolution,
                        landscape: self.default_landscape,
                        quick_boot: self.default_quick_boot,
                        device_profile: self.default_device_profile,
                        input_mode: self.default_input_mode,
                        keymap_choice: self.default_keymap_choice,
                        hud_overlay: self.default_hud_overlay,
                    });
                    next_id += 1;
                }
            }
        }
        if seeded.is_empty() {
            seeded.push(SavedInstance {
                id: 1,
                name: SavedInstance::default_name(34, ImageFlavor::PlayStore, 1),
                api_level: 34,
                flavor: ImageFlavor::PlayStore,
                avd_slot: 1,
                cpus: self.default_cpus,
                ram_gb: self.default_ram_gb,
                fps: self.default_fps,
                resolution: self.default_resolution,
                landscape: self.default_landscape,
                quick_boot: self.default_quick_boot,
                device_profile: self.default_device_profile,
                input_mode: self.default_input_mode,
                keymap_choice: self.default_keymap_choice,
                hud_overlay: self.default_hud_overlay,
            });
        }
        let first_id = seeded[0].id;
        self.saved_instances = seeded;
        self.instance_pane = InstancePane::Inspector(first_id);
        self.save_instances();
    }

    fn save_instances(&self) {
        let p = Self::instances_path();
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = p.with_extension("cfg.tmp");
        let body = serialize_instances(&self.saved_instances);
        if std::fs::write(&tmp, body).is_ok() {
            let _ = std::fs::rename(&tmp, &p).or_else(|_| {
                let _ = std::fs::remove_file(&p);
                std::fs::rename(&tmp, &p)
            });
        }
    }

    fn save_settings(&self) {
        let p = Self::settings_path();
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let (cpus, ram_gb, fps, res, land, qb, hud, dp, mode, km) =
            if let Some(inst) = self.primary_instance() {
                (
                    inst.cpus,
                    inst.ram_gb,
                    inst.fps,
                    inst.resolution,
                    inst.landscape,
                    inst.quick_boot,
                    inst.hud_overlay,
                    inst.device_profile,
                    inst.input_mode,
                    inst.keymap_choice,
                )
            } else {
                (
                    self.default_cpus,
                    self.default_ram_gb,
                    self.default_fps,
                    self.default_resolution,
                    self.default_landscape,
                    self.default_quick_boot,
                    self.default_hud_overlay,
                    self.default_device_profile,
                    self.default_input_mode,
                    self.default_keymap_choice,
                )
            };
        let res_slug = match res {
            ResolutionPreset::Hd720 => "720",
            ResolutionPreset::Hd900 => "900",
            ResolutionPreset::Fhd1080 => "1080",
            ResolutionPreset::Qhd1440 => "1440",
            ResolutionPreset::Uhd4k => "2160",
        };
        let mode_slug = match mode {
            InputMode::Joystick => "joystick",
            InputMode::Manual => "manual",
            InputMode::External => "external",
        };
        let body = format!(
            "cpus={cpus}\nram_gb={ram_gb}\nfps={fps}\nresolution={res_slug}\n\
             landscape={land}\nquick_boot={qb}\nhud_overlay={hud}\ndevice_profile={}\n\
             input_mode={mode_slug}\nkeymap={}\nauto_update={}\n",
            dp.slug(),
            km.slug(),
            self.auto_update,
        );
        let _ = std::fs::write(p, body);
        self.save_instances();
    }

    fn primary_instance(&self) -> Option<&SavedInstance> {
        if let InstancePane::Inspector(id) = self.instance_pane
            && let Some(inst) = self.saved_instances.iter().find(|i| i.id == id)
        {
            return Some(inst);
        }
        if let Some(run) = self.instances.iter().find(|r| !r.is_stopping())
            && let Some(inst) = self.saved_instances.iter().find(|i| i.id == run.saved_id)
        {
            return Some(inst);
        }
        self.saved_instances.first()
    }

    fn next_instance_id(&self) -> u32 {
        self.saved_instances.iter().map(|i| i.id).max().unwrap_or(0) + 1
    }

    fn next_avd_slot_for(&self, api: u32, flavor: ImageFlavor) -> u32 {
        let mut slot = 1u32;
        while self
            .saved_instances
            .iter()
            .any(|i| i.api_level == api && i.flavor == flavor && i.avd_slot == slot)
        {
            slot += 1;
        }
        slot
    }

    fn next_free_console_port(&self) -> u16 {
        let mut port = 5554u16;
        while port <= 5584 {
            let tracked = self.instances.iter().any(|i| i.console_port == port);
            let port_in_use = !tracked
                && (std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
                    || std::net::TcpListener::bind(("127.0.0.1", port + 1)).is_err());
            if !tracked && !port_in_use {
                break;
            }
            port = port.saturating_add(2);
        }
        port
    }

    fn create_instance(&mut self, custom_name: String, api: u32, flavor: ImageFlavor) {
        let id = self.next_instance_id();
        let avd_slot = self.next_avd_slot_for(api, flavor);
        let name = if custom_name.trim().is_empty() {
            SavedInstance::default_name(api, flavor, avd_slot)
        } else {
            custom_name.trim().chars().take(48).collect()
        };
        let (cpus, ram_gb, fps, resolution, landscape, quick_boot, device_profile, input_mode, keymap_choice, hud_overlay) =
            if let Some(base) = self.primary_instance() {
                (
                    base.cpus,
                    base.ram_gb,
                    base.fps,
                    base.resolution,
                    base.landscape,
                    base.quick_boot,
                    base.device_profile,
                    base.input_mode,
                    base.keymap_choice,
                    base.hud_overlay,
                )
            } else {
                (
                    self.default_cpus,
                    self.default_ram_gb,
                    self.default_fps,
                    self.default_resolution,
                    self.default_landscape,
                    self.default_quick_boot,
                    self.default_device_profile,
                    self.default_input_mode,
                    self.default_keymap_choice,
                    self.default_hud_overlay,
                )
            };
        self.saved_instances.push(SavedInstance {
            id,
            name: name.clone(),
            api_level: api,
            flavor,
            avd_slot,
            cpus,
            ram_gb,
            fps,
            resolution,
            landscape,
            quick_boot,
            device_profile,
            input_mode,
            keymap_choice,
            hud_overlay,
        });
        self.instance_pane = InstancePane::Inspector(id);
        self.new_inst_name.clear();
        self.save_instances();
        self.log(format!(
            "Added instance '{name}' (Android {} · {}).",
            api_to_android_ver(api),
            flavor.short_label()
        ));
        if !self.inv_cache.is_installed(api, flavor) {
            self.start_download_android(api, flavor);
        }
    }

    fn clone_instance(&mut self, source_id: u32) {
        let Some(src) = self
            .saved_instances
            .iter()
            .find(|i| i.id == source_id)
            .cloned()
        else {
            return;
        };
        let id = self.next_instance_id();
        let avd_slot = self.next_avd_slot_for(src.api_level, src.flavor);
        let name = SavedInstance::default_name(src.api_level, src.flavor, avd_slot);
        let mut copy = src;
        copy.id = id;
        copy.avd_slot = avd_slot;
        copy.name = name.clone();
        self.saved_instances.push(copy);
        self.instance_pane = InstancePane::Inspector(id);
        self.save_instances();
        self.log(format!("Created instance '{name}' (isolated AVD slot #{avd_slot})."));
    }

    fn delete_instance(&mut self, saved_id: u32) {
        if self.instances.iter().any(|r| r.saved_id == saved_id) {
            self.log("Stop this instance before deleting it.");
            return;
        }
        let Some(pos) = self.saved_instances.iter().position(|i| i.id == saved_id) else {
            return;
        };
        let removed = self.saved_instances.remove(pos);
        self.confirm_delete_instance = None;
        self.save_instances();
        match remove_avd_files(&removed.avd_name()) {
            Ok(freed) => {
                if freed > 0 {
                    self.log(format!(
                        "Removed instance '{}' (freed {} AVD data).",
                        removed.name,
                        format_bytes_human(freed)
                    ));
                } else {
                    self.log(format!("Removed instance '{}'.", removed.name));
                }
            }
            Err(e) => self.log(format!("Removed instance '{}', warning: {e}", removed.name)),
        }
        // If that was the last instance using its base image, jump straight to Storage cleanup;
        // otherwise select the nearest surviving instance (or CreateNew if none left).
        if self.image_usage_count(removed.api_level, removed.flavor) == 0
            && self.inv_cache.is_installed(removed.api_level, removed.flavor)
        {
            self.instance_pane = InstancePane::Storage;
        } else if let Some(next) = self
            .saved_instances
            .get(pos.min(self.saved_instances.len().saturating_sub(1)))
        {
            self.instance_pane = InstancePane::Inspector(next.id);
        } else {
            self.instance_pane = InstancePane::CreateNew;
        }
    }

    fn image_usage_count(&self, api: u32, flavor: ImageFlavor) -> usize {
        let saved = self
            .saved_instances
            .iter()
            .filter(|i| i.api_level == api && i.flavor == flavor)
            .count();
        let running = self
            .instances
            .iter()
            .filter(|r| r.api_level == api && r.flavor == flavor)
            .count();
        saved.max(running)
    }

    fn remove_unused_image(&mut self, api: u32, flavor: ImageFlavor) {
        if self.image_usage_count(api, flavor) > 0 {
            self.log("Delete or stop all instances using this Android image before removing it.");
            return;
        }
        if self.download.lock().map(|d| d.active).unwrap_or(false) {
            self.log("Wait for the active download to finish before removing images.");
            return;
        }
        self.confirm_remove_image = None;
        match remove_installed_image(api, flavor) {
            Ok(freed) => {
                self.inv_cache.force_refresh();
                self.log(format!(
                    "Removed unused Android {} ({}) image — freed {}.",
                    api_to_android_ver(api),
                    flavor.short_label(),
                    format_bytes_human(freed)
                ));
            }
            Err(e) => {
                if let Ok(mut st) = self.download.lock() {
                    st.error = Some(e.clone());
                }
                self.log(e);
            }
        }
    }

    fn log(&self, msg: impl Into<String>) {
        if let Ok(mut g) = self.logs.lock() {
            g.push(msg.into());
            if g.len() > 80 {
                let drop_n = g.len() - 80;
                g.drain(..drop_n);
            }
        }
    }

    fn start_download_android(&self, api: u32, flavor: ImageFlavor) {
        {
            let mut dl = self.download.lock().unwrap();
            if dl.active {
                return;
            }
            self.download_cancel.store(false, Ordering::Release);
            dl.reset_progress(
                format!("Android {} · {}", api_to_android_ver(api), flavor.label()),
                "Connecting to Google repository...",
                true,
            );
        }
        let dl_arc = self.download.clone();
        let cancel_arc = self.download_cancel.clone();
        let logs = self.logs.clone();
        self.log(format!(
            "Downloading Android {} (API {api}) · {} (auto-resume enabled)...",
            api_to_android_ver(api),
            flavor.label()
        ));

        std::thread::spawn(move || {
            let res = download_and_extract_cancellable(
                api,
                flavor,
                Some(cancel_arc.as_ref()),
                |done, total, phase| {
                    if let Ok(mut st) = dl_arc.lock() {
                        st.update_progress(done, total, phase);
                    }
                },
            );
            let mut st = dl_arc.lock().unwrap();
            st.active = false;
            st.cancellable = false;
            st.speed_bps = 0.0;
            match res {
                Ok(img) => {
                    st.phase = "Installed".into();
                    if let Ok(mut g) = logs.lock() {
                        g.push(format!(
                            "Installed Android {} · {} at {}",
                            api_to_android_ver(api),
                            flavor.label(),
                            img.dir.display()
                        ));
                    }
                }
                Err(e) => {
                    if !cancel_arc.load(Ordering::Acquire) {
                        st.error = Some(e.clone());
                    }
                    if let Ok(mut g) = logs.lock() {
                        g.push(format!("Download stopped: {e}"));
                    }
                }
            }
        });
    }

    fn start_install_gpu_runtime(&self) {
        {
            let mut dl = self.download.lock().unwrap();
            if dl.active {
                return;
            }
            self.download_cancel.store(false, Ordering::Release);
            dl.reset_progress(
                "Google Android Emulator (WHPX · Vulkan)",
                "Fetching manifest...",
                true,
            );
        }
        let dl_arc = self.download.clone();
        let cancel_arc = self.download_cancel.clone();
        let logs = self.logs.clone();
        self.log("Installing official Google Android Emulator (WHPX + Vulkan)...");

        std::thread::spawn(move || {
            let res = install_gpu_runtime_cancellable(
                Some(cancel_arc.as_ref()),
                |done, total, phase| {
                    if let Ok(mut st) = dl_arc.lock() {
                        st.update_progress(done, total, phase);
                    }
                },
            );
            let mut st = dl_arc.lock().unwrap();
            st.active = false;
            st.cancellable = false;
            st.speed_bps = 0.0;
            match res {
                Ok(exe) => {
                    st.phase = "Installed".into();
                    if let Ok(mut g) = logs.lock() {
                        g.push(format!("Google Android Emulator ready: {}", exe.display()));
                    }
                }
                Err(e) => {
                    if !cancel_arc.load(Ordering::Acquire) {
                        st.error = Some(e.clone());
                    }
                    if let Ok(mut g) = logs.lock() {
                        g.push(format!("Google Android Emulator install failed: {e}"));
                    }
                }
            }
        });
    }

    fn start_check_updates(&self, quiet: bool) {
        {
            let mut st = self.updater_state.lock().unwrap();
            if st.checking {
                return;
            }
            st.checking = true;
            st.error = None;
            if !quiet {
                st.banner_dismissed = false;
            }
        }
        let state = self.updater_state.clone();
        let logs = self.logs.clone();
        if !quiet {
            self.log(format!("Checking GitHub for updates (current v{CURRENT_VERSION})..."));
        }
        std::thread::spawn(move || {
            if quiet {
                std::thread::sleep(std::time::Duration::from_millis(900));
            }
            let res = updater::check_for_updates();
            let mut st = state.lock().unwrap();
            st.checking = false;
            match res {
                Ok(check) => {
                    let newer = check.is_newer;
                    let latest_ver = check.latest.version.clone();
                    st.last_check = Some(check);
                    st.error = None;
                    if newer {
                        if let Ok(mut g) = logs.lock() {
                            g.push(format!(
                                "Update available: Valkyr v{latest_ver} (installed: v{CURRENT_VERSION})"
                            ));
                        }
                    } else if !quiet
                        && let Ok(mut g) = logs.lock()
                    {
                        g.push(format!("Valkyr v{CURRENT_VERSION} is up to date."));
                    }
                }
                Err(e) => {
                    if !quiet {
                        st.error = Some(e.clone());
                        if let Ok(mut g) = logs.lock() {
                            g.push(format!("Update check failed: {e}"));
                        }
                    }
                }
            }
        });
    }

    fn start_install_update(&self, release: ReleaseInfo) {
        {
            let mut dl = self.download.lock().unwrap();
            if dl.active {
                return;
            }
            self.download_cancel.store(false, Ordering::Release);
            dl.reset_progress(
                format!("Valkyr v{} Update", release.version),
                "Connecting to GitHub Releases...",
                true,
            );
        }
        let dl_arc = self.download.clone();
        let cancel_arc = self.download_cancel.clone();
        let quit_arc = self.pending_quit.clone();
        let logs = self.logs.clone();
        let target_ver = release.version.clone();
        self.log(format!("Downloading Valkyr v{target_ver} update..."));

        std::thread::spawn(move || {
            let res = updater::download_update(
                &release,
                Some(cancel_arc.as_ref()),
                |done, total, phase| {
                    if let Ok(mut st) = dl_arc.lock() {
                        st.update_progress(done, total, phase);
                    }
                },
            );
            match res {
                Ok(downloaded) => {
                    if let Ok(mut st) = dl_arc.lock() {
                        st.phase = format!("Launching Valkyr v{target_ver} installer...");
                        st.cancellable = false;
                        st.speed_bps = 0.0;
                    }
                    match updater::launch_update_installer(&downloaded) {
                        Ok(()) => {
                            if let Ok(mut g) = logs.lock() {
                                g.push(format!(
                                    "Update v{target_ver} ready — closing Valkyr to install & relaunch..."
                                ));
                            }
                            if let Ok(mut st) = dl_arc.lock() {
                                st.active = false;
                            }
                            quit_arc.store(true, Ordering::Release);
                        }
                        Err(e) => {
                            if let Ok(mut st) = dl_arc.lock() {
                                st.active = false;
                                st.error = Some(e.clone());
                            }
                            if let Ok(mut g) = logs.lock() {
                                g.push(format!("Failed to launch updater: {e}"));
                            }
                        }
                    }
                }
                Err(e) => {
                    if let Ok(mut st) = dl_arc.lock() {
                        st.active = false;
                        st.cancellable = false;
                        st.speed_bps = 0.0;
                        if !cancel_arc.load(Ordering::Acquire) {
                            st.error = Some(e.clone());
                        }
                    }
                    if let Ok(mut g) = logs.lock() {
                        g.push(format!("Update download failed: {e}"));
                    }
                }
            }
        });
    }

    fn start_magisk_root(&mut self, api: u32, flavor: ImageFlavor) {
        if self.root_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(installed) = find_installed_image_flavor(api, flavor) else {
            self.root_busy.store(false, Ordering::Release);
            self.log("Download this Android image before rooting.");
            return;
        };
        let running_serial = self
            .instances
            .iter()
            .find(|i| !i.is_stopping() && i.api_level == api && i.flavor == flavor)
            .map(|i| format!("emulator-{}", i.console_port));
        let dl_arc = self.download.clone();
        let logs = self.logs.clone();
        let busy = self.root_busy.clone();
        {
            let mut st = dl_arc.lock().unwrap();
            if st.active {
                self.root_busy.store(false, Ordering::Release);
                self.log("Wait for the active download to finish before rooting.");
                return;
            }
            st.reset_progress(
                format!(
                    "Magisk {} · Android {} ({})",
                    magisk::MAGISK_VERSION,
                    api_to_android_ver(api),
                    flavor.short_label()
                ),
                "Preparing Magisk patch...",
                false,
            );
        }
        self.log(format!(
            "Starting 1-click Magisk {} root for Android {} ({})...",
            magisk::MAGISK_VERSION,
            api_to_android_ver(api),
            flavor.short_label()
        ));

        std::thread::spawn(move || {
            let res = magisk::root_image_with_magisk(
                &installed,
                api,
                flavor,
                running_serial.as_deref(),
                |phase, done, total| {
                    if let Ok(mut st) = dl_arc.lock() {
                        st.update_progress(done, total, phase);
                    }
                },
            );
            {
                let mut st = dl_arc.lock().unwrap();
                st.active = false;
                match res {
                    Ok(msg) => {
                        st.phase = "Rooted".into();
                        if let Ok(mut g) = logs.lock() {
                            g.push(msg);
                        }
                    }
                    Err(e) => {
                        st.error = Some(e.clone());
                        if let Ok(mut g) = logs.lock() {
                            g.push(format!("Magisk root failed: {e}"));
                        }
                    }
                }
            }
            busy.store(false, Ordering::Release);
        });
    }

    fn start_magisk_unroot(&mut self, api: u32, flavor: ImageFlavor) {
        if self.root_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(installed) = find_installed_image_flavor(api, flavor) else {
            self.root_busy.store(false, Ordering::Release);
            return;
        };
        let running_serial = self
            .instances
            .iter()
            .find(|i| !i.is_stopping() && i.api_level == api && i.flavor == flavor)
            .map(|i| format!("emulator-{}", i.console_port));
        let logs = self.logs.clone();
        let busy = self.root_busy.clone();
        self.log(format!(
            "Restoring stock unrooted ramdisk for Android {} ({})...",
            api_to_android_ver(api),
            flavor.short_label()
        ));
        std::thread::spawn(move || {
            match magisk::unroot_image(&installed, api, flavor, running_serial.as_deref()) {
                Ok(msg) => {
                    if let Ok(mut g) = logs.lock() {
                        g.push(msg);
                    }
                }
                Err(e) => {
                    if let Ok(mut g) = logs.lock() {
                        g.push(format!("Unroot failed: {e}"));
                    }
                }
            }
            busy.store(false, Ordering::Release);
        });
    }

    fn rotate_instance(&mut self, saved_id: u32, new_landscape: bool) {
        if let Some(inst) = self.saved_instances.iter_mut().find(|i| i.id == saved_id) {
            inst.landscape = new_landscape;
        }
        self.save_instances();
        let running_port = self
            .instances
            .iter()
            .find(|r| r.saved_id == saved_id && !r.is_stopping())
            .map(|r| {
                r.km_landscape.store(new_landscape, Ordering::Release);
                r.console_port
            });
        let lbl = if new_landscape { "Landscape" } else { "Portrait" };
        if let Some(p) = running_port {
            self.log(format!("Rotating running emulator-{p} to {lbl}..."));
            std::thread::spawn(move || {
                let _ = adb::set_live_orientation(p, new_landscape);
            });
        } else {
            self.log(format!("Orientation set to {lbl} (will apply on launch)."));
        }
    }

    fn launch_instance(&mut self, saved_id: u32) {
        if self.instances.iter().any(|r| r.saved_id == saved_id) {
            self.log("This instance is already running (clone it to run another copy side-by-side).");
            return;
        }
        let Some(cfg) = self
            .saved_instances
            .iter()
            .find(|i| i.id == saved_id)
            .cloned()
        else {
            return;
        };
        let Some(installed) = find_installed_image_flavor(cfg.api_level, cfg.flavor) else {
            self.log(format!(
                "Android {} ({}) is not downloaded yet — downloading now...",
                api_to_android_ver(cfg.api_level),
                cfg.flavor.short_label()
            ));
            self.start_download_android(cfg.api_level, cfg.flavor);
            return;
        };

        let console_port = self.next_free_console_port();
        if console_port > 5584 {
            self.log("Maximum concurrent instance limit reached (ports 5554–5584).");
            return;
        }
        let adb_port = console_port + 1;

        let Some(ext) = detect_external_vmm() else {
            self.log("Google Android Emulator not installed — click 'Install Google Emulator' in the sidebar.");
            return;
        };
        let (width, height) = cfg.resolution.dims(cfg.landscape);
        let ram_mb = (cfg.ram_gb as usize) * 1024;
        let opts = GfxstreamAvdOptions {
            api_level: cfg.api_level,
            flavor: cfg.flavor,
            ram_mb,
            cpus: cfg.cpus,
            width,
            height,
            fps: cfg.fps,
            headless: false,
            gaming: true,
            cold_boot: !cfg.quick_boot,
            adb_port,
            instance_slot: cfg.avd_slot,
            device_profile: cfg.device_profile,
        };

        let built = match ext.kind {
            ExternalVmm::GfxstreamEmulator => {
                crate::android::build_gfxstream_avd_command(&ext.path, &installed, &opts)
            }
            _ => Ok((
                crate::android::build_android_launch_command(
                    &ext,
                    &installed.kernel,
                    installed.ramdisk.as_deref(),
                    &installed.system_img,
                    ram_mb,
                    cfg.cpus,
                    adb_port,
                ),
                console_port,
            )),
        };

        let (mut cmd, actual_port) = match built {
            Ok(pair) => pair,
            Err(e) => {
                self.log(format!("Launch setup error: {e}"));
                return;
            }
        };

        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let inst_label = cfg.name.clone();

        match cmd.spawn() {
            Ok(mut child) => {
                let emu_pid = child.id();
                if let Some(stdout) = child.stdout.take() {
                    let buf = self.emu_console.clone();
                    let tag = inst_label.clone();
                    std::thread::spawn(move || {
                        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                            if let Ok(mut g) = buf.lock() {
                                g.push(format!("[{tag}] {line}"));
                                if g.len() > 500 {
                                    let excess = g.len() - 500;
                                    g.drain(..excess);
                                }
                            }
                        }
                    });
                }
                if let Some(stderr) = child.stderr.take() {
                    let buf = self.emu_console.clone();
                    let tag = inst_label.clone();
                    std::thread::spawn(move || {
                        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                            if let Ok(mut g) = buf.lock() {
                                g.push(format!("[{tag}] {line}"));
                                if g.len() > 500 {
                                    let excess = g.len() - 500;
                                    g.drain(..excess);
                                }
                            }
                        }
                    });
                }

                let km_stop = Arc::new(AtomicBool::new(false));
                let km_mode = Arc::new(AtomicU8::new(cfg.input_mode as u8));
                let km_hud = Arc::new(AtomicBool::new(cfg.hud_overlay));
                let km_landscape = Arc::new(AtomicBool::new(cfg.landscape));
                let km_reload = Arc::new(AtomicBool::new(false));
                let km_swap = Arc::new(Mutex::new(None));

                let fps_target = cfg.fps;
                let dp = cfg.device_profile;
                let avd_name = cfg.avd_name();
                let avd_dir = valkyr_data_dir().join("avd").join(format!("{avd_name}.avd"));
                let pending_magisk_apk = magisk::pending_apk_install(&installed.dir, &avd_dir);
                adb::run_after_boot(
                    actual_port,
                    km_stop.clone(),
                    format!(
                        "settings put global device_name '{}'; \
                         cmd power set-fixed-performance-mode-enabled true; \
                         settings put system peak_refresh_rate {fps_target}.0; \
                         settings put system min_refresh_rate {fps_target}.0; \
                         settings put global animator_duration_scale 0; \
                         if command -v su >/dev/null 2>&1; then \
                           su -c \"resetprop ro.product.model '{}' && resetprop ro.product.manufacturer '{}' && resetprop ro.product.brand '{}' && resetprop ro.product.device '{}' && resetprop ro.product.name '{}' && resetprop ro.product.system.model '{}' && resetprop ro.product.vendor.model '{}'\"; \
                         fi",
                        dp.friendly_name(),
                        dp.model(),
                        dp.manufacturer(),
                        dp.brand(),
                        dp.device_code(),
                        dp.product_name(),
                        dp.model(),
                        dp.model(),
                    ),
                    pending_magisk_apk,
                );

                let km_handle = match load_or_create_profile(cfg.keymap_choice.slug()) {
                    Ok((prof, path)) => {
                        self.log(format!(
                            "Launched '{}' on emulator-{actual_port} · {} ({}) · {} · F8 mode · ~ aim-lock · F10 HUD",
                            cfg.name,
                            cfg.device_profile.short_label(),
                            cfg.device_profile.model(),
                            cfg.input_mode.label(),
                        ));
                        Some(spawn_keymapper(InputBridgeConfig {
                            profile: prof,
                            cfg_path: path,
                            console_port: actual_port,
                            emulator_pid: Some(emu_pid),
                            native_landscape: cfg.landscape,
                            live_landscape: km_landscape.clone(),
                            mode: km_mode.clone(),
                            hud_enabled: km_hud.clone(),
                            reload_signal: km_reload.clone(),
                            swap_profile: km_swap.clone(),
                            stop: km_stop.clone(),
                        }))
                    }
                    Err(e) => {
                        self.log(format!("Keymap load warning: {e}"));
                        None
                    }
                };

                self.instances.push(RunningInstance {
                    saved_id: cfg.id,
                    name: cfg.name,
                    api_level: cfg.api_level,
                    flavor: cfg.flavor,
                    console_port: actual_port,
                    child: Some(child),
                    stop_done: None,
                    km_stop,
                    km_mode,
                    km_hud,
                    km_landscape,
                    km_reload,
                    km_swap,
                    km_handle,
                });
            }
            Err(e) => self.log(format!("Failed to launch '{}': {e}", cfg.name)),
        }
    }

    fn stop_instance_by_port(&mut self, port: u16) {
        let Some(inst) = self.instances.iter_mut().find(|i| i.console_port == port) else {
            return;
        };
        if inst.is_stopping() {
            return;
        }
        let done_flag = Arc::new(AtomicBool::new(false));
        inst.stop_done = Some(done_flag.clone());
        inst.km_stop.store(true, Ordering::Release);
        let mut child_opt = inst.child.take();
        let mut km_handle = inst.km_handle.take();
        let logs = self.logs.clone();
        let name = inst.name.clone();
        self.log(format!("Stopping '{name}' (emulator-{port})..."));
        // Keep the slot & port reserved in `self.instances` until shutdown finishes so clicking
        // Launch cannot collide on `emulator-5554` or corrupt a flushing Quick-Boot snapshot!
        std::thread::spawn(move || {
            if let Some(adb_exe) = adb::find_adb() {
                let serial = format!("emulator-{port}");
                let _ = Command::new(&adb_exe)
                    .creation_flags(CREATE_NO_WINDOW)
                    .args(["-s", &serial, "emu", "kill"])
                    .output();
            }
            if let Some(mut child) = child_opt.take() {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
                let mut exited = false;
                while std::time::Instant::now() < deadline {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        exited = true;
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(120));
                }
                if !exited {
                    let pid = child.id();
                    let _ = Command::new("taskkill.exe")
                        .creation_flags(CREATE_NO_WINDOW)
                        .args(["/PID", &pid.to_string(), "/T", "/F"])
                        .output();
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            if let Some(h) = km_handle.take() {
                let _ = h.join();
            }
            if let Ok(mut g) = logs.lock() {
                g.push(format!("Stopped '{name}' (emulator-{port})."));
            }
            done_flag.store(true, Ordering::Release);
        });
    }

    fn poll_running(&mut self) {
        let mut remove_ports = Vec::new();
        for inst in &mut self.instances {
            if let Some(ref done) = inst.stop_done {
                if done.load(Ordering::Acquire) {
                    remove_ports.push((inst.console_port, true));
                }
            } else if let Some(ref mut ch) = inst.child
                && matches!(ch.try_wait(), Ok(Some(_)))
            {
                remove_ports.push((inst.console_port, false));
            }
        }
        for (port, was_stopping) in remove_ports {
            if let Some(pos) = self.instances.iter().position(|i| i.console_port == port) {
                let mut inst = self.instances.remove(pos);
                inst.km_stop.store(true, Ordering::Release);
                if let Some(h) = inst.km_handle.take() {
                    std::thread::spawn(move || {
                        let _ = h.join();
                    });
                }
                if !was_stopping {
                    self.log(format!(
                        "'{}' (emulator-{}) closed.",
                        inst.name, inst.console_port
                    ));
                }
            }
        }
    }

    fn install_apk_path(&self, apk_path: PathBuf, port: Option<u16>) {
        let Some(target_port) = port.or_else(|| {
            self.instances
                .iter()
                .find(|r| !r.is_stopping())
                .map(|r| r.console_port)
        }) else {
            self.log(format!(
                "Launch Android first before installing {} (no Valkyr instance running).",
                apk_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("APK")
            ));
            return;
        };
        let target = format!("emulator-{target_port}");
        let logs = self.logs.clone();
        self.log(format!("Installing {} into {target}...", apk_path.display()));
        std::thread::spawn(move || match adb::install_apk(&apk_path, Some(&target)) {
            Ok(out) => {
                if let Ok(mut g) = logs.lock() {
                    g.push(format!("APK installed: {out}"));
                }
            }
            Err(e) => {
                if let Ok(mut g) = logs.lock() {
                    g.push(format!("APK install failed: {e}"));
                }
            }
        });
    }

    fn install_apk_dialog(&self) {
        let Some(target_port) = self
            .instances
            .iter()
            .find(|r| !r.is_stopping())
            .map(|r| r.console_port)
        else {
            self.log("Launch Android first before installing an APK.");
            return;
        };
        if self.apk_picker_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let busy = self.apk_picker_busy.clone();
        let logs = self.logs.clone();
        let target = format!("emulator-{target_port}");
        // Run file dialog off the UI thread so egui rendering & downloads never freeze!
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .add_filter("Android Package", &["apk"])
                .set_title("Install APK into Valkyr")
                .pick_file();
            busy.store(false, Ordering::Release);
            if let Some(apk_path) = picked {
                if let Ok(mut g) = logs.lock() {
                    g.push(format!("Installing {} into {target}...", apk_path.display()));
                }
                match adb::install_apk(&apk_path, Some(&target)) {
                    Ok(out) => {
                        if let Ok(mut g) = logs.lock() {
                            g.push(format!("APK installed: {out}"));
                        }
                    }
                    Err(e) => {
                        if let Ok(mut g) = logs.lock() {
                            g.push(format!("APK install failed: {e}"));
                        }
                    }
                }
            }
        });
    }

    fn open_adb_shell_port(&self, port: Option<u16>) {
        let Some(target_port) = port.or_else(|| {
            self.instances
                .iter()
                .find(|r| !r.is_stopping())
                .map(|r| r.console_port)
        }) else {
            self.log("Launch Android first before opening ADB Shell.");
            return;
        };
        if let Some(adb_exe) = adb::find_adb() {
            let serial = format!("emulator-{target_port}");
            // Spawn `adb.exe` directly with `CREATE_NEW_CONSOLE` (zero `cmd.exe` injection or extra flash!).
            let _ = Command::new(&adb_exe)
                .creation_flags(CREATE_NEW_CONSOLE)
                .args(["-s", &serial, "shell"])
                .spawn();
            self.log(format!("Opened ADB Shell ({serial})"));
        } else {
            self.log("adb.exe not found on PATH or platform-tools.");
        }
    }

    fn run_gaming_debloat(&self, debloat: bool, port: Option<u16>) {
        let Some(target_port) = port.or_else(|| {
            self.instances
                .iter()
                .find(|r| !r.is_stopping())
                .map(|r| r.console_port)
        }) else {
            self.log("Launch Android first before running Gaming Debloat (refusing to touch USB devices).");
            return;
        };
        if self.opt_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let target = format!("emulator-{target_port}");
        let logs = self.logs.clone();
        let busy = self.opt_busy.clone();
        if debloat {
            self.log(format!(
                "Applying gaming debloat to {target} (disabling non-essential bloat apps + 0x animations)..."
            ));
        } else {
            self.log(format!("Restoring default Android apps on {target}..."));
        }

        std::thread::spawn(move || {
            let res = if debloat {
                adb::optimize_for_gaming(Some(&target))
            } else {
                adb::restore_default_apps(Some(&target))
            };
            busy.store(false, Ordering::Release);
            match res {
                Ok(rep) => {
                    let ram_note = match (rep.ram_avail_before_mb, rep.ram_avail_after_mb) {
                        (Some(b), Some(a)) => format!(" · Free RAM {b} -> {a} MiB"),
                        _ => String::new(),
                    };
                    let msg = if debloat {
                        format!(
                            "Gaming debloat complete: disabled {}/{} packages, 0x animations{ram_note} (Play Store & ARM64 preserved)",
                            rep.modified_count, rep.total_checked
                        )
                    } else {
                        format!(
                            "Restored {}/{} default packages and 1.0x animations{ram_note}",
                            rep.modified_count, rep.total_checked
                        )
                    };
                    if let Ok(mut g) = logs.lock() {
                        g.push(msg);
                    }
                }
                Err(e) => {
                    if let Ok(mut g) = logs.lock() {
                        g.push(format!("Gaming optimize failed: {e}"));
                    }
                }
            }
        });
    }

}

// --- Shared Precision UI Components ---

fn api_to_android_ver(api: u32) -> &'static str {
    match api {
        30 => "11",
        31 => "12",
        32 => "12L",
        33 => "13",
        34 => "14",
        35 => "15",
        36 => "16",
        _ => "14",
    }
}

fn surface_card() -> Frame {
    Frame::NONE
        .fill(bg_surface())
        .stroke(Stroke::new(1.0_f32, border_hairline()))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(16))
}

fn section_eyebrow(ui: &mut egui::Ui, label: &str) {
    ui.label(
        RichText::new(label)
            .font(bold_font(10.5))
            .color(TEXT_MUTED),
    );
}

/// Crisp vector device orientation silhouette showing Landscape (16:9) vs Portrait (9:16),
/// active resolution preset, and subtle emerald screen glow while running.
fn draw_device_preview(
    ui: &mut egui::Ui,
    landscape: bool,
    running: bool,
    res_tag: &str,
    fps: u32,
) {
    let slot = Vec2::new(72.0, 48.0);
    let (slot_rect, _) = ui.allocate_exact_size(slot, Sense::hover());
    let p = ui.painter();
    let frame_size = if landscape {
        Vec2::new(66.0, 40.0)
    } else {
        Vec2::new(30.0, 48.0)
    };
    let bezel = Rect::from_center_size(slot_rect.center(), frame_size);
    let screen = bezel.shrink(3.0);

    // Subtle ambient glow behind running device
    if running {
        p.rect_filled(
            bezel.expand(2.5),
            9.0,
            Color32::from_rgba_unmultiplied(16, 185, 129, 26),
        );
    }

    // Titanium device shell
    p.rect_filled(bezel, 7.0, bg_surface_2());
    p.rect_stroke(
        bezel,
        7.0,
        Stroke::new(1.2_f32, if running { ACCENT } else { border_seg_active() }),
        egui::StrokeKind::Inside,
    );

    // Inner display glass
    let screen_fill = if running {
        Color32::from_rgb(13, 33, 28)
    } else {
        bg_app()
    };
    p.rect_filled(screen, 4.5, screen_fill);
    if running {
        p.line_segment(
            [
                Pos2::new(screen.left() + 5.0, screen.top() + 1.0),
                Pos2::new(screen.right() - 5.0, screen.top() + 1.0),
            ],
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(16, 185, 129, 120)),
        );
    }

    // Crisp micro-telemetry inside display silhouette
    let (top_lbl, bot_lbl) = if landscape {
        (res_tag.to_string(), format!("{fps}Hz"))
    } else {
        (res_tag.to_string(), String::new())
    };
    if bot_lbl.is_empty() {
        p.text(
            screen.center(),
            egui::Align2::CENTER_CENTER,
            top_lbl,
            mono_font(8.0),
            if running { ACCENT_TEXT_SOFT } else { TEXT_MUTED },
        );
    } else {
        p.text(
            Pos2::new(screen.center().x, screen.center().y - 5.0),
            egui::Align2::CENTER_CENTER,
            top_lbl,
            mono_font(9.5),
            if running { TEXT_PRIMARY } else { TEXT_SECONDARY },
        );
        p.text(
            Pos2::new(screen.center().x, screen.center().y + 6.5),
            egui::Align2::CENTER_CENTER,
            bot_lbl,
            mono_font(8.5),
            if running { ACCENT } else { TEXT_MUTED },
        );
    }
}

fn hairline(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, border_hairline());
}

fn draw_brand_mark(painter: &egui::Painter, rect: Rect) {
    painter.rect_filled(rect, 7.0, ACCENT_TINT);
    painter.rect_stroke(
        rect,
        7.0,
        Stroke::new(1.0_f32, ACCENT_BORDER),
        egui::StrokeKind::Inside,
    );
    let c = rect.center();
    let visor = Rect::from_center_size(Pos2::new(c.x, c.y + 1.0), Vec2::new(16.0, 10.5));
    painter.rect_stroke(
        visor,
        3.5,
        Stroke::new(1.6_f32, ACCENT),
        egui::StrokeKind::Inside,
    );
    // Dual optical sensors
    painter.circle_filled(Pos2::new(c.x - 3.2, c.y + 1.0), 1.5, ACCENT);
    painter.circle_filled(Pos2::new(c.x + 3.2, c.y + 1.0), 1.5, ACCENT);
    // Subtle twin antennas
    painter.line_segment(
        [Pos2::new(c.x - 4.5, visor.top()), Pos2::new(c.x - 6.5, visor.top() - 3.5)],
        Stroke::new(1.4_f32, ACCENT),
    );
    painter.line_segment(
        [Pos2::new(c.x + 4.5, visor.top()), Pos2::new(c.x + 6.5, visor.top() - 3.5)],
        Stroke::new(1.4_f32, ACCENT),
    );
}

/// Consistent 1.5px geometric vector icons (no Unicode/emoji glyphs).
fn draw_icon(painter: &egui::Painter, center: Pos2, size: f32, kind: IconKind, color: Color32) {
    let r = size * 0.5;
    let st = Stroke::new(1.45_f32, color);
    match kind {
        IconKind::Instances => {
            let g = r * 0.22;
            let b = r - g;
            for (dx, dy) in [(-b, -b), (g, -b), (-b, g), (g, g)] {
                let cell = Rect::from_min_size(
                    Pos2::new(center.x + dx, center.y + dy),
                    Vec2::splat(b - g * 0.3),
                );
                painter.rect_stroke(cell, 1.5, st, egui::StrokeKind::Inside);
            }
        }
        IconKind::Keymap => {
            painter.circle_stroke(center, r * 0.78, st);
            painter.line_segment(
                [Pos2::new(center.x - r, center.y), Pos2::new(center.x - r * 0.38, center.y)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x + r * 0.38, center.y), Pos2::new(center.x + r, center.y)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x, center.y - r), Pos2::new(center.x, center.y - r * 0.38)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x, center.y + r * 0.38), Pos2::new(center.x, center.y + r)],
                st,
            );
        }
        IconKind::Hardware => {
            let core = Rect::from_center_size(center, Vec2::splat(r * 1.15));
            painter.rect_stroke(core, 2.0, st, egui::StrokeKind::Inside);
            for d in [-r * 0.32, r * 0.32] {
                painter.line_segment(
                    [Pos2::new(center.x + d, core.top()), Pos2::new(center.x + d, center.y - r)],
                    st,
                );
                painter.line_segment(
                    [Pos2::new(center.x + d, core.bottom()), Pos2::new(center.x + d, center.y + r)],
                    st,
                );
                painter.line_segment(
                    [Pos2::new(core.left(), center.y + d), Pos2::new(center.x - r, center.y + d)],
                    st,
                );
                painter.line_segment(
                    [Pos2::new(core.right(), center.y + d), Pos2::new(center.x + r, center.y + d)],
                    st,
                );
            }
        }
        IconKind::Play => {
            let pts = vec![
                Pos2::new(center.x - r * 0.45, center.y - r * 0.65),
                Pos2::new(center.x + r * 0.7, center.y),
                Pos2::new(center.x - r * 0.45, center.y + r * 0.65),
            ];
            painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        IconKind::Stop => {
            let sq = Rect::from_center_size(center, Vec2::splat(r * 1.1));
            painter.rect_filled(sq, 1.5, color);
        }
        IconKind::Download => {
            painter.line_segment(
                [Pos2::new(center.x, center.y - r * 0.8), Pos2::new(center.x, center.y + r * 0.45)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x - r * 0.45, center.y + r * 0.05), Pos2::new(center.x, center.y + r * 0.5)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x + r * 0.45, center.y + r * 0.05), Pos2::new(center.x, center.y + r * 0.5)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x - r * 0.65, center.y + r * 0.85), Pos2::new(center.x + r * 0.65, center.y + r * 0.85)],
                st,
            );
        }
        IconKind::Tune => {
            for (dy, knob_x) in [(-r * 0.48, -r * 0.25), (0.0, r * 0.32), (r * 0.48, -r * 0.1)] {
                let y = center.y + dy;
                painter.line_segment(
                    [Pos2::new(center.x - r * 0.85, y), Pos2::new(center.x + r * 0.85, y)],
                    st,
                );
                painter.circle_filled(Pos2::new(center.x + knob_x, y), 2.1, color);
            }
        }
        IconKind::Terminal => {
            painter.line_segment(
                [Pos2::new(center.x - r * 0.7, center.y - r * 0.45), Pos2::new(center.x - r * 0.15, center.y)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x - r * 0.7, center.y + r * 0.45), Pos2::new(center.x - r * 0.15, center.y)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x + r * 0.05, center.y + r * 0.45), Pos2::new(center.x + r * 0.75, center.y + r * 0.45)],
                st,
            );
        }
        IconKind::Package => {
            let bx = Rect::from_center_size(center, Vec2::splat(r * 1.45));
            painter.rect_stroke(bx, 2.5, st, egui::StrokeKind::Inside);
            painter.line_segment(
                [Pos2::new(center.x - r * 0.35, center.y), Pos2::new(center.x + r * 0.35, center.y)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x, center.y - r * 0.35), Pos2::new(center.x, center.y + r * 0.35)],
                st,
            );
        }
        IconKind::Save => {
            let bx = Rect::from_center_size(center, Vec2::splat(r * 1.45));
            painter.rect_stroke(bx, 2.0, st, egui::StrokeKind::Inside);
            let inner = Rect::from_min_size(
                Pos2::new(bx.left() + 2.5, bx.top() + 1.5),
                Vec2::new(bx.width() - 5.0, bx.height() * 0.38),
            );
            painter.rect_stroke(inner, 1.0, st, egui::StrokeKind::Inside);
        }
        IconKind::Reset => {
            painter.circle_stroke(center, r * 0.65, st);
            painter.line_segment(
                [Pos2::new(center.x + r * 0.25, center.y - r * 0.75), Pos2::new(center.x + r * 0.72, center.y - r * 0.45)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x + r * 0.72, center.y - r * 0.45), Pos2::new(center.x + r * 0.38, center.y - r * 0.1)],
                st,
            );
        }
        IconKind::Info => {
            painter.circle_stroke(center, r * 0.82, st);
            painter.circle_filled(Pos2::new(center.x, center.y - r * 0.36), 1.15, color);
            painter.line_segment(
                [Pos2::new(center.x, center.y - r * 0.08), Pos2::new(center.x, center.y + r * 0.46)],
                st,
            );
        }
        IconKind::Plus => {
            painter.line_segment(
                [Pos2::new(center.x - r * 0.65, center.y), Pos2::new(center.x + r * 0.65, center.y)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x, center.y - r * 0.65), Pos2::new(center.x, center.y + r * 0.65)],
                st,
            );
        }
        IconKind::Trash => {
            painter.line_segment(
                [Pos2::new(center.x - r * 0.72, center.y - r * 0.45), Pos2::new(center.x + r * 0.72, center.y - r * 0.45)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x - r * 0.25, center.y - r * 0.78), Pos2::new(center.x + r * 0.25, center.y - r * 0.78)],
                st,
            );
            let body = Rect::from_min_max(
                Pos2::new(center.x - r * 0.52, center.y - r * 0.42),
                Pos2::new(center.x + r * 0.52, center.y + r * 0.78),
            );
            painter.rect_stroke(body, 1.5, st, egui::StrokeKind::Inside);
            painter.line_segment(
                [Pos2::new(center.x - r * 0.16, center.y - r * 0.15), Pos2::new(center.x - r * 0.16, center.y + r * 0.5)],
                st,
            );
            painter.line_segment(
                [Pos2::new(center.x + r * 0.16, center.y - r * 0.15), Pos2::new(center.x + r * 0.16, center.y + r * 0.5)],
                st,
            );
        }
        IconKind::Drive => {
            let body = Rect::from_center_size(center, Vec2::new(r * 1.65, r * 1.2));
            painter.rect_stroke(body, 2.0, st, egui::StrokeKind::Inside);
            painter.line_segment(
                [
                    Pos2::new(body.left() + 1.5, center.y + r * 0.12),
                    Pos2::new(body.right() - 1.5, center.y + r * 0.12),
                ],
                st,
            );
            painter.circle_filled(Pos2::new(body.right() - 3.8, center.y + r * 0.36), 1.1, color);
        }
    }
}

fn status_badge(ui: &mut egui::Ui, text: &str, dot_color: Color32, bg: Color32, fg: Color32) {
    Frame::NONE
        .fill(bg)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
                ui.painter().circle_filled(dot_rect.center(), 3.0, dot_color);
                ui.label(RichText::new(text).font(bold_font(11.0)).color(fg));
            });
        });
}

fn action_button(
    ui: &mut egui::Ui,
    icon: Option<IconKind>,
    label: &str,
    style: BtnStyle,
    enabled: bool,
) -> egui::Response {
    action_button_sized(ui, icon, label, style, enabled, None)
}

fn action_button_full(
    ui: &mut egui::Ui,
    icon: Option<IconKind>,
    label: &str,
    style: BtnStyle,
    enabled: bool,
) -> egui::Response {
    let w = ui.available_width();
    action_button_sized(ui, icon, label, style, enabled, Some(w))
}

fn action_button_sized(
    ui: &mut egui::Ui,
    icon: Option<IconKind>,
    label: &str,
    style: BtnStyle,
    enabled: bool,
    fixed_width: Option<f32>,
) -> egui::Response {
    let font = match style {
        BtnStyle::Primary | BtnStyle::Danger => bold_font(12.5),
        BtnStyle::Secondary | BtnStyle::Ghost => body_font(12.5),
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, TEXT_PRIMARY);
    let icon_w = if icon.is_some() { 18.0 } else { 0.0 };
    let desired = Vec2::new(
        fixed_width.unwrap_or_else(|| (galley.size().x + icon_w + 24.0).max(74.0)),
        32.0,
    );
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);

    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let (bg, border, fg) = match (style, enabled, resp.hovered(), resp.is_pointer_button_down_on()) {
        (BtnStyle::Primary, false, _, _) => (Color32::from_rgb(18, 56, 44), Color32::TRANSPARENT, Color32::from_rgb(96, 136, 122)),
        (BtnStyle::Primary, true, _, true) => (Color32::from_rgb(13, 158, 110), Color32::TRANSPARENT, Color32::from_rgb(6, 18, 14)),
        (BtnStyle::Primary, true, true, false) => (ACCENT_HOVER, Color32::TRANSPARENT, Color32::from_rgb(6, 18, 14)),
        (BtnStyle::Primary, true, false, false) => (ACCENT, Color32::TRANSPARENT, Color32::from_rgb(6, 18, 14)),

        (BtnStyle::Danger, false, _, _) => (SEMANTIC_RED_TINT, border_hairline(), TEXT_MUTED),
        (BtnStyle::Danger, true, true, _) => (SEMANTIC_RED_HOVER, Color32::TRANSPARENT, TEXT_PRIMARY),
        (BtnStyle::Danger, true, false, _) => (SEMANTIC_RED, Color32::TRANSPARENT, TEXT_PRIMARY),

        (BtnStyle::Secondary, false, _, _) => (bg_surface_2(), border_hairline(), TEXT_MUTED),
        (BtnStyle::Secondary, true, true, _) => (bg_surface_hover(), border_seg_active(), TEXT_PRIMARY),
        (BtnStyle::Secondary, true, false, _) => (bg_surface_2(), border_control(), TEXT_PRIMARY),

        (BtnStyle::Ghost, false, _, _) => (Color32::TRANSPARENT, Color32::TRANSPARENT, TEXT_MUTED),
        (BtnStyle::Ghost, true, true, _) => (bg_surface_2(), border_hairline(), TEXT_PRIMARY),
        (BtnStyle::Ghost, true, false, _) => (Color32::TRANSPARENT, Color32::TRANSPARENT, TEXT_SECONDARY),
    };

    let p = ui.painter();
    p.rect_filled(rect, 7.0, bg);
    if style == BtnStyle::Primary && enabled {
        // Subtle 1px top specular highlight for tactile depth
        p.line_segment(
            [
                Pos2::new(rect.left() + 7.0, rect.top() + 0.5),
                Pos2::new(rect.right() - 7.0, rect.top() + 0.5),
            ],
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 58)),
        );
    }
    if border != Color32::TRANSPARENT {
        p.rect_stroke(rect, 7.0, Stroke::new(1.0_f32, border), egui::StrokeKind::Inside);
    }

    let content_w = galley.size().x + if icon.is_some() { 18.0 } else { 0.0 };
    let mut x = rect.center().x - content_w * 0.5;
    if let Some(ic) = icon {
        draw_icon(p, Pos2::new(x + 6.0, rect.center().y), 12.0, ic, fg);
        x += 18.0;
    }
    p.galley(
        Pos2::new(x, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );
    resp
}

fn segmented_control<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    current: &mut T,
    options: &[(T, &str)],
) -> bool {
    let mut changed = false;
    Frame::NONE
        .fill(bg_surface())
        .stroke(Stroke::new(1.0_f32, border_hairline()))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for &(val, lbl) in options {
                    let selected = *current == val;
                    let font = if selected { bold_font(12.0) } else { body_font(12.0) };
                    let galley = ui.painter().layout_no_wrap(lbl.to_string(), font, TEXT_PRIMARY);
                    let size = Vec2::new(galley.size().x + 16.0, 25.0);
                    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    let p = ui.painter();
                    if selected {
                        p.rect_filled(rect, 5.0, bg_seg_active());
                        p.rect_stroke(
                            rect,
                            5.0,
                            Stroke::new(1.0_f32, border_seg_active()),
                            egui::StrokeKind::Inside,
                        );
                        p.line_segment(
                            [
                                Pos2::new(rect.left() + 5.0, rect.top() + 0.5),
                                Pos2::new(rect.right() - 5.0, rect.top() + 0.5),
                            ],
                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 24)),
                        );
                    } else if resp.hovered() {
                        p.rect_filled(rect, 5.0, bg_surface_hover());
                    }
                    let fg = if selected || resp.hovered() {
                        TEXT_PRIMARY
                    } else {
                        TEXT_SECONDARY
                    };
                    p.galley(
                        Pos2::new(
                            rect.center().x - galley.size().x * 0.5,
                            rect.center().y - galley.size().y * 0.5,
                        ),
                        galley,
                        fg,
                    );
                    if resp.clicked() && !selected {
                        *current = val;
                        changed = true;
                    }
                }
            });
        });
    changed
}

fn sidebar_nav_item(
    ui: &mut egui::Ui,
    icon: IconKind,
    label: &str,
    active: bool,
    dot_badge: bool,
) -> egui::Response {
    let desired = Vec2::new(ui.available_width(), 34.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let p = ui.painter();
    if active {
        p.rect_filled(rect, 7.0, bg_nav_active());
        // Sleek 3px left accent indicator pill (no heavy green outline box!)
        let bar = Rect::from_min_max(
            Pos2::new(rect.left() + 2.0, rect.top() + 7.0),
            Pos2::new(rect.left() + 5.0, rect.bottom() - 7.0),
        );
        p.rect_filled(bar, 2.0, ACCENT);
    } else if resp.hovered() {
        p.rect_filled(rect, 7.0, bg_surface());
    }

    let icon_color = if active { ACCENT } else if resp.hovered() { TEXT_PRIMARY } else { TEXT_MUTED };
    let text_color = if active || resp.hovered() { TEXT_PRIMARY } else { TEXT_SECONDARY };

    draw_icon(p, Pos2::new(rect.left() + 20.0, rect.center().y), 13.5, icon, icon_color);
    let font = if active { bold_font(13.0) } else { body_font(13.0) };
    let galley = p.layout_no_wrap(label.to_string(), font, text_color);
    p.galley(
        Pos2::new(rect.left() + 36.0, rect.center().y - galley.size().y * 0.5),
        galley,
        text_color,
    );
    if dot_badge {
        p.circle_filled(Pos2::new(rect.right() - 12.0, rect.center().y), 3.6, ACCENT);
    }
    resp
}

impl eframe::App for ValkyrLauncher {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_settings();
        let adb_exe = adb::find_adb();
        let mut drained: Vec<RunningInstance> = std::mem::take(&mut self.instances);
        if drained.is_empty() {
            return;
        }
        // Trigger graceful `adb emu kill` concurrently across all instances (never serially!).
        for inst in &drained {
            inst.km_stop.store(true, Ordering::Release);
            if !inst.is_stopping()
                && let Some(ref adb) = adb_exe
            {
                let adb_cl = adb.clone();
                let serial = format!("emulator-{}", inst.console_port);
                std::thread::spawn(move || {
                    let _ = Command::new(&adb_cl)
                        .creation_flags(CREATE_NO_WINDOW)
                        .args(["-s", &serial, "emu", "kill"])
                        .output();
                });
            }
        }
        // Wait against one shared 10s deadline across all instances so multi-instance exit stays
        // well within the auto-updater timeout while letting 8 GB snapshots flush cleanly.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let mut all_done = true;
            for inst in &mut drained {
                if let Some(ref done) = inst.stop_done {
                    if !done.load(Ordering::Acquire) {
                        all_done = false;
                    }
                } else if let Some(ref mut ch) = inst.child
                    && !matches!(ch.try_wait(), Ok(Some(_)))
                {
                    all_done = false;
                }
            }
            if all_done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
        for mut inst in drained {
            if let Some(mut ch) = inst.child.take()
                && !matches!(ch.try_wait(), Ok(Some(_)))
            {
                let pid = ch.id();
                let _ = Command::new("taskkill.exe")
                    .creation_flags(CREATE_NO_WINDOW)
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .output();
                let _ = ch.kill();
                let _ = ch.wait();
            }
            if let Some(h) = inst.km_handle.take() {
                let _ = h.join();
            }
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.pending_quit.load(Ordering::Acquire) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        // Sync live in-game hotkey changes (F8 mode / F10 HUD / F11 rotate) back to each
        // matching `SavedInstance` BEFORE `poll_running()` so toggles right before exit persist!
        let mut any_saved_changed = false;
        let mut hotkey_logs: Vec<String> = Vec::new();
        for run in &self.instances {
            if run.is_stopping() {
                continue;
            }
            if let Some(saved) = self.saved_instances.iter_mut().find(|s| s.id == run.saved_id) {
                let m = InputMode::from_u8(run.km_mode.load(Ordering::Acquire));
                if m != saved.input_mode {
                    saved.input_mode = m;
                    any_saved_changed = true;
                    hotkey_logs.push(format!("'{}' input mode -> {}", saved.name, m.label()));
                }
                let h = run.km_hud.load(Ordering::Acquire);
                if h != saved.hud_overlay {
                    saved.hud_overlay = h;
                    any_saved_changed = true;
                    hotkey_logs.push(format!(
                        "'{}' in-game HUD -> {}",
                        saved.name,
                        if h { "ON" } else { "OFF" }
                    ));
                }
                let l = run.km_landscape.load(Ordering::Acquire);
                if l != saved.landscape {
                    saved.landscape = l;
                    any_saved_changed = true;
                    hotkey_logs.push(format!(
                        "'{}' orientation -> {}",
                        saved.name,
                        if l { "Landscape" } else { "Portrait" }
                    ));
                }
            }
        }
        if any_saved_changed {
            self.save_instances();
        }
        for line in hotkey_logs {
            self.log(line);
        }
        self.poll_running();
        let dl_now = self.download.lock().map(|d| d.active).unwrap_or(false);
        if self.prev_dl_active && !dl_now {
            self.inv_cache.force_refresh();
        } else {
            self.inv_cache.maybe_refresh();
        }
        self.prev_dl_active = dl_now;

        // Drag-and-drop `.apk` installation onto the Valkyr Launcher window!
        let dropped_files = ctx.input(|i| i.raw.dropped_files.clone());
        let hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        for f in dropped_files {
            if let Some(path) = f.path {
                if path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("apk"))
                {
                    self.install_apk_path(path, None);
                } else {
                    self.log(format!(
                        "Ignored dropped file (expected .apk): {}",
                        path.display()
                    ));
                }
            }
        }

        if !self.dark_chrome_applied
            && let Some(hwnd) = find_launcher_hwnd()
        {
            apply_dark_titlebar(hwnd);
            crate::taskbar::apply_to_window(hwnd, false);
            self.dark_chrome_applied = true;
        }

        if self.logo_tex.is_none() {
            let img = egui::ColorImage::from_rgba_unmultiplied([64, 64], VALKYR_ICON_RGBA);
            self.logo_tex = Some(ctx.load_texture(
                "valkyr_brand_icon",
                img,
                egui::TextureOptions::LINEAR,
            ));
        }

        let dl_active = self.download.lock().map(|d| d.active).unwrap_or(false);
        let opt_active = self.opt_busy.load(Ordering::Acquire);
        let root_active = self.root_busy.load(Ordering::Acquire);
        let (upd_checking, update_avail) = self
            .updater_state
            .lock()
            .map(|u| {
                let avail = u
                    .last_check
                    .as_ref()
                    .filter(|c| c.is_newer)
                    .map(|c| c.latest.clone());
                (u.checking, avail)
            })
            .unwrap_or((false, None));
        if dl_active || opt_active || root_active || upd_checking || !self.instances.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }

        if !dl_active {
            if self.hw.gpu_runtime_path.is_none() {
                self.hw.gpu_runtime_path = find_installed_gpu_runtime();
            }
            if self.hw.adb_path.is_none() {
                self.hw.adb_path = adb::find_adb();
            }
        }

        // --- Left Navigation Rail (204px, single crisp right-edge hairline) ---
        egui::SidePanel::left("valkyr_rail")
            .resizable(false)
            .exact_width(204.0)
            .frame(
                Frame::NONE
                    .fill(bg_rail())
                    .inner_margin(Margin::symmetric(14, 16)),
            )
            .show(ctx, |ui| {
                // Draw clean 1px right-edge divider (no boxy 4-sided outline)
                let rail_rect = ui.max_rect().expand2(Vec2::new(14.0, 16.0));
                ui.painter().line_segment(
                    [
                        Pos2::new(rail_rect.right() - 0.5, rail_rect.top()),
                        Pos2::new(rail_rect.right() - 0.5, rail_rect.bottom()),
                    ],
                    Stroke::new(1.0_f32, border_hairline()),
                );

                // Brand identity (Valkyr crest + crisp version tag)
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if let Some(tex) = &self.logo_tex {
                        ui.add(
                            egui::Image::new(tex)
                                .fit_to_exact_size(Vec2::splat(34.0))
                                .corner_radius(CornerRadius::same(8)),
                        );
                    } else {
                        let (mark_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                        draw_brand_mark(ui.painter(), mark_rect);
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new("Valkyr")
                                .font(bold_font(16.0))
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(format!("v{CURRENT_VERSION}"))
                                .font(mono_font(10.5))
                                .color(TEXT_MUTED),
                        );
                    });
                });

                ui.add_space(22.0);

                for (tab, icon, label, badge) in [
                    (NavTab::Instances, IconKind::Instances, "Instances", false),
                    (NavTab::Keymaps, IconKind::Keymap, "Keymap Studio", false),
                    (NavTab::Hardware, IconKind::Hardware, "Hardware", false),
                    (NavTab::About, IconKind::Info, "About", update_avail.is_some()),
                ] {
                    if sidebar_nav_item(ui, icon, label, self.tab == tab, badge).clicked() {
                        self.tab = tab;
                    }
                    ui.add_space(3.0);
                }

                // Bottom pinned utilities & quiet hardware readiness
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    ui.add_space(2.0);
                    if self.hw.gpu_runtime_path.is_some() {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (d, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                            ui.painter().circle_filled(d.center(), 3.0, ACCENT);
                            ui.label(
                                RichText::new("WHPX · Engine Ready")
                                    .font(body_font(11.5))
                                    .color(TEXT_SECONDARY),
                            );
                        });
                    } else if action_button_full(
                        ui,
                        Some(IconKind::Download),
                        "Install Emulator",
                        BtnStyle::Primary,
                        !dl_active,
                    )
                    .clicked()
                    {
                        self.start_install_gpu_runtime();
                    }

                    ui.add_space(4.0);
                    let gpu_meta = match self.hw.gpu.vulkan_version {
                        Some((maj, min, _)) => format!(
                            "{} · Vk {maj}.{min}",
                            short_gpu_name(&self.hw.gpu.adapter_name)
                        ),
                        None => short_gpu_name(&self.hw.gpu.adapter_name),
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(gpu_meta)
                                .font(mono_font(10.5))
                                .color(TEXT_MUTED),
                        )
                        .truncate(),
                    );

                    ui.add_space(10.0);
                    hairline(ui);
                    ui.add_space(8.0);

                    if action_button_full(
                        ui,
                        Some(IconKind::Package),
                        "Install APK...",
                        BtnStyle::Secondary,
                        true,
                    )
                    .clicked()
                    {
                        self.install_apk_dialog();
                    }
                });
            });

        // --- Slim IDE-Style Status Bar & Toggleable Console Drawer ---
        let console_lines = self.emu_console.lock().map(|g| g.len()).unwrap_or(0);
        let footer_h = if self.show_console { 214.0 } else { 36.0 };
        egui::TopBottomPanel::bottom("valkyr_footer")
            .resizable(false)
            .exact_height(footer_h)
            .frame(
                Frame::NONE
                    .fill(bg_footer())
                    .inner_margin(Margin::symmetric(16, 7)),
            )
            .show(ctx, |ui| {
                // Crisp top-edge hairline only
                let frect = ui.max_rect().expand2(Vec2::new(16.0, 7.0));
                ui.painter().line_segment(
                    [
                        Pos2::new(frect.left(), frect.top() + 0.5),
                        Pos2::new(frect.right(), frect.top() + 0.5),
                    ],
                    Stroke::new(1.0_f32, border_hairline()),
                );

                ui.horizontal(|ui| {
                    let (dot_col, state_txt) = if dl_active {
                        (SEMANTIC_AMBER, "Downloading")
                    } else if opt_active {
                        (SEMANTIC_AMBER, "Optimizing")
                    } else if !self.instances.is_empty() {
                        (ACCENT, "Running")
                    } else {
                        (ACCENT, "Ready")
                    };
                    let (drect, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                    ui.painter().circle_filled(drect.center(), 3.0, dot_col);
                    ui.label(
                        RichText::new(state_txt)
                            .font(bold_font(11.0))
                            .color(TEXT_SECONDARY),
                    );
                    ui.add_space(6.0);

                    let con_lbl = if self.show_console {
                        "Hide Console".to_string()
                    } else if console_lines > 0 {
                        format!("Console ({console_lines})")
                    } else {
                        "Console".to_string()
                    };
                    let con_btn = ui.add(
                        egui::Button::new(
                            RichText::new(con_lbl)
                                .font(mono_font(10.5))
                                .color(if self.show_console { ACCENT } else { TEXT_SECONDARY }),
                        )
                        .fill(if self.show_console { ACCENT_TINT } else { bg_surface() })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if self.show_console { ACCENT_BORDER } else { border_hairline() },
                        ))
                        .corner_radius(CornerRadius::same(4)),
                    );
                    if con_btn.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if con_btn.clicked() {
                        self.show_console = !self.show_console;
                    }
                    if self.show_console {
                        let copy_btn = ui.add(
                            egui::Button::new(
                                RichText::new("Copy")
                                    .font(mono_font(10.5))
                                    .color(TEXT_MUTED),
                            )
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::new(1.0_f32, border_hairline()))
                            .corner_radius(CornerRadius::same(4)),
                        );
                        if copy_btn.clicked()
                            && let Ok(g) = self.emu_console.lock()
                        {
                            ui.ctx().copy_text(g.join("\n"));
                        }
                        let clr_btn = ui.add(
                            egui::Button::new(
                                RichText::new("Clear")
                                    .font(mono_font(10.5))
                                    .color(TEXT_MUTED),
                            )
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::new(1.0_f32, border_hairline()))
                            .corner_radius(CornerRadius::same(4)),
                        );
                        if clr_btn.clicked()
                            && let Ok(mut g) = self.emu_console.lock()
                        {
                            g.clear();
                        }
                    } else {
                        // Single quiet latest activity line inline (truncated cleanly with hover)
                        let latest = self
                            .logs
                            .lock()
                            .ok()
                            .and_then(|g| g.last().cloned())
                            .unwrap_or_default();
                        if !latest.is_empty() {
                            ui.add_space(6.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&latest)
                                        .font(body_font(11.0))
                                        .color(TEXT_MUTED),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&latest);
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new("F8 Mode  ·  F9 Reload  ·  ~ Lock  ·  F10 HUD  ·  F11 Rotate")
                                .font(mono_font(10.5))
                                .color(TEXT_MUTED),
                        );
                    });
                });
                if self.show_console {
                    ui.add_space(6.0);
                    // Snapshot console lines and release mutex BEFORE laying out virtualized rows!
                    let snapshot: Vec<String> = self
                        .emu_console
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_default();
                    Frame::NONE
                        .fill(bg_app())
                        .stroke(Stroke::new(1.0_f32, border_hairline()))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            if snapshot.is_empty() {
                                ui.label(
                                    RichText::new("Emulator terminal is hidden by default — launch Android to stream live output here.")
                                        .font(mono_font(11.0))
                                        .color(TEXT_MUTED),
                                );
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("emu_console_scroll")
                                    .stick_to_bottom(true)
                                    .max_height(162.0)
                                    .show_rows(ui, 15.0, snapshot.len(), |ui, row_range| {
                                        for line in &snapshot[row_range] {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(line)
                                                        .font(mono_font(11.0))
                                                        .color(TEXT_SECONDARY),
                                                )
                                                .selectable(true),
                                            );
                                        }
                                    });
                            }
                        });
                }
            });

        // --- Instances Master Roster Column (272px, shown only on Instances tab) ---
        if self.tab == NavTab::Instances {
            self.render_instance_roster(ctx);
        }

        // --- Main Content Surface ---
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(bg_app()).inner_margin(Margin::symmetric(26, 20)))
            .show(ctx, |ui| {
                let dl_snap = {
                    let g = self.download.lock().unwrap();
                    (
                        g.active,
                        g.cancellable,
                        g.label.clone(),
                        g.phase.clone(),
                        g.done_bytes,
                        g.total_bytes,
                        g.speed_bps,
                        g.error.clone(),
                    )
                };

                if hovering_files {
                    Frame::NONE
                        .fill(ACCENT_TINT)
                        .stroke(Stroke::new(1.5_f32, ACCENT))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new("Drop .apk file anywhere to install into your running Android instance")
                                    .font(bold_font(13.0))
                                    .color(ACCENT),
                            );
                        });
                    ui.add_space(10.0);
                }

                // Non-intrusive Auto-Update Available Banner
                let banner_dismissed = self
                    .updater_state
                    .lock()
                    .map(|u| u.banner_dismissed)
                    .unwrap_or(false);
                if let Some(ref rel) = update_avail
                    && !banner_dismissed
                    && !dl_snap.0
                {
                    let mut do_update = false;
                    let mut open_about = false;
                    let mut dismiss = false;
                    Frame::NONE
                        .fill(ACCENT_TINT)
                        .stroke(Stroke::new(1.0_f32, ACCENT_BORDER))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(14, 9))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                status_badge(ui, "Update Available", ACCENT, bg_surface(), ACCENT);
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(format!(
                                        "Valkyr v{} is ready",
                                        rel.version
                                    ))
                                    .font(bold_font(12.5))
                                    .color(TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(format!("(installed: v{CURRENT_VERSION})"))
                                        .font(body_font(12.0))
                                        .color(ACCENT_TEXT_SOFT),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    if action_button(ui, None, "Dismiss", BtnStyle::Ghost, true)
                                        .clicked()
                                    {
                                        dismiss = true;
                                    }
                                    if action_button(ui, None, "Details", BtnStyle::Secondary, true)
                                        .clicked()
                                    {
                                        open_about = true;
                                    }
                                    if action_button(
                                        ui,
                                        Some(IconKind::Download),
                                        &format!("Update to v{}", rel.version),
                                        BtnStyle::Primary,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        do_update = true;
                                    }
                                });
                            });
                        });
                    if dismiss && let Ok(mut u) = self.updater_state.lock() {
                        u.banner_dismissed = true;
                    }
                    if open_about {
                        self.tab = NavTab::About;
                    }
                    if do_update {
                        self.start_install_update(rel.clone());
                    }
                    ui.add_space(12.0);
                }

                if dl_snap.0 {
                    surface_card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let frac = (dl_snap.4 as f32 / dl_snap.5.max(1) as f32).clamp(0.0, 1.0);
                        let speed_mibs = dl_snap.6 / 1_048_576.0;
                        let eta_str = if speed_mibs >= 0.05 && dl_snap.5 > dl_snap.4 {
                            let secs = ((dl_snap.5 - dl_snap.4) as f64 / dl_snap.6).round() as u64;
                            if secs >= 60 {
                                format!(" · {}m {:02}s", secs / 60, secs % 60)
                            } else {
                                format!(" · {}s", secs)
                            }
                        } else {
                            String::new()
                        };
                        let speed_str = if speed_mibs >= 0.05 {
                            format!(" · {:.1} MiB/s{eta_str}", speed_mibs)
                        } else {
                            String::new()
                        };
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{} — {}", dl_snap.2, dl_snap.3))
                                    .font(bold_font(13.0))
                                    .color(TEXT_PRIMARY),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                if dl_snap.1 {
                                    let cancel_btn = ui.add(
                                        egui::Button::new(
                                            RichText::new("Cancel")
                                                .font(body_font(11.0))
                                                .color(TEXT_SECONDARY),
                                        )
                                        .fill(bg_surface_2())
                                        .stroke(Stroke::new(1.0_f32, border_control()))
                                        .corner_radius(CornerRadius::same(4)),
                                    );
                                    if cancel_btn.hovered() {
                                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                    }
                                    if cancel_btn.clicked() {
                                        self.download_cancel.store(true, Ordering::Release);
                                        if let Ok(mut st) = self.download.lock() {
                                            st.phase = "Cancelling (saving progress for resume)...".into();
                                        }
                                    }
                                }
                                ui.label(
                                    RichText::new(format!(
                                        "{:.0}% · {:.1} / {:.1} MiB{speed_str}",
                                        frac * 100.0,
                                        dl_snap.4 as f64 / 1_048_576.0,
                                        dl_snap.5 as f64 / 1_048_576.0
                                    ))
                                    .font(mono_font(12.0))
                                    .color(ACCENT),
                                );
                            });
                        });
                        ui.add_space(8.0);
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .desired_height(6.0)
                                .corner_radius(CornerRadius::same(3))
                                .fill(ACCENT),
                        );
                    });
                    ui.add_space(14.0);
                } else if let Some(err) = dl_snap.7 {
                    let mut dismiss_err = false;
                    Frame::NONE
                        .fill(SEMANTIC_RED_TINT)
                        .stroke(Stroke::new(1.0_f32, SEMANTIC_RED))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("Action failed: {err}"))
                                        .font(body_font(12.5))
                                        .color(TEXT_PRIMARY),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let btn = ui.add(
                                        egui::Button::new(
                                            RichText::new("Dismiss")
                                                .font(body_font(11.0))
                                                .color(TEXT_SECONDARY),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::new(1.0_f32, SEMANTIC_RED))
                                        .corner_radius(CornerRadius::same(4)),
                                    );
                                    if btn.clicked() {
                                        dismiss_err = true;
                                    }
                                });
                            });
                        });
                    if dismiss_err && let Ok(mut st) = self.download.lock() {
                        st.error = None;
                    }
                    ui.add_space(12.0);
                }

                egui::ScrollArea::vertical()
                    .id_salt(("central_tab_scroll", self.tab as u8))
                    .show(ui, |ui| match self.tab {
                    NavTab::Instances => self.render_instances_tab(ui, dl_snap.0, opt_active),
                    NavTab::Keymaps => self.render_keymaps_tab(ui),
                    NavTab::Hardware => self.render_hardware_tab(ui, dl_snap.0),
                    NavTab::About => self.render_about_tab(ui, dl_snap.0),
                });
            });
    }
}

impl ValkyrLauncher {
    fn render_instance_roster(&mut self, ctx: &egui::Context) {
        let downloaded = self.inv_cache.installed_entries();
        let total_bytes: u64 = downloaded.iter().map(|(_, _, sz)| *sz).sum();
        let unused_count = downloaded
            .iter()
            .filter(|&&(api, flv, _)| self.image_usage_count(api, flv) == 0)
            .count();
        let creating = matches!(self.instance_pane, InstancePane::CreateNew);
        let in_storage = matches!(self.instance_pane, InstancePane::Storage);

        egui::SidePanel::left("valkyr_roster")
            .resizable(false)
            .exact_width(272.0)
            .frame(
                Frame::NONE
                    .fill(bg_roster())
                    .inner_margin(Margin::symmetric(12, 16)),
            )
            .show(ctx, |ui| {
                // Single crisp right-edge divider
                let panel_rect = ui.max_rect().expand2(Vec2::new(12.0, 16.0));
                ui.painter().line_segment(
                    [
                        Pos2::new(panel_rect.right() - 0.5, panel_rect.top()),
                        Pos2::new(panel_rect.right() - 0.5, panel_rect.bottom()),
                    ],
                    Stroke::new(1.0_f32, border_hairline()),
                );

                // Roster Header: INSTANCES + compact "+ New" toggle
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    section_eyebrow(ui, "INSTANCES");
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("{}", self.saved_instances.len()))
                            .font(mono_font(10.5))
                            .color(TEXT_MUTED),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn = action_button_sized(
                            ui,
                            Some(IconKind::Plus),
                            "New",
                            if creating {
                                BtnStyle::Primary
                            } else {
                                BtnStyle::Secondary
                            },
                            true,
                            Some(72.0),
                        );
                        if btn.clicked() {
                            if creating {
                                if let Some(first) = self.saved_instances.first() {
                                    self.instance_pane = InstancePane::Inspector(first.id);
                                }
                            } else {
                                self.instance_pane = InstancePane::CreateNew;
                                self.confirm_delete_instance = None;
                            }
                        }
                    });
                });

                ui.add_space(10.0);

                // Bottom-pinned Storage & Images trigger (allocated first in bottom-up reserve, or fixed height below ScrollArea)
                let avail_h = ui.available_height();
                let list_h = (avail_h - 68.0).max(120.0);
                egui::ScrollArea::vertical()
                    .id_salt("instance_roster_scroll")
                    .max_height(list_h)
                    .show(ui, |ui| {
                        if self.saved_instances.is_empty() {
                            ui.add_space(20.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("No instances yet")
                                        .font(body_font(12.5))
                                        .color(TEXT_MUTED),
                                );
                            });
                        }
                        let mut select_id: Option<u32> = None;
                        for inst in &self.saved_instances {
                            let selected = matches!(
                                self.instance_pane,
                                InstancePane::Inspector(id) if id == inst.id
                            );
                            let running = self
                                .instances
                                .iter()
                                .find(|r| r.saved_id == inst.id)
                                .map(|r| r.is_stopping());
                            let installed = self.inv_cache.is_installed(inst.api_level, inst.flavor);

                            let desired = Vec2::new(ui.available_width(), 56.0);
                            let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            let p = ui.painter();
                            if selected {
                                p.rect_filled(rect, 8.0, bg_surface_2());
                                let bar = Rect::from_min_max(
                                    Pos2::new(rect.left() + 2.0, rect.top() + 10.0),
                                    Pos2::new(rect.left() + 5.0, rect.bottom() - 10.0),
                                );
                                p.rect_filled(bar, 2.0, ACCENT);
                            } else if resp.hovered() {
                                p.rect_filled(rect, 8.0, bg_surface());
                            }

                            // OS Version Square Tile ("11", "12L", "14", ...)
                            let tile = Rect::from_min_size(
                                Pos2::new(rect.left() + 12.0, rect.center().y - 16.0),
                                Vec2::splat(32.0),
                            );
                            let (tile_bg, tile_border, tile_fg) = match running {
                                Some(false) => (ACCENT_TINT, ACCENT_BORDER, ACCENT),
                                Some(true) => (SEMANTIC_AMBER_TINT, SEMANTIC_AMBER, SEMANTIC_AMBER),
                                None if installed => (bg_surface(), border_control(), TEXT_PRIMARY),
                                None => (SEMANTIC_AMBER_TINT, Color32::from_rgb(92, 68, 26), SEMANTIC_AMBER),
                            };
                            p.rect_filled(tile, 7.0, tile_bg);
                            p.rect_stroke(
                                tile,
                                7.0,
                                Stroke::new(1.0_f32, tile_border),
                                egui::StrokeKind::Inside,
                            );
                            p.text(
                                tile.center(),
                                egui::Align2::CENTER_CENTER,
                                api_to_android_ver(inst.api_level),
                                mono_font(11.0),
                                tile_fg,
                            );

                            // Title + concise subtitle (zero pill soup!)
                            let text_x = tile.right() + 10.0;
                            let max_text_w = (rect.right() - text_x - 22.0).max(40.0);
                            let name_galley = p.layout(
                                inst.name.clone(),
                                if selected { bold_font(13.0) } else { body_font(13.0) },
                                if selected || resp.hovered() {
                                    TEXT_PRIMARY
                                } else {
                                    TEXT_SECONDARY
                                },
                                max_text_w,
                            );
                            p.galley(Pos2::new(text_x, rect.top() + 11.0), name_galley, TEXT_PRIMARY);

                            let flv_short = match inst.flavor {
                                ImageFlavor::PlayStore => "Play Store",
                                ImageFlavor::GoogleApis => "Clean",
                            };
                            let sub = format!(
                                "{flv_short} · {}c · {}GB · {}Hz",
                                inst.cpus, inst.ram_gb, inst.fps
                            );
                            p.text(
                                Pos2::new(text_x, rect.top() + 31.0),
                                egui::Align2::LEFT_TOP,
                                sub,
                                mono_font(10.0),
                                TEXT_MUTED,
                            );

                            // Quiet 6px status indicator dot on far right
                            let dot_color = match running {
                                Some(false) => ACCENT,
                                Some(true) => SEMANTIC_AMBER,
                                None if installed => Color32::from_rgb(58, 72, 92),
                                None => SEMANTIC_AMBER,
                            };
                            p.circle_filled(Pos2::new(rect.right() - 12.0, rect.center().y), 3.2, dot_color);

                            if resp.clicked() {
                                select_id = Some(inst.id);
                            }
                            ui.add_space(3.0);
                        }
                        if let Some(id) = select_id {
                            self.instance_pane = InstancePane::Inspector(id);
                            self.confirm_delete_instance = None;
                        }
                    });

                // Bottom-pinned Storage & Images manager trigger
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    let desired = Vec2::new(ui.available_width(), 48.0);
                    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    let p = ui.painter();
                    if in_storage {
                        p.rect_filled(rect, 8.0, bg_surface_2());
                        let bar = Rect::from_min_max(
                            Pos2::new(rect.left() + 2.0, rect.top() + 9.0),
                            Pos2::new(rect.left() + 5.0, rect.bottom() - 9.0),
                        );
                        p.rect_filled(bar, 2.0, ACCENT);
                    } else if resp.hovered() {
                        p.rect_filled(rect, 8.0, bg_surface());
                    }

                    let icon_col = if in_storage {
                        ACCENT
                    } else if unused_count > 0 {
                        SEMANTIC_AMBER
                    } else {
                        TEXT_MUTED
                    };
                    draw_icon(
                        p,
                        Pos2::new(rect.left() + 20.0, rect.center().y),
                        14.0,
                        IconKind::Drive,
                        icon_col,
                    );
                    p.text(
                        Pos2::new(rect.left() + 36.0, rect.top() + 9.0),
                        egui::Align2::LEFT_TOP,
                        "Storage & Images",
                        if in_storage { bold_font(12.5) } else { body_font(12.5) },
                        if in_storage || resp.hovered() {
                            TEXT_PRIMARY
                        } else {
                            TEXT_SECONDARY
                        },
                    );
                    let sub_txt = if unused_count > 0 {
                        format!(
                            "{} · {unused_count} unused",
                            format_bytes_human(total_bytes)
                        )
                    } else {
                        format!(
                            "{} · {} {}",
                            format_bytes_human(total_bytes),
                            downloaded.len(),
                            if downloaded.len() == 1 { "image" } else { "images" }
                        )
                    };
                    p.text(
                        Pos2::new(rect.left() + 36.0, rect.top() + 27.0),
                        egui::Align2::LEFT_TOP,
                        sub_txt,
                        mono_font(10.0),
                        if unused_count > 0 { SEMANTIC_AMBER } else { TEXT_MUTED },
                    );
                    if resp.clicked() {
                        self.instance_pane = InstancePane::Storage;
                        self.confirm_remove_image = None;
                    }

                    ui.add_space(6.0);
                    hairline(ui);
                });
            });
    }

    fn render_instances_tab(&mut self, ui: &mut egui::Ui, dl_active: bool, opt_active: bool) {
        // Ensure `Inspector(id)` always points at a valid saved instance.
        if let InstancePane::Inspector(id) = self.instance_pane
            && !self.saved_instances.iter().any(|i| i.id == id)
        {
            self.instance_pane = self
                .saved_instances
                .first()
                .map(|i| InstancePane::Inspector(i.id))
                .unwrap_or(InstancePane::CreateNew);
        }

        match self.instance_pane {
            InstancePane::Inspector(id) => {
                self.render_instance_inspector(ui, id, dl_active, opt_active);
            }
            InstancePane::CreateNew => {
                self.render_create_instance_pane(ui, dl_active);
            }
            InstancePane::Storage => {
                self.render_storage_pane(ui, dl_active);
            }
        }
    }

    fn render_instance_inspector(
        &mut self,
        ui: &mut egui::Ui,
        inst_id: u32,
        dl_active: bool,
        opt_active: bool,
    ) {
        let Some(idx) = self.saved_instances.iter().position(|i| i.id == inst_id) else {
            return;
        };

        let root_active = self.root_busy.load(Ordering::Acquire);
        let inst_api = self.saved_instances[idx].api_level;
        let inst_flavor = self.saved_instances[idx].flavor;
        let inst_name = self.saved_instances[idx].name.clone();
        let inst_slot = self.saved_instances[idx].avd_slot;
        let inst_land = self.saved_instances[idx].landscape;
        let inst_res = self.saved_instances[idx].resolution;
        let inst_fps = self.saved_instances[idx].fps;
        let (w, h) = inst_res.dims(inst_land);

        let running_info = self
            .instances
            .iter()
            .find(|r| r.saved_id == inst_id)
            .map(|r| (r.console_port, r.is_stopping()));
        let is_running = matches!(running_info, Some((_, false)));
        let is_installed = self.inv_cache.is_installed(inst_api, inst_flavor);
        let root_state = self.inv_cache.root_status(inst_api, inst_flavor);
        let is_confirming_del = self.confirm_delete_instance == Some(inst_id);

        let mut launch_req = false;
        let mut download_req = false;
        let mut stop_port_req: Option<u16> = None;
        let mut shell_port_req: Option<u16> = None;
        let mut debloat_req: Option<(bool, u16)> = None;
        let mut clone_req = false;
        let mut delete_confirm_req = false;
        let mut rotate_req: Option<bool> = None;
        let mut magisk_root_req = false;
        let mut magisk_unroot_req = false;
        let mut any_inst_edited = false;
        let mut live_mode_sync: Option<InputMode> = None;
        let mut live_hud_sync: Option<bool> = None;
        let mut live_km_sync: Option<KeymapChoice> = None;

        // --- Architectural Hero Header (No Boxed Card, Crisp Device Preview + Single Focal CTA) ---
        let hero_avail_w = ui.available_width();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            draw_device_preview(ui, inst_land, is_running, inst_res.short_label(), inst_fps);

            // Reserve space on the right for `+ Clone` + `Launch`/`Download` so long names/subtitles never overlap
            let text_col_w = (hero_avail_w - 72.0 - 230.0).max(160.0);
            ui.allocate_ui_with_layout(
                Vec2::new(text_col_w, 48.0),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.add(
                            egui::Label::new(
                                RichText::new(&inst_name)
                                    .font(bold_font(20.0))
                                    .color(TEXT_PRIMARY),
                            )
                            .truncate(),
                        );
                        if let Some((port, stopping)) = running_info {
                            if stopping {
                                status_badge(
                                    ui,
                                    "Stopping...",
                                    SEMANTIC_AMBER,
                                    SEMANTIC_AMBER_TINT,
                                    SEMANTIC_AMBER,
                                );
                            } else {
                                status_badge(
                                    ui,
                                    &format!("Running · :{port}"),
                                    ACCENT,
                                    ACCENT_TINT,
                                    ACCENT,
                                );
                            }
                        } else if !is_installed {
                            status_badge(
                                ui,
                                "Not Downloaded",
                                SEMANTIC_AMBER,
                                SEMANTIC_AMBER_TINT,
                                SEMANTIC_AMBER,
                            );
                        }
                        match root_state {
                            RootStatus::Rooted => {
                                status_badge(
                                    ui,
                                    &format!("Magisk {}", magisk::MAGISK_VERSION),
                                    ACCENT,
                                    ACCENT_TINT,
                                    ACCENT,
                                );
                            }
                            RootStatus::PendingRestart => {
                                status_badge(
                                    ui,
                                    "Magisk · Restart",
                                    SEMANTIC_AMBER,
                                    SEMANTIC_AMBER_TINT,
                                    SEMANTIC_AMBER,
                                );
                            }
                            RootStatus::Stock => {}
                        }
                    });
                    let sub_meta = format!(
                        "Android {}  ·  {}  ·  API {}  ·  Slot #{}",
                        api_to_android_ver(inst_api),
                        inst_flavor.label(),
                        inst_api,
                        inst_slot,
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(&sub_meta)
                                .font(body_font(12.0))
                                .color(TEXT_MUTED),
                        )
                        .truncate(),
                    )
                    .on_hover_text(format!("{sub_meta}  ·  {w}×{h} @ {inst_fps} Hz"));
                },
            );

            // Strictly ONE Primary CTA on the right
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if let Some((port, stopping)) = running_info {
                    if !stopping
                        && action_button(ui, Some(IconKind::Stop), "Stop", BtnStyle::Danger, true)
                            .clicked()
                    {
                        stop_port_req = Some(port);
                    }
                } else if is_installed {
                    if action_button(ui, Some(IconKind::Play), "Launch", BtnStyle::Primary, true)
                        .clicked()
                    {
                        launch_req = true;
                    }
                } else if action_button(
                    ui,
                    Some(IconKind::Download),
                    "Download Image",
                    BtnStyle::Primary,
                    !dl_active,
                )
                .clicked()
                {
                    download_req = true;
                }

                if action_button(ui, Some(IconKind::Plus), "Clone", BtnStyle::Secondary, true)
                    .clicked()
                {
                    clone_req = true;
                }
            });
        });

        ui.add_space(18.0);
        hairline(ui);
        ui.add_space(16.0);

        let row_lbl = |ui: &mut egui::Ui, text: &str| {
            ui.allocate_ui_with_layout(
                Vec2::new(92.0, 31.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.label(
                        RichText::new(text)
                            .font(body_font(12.5))
                            .color(TEXT_SECONDARY),
                    );
                },
            );
        };
        let inline_lbl = |ui: &mut egui::Ui, text: &str| {
            let galley = ui
                .painter()
                .layout_no_wrap(text.to_string(), body_font(12.5), TEXT_SECONDARY);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(galley.size().x, 31.0), Sense::hover());
            ui.painter().galley(
                Pos2::new(rect.left(), rect.center().y - galley.size().y * 0.5),
                galley,
                TEXT_SECONDARY,
            );
        };

        // --- Section 1: Compute & Display (Clean borderless workspace section — zero nested cards!) ---
        {
            let inst = &mut self.saved_instances[idx];
            section_eyebrow(ui, "COMPUTE & DISPLAY");
            ui.add_space(10.0);

            egui::Grid::new(("inspector_compute", inst_id))
                .num_columns(2)
                .spacing([18.0, 10.0])
                .show(ui, |ui| {
                    row_lbl(ui, "CPU Cores");
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 20.0;
                        any_inst_edited |= segmented_control(
                            ui,
                            &mut inst.cpus,
                            &[(2, "2"), (4, "4"), (6, "6"), (8, "8")],
                        );
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            inline_lbl(ui, "Memory");
                            any_inst_edited |= segmented_control(
                                ui,
                                &mut inst.ram_gb,
                                &[(2, "2 GB"), (4, "4 GB"), (6, "6 GB"), (8, "8 GB")],
                            );
                        });
                    });
                    ui.end_row();

                    row_lbl(ui, "Resolution");
                    any_inst_edited |= segmented_control(
                        ui,
                        &mut inst.resolution,
                        &[
                            (ResolutionPreset::Hd720, "720p"),
                            (ResolutionPreset::Hd900, "900p"),
                            (ResolutionPreset::Fhd1080, "1080p"),
                            (ResolutionPreset::Qhd1440, "1440p"),
                            (ResolutionPreset::Uhd4k, "4K"),
                        ],
                    );
                    ui.end_row();

                    row_lbl(ui, "Refresh Rate");
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 20.0;
                        any_inst_edited |= segmented_control(
                            ui,
                            &mut inst.fps,
                            &[(60, "60"), (120, "120"), (165, "165"), (240, "240 FPS")],
                        );
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            inline_lbl(ui, "Orientation");
                            if segmented_control(
                                ui,
                                &mut inst.landscape,
                                &[(true, "Landscape"), (false, "Portrait")],
                            ) {
                                any_inst_edited = true;
                                rotate_req = Some(inst.landscape);
                            }
                        });
                    });
                    ui.end_row();

                    row_lbl(ui, "Boot Mode");
                    any_inst_edited |= segmented_control(
                        ui,
                        &mut inst.quick_boot,
                        &[(true, "Quick-Boot (~4s)"), (false, "Cold Boot")],
                    );
                    ui.end_row();
                });

            ui.add_space(20.0);
            hairline(ui);
            ui.add_space(16.0);

            // --- Section 2: Input & Device Identity ---
            section_eyebrow(ui, "INPUT & DEVICE SPOOFER");
            ui.add_space(10.0);

            egui::Grid::new(("inspector_input", inst_id))
                .num_columns(2)
                .spacing([18.0, 10.0])
                .show(ui, |ui| {
                    row_lbl(ui, "Input Mode");
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 20.0;
                        if segmented_control(
                            ui,
                            &mut inst.input_mode,
                            &[
                                (InputMode::Joystick, "Joystick"),
                                (InputMode::Manual, "Manual"),
                                (InputMode::External, "External KB"),
                            ],
                        ) {
                            any_inst_edited = true;
                            live_mode_sync = Some(inst.input_mode);
                        }
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            inline_lbl(ui, "In-Game HUD");
                            if segmented_control(
                                ui,
                                &mut inst.hud_overlay,
                                &[(true, "On (F10)"), (false, "Off")],
                            ) {
                                any_inst_edited = true;
                                live_hud_sync = Some(inst.hud_overlay);
                            }
                        });
                    });
                    ui.end_row();

                    row_lbl(ui, "Keymap");
                    if segmented_control(
                        ui,
                        &mut inst.keymap_choice,
                        &[
                            (KeymapChoice::Fps, KeymapChoice::Fps.label()),
                            (KeymapChoice::Moba, KeymapChoice::Moba.label()),
                            (KeymapChoice::Action, KeymapChoice::Action.label()),
                            (KeymapChoice::Runner, KeymapChoice::Runner.label()),
                        ],
                    ) {
                        any_inst_edited = true;
                        live_km_sync = Some(inst.keymap_choice);
                    }
                    ui.end_row();

                    row_lbl(ui, "Phone Model");
                    any_inst_edited |= segmented_control(
                        ui,
                        &mut inst.device_profile,
                        &[
                            (DeviceProfile::RogPhone8, "ROG 8"),
                            (DeviceProfile::GalaxyS24Ultra, "S24U"),
                            (DeviceProfile::RedMagic9Pro, "RedMagic"),
                            (DeviceProfile::OnePlus12, "OP12"),
                            (DeviceProfile::Pixel8Pro, "Pixel 8"),
                        ],
                    );
                    ui.end_row();
                });

            ui.add_space(20.0);
            hairline(ui);
            ui.add_space(16.0);

            // --- Section 3: Instance & System Maintenance (aligned to exact 92px + 18px grid!) ---
            section_eyebrow(ui, "INSTANCE & SYSTEM");
            ui.add_space(10.0);

            egui::Grid::new(("inspector_system", inst_id))
                .num_columns(2)
                .spacing([18.0, 10.0])
                .show(ui, |ui| {
                    row_lbl(ui, "Name");
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.spacing_mut().item_spacing.y = 8.0;
                        if ui
                            .add_sized(
                                Vec2::new(200.0, 31.0),
                                egui::TextEdit::singleline(&mut inst.name)
                                    .margin(Margin::symmetric(10, 6))
                                    .font(body_font(12.5)),
                            )
                            .changed()
                        {
                            any_inst_edited = true;
                        }

                        if is_installed {
                            if root_state == RootStatus::Stock {
                                if action_button(
                                    ui,
                                    Some(IconKind::Hardware),
                                    if root_active { "Rooting..." } else { "Root (Magisk)" },
                                    BtnStyle::Secondary,
                                    !root_active && !dl_active,
                                )
                                .clicked()
                                {
                                    magisk_root_req = true;
                                }
                            } else if action_button(
                                ui,
                                Some(IconKind::Reset),
                                if root_active { "Restoring..." } else { "Unroot" },
                                BtnStyle::Secondary,
                                !root_active && !dl_active,
                            )
                            .clicked()
                            {
                                magisk_unroot_req = true;
                            }
                        }

                        if action_button(
                            ui,
                            Some(IconKind::Trash),
                            "Delete Instance",
                            BtnStyle::Ghost,
                            running_info.is_none(),
                        )
                        .clicked()
                        {
                            self.confirm_delete_instance = if is_confirming_del {
                                None
                            } else {
                                Some(inst_id)
                            };
                        }
                    });
                    ui.end_row();

                    row_lbl(ui, "Tools");
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let live_port = match running_info {
                            Some((port, false)) => Some(port),
                            _ => None,
                        };
                        let debloat_resp = action_button(
                            ui,
                            Some(IconKind::Tune),
                            if opt_active { "Optimizing..." } else { "Gaming Debloat" },
                            BtnStyle::Secondary,
                            live_port.is_some() && !opt_active,
                        )
                        .on_hover_text(if live_port.is_some() {
                            "Disable background bloat apps, set 0x animations, and free RAM on this running instance"
                        } else {
                            "Launch this instance first to run Gaming Debloat"
                        });
                        if let Some(port) = live_port
                            && debloat_resp.clicked()
                        {
                            debloat_req = Some((true, port));
                        }

                        let restore_resp = action_button(
                            ui,
                            Some(IconKind::Reset),
                            "Restore Apps",
                            BtnStyle::Secondary,
                            live_port.is_some() && !opt_active,
                        )
                        .on_hover_text(if live_port.is_some() {
                            "Re-enable default Android apps and restore 1.0x animations"
                        } else {
                            "Launch this instance first to restore disabled apps"
                        });
                        if let Some(port) = live_port
                            && restore_resp.clicked()
                        {
                            debloat_req = Some((false, port));
                        }

                        let adb_resp = action_button(
                            ui,
                            Some(IconKind::Terminal),
                            "ADB Shell",
                            BtnStyle::Secondary,
                            live_port.is_some(),
                        )
                        .on_hover_text(if let Some(port) = live_port {
                            format!("Open interactive ADB shell on emulator-{port}")
                        } else {
                            "Launch this instance first to open ADB Shell".into()
                        });
                        if let Some(port) = live_port
                            && adb_resp.clicked()
                        {
                            shell_port_req = Some(port);
                        }
                    });
                    ui.end_row();
                });
        }

        if is_confirming_del {
            ui.add_space(12.0);
            Frame::NONE
                .fill(SEMANTIC_RED_TINT)
                .stroke(Stroke::new(1.0_f32, SEMANTIC_RED))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Delete '{inst_name}' and wipe its AVD storage (slot #{inst_slot})?"
                            ))
                            .font(body_font(12.5))
                            .color(TEXT_PRIMARY),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if action_button(ui, None, "Cancel", BtnStyle::Ghost, true).clicked() {
                                self.confirm_delete_instance = None;
                            }
                            if action_button(
                                ui,
                                Some(IconKind::Trash),
                                "Confirm Delete",
                                BtnStyle::Danger,
                                true,
                            )
                            .clicked()
                            {
                                delete_confirm_req = true;
                            }
                        });
                    });
                });
        }

        // Apply deferred actions cleanly outside borrow scope
        if any_inst_edited {
            self.save_instances();
        }
        if let Some(run) = self.instances.iter().find(|r| r.saved_id == inst_id) {
            if let Some(m) = live_mode_sync {
                run.km_mode.store(m as u8, Ordering::Release);
                self.log(format!("'{}' input mode -> {}", run.name, m.label()));
            }
            if let Some(h) = live_hud_sync {
                run.km_hud.store(h, Ordering::Release);
            }
            if let Some(km) = live_km_sync
                && let Ok((prof, path)) = load_or_create_profile(km.slug())
                && let Ok(mut slot) = run.km_swap.lock()
            {
                *slot = Some((prof, path));
                self.log(format!("'{}' keymap preset -> '{}'", run.name, km.label()));
            }
        }
        if launch_req {
            self.launch_instance(inst_id);
        }
        if download_req {
            self.start_download_android(inst_api, inst_flavor);
        }
        if let Some(p) = stop_port_req {
            self.stop_instance_by_port(p);
        }
        if let Some(p) = shell_port_req {
            self.open_adb_shell_port(Some(p));
        }
        if let Some((d, p)) = debloat_req {
            self.run_gaming_debloat(d, Some(p));
        }
        if clone_req {
            self.clone_instance(inst_id);
        }
        if delete_confirm_req {
            self.delete_instance(inst_id);
        }
        if let Some(land) = rotate_req {
            self.rotate_instance(inst_id, land);
        }
        if magisk_root_req {
            self.start_magisk_root(inst_api, inst_flavor);
        }
        if magisk_unroot_req {
            self.start_magisk_unroot(inst_api, inst_flavor);
        }
    }

    fn render_create_instance_pane(&mut self, ui: &mut egui::Ui, dl_active: bool) {
        ui.label(
            RichText::new("New Android Instance")
                .font(bold_font(20.0))
                .color(TEXT_PRIMARY),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new("Choose an Android version and ROM flavor. Downloaded base images are shared across instances with isolated userdata.")
                .font(body_font(12.5))
                .color(TEXT_MUTED),
        );

        ui.add_space(18.0);
        section_eyebrow(ui, "ROM FLAVOR");
        ui.add_space(8.0);

        let flavors: &[(ImageFlavor, &str, &str)] = &[
            (
                ImageFlavor::PlayStore,
                "Google Play + ARM64",
                "Official Play Store, Google Services, and ARM64 game translation (libndk_translation).",
            ),
            (
                ImageFlavor::GoogleApis,
                "Clean · No Play Store + ARM64",
                "Lighter google_apis userdebug ROM with ARM64 translation, Vulkan 1.4, and built-in adb root.",
            ),
        ];
        ui.columns(2, |cols| {
            for (i, &(flv, title, desc)) in flavors.iter().enumerate() {
                let selected = self.new_inst_flavor == flv;
                let desired = Vec2::new(cols[i].available_width(), 74.0);
                let (rect, resp) = cols[i].allocate_exact_size(desired, Sense::click());
                if resp.hovered() {
                    cols[i].ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                let p = cols[i].painter();
                p.rect_filled(
                    rect,
                    9.0,
                    if selected {
                        bg_nav_active()
                    } else if resp.hovered() {
                        bg_surface_2()
                    } else {
                        bg_surface()
                    },
                );
                p.rect_stroke(
                    rect,
                    9.0,
                    Stroke::new(
                        if selected { 1.3_f32 } else { 1.0_f32 },
                        if selected { ACCENT_BORDER } else { border_hairline() },
                    ),
                    egui::StrokeKind::Inside,
                );
                // Selection dot
                let dot_c = Pos2::new(rect.left() + 18.0, rect.top() + 21.0);
                if selected {
                    p.circle_filled(dot_c, 4.5, ACCENT);
                } else {
                    p.circle_stroke(dot_c, 4.5, Stroke::new(1.2_f32, border_seg_active()));
                }
                p.text(
                    Pos2::new(rect.left() + 31.0, rect.top() + 13.0),
                    egui::Align2::LEFT_TOP,
                    title,
                    bold_font(13.0),
                    TEXT_PRIMARY,
                );
                let g = p.layout(
                    desc.into(),
                    body_font(11.5),
                    if selected { ACCENT_TEXT_SOFT } else { TEXT_MUTED },
                    (rect.width() - 44.0).max(80.0),
                );
                p.galley(Pos2::new(rect.left() + 31.0, rect.top() + 34.0), g, TEXT_MUTED);
                if resp.clicked() {
                    self.new_inst_flavor = flv;
                }
            }
        });

        ui.add_space(18.0);
        section_eyebrow(ui, "ANDROID VERSION");
        ui.add_space(8.0);

        let versions: &[(u32, &str, &str)] = &[
            (30, "Android 11", "Lowest RAM · ARM64 + 32-bit ARM"),
            (32, "Android 12L", "Ultra-light · ARM64 + 32-bit ARM"),
            (33, "Android 13", "Balanced · ARM64 + 32-bit ARM"),
            (34, "Android 14", "Recommended · Vulkan 1.4"),
            (35, "Android 15", "Desktop windowing · ARM64"),
            (36, "Android 16", "Latest release · ARM64"),
        ];

        for row in versions.chunks(3) {
            ui.columns(3, |cols| {
                for (i, &(api, title, note)) in row.iter().enumerate() {
                    let selected = self.new_inst_api == api;
                    let installed = self.inv_cache.is_installed(api, self.new_inst_flavor);
                    let desired = Vec2::new(cols[i].available_width(), 64.0);
                    let (rect, resp) = cols[i].allocate_exact_size(desired, Sense::click());
                    if resp.hovered() {
                        cols[i].ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    let p = cols[i].painter();
                    p.rect_filled(
                        rect,
                        8.0,
                        if selected {
                            bg_surface_2()
                        } else if resp.hovered() {
                            bg_surface()
                        } else {
                            bg_roster()
                        },
                    );
                    p.rect_stroke(
                        rect,
                        8.0,
                        Stroke::new(
                            if selected { 1.3_f32 } else { 1.0_f32 },
                            if selected { ACCENT } else { border_hairline() },
                        ),
                        egui::StrokeKind::Inside,
                    );
                    p.text(
                        Pos2::new(rect.left() + 12.0, rect.top() + 11.0),
                        egui::Align2::LEFT_TOP,
                        title,
                        bold_font(13.0),
                        TEXT_PRIMARY,
                    );
                    if installed {
                        p.circle_filled(Pos2::new(rect.right() - 14.0, rect.top() + 18.0), 3.5, ACCENT);
                    } else {
                        p.text(
                            Pos2::new(rect.right() - 10.0, rect.top() + 12.0),
                            egui::Align2::RIGHT_TOP,
                            format!("API {api}"),
                            mono_font(10.0),
                            TEXT_MUTED,
                        );
                    }
                    p.text(
                        Pos2::new(rect.left() + 12.0, rect.top() + 34.0),
                        egui::Align2::LEFT_TOP,
                        note,
                        body_font(11.0),
                        TEXT_MUTED,
                    );
                    if resp.clicked() {
                        self.new_inst_api = api;
                    }
                }
            });
            ui.add_space(8.0);
        }

        ui.add_space(12.0);
        hairline(ui);
        ui.add_space(14.0);

        let img_ready = self
            .inv_cache
            .is_installed(self.new_inst_api, self.new_inst_flavor);
        let next_slot = self.next_avd_slot_for(self.new_inst_api, self.new_inst_flavor);
        let hint = SavedInstance::default_name(self.new_inst_api, self.new_inst_flavor, next_slot);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            ui.label(
                RichText::new("Instance Name")
                    .font(body_font(12.5))
                    .color(TEXT_SECONDARY),
            );
            ui.add_sized(
                Vec2::new(260.0, 32.0),
                egui::TextEdit::singleline(&mut self.new_inst_name)
                    .hint_text(&hint)
                    .margin(Margin::symmetric(10, 7))
                    .font(body_font(12.5)),
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let add_lbl = if img_ready {
                    "Create Instance"
                } else {
                    "Create & Download"
                };
                if action_button(
                    ui,
                    Some(if img_ready { IconKind::Plus } else { IconKind::Download }),
                    add_lbl,
                    BtnStyle::Primary,
                    img_ready || !dl_active,
                )
                .clicked()
                {
                    let name = self.new_inst_name.clone();
                    let api = self.new_inst_api;
                    let flv = self.new_inst_flavor;
                    self.create_instance(name, api, flv);
                }
                if !self.saved_instances.is_empty()
                    && action_button(ui, None, "Cancel", BtnStyle::Ghost, true).clicked()
                {
                    self.new_inst_name.clear();
                    self.instance_pane = InstancePane::Inspector(self.saved_instances[0].id);
                }
            });
        });
    }

    fn render_storage_pane(&mut self, ui: &mut egui::Ui, dl_active: bool) {
        let downloaded = self.inv_cache.installed_entries();
        let total_bytes: u64 = downloaded.iter().map(|(_, _, sz)| *sz).sum();
        let unused_bytes: u64 = downloaded
            .iter()
            .filter(|&&(api, flv, _)| self.image_usage_count(api, flv) == 0)
            .map(|(_, _, sz)| *sz)
            .sum();
        let mut remove_img_req: Option<(u32, ImageFlavor)> = None;

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.label(
                    RichText::new("Storage & Images")
                        .font(bold_font(20.0))
                        .color(TEXT_PRIMARY),
                );
                let summary = if unused_bytes > 0 {
                    format!(
                        "{} downloaded ({}) · {} unused and safe to remove",
                        downloaded.len(),
                        format_bytes_human(total_bytes),
                        format_bytes_human(unused_bytes)
                    )
                } else {
                    format!(
                        "{} downloaded ({}) · all images currently in use",
                        downloaded.len(),
                        format_bytes_human(total_bytes)
                    )
                };
                ui.label(
                    RichText::new(summary)
                        .font(body_font(12.5))
                        .color(if unused_bytes > 0 { SEMANTIC_AMBER } else { TEXT_MUTED }),
                );
            });
        });

        ui.add_space(16.0);
        hairline(ui);
        ui.add_space(12.0);

        if downloaded.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new("No Android system images downloaded yet.")
                        .font(bold_font(14.0))
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Click '+ New' in the Instances roster to create an instance and download its base image.")
                        .font(body_font(12.0))
                        .color(TEXT_MUTED),
                );
            });
            return;
        }

        for (i, &(api, flv, sz)) in downloaded.iter().enumerate() {
            if i > 0 {
                hairline(ui);
            }
            ui.add_space(10.0);
            let used_by = self.image_usage_count(api, flv);
            let confirming = self.confirm_remove_image == Some((api, flv));
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Android {} · {}",
                                api_to_android_ver(api),
                                flv.short_label()
                            ))
                            .font(bold_font(14.0))
                            .color(TEXT_PRIMARY),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("API {api} · {}", format_bytes_human(sz)))
                                .font(mono_font(11.5))
                                .color(TEXT_SECONDARY),
                        );
                    });
                    let use_txt = if used_by > 0 {
                        format!(
                            "In use by {used_by} {} — delete its instance first to remove this base image",
                            if used_by == 1 { "instance" } else { "instances" }
                        )
                    } else {
                        "Unused base image — remove to reclaim disk space".into()
                    };
                    ui.label(
                        RichText::new(use_txt)
                            .font(body_font(11.5))
                            .color(if used_by > 0 { TEXT_MUTED } else { SEMANTIC_AMBER }),
                    );
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if used_by == 0 {
                        if confirming {
                            if action_button(ui, None, "Cancel", BtnStyle::Ghost, true).clicked() {
                                self.confirm_remove_image = None;
                            }
                            if action_button(
                                ui,
                                Some(IconKind::Trash),
                                "Confirm Remove",
                                BtnStyle::Danger,
                                !dl_active,
                            )
                            .clicked()
                            {
                                remove_img_req = Some((api, flv));
                            }
                        } else if action_button(
                            ui,
                            Some(IconKind::Trash),
                            "Remove Image",
                            BtnStyle::Danger,
                            !dl_active,
                        )
                        .clicked()
                        {
                            self.confirm_remove_image = Some((api, flv));
                        }
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "{used_by} {}",
                                if used_by == 1 { "instance" } else { "instances" }
                            ))
                            .font(mono_font(11.5))
                            .color(TEXT_MUTED),
                        );
                    }
                });
            });
            ui.add_space(10.0);
        }

        if let Some((api, flv)) = remove_img_req {
            self.remove_unused_image(api, flv);
        }
    }

    fn render_keymaps_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Keymap Studio")
                    .font(bold_font(20.0))
                    .color(TEXT_PRIMARY),
            );
            if self.editor_dirty {
                ui.add_space(8.0);
                status_badge(
                    ui,
                    "Unsaved Changes",
                    SEMANTIC_AMBER,
                    SEMANTIC_AMBER_TINT,
                    SEMANTIC_AMBER,
                );
            }
        });
        ui.add_space(10.0);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let mut preset_sel = match self.editor_preset.as_str() {
                "moba" => "moba",
                "action" => "action",
                "runner" => "runner",
                _ => "fps",
            };
            if segmented_control(
                ui,
                &mut preset_sel,
                &[
                    ("fps", "FPS"),
                    ("moba", "MOBA"),
                    ("action", "Action"),
                    ("runner", "Runner"),
                ],
            ) {
                if self.editor_dirty {
                    self.pending_preset_switch = Some(preset_sel.into());
                } else if let Ok((prof, path)) = load_or_create_profile(preset_sel) {
                    self.editor_preset = preset_sel.into();
                    self.selected_tap = (!prof.taps.is_empty()).then_some(0);
                    self.awaiting_rebind = false;
                    self.editor_profile = prof;
                    self.editor_path = path;
                    self.editor_dirty = false;
                    self.pending_preset_switch = None;
                    self.dragging = None;
                }
            }

            if action_button(
                ui,
                Some(IconKind::Save),
                "Save Profile",
                if self.editor_dirty {
                    BtnStyle::Primary
                } else {
                    BtnStyle::Secondary
                },
                true,
            )
            .clicked()
            {
                match save_profile(&self.editor_profile, &self.editor_path) {
                    Ok(()) => {
                        self.editor_dirty = false;
                        // Trigger immediate live hot-reload if this preset matches the active one!
                        let active_km = self
                            .primary_instance()
                            .map(|i| i.keymap_choice)
                            .unwrap_or(self.default_keymap_choice);
                        let matches_active = self.editor_preset == active_km.slug();
                        if matches_active {
                            for inst in &self.instances {
                                inst.km_reload.store(true, Ordering::Release);
                            }
                        }
                        self.log(if matches_active && !self.instances.is_empty() {
                            format!(
                                "Saved '{}' to {} (applied live to running instances!).",
                                self.editor_profile.name,
                                self.editor_path.display()
                            )
                        } else {
                            format!(
                                "Saved '{}' to {}.",
                                self.editor_profile.name,
                                self.editor_path.display()
                            )
                        });
                    }
                    Err(e) => self.log(format!("Save failed: {e}")),
                }
            }

            if action_button(ui, Some(IconKind::Package), "Add Button", BtnStyle::Secondary, true)
                .clicked()
            {
                let n = self.editor_profile.taps.len() + 1;
                self.editor_profile.taps.push(TapBinding {
                    name: format!("btn{n}"),
                    vk: 0x47, // 'G'
                    x: 0.50,
                    y: 0.50,
                    skill_shot: self.editor_preset == "moba",
                });
                self.selected_tap = Some(self.editor_profile.taps.len() - 1);
                self.awaiting_rebind = false;
                self.editor_dirty = true;
            }

            if action_button(ui, Some(IconKind::Reset), "Reset Preset", BtnStyle::Ghost, true)
                .clicked()
            {
                self.editor_profile = KeymapProfile::preset(&self.editor_preset);
                self.selected_tap = (!self.editor_profile.taps.is_empty()).then_some(0);
                self.awaiting_rebind = false;
                self.editor_dirty = true;
                self.log(format!(
                    "Reset '{}' layout to defaults (click Save Profile to apply).",
                    self.editor_preset
                ));
            }
        });

        if let Some(target_preset) = self.pending_preset_switch.clone() {
            ui.add_space(8.0);
            Frame::NONE
                .fill(SEMANTIC_AMBER_TINT)
                .stroke(Stroke::new(1.0_f32, SEMANTIC_AMBER))
                .corner_radius(CornerRadius::same(7))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Discard unsaved edits to '{}' and switch to '{}'?",
                                self.editor_preset, target_preset
                            ))
                            .font(body_font(12.0))
                            .color(TEXT_PRIMARY),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if action_button(ui, None, "Cancel", BtnStyle::Ghost, true).clicked() {
                                self.pending_preset_switch = None;
                            }
                            if action_button(ui, None, "Discard & Switch", BtnStyle::Danger, true)
                                .clicked()
                                && let Ok((prof, path)) = load_or_create_profile(&target_preset)
                            {
                                self.editor_preset = target_preset;
                                self.selected_tap = (!prof.taps.is_empty()).then_some(0);
                                self.awaiting_rebind = false;
                                self.editor_profile = prof;
                                self.editor_path = path;
                                self.editor_dirty = false;
                                self.pending_preset_switch = None;
                                self.dragging = None;
                            }
                        });
                    });
                });
        }

        // Capture next pressed key when user clicks "Rebind Key" (`Esc` cancels; ignore chords & WASD conflict).
        if self.awaiting_rebind
            && !ui.ctx().wants_keyboard_input()
            && let Some(idx) = self.selected_tap
            && let Some(tap) = self.editor_profile.taps.get_mut(idx)
        {
            enum RebindEvt {
                Cancel,
                Key(i32),
            }
            let evt = ui.input(|inp| {
                for ev in &inp.events {
                    if let egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } = ev
                    {
                        if *key == egui::Key::Escape {
                            return Some(RebindEvt::Cancel);
                        }
                        if modifiers.alt || modifiers.ctrl {
                            return None; // Ignore OS/editor chords like Alt+Tab or Ctrl+S
                        }
                        if let Some(vk) = egui_key_to_vk(*key) {
                            return Some(RebindEvt::Key(vk));
                        }
                    }
                }
                None
            });
            match evt {
                Some(RebindEvt::Cancel) => {
                    self.awaiting_rebind = false;
                    self.log("Rebind cancelled.");
                }
                Some(RebindEvt::Key(vk)) => {
                    if [0x57, 0x41, 0x53, 0x44].contains(&vk) {
                        self.awaiting_rebind = false;
                        self.log("W/A/S/D are reserved for the Joystick — pick another key.");
                    } else {
                        tap.vk = vk;
                        let tap_name = tap.name.clone();
                        self.awaiting_rebind = false;
                        self.editor_dirty = true;
                        self.log(format!(
                            "Bound '{tap_name}' -> {}",
                            vk_to_name(vk).unwrap_or_else(|| "?".into())
                        ));
                    }
                }
                None => {}
            }
        }

        ui.add_space(16.0);

        // --- Interactive Direct-Manipulation Aspect-Accurate Viewport ---
        surface_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let preview_landscape = self
                .primary_instance()
                .map(|i| i.landscape)
                .unwrap_or(self.default_landscape);
            let vp_label = if preview_landscape {
                "16:9 Landscape"
            } else {
                "9:16 Portrait"
            };
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Interactive Touch Canvas")
                        .font(bold_font(13.5))
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(6.0);
                status_badge(ui, vp_label, TEXT_MUTED, bg_surface_2(), TEXT_SECONDARY);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new("Drag WASD, RMB Look, or any key badge to reposition")
                            .font(body_font(11.5))
                            .color(TEXT_MUTED),
                    );
                });
            });
            ui.add_space(10.0);

            let (canvas_w, canvas_h) = if preview_landscape {
                let max_w = ui.available_width().clamp(360.0, 622.0);
                (max_w, max_w * 9.0 / 16.0)
            } else {
                let h = 380.0_f32;
                (h * 9.0 / 16.0, h)
            };
            let (rect, resp) = ui.allocate_exact_size(
                Vec2::new(canvas_w, canvas_h),
                Sense::click_and_drag(),
            );

            // Hit-test in reverse draw order so visually topmost buttons grab first!
            if resp.clicked()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                for (i, tap) in self.editor_profile.taps.iter().enumerate().rev() {
                    let tp = Pos2::new(
                        rect.left() + tap.x * rect.width(),
                        rect.top() + tap.y * rect.height(),
                    );
                    if pos.distance(tp) <= 24.0 {
                        self.selected_tap = Some(i);
                        self.awaiting_rebind = false;
                        break;
                    }
                }
            }

            // Handle direct drag interaction on WASD, RMB Look, and every hotkey node
            if resp.drag_started()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let mut picked = None;
                for (i, tap) in self.editor_profile.taps.iter().enumerate().rev() {
                    let tp = Pos2::new(
                        rect.left() + tap.x * rect.width(),
                        rect.top() + tap.y * rect.height(),
                    );
                    if pos.distance(tp) <= 24.0 {
                        picked = Some(DragTarget::Tap(i));
                        self.selected_tap = Some(i);
                        self.awaiting_rebind = false;
                        break;
                    }
                }
                if picked.is_none() && self.editor_profile.mouse_look.enabled {
                    let mp = Pos2::new(
                        rect.left() + self.editor_profile.mouse_look.cx * rect.width(),
                        rect.top() + self.editor_profile.mouse_look.cy * rect.height(),
                    );
                    if pos.distance(mp) <= 26.0 {
                        picked = Some(DragTarget::MouseLook);
                    }
                }
                if picked.is_none() {
                    let jp = Pos2::new(
                        rect.left() + self.editor_profile.joystick.cx * rect.width(),
                        rect.top() + self.editor_profile.joystick.cy * rect.height(),
                    );
                    let jr = (self.editor_profile.joystick.radius * rect.width()).max(32.0);
                    if pos.distance(jp) <= jr {
                        picked = Some(DragTarget::Joystick);
                    }
                }
                self.dragging = picked;
            }

            if resp.dragged()
                && let (Some(target), Some(pos)) = (self.dragging, resp.interact_pointer_pos())
            {
                let nx = ((pos.x - rect.left()) / rect.width()).clamp(0.04, 0.96);
                let ny = ((pos.y - rect.top()) / rect.height()).clamp(0.06, 0.94);
                match target {
                    DragTarget::Joystick => {
                        self.editor_profile.joystick.cx = nx;
                        self.editor_profile.joystick.cy = ny;
                    }
                    DragTarget::MouseLook => {
                        // Match KeymapProfile::parse clamp (`0.10..=0.90`) so saved values round-trip cleanly.
                        self.editor_profile.mouse_look.cx = nx.clamp(0.10, 0.90);
                        self.editor_profile.mouse_look.cy = ny.clamp(0.10, 0.90);
                    }
                    DragTarget::Tap(i) => {
                        if let Some(t) = self.editor_profile.taps.get_mut(i) {
                            t.x = nx;
                            t.y = ny;
                        }
                    }
                }
                self.editor_dirty = true;
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            } else if resp.drag_stopped() {
                self.dragging = None;
            } else if resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::Grab);
            }

            let painter = ui.painter_at(rect);
            // Outer titanium bezel frame around the touch viewport
            painter.rect_filled(rect, 12.0, bg_app());
            painter.rect_stroke(
                rect,
                12.0,
                Stroke::new(1.5_f32, border_control()),
                egui::StrokeKind::Inside,
            );

            // Subtle precision 8x4 alignment grid + center reticle
            for i in 1..8 {
                let gx = rect.left() + rect.width() * (i as f32 / 8.0);
                painter.line_segment(
                    [Pos2::new(gx, rect.top() + 4.0), Pos2::new(gx, rect.bottom() - 4.0)],
                    Stroke::new(0.5_f32, Color32::from_rgb(21, 26, 36)),
                );
            }
            for i in 1..4 {
                let gy = rect.top() + rect.height() * (i as f32 / 4.0);
                painter.line_segment(
                    [Pos2::new(rect.left() + 4.0, gy), Pos2::new(rect.right() - 4.0, gy)],
                    Stroke::new(0.5_f32, Color32::from_rgb(21, 26, 36)),
                );
            }
            let c = rect.center();
            painter.line_segment(
                [Pos2::new(c.x - 6.0, c.y), Pos2::new(c.x + 6.0, c.y)],
                Stroke::new(0.8_f32, border_hairline()),
            );
            painter.line_segment(
                [Pos2::new(c.x, c.y - 6.0), Pos2::new(c.x, c.y + 6.0)],
                Stroke::new(0.8_f32, border_hairline()),
            );

            // Active drag crosshair guides + coordinate HUD
            if let Some(target) = self.dragging {
                let (cx, cy, name) = match target {
                    DragTarget::Joystick => (
                        self.editor_profile.joystick.cx,
                        self.editor_profile.joystick.cy,
                        "WASD".to_string(),
                    ),
                    DragTarget::MouseLook => (
                        self.editor_profile.mouse_look.cx,
                        self.editor_profile.mouse_look.cy,
                        "RMB Look".to_string(),
                    ),
                    DragTarget::Tap(i) => self
                        .editor_profile
                        .taps
                        .get(i)
                        .map(|t| (t.x, t.y, t.name.clone()))
                        .unwrap_or((0.5, 0.5, String::new())),
                };
                let px = rect.left() + cx * rect.width();
                let py = rect.top() + cy * rect.height();
                painter.line_segment(
                    [Pos2::new(px, rect.top()), Pos2::new(px, rect.bottom())],
                    Stroke::new(1.0_f32, ACCENT_BORDER),
                );
                painter.line_segment(
                    [Pos2::new(rect.left(), py), Pos2::new(rect.right(), py)],
                    Stroke::new(1.0_f32, ACCENT_BORDER),
                );
                let hud_rect = Rect::from_min_size(
                    Pos2::new(rect.left() + 10.0, rect.top() + 10.0),
                    Vec2::new(166.0, 24.0),
                );
                painter.rect_filled(hud_rect, 5.0, bg_surface());
                painter.rect_stroke(
                    hud_rect,
                    5.0,
                    Stroke::new(1.0_f32, ACCENT_BORDER),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    hud_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    format!("{name}  ({cx:.2}, {cy:.2})"),
                    mono_font(11.0),
                    ACCENT,
                );
            }

            // WASD Virtual Joystick ring
            let jx = rect.left() + self.editor_profile.joystick.cx * rect.width();
            let jy = rect.top() + self.editor_profile.joystick.cy * rect.height();
            let jr = self.editor_profile.joystick.radius * rect.width();
            let joy_active = self.dragging == Some(DragTarget::Joystick);
            painter.circle_filled(
                Pos2::new(jx, jy),
                jr,
                Color32::from_rgba_unmultiplied(16, 185, 129, if joy_active { 48 } else { 24 }),
            );
            painter.circle_stroke(
                Pos2::new(jx, jy),
                jr,
                Stroke::new(if joy_active { 2.0_f32 } else { 1.4_f32 }, ACCENT),
            );
            painter.text(
                Pos2::new(jx, jy),
                egui::Align2::CENTER_CENTER,
                "WASD",
                bold_font(12.5),
                ACCENT,
            );

            // RMB Mouse-Look anchor
            if self.editor_profile.mouse_look.enabled {
                let mx = rect.left() + self.editor_profile.mouse_look.cx * rect.width();
                let my = rect.top() + self.editor_profile.mouse_look.cy * rect.height();
                let ml_active = self.dragging == Some(DragTarget::MouseLook);
                painter.circle_filled(
                    Pos2::new(mx, my),
                    19.0,
                    Color32::from_rgba_unmultiplied(232, 166, 48, if ml_active { 46 } else { 20 }),
                );
                painter.circle_stroke(
                    Pos2::new(mx, my),
                    19.0,
                    Stroke::new(if ml_active { 2.0_f32 } else { 1.4_f32 }, SEMANTIC_AMBER),
                );
                painter.text(
                    Pos2::new(mx, my - 26.0),
                    egui::Align2::CENTER_CENTER,
                    "RMB Look",
                    bold_font(10.5),
                    SEMANTIC_AMBER,
                );
            }

            // Hotkey tap nodes
            let hover_pos = resp.hover_pos();
            for (i, tap) in self.editor_profile.taps.iter().enumerate() {
                let tx = rect.left() + tap.x * rect.width();
                let ty = rect.top() + tap.y * rect.height();
                let active = self.dragging == Some(DragTarget::Tap(i));
                let selected = self.selected_tap == Some(i);
                let hovered = hover_pos.is_some_and(|p| p.distance(Pos2::new(tx, ty)) <= 24.0);
                let key_lbl = vk_to_name(tap.vk).unwrap_or_else(|| "?".into());
                let badge = Rect::from_center_size(Pos2::new(tx, ty), Vec2::new(44.0, 23.0));
                let stroke_col = if active || selected {
                    ACCENT
                } else if hovered {
                    TEXT_PRIMARY
                } else if tap.skill_shot {
                    Color32::from_rgb(56, 189, 248)
                } else {
                    border_seg_active()
                };
                painter.rect_filled(
                    badge,
                    5.0,
                    if active || selected {
                        ACCENT_TINT
                    } else if hovered {
                        bg_surface_hover()
                    } else {
                        bg_surface_2()
                    },
                );
                painter.rect_stroke(
                    badge,
                    5.0,
                    Stroke::new(if active || selected { 1.8_f32 } else { 1.1_f32 }, stroke_col),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    badge.center(),
                    egui::Align2::CENTER_CENTER,
                    &key_lbl,
                    bold_font(10.5),
                    if active || selected { ACCENT } else { TEXT_PRIMARY },
                );
                let sub = if tap.skill_shot {
                    format!("{} · aim", tap.name)
                } else {
                    tap.name.clone()
                };
                painter.text(
                    Pos2::new(tx, ty + 18.0),
                    egui::Align2::CENTER_CENTER,
                    &sub,
                    body_font(10.0),
                    if tap.skill_shot {
                        Color32::from_rgb(56, 189, 248)
                    } else {
                        TEXT_MUTED
                    },
                );
            }
        });

        ui.add_space(10.0);

        // --- Selected Button Inspector (Rebind Key / Rename / MOBA Skill-Shot / Delete) ---
        if let Some(idx) = self.selected_tap
            && idx < self.editor_profile.taps.len()
        {
            surface_card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                let mut delete_me = false;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.label(
                        RichText::new("Selected Button")
                            .font(bold_font(12.5))
                            .color(TEXT_PRIMARY),
                    );
                    let tap = &mut self.editor_profile.taps[idx];
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut tap.name)
                                .desired_width(126.0)
                                .margin(Margin::symmetric(10, 7))
                                .font(mono_font(12.0)),
                        )
                        .changed()
                    {
                        self.editor_dirty = true;
                    }
                    let key_lbl = vk_to_name(tap.vk).unwrap_or_else(|| "?".into());
                    let rebind_txt = if self.awaiting_rebind {
                        "Press any key...".to_string()
                    } else {
                        format!("Key: {key_lbl} · Rebind")
                    };
                    if action_button(
                        ui,
                        None,
                        &rebind_txt,
                        if self.awaiting_rebind {
                            BtnStyle::Primary
                        } else {
                            BtnStyle::Secondary
                        },
                        true,
                    )
                    .clicked()
                    {
                        self.awaiting_rebind = !self.awaiting_rebind;
                    }
                    ui.label(
                        RichText::new("MOBA Skill-Shot")
                            .font(body_font(12.0))
                            .color(TEXT_SECONDARY),
                    );
                    if segmented_control(ui, &mut tap.skill_shot, &[(false, "Tap"), (true, "Aim")])
                    {
                        self.editor_dirty = true;
                    }
                    if action_button(ui, Some(IconKind::Trash), "Delete", BtnStyle::Ghost, true)
                        .clicked()
                    {
                        delete_me = true;
                    }
                });
                if delete_me {
                    self.editor_profile.taps.remove(idx);
                    self.selected_tap = if self.editor_profile.taps.is_empty() {
                        None
                    } else {
                        Some(idx.saturating_sub(1))
                    };
                    self.awaiting_rebind = false;
                    self.editor_dirty = true;
                }
            });
            ui.add_space(10.0);
        }

        // --- Precision Numeric Controls ---
        surface_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(
                    RichText::new("FPS Mouse-Look (~)")
                        .font(body_font(12.5))
                        .color(TEXT_SECONDARY),
                );
                if segmented_control(
                    ui,
                    &mut self.editor_profile.mouse_look.enabled,
                    &[(true, "On"), (false, "Off")],
                ) {
                    self.editor_dirty = true;
                }
                ui.label(RichText::new("Sensitivity").font(body_font(12.5)).color(TEXT_SECONDARY));
                if ui
                    .add(egui::Slider::new(
                        &mut self.editor_profile.mouse_look.sensitivity,
                        0.3..=3.0,
                    ))
                    .changed()
                {
                    self.editor_dirty = true;
                }
                ui.label(RichText::new("Joystick Radius").font(body_font(12.5)).color(TEXT_SECONDARY));
                if ui
                    .add(egui::Slider::new(
                        &mut self.editor_profile.joystick.radius,
                        0.05..=0.25,
                    ))
                    .changed()
                {
                    self.editor_dirty = true;
                }
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("Config file: {}", self.editor_path.display()))
                    .font(mono_font(11.0))
                    .color(TEXT_MUTED),
            );
        });
    }

    fn render_hardware_tab(&mut self, ui: &mut egui::Ui, dl_active: bool) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Hardware & Engine")
                    .font(bold_font(20.0))
                    .color(TEXT_PRIMARY),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if action_button(
                    ui,
                    Some(IconKind::Reset),
                    "Re-Probe",
                    BtnStyle::Secondary,
                    true,
                )
                .clicked()
                {
                    self.hw = HardwareSnapshot::probe();
                    self.log("Re-probed WHPX, XApic, DXGI GPU, Vulkan, and ADB.");
                }
            });
        });
        ui.add_space(14.0);

        // --- 4-Tile System Readiness Strip ---
        let vk_short = self
            .hw
            .gpu
            .vulkan_version
            .map(|(a, b, _)| format!("Vulkan {a}.{b}"))
            .unwrap_or_else(|| "No Vulkan".into());
        let tiles: &[(&str, String, String, bool)] = &[
            (
                "HYPERVISOR",
                if self.hw.whpx_ok { "WHPX Active".into() } else { "Disabled".into() },
                if self.hw.xapic_ok { "XApic SMP enabled".into() } else { "Enable in Windows Features".into() },
                self.hw.whpx_ok,
            ),
            (
                "GRAPHICS",
                short_gpu_name(&self.hw.gpu.adapter_name),
                format!("{} · {} MiB VRAM", vk_short, self.hw.gpu.dedicated_vram_mb),
                self.hw.gpu.vulkan_version.is_some(),
            ),
            (
                "EMULATOR ENGINE",
                if self.hw.gpu_runtime_path.is_some() { "Ready".into() } else { "Not Installed".into() },
                if self.hw.gpu_runtime_path.is_some() { "Google WHPX + gfxstream".into() } else { "Click Install below".into() },
                self.hw.gpu_runtime_path.is_some(),
            ),
            (
                "ADB BRIDGE",
                if self.hw.adb_path.is_some() { "Connected".into() } else { "Not Found".into() },
                if self.hw.adb_path.is_some() { "APK, Debloat & Magisk ready".into() } else { "Install platform-tools".into() },
                self.hw.adb_path.is_some(),
            ),
        ];
        ui.columns(4, |cols| {
            for (i, (eyebrow, value, sub, ok)) in tiles.iter().enumerate() {
                let desired = Vec2::new(cols[i].available_width(), 82.0);
                let (rect, _) = cols[i].allocate_exact_size(desired, Sense::hover());
                let p = cols[i].painter();
                p.rect_filled(rect, 9.0, bg_surface());
                p.rect_stroke(
                    rect,
                    9.0,
                    Stroke::new(1.0_f32, border_hairline()),
                    egui::StrokeKind::Inside,
                );
                p.circle_filled(
                    Pos2::new(rect.right() - 14.0, rect.top() + 16.0),
                    3.5,
                    if *ok { ACCENT } else { SEMANTIC_AMBER },
                );
                p.text(
                    Pos2::new(rect.left() + 14.0, rect.top() + 12.0),
                    egui::Align2::LEFT_TOP,
                    *eyebrow,
                    bold_font(10.0),
                    TEXT_MUTED,
                );
                let g = p.layout(
                    value.clone(),
                    bold_font(14.0),
                    TEXT_PRIMARY,
                    (rect.width() - 28.0).max(60.0),
                );
                p.galley(Pos2::new(rect.left() + 14.0, rect.top() + 30.0), g, TEXT_PRIMARY);
                p.text(
                    Pos2::new(rect.left() + 14.0, rect.bottom() - 24.0),
                    egui::Align2::LEFT_TOP,
                    sub,
                    mono_font(10.0),
                    TEXT_MUTED,
                );
            }
        });
        ui.add_space(16.0);

        section_eyebrow(ui, "DIAGNOSTICS & PATHS");
        ui.add_space(8.0);

        surface_card().show(ui, |ui| {
            ui.set_width(ui.available_width());

            let vk_str = self
                .hw
                .gpu
                .vulkan_version
                .map(|(a, b, c)| format!("Vulkan {a}.{b}.{c} (vulkan-1.dll)"))
                .unwrap_or_else(|| "Not found".into());
            let rt_str = self
                .hw
                .gpu_runtime_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "Not installed".into());
            let adb_str = self
                .hw
                .adb_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "Not found".into());

            let rows: &[(&str, String, Color32)] = &[
                (
                    "Windows Hypervisor (WHPX)",
                    if self.hw.whpx_ok {
                        "Active (WinHvPlatform.dll + WinHvEmulation.dll)".into()
                    } else {
                        "Disabled".into()
                    },
                    if self.hw.whpx_ok { ACCENT } else { SEMANTIC_RED },
                ),
                (
                    "In-Hypervisor XApic",
                    if self.hw.xapic_ok {
                        "Enabled (SMP + IRQ Injection)".into()
                    } else {
                        "Unavailable".into()
                    },
                    TEXT_PRIMARY,
                ),
                (
                    "Host GPU (DXGI)",
                    format!(
                        "{} ({} MiB VRAM)",
                        self.hw.gpu.adapter_name, self.hw.gpu.dedicated_vram_mb
                    ),
                    TEXT_PRIMARY,
                ),
                ("Host Vulkan Runtime", vk_str, TEXT_PRIMARY),
                ("Google Android Emulator", rt_str, TEXT_SECONDARY),
                ("Android Debug Bridge (ADB)", adb_str, TEXT_SECONDARY),
            ];

            for (i, (k, v, col)) in rows.iter().enumerate() {
                if i > 0 {
                    hairline(ui);
                }
                ui.add_space(7.0);
                ui.horizontal(|ui| {
                    let (lr, _) = ui.allocate_exact_size(Vec2::new(195.0, 18.0), Sense::hover());
                    ui.painter().text(
                        Pos2::new(lr.left(), lr.center().y),
                        egui::Align2::LEFT_CENTER,
                        *k,
                        body_font(12.5),
                        TEXT_SECONDARY,
                    );
                    ui.add(
                        egui::Label::new(RichText::new(v).font(mono_font(12.0)).color(*col))
                            .truncate(),
                    )
                    .on_hover_text(v);
                });
                ui.add_space(7.0);
            }

            if self.hw.gpu_runtime_path.is_none() {
                ui.add_space(10.0);
                if action_button(
                    ui,
                    Some(IconKind::Download),
                    "Install Google Emulator",
                    BtnStyle::Primary,
                    !dl_active,
                )
                .clicked()
                {
                    self.start_install_gpu_runtime();
                }
            }
        });
    }

    fn render_about_tab(&mut self, ui: &mut egui::Ui, dl_active: bool) {
        ui.label(
            RichText::new("About Valkyr")
                .font(bold_font(20.0))
                .color(TEXT_PRIMARY),
        );
        ui.add_space(14.0);

        // --- App Version & Build Identity Card ---
        surface_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                if let Some(tex) = &self.logo_tex {
                    ui.add(
                        egui::Image::new(tex)
                            .fit_to_exact_size(Vec2::splat(48.0))
                            .corner_radius(CornerRadius::same(10)),
                    );
                } else {
                    let (mark_rect, _) = ui.allocate_exact_size(Vec2::splat(48.0), Sense::hover());
                    draw_brand_mark(ui.painter(), mark_rect);
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Valkyr · Android Emulator Frontend")
                                .font(bold_font(17.0))
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(6.0);
                        status_badge(
                            ui,
                            &format!("v{CURRENT_VERSION}"),
                            ACCENT,
                            ACCENT_TINT,
                            ACCENT,
                        );
                    });
                    ui.label(
                        RichText::new("Native Rust Windows frontend · Google WHPX + Hardware Vulkan Engine")
                            .font(body_font(12.5))
                            .color(TEXT_SECONDARY),
                    );
                });
            });

            ui.add_space(14.0);
            let exe_path = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "valkyr.exe".into());
            let data_dir = valkyr_data_dir();
            let install_kind = updater::detect_install_kind();

            let rows: &[(&str, String, Color32)] = &[
                ("App Version", format!("v{CURRENT_VERSION}"), ACCENT),
                ("Architecture", "Windows x64 (Rust Native UI + Google WHPX/Vulkan Engine)".into(), TEXT_PRIMARY),
                ("Installation Type", install_kind.label().into(), TEXT_PRIMARY),
                ("Executable Path", exe_path, TEXT_SECONDARY),
                ("Data Directory", data_dir.display().to_string(), TEXT_SECONDARY),
                ("GitHub Repository", updater::REPO_URL.into(), TEXT_SECONDARY),
                ("License", "MIT License · Copyright (c) 2026 swiftxzs".into(), TEXT_SECONDARY),
            ];

            for (i, (k, v, col)) in rows.iter().enumerate() {
                if i > 0 {
                    hairline(ui);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let (lr, _) = ui.allocate_exact_size(Vec2::new(180.0, 18.0), Sense::hover());
                    ui.painter().text(
                        Pos2::new(lr.left(), lr.center().y),
                        egui::Align2::LEFT_CENTER,
                        *k,
                        body_font(12.5),
                        TEXT_SECONDARY,
                    );
                    ui.add(
                        egui::Label::new(RichText::new(v).font(mono_font(11.5)).color(*col))
                            .truncate(),
                    )
                    .on_hover_text(v);
                });
                ui.add_space(6.0);
            }

            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if action_button(ui, None, "Open Data Folder", BtnStyle::Secondary, true).clicked() {
                    let _ = std::fs::create_dir_all(&data_dir);
                    updater::open_shell_target(&data_dir.to_string_lossy());
                }
                if action_button(ui, None, "GitHub Repository", BtnStyle::Ghost, true).clicked() {
                    updater::open_shell_target(updater::REPO_URL);
                }
                if action_button(ui, None, "All Releases", BtnStyle::Ghost, true).clicked() {
                    updater::open_shell_target(updater::RELEASES_URL);
                }
            });
        });

        ui.add_space(12.0);

        // --- Auto-Updater Card ---
        let (checking, last_check, check_err) = self
            .updater_state
            .lock()
            .map(|u| (u.checking, u.last_check.clone(), u.error.clone()))
            .unwrap_or((false, None, None));

        surface_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Software Updates")
                        .font(bold_font(15.0))
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(8.0);
                if checking {
                    status_badge(
                        ui,
                        "Checking...",
                        SEMANTIC_AMBER,
                        SEMANTIC_AMBER_TINT,
                        SEMANTIC_AMBER,
                    );
                } else if let Some(ref chk) = last_check {
                    if chk.is_newer {
                        status_badge(
                            ui,
                            &format!("v{} Available", chk.latest.version),
                            ACCENT,
                            ACCENT_TINT,
                            ACCENT,
                        );
                    } else {
                        status_badge(ui, "Up to Date", ACCENT, ACCENT_TINT, ACCENT);
                    }
                } else if check_err.is_some() {
                    status_badge(
                        ui,
                        "Check Failed",
                        SEMANTIC_RED,
                        SEMANTIC_RED_TINT,
                        SEMANTIC_RED,
                    );
                } else {
                    status_badge(ui, "Not Checked Yet", TEXT_MUTED, bg_surface_2(), TEXT_SECONDARY);
                }
            });

            ui.add_space(8.0);
            if let Some(ref chk) = last_check {
                let date = chk
                    .latest
                    .published_at
                    .split('T')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("recent");
                let summary = if chk.is_newer {
                    format!(
                        "New version available: Valkyr v{} (published {date}). You are running v{CURRENT_VERSION}.",
                        chk.latest.version
                    )
                } else {
                    format!(
                        "You are running the latest version of Valkyr (v{CURRENT_VERSION}, latest release: v{} · {date}).",
                        chk.latest.version
                    )
                };
                ui.label(RichText::new(summary).font(body_font(12.5)).color(TEXT_SECONDARY));
            } else if let Some(ref err) = check_err {
                ui.label(
                    RichText::new(format!("Could not reach GitHub Releases: {err}"))
                        .font(body_font(12.5))
                        .color(SEMANTIC_RED),
                );
            } else {
                ui.label(
                    RichText::new(format!(
                        "Installed version: v{CURRENT_VERSION}. Valkyr checks GitHub Releases automatically and installs updates in-place."
                    ))
                    .font(body_font(12.5))
                    .color(TEXT_SECONDARY),
                );
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(
                    RichText::new("Auto-Check on Startup")
                        .font(body_font(12.5))
                        .color(TEXT_SECONDARY),
                );
                if segmented_control(
                    ui,
                    &mut self.auto_update,
                    &[(true, "On"), (false, "Off")],
                ) {
                    self.save_settings();
                }
            });

            ui.add_space(12.0);
            let mut trigger_check = false;
            let mut trigger_install: Option<ReleaseInfo> = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if let Some(ref chk) = last_check
                    && chk.is_newer
                    && action_button(
                        ui,
                        Some(IconKind::Download),
                        &format!("Download & Install v{}", chk.latest.version),
                        BtnStyle::Primary,
                        !dl_active && !checking,
                    )
                    .clicked()
                {
                    trigger_install = Some(chk.latest.clone());
                }
                if action_button(
                    ui,
                    Some(IconKind::Reset),
                    if checking { "Checking..." } else { "Check for Updates" },
                    BtnStyle::Secondary,
                    !checking,
                )
                .clicked()
                {
                    trigger_check = true;
                }
                if let Some(ref chk) = last_check
                    && action_button(ui, None, "Open Release Page", BtnStyle::Ghost, true).clicked()
                {
                    updater::open_shell_target(&chk.latest.html_url);
                }
            });
            if trigger_check {
                self.start_check_updates(false);
            }
            if let Some(rel) = trigger_install {
                self.start_install_update(rel);
            }

            if let Some(ref chk) = last_check
                && !chk.latest.notes.trim().is_empty()
            {
                ui.add_space(12.0);
                hairline(ui);
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!("Release Notes — {}", chk.latest.title))
                        .font(bold_font(12.5))
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(6.0);
                Frame::NONE
                    .fill(bg_app())
                    .stroke(Stroke::new(1.0_f32, border_hairline()))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical()
                            .id_salt("release_notes_scroll")
                            .max_height(150.0)
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(chk.latest.notes.trim())
                                        .font(mono_font(11.0))
                                        .color(TEXT_SECONDARY),
                                );
                            });
                    });
            }
        });
    }
}

fn egui_key_to_vk(key: egui::Key) -> Option<i32> {
    use egui::Key;
    match key {
        Key::Space => Some(0x20),
        Key::Tab => Some(0x09),
        Key::Enter => Some(0x0D),
        Key::Escape => Some(0x1B),
        _ => name_to_vk(key.name()),
    }
}

fn short_gpu_name(full: &str) -> String {
    full.replace("NVIDIA GeForce ", "")
        .replace(" Laptop GPU", "")
}

/// Configure native Windows fonts (`Segoe UI`, `Segoe UI Bold`, `Consolas`) with automatic fallback.
fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts
            .font_data
            .insert("segoe_ui".into(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe_ui".into());
    }

    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeuib.ttf") {
        fonts
            .font_data
            .insert("segoe_ui_bold".into(), Arc::new(FontData::from_owned(bytes)));
        fonts.families.insert(
            FontFamily::Name("bold".into()),
            vec!["segoe_ui_bold".into(), "segoe_ui".into()],
        );
    } else {
        let fallback = fonts
            .families
            .get(&FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        fonts
            .families
            .insert(FontFamily::Name("bold".into()), fallback);
    }

    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") {
        fonts
            .font_data
            .insert("consolas".into(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "consolas".into());
    }

    ctx.set_fonts(fonts);
}

fn find_launcher_hwnd() -> Option<HWND> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if unsafe { IsWindowVisible(hwnd).as_bool() } {
            let mut r = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut r).is_ok() } && (r.right - r.left) > 300 {
                let slot = lparam.0 as *mut isize;
                unsafe {
                    *slot = hwnd.0 as isize;
                }
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut raw: isize = 0;
    unsafe {
        let tid = GetCurrentThreadId();
        let _ = EnumThreadWindows(tid, Some(enum_proc), LPARAM(&mut raw as *mut isize as isize));
    }
    if raw != 0 {
        Some(HWND(raw as *mut std::ffi::c_void))
    } else {
        None
    }
}

fn apply_dark_titlebar(hwnd: HWND) {
    unsafe {
        let dark: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast(),
            std::mem::size_of_val(&corner) as u32,
        );
    }
}

/// Launch the native Rust Valkyr Android Emulator window.
pub fn run_launcher() -> Result<(), String> {
    let icon = egui::IconData {
        rgba: VALKYR_ICON_RGBA.to_vec(),
        width: 64,
        height: 64,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Valkyr · Android Emulator Frontend")
            .with_inner_size([1180.0, 780.0])
            .with_min_inner_size([980.0, 620.0])
            .with_icon(Arc::new(icon)),
        ..Default::default()
    };

    eframe::run_native(
        "Valkyr",
        options,
        Box::new(|cc| {
            configure_fonts(&cc.egui_ctx);
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = bg_app();
            visuals.window_fill = bg_surface();
            visuals.extreme_bg_color = bg_app();
            visuals.widgets.inactive.bg_fill = bg_surface_2();
            visuals.widgets.inactive.weak_bg_fill = bg_surface_2();
            visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, border_control());
            visuals.widgets.hovered.bg_fill = bg_surface_hover();
            visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, border_seg_active());
            visuals.widgets.active.bg_fill = bg_seg_active();
            visuals.selection.bg_fill = ACCENT_TINT;
            visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
            cc.egui_ctx.set_visuals(visuals);
            Ok(Box::new(ValkyrLauncher::new()))
        }),
    )
    .map_err(|e| format!("Failed to start Valkyr Launcher: {e}"))
}
