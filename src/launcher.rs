//! DroidVM Native Rust Gaming Launcher (`eframe`/`egui`).
//!
//! Precision-hardware Operate-mode desktop studio UI:
//! - Native Windows typography (`Segoe UI` / `Segoe UI Bold` / `Consolas` with graceful fallback)
//! - Restrained obsidian surface hierarchy + single emerald primary signal accent
//! - Consistent 1.5px geometric vector icons (no Unicode/emoji icon glyphs)
//! - Unified segmented controls, hairline-divided lists (no nested cards), and keycap hints
//! - Multi-version Android switcher (12L / 13 / 14 / 15 / 16 × Google Play + ARM64 or AOSP)
//! - 1-click Gaming Debloat & reversible Restore via ADB + live download progress
//! - Direct-manipulation Keymap Studio (drag WASD, RMB Look, and every hotkey directly on canvas)

use crate::adb;
use crate::android::{ExternalVmm, GfxstreamAvdOptions, detect_external_vmm};
use crate::gfxstream::{HostGpuCapabilities, probe_host_gpu};
use crate::images::{
    ImageFlavor, download_and_extract_with_progress, find_installed_gpu_runtime,
    find_installed_image_flavor, install_gpu_runtime_with_progress,
};
use crate::keymapper::{
    InputMode, KeymapProfile, load_or_create_profile, save_profile, spawn_keymapper, vk_to_name,
};
use crate::whpx;
use eframe::egui::{
    self, Align, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId,
    Frame, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use std::path::PathBuf;
use std::process::{Child, Command};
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

// --- Design Tokens (Solid Obsidian Studio + Single Emerald Signal) ---
fn bg_app() -> Color32 {
    Color32::from_rgb(11, 13, 17)
}

fn bg_rail() -> Color32 {
    Color32::from_rgb(15, 18, 24)
}

fn bg_footer() -> Color32 {
    Color32::from_rgb(15, 18, 24)
}

fn bg_surface() -> Color32 {
    Color32::from_rgb(20, 24, 32)
}

fn bg_surface_2() -> Color32 {
    Color32::from_rgb(26, 31, 41)
}

fn bg_surface_hover() -> Color32 {
    Color32::from_rgb(33, 39, 52)
}

fn bg_seg_active() -> Color32 {
    Color32::from_rgb(39, 46, 61)
}

fn bg_row_selected() -> Color32 {
    Color32::from_rgb(23, 31, 40)
}

fn border_hairline() -> Color32 {
    Color32::from_rgb(32, 38, 50)
}

fn border_control() -> Color32 {
    Color32::from_rgb(46, 54, 70)
}

fn border_seg_active() -> Color32 {
    Color32::from_rgb(66, 78, 100)
}

const TEXT_PRIMARY: Color32 = Color32::from_rgb(240, 242, 246);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(156, 165, 183);
const TEXT_MUTED: Color32 = Color32::from_rgb(112, 122, 142);

const ACCENT: Color32 = Color32::from_rgb(16, 185, 129);
const ACCENT_HOVER: Color32 = Color32::from_rgb(28, 204, 144);
const ACCENT_TINT: Color32 = Color32::from_rgb(15, 42, 34);
const ACCENT_BORDER: Color32 = Color32::from_rgb(26, 98, 74);

const SEMANTIC_AMBER: Color32 = Color32::from_rgb(232, 166, 48);
const SEMANTIC_AMBER_TINT: Color32 = Color32::from_rgb(44, 34, 18);
const SEMANTIC_RED: Color32 = Color32::from_rgb(229, 72, 77);
const SEMANTIC_RED_HOVER: Color32 = Color32::from_rgb(242, 90, 95);
const SEMANTIC_RED_TINT: Color32 = Color32::from_rgb(48, 22, 24);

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeymapChoice {
    Fps,
    Moba,
    Action,
}

impl KeymapChoice {
    fn label(self) -> &'static str {
        match self {
            Self::Fps => "FPS",
            Self::Moba => "MOBA",
            Self::Action => "Action",
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Self::Fps => "fps",
            Self::Moba => "moba",
            Self::Action => "action",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolutionPreset {
    Hd720,
    Hd900,
    Fhd1080,
}

impl ResolutionPreset {
    fn dims(self, landscape: bool) -> (u32, u32) {
        let (w, h) = match self {
            Self::Hd720 => (1280, 720),
            Self::Hd900 => (1600, 900),
            Self::Fhd1080 => (1920, 1080),
        };
        if landscape { (w, h) } else { (h, w) }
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
    Cpu,
    Package,
    Save,
    Reset,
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
    label: String,
    phase: String,
    done_bytes: u64,
    total_bytes: u64,
    error: Option<String>,
}

struct RunningInstance {
    api_level: u32,
    flavor: ImageFlavor,
    console_port: u16,
    child: Child,
    km_stop: Arc<AtomicBool>,
    km_handle: Option<JoinHandle<()>>,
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

struct DroidVmLauncher {
    tab: NavTab,
    // Instance configuration
    selected_api: u32,
    selected_flavor: ImageFlavor,
    cpus: u32,
    ram_gb: u32,
    fps: u32,
    resolution: ResolutionPreset,
    landscape: bool,
    quick_boot: bool,
    input_mode: InputMode,
    live_input_mode: Arc<AtomicU8>,
    keymap_choice: KeymapChoice,
    // Running Android process
    running: Option<RunningInstance>,
    // Background download status
    download: Arc<Mutex<DownloadState>>,
    // Interactive keymap studio state
    editor_preset: String,
    editor_profile: KeymapProfile,
    editor_path: PathBuf,
    editor_dirty: bool,
    dragging: Option<DragTarget>,
    // Hardware probe & logs
    hw: HardwareSnapshot,
    logs: Arc<Mutex<Vec<String>>>,
    opt_busy: Arc<AtomicBool>,
    // Native Win11 dark titlebar chrome & sidebar Valkyr crest texture
    dark_chrome_applied: bool,
    logo_tex: Option<egui::TextureHandle>,
}

impl DroidVmLauncher {
    fn new() -> Self {
        let hw = HardwareSnapshot::probe();
        let (editor_profile, editor_path) = load_or_create_profile("fps")
            .unwrap_or_else(|_| (KeymapProfile::preset("fps"), PathBuf::from("fps.cfg")));

        let mut selected_api = 34;
        let mut selected_flavor = ImageFlavor::PlayStore;
        for (api, flv) in [
            (34, ImageFlavor::PlayStore),
            (32, ImageFlavor::PlayStore),
            (33, ImageFlavor::PlayStore),
            (35, ImageFlavor::PlayStore),
            (34, ImageFlavor::Aosp),
        ] {
            if find_installed_image_flavor(api, flv).is_some() {
                selected_api = api;
                selected_flavor = flv;
                break;
            }
        }

        let init_logs = vec![format!(
            "Ready · {} ({} MiB VRAM) · WHPX {} · XApic {}",
            short_gpu_name(&hw.gpu.adapter_name),
            hw.gpu.dedicated_vram_mb,
            if hw.whpx_ok { "active" } else { "off" },
            if hw.xapic_ok { "on" } else { "off" }
        )];

        Self {
            tab: NavTab::Instances,
            selected_api,
            selected_flavor,
            cpus: 6,
            ram_gb: 4,
            fps: 120,
            resolution: ResolutionPreset::Hd900,
            landscape: true,
            quick_boot: true,
            input_mode: InputMode::Joystick,
            live_input_mode: Arc::new(AtomicU8::new(InputMode::Joystick as u8)),
            keymap_choice: KeymapChoice::Fps,
            running: None,
            download: Arc::new(Mutex::new(DownloadState {
                active: false,
                label: String::new(),
                phase: String::new(),
                done_bytes: 0,
                total_bytes: 1,
                error: None,
            })),
            editor_preset: "fps".into(),
            editor_profile,
            editor_path,
            editor_dirty: false,
            dragging: None,
            hw,
            logs: Arc::new(Mutex::new(init_logs)),
            opt_busy: Arc::new(AtomicBool::new(false)),
            dark_chrome_applied: false,
            logo_tex: None,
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
            dl.active = true;
            dl.label = format!("Android {} · {}", api_to_android_ver(api), flavor.label());
            dl.phase = "Connecting to Google repository...".into();
            dl.done_bytes = 0;
            dl.total_bytes = 1;
            dl.error = None;
        }
        let dl_arc = self.download.clone();
        let logs = self.logs.clone();
        self.log(format!(
            "Downloading Android {} (API {api}) · {}...",
            api_to_android_ver(api),
            flavor.label()
        ));

        std::thread::spawn(move || {
            let res = download_and_extract_with_progress(api, flavor, |done, total, phase| {
                if let Ok(mut st) = dl_arc.lock() {
                    st.done_bytes = done;
                    st.total_bytes = total.max(1);
                    st.phase = phase.to_string();
                }
            });
            let mut st = dl_arc.lock().unwrap();
            st.active = false;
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
                    st.error = Some(e.clone());
                    if let Ok(mut g) = logs.lock() {
                        g.push(format!("Download failed: {e}"));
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
            dl.active = true;
            dl.label = "WHPX + gfxstream Vulkan 3D Runtime".into();
            dl.phase = "Fetching manifest...".into();
            dl.done_bytes = 0;
            dl.total_bytes = 1;
            dl.error = None;
        }
        let dl_arc = self.download.clone();
        let logs = self.logs.clone();
        self.log("Installing WHPX + gfxstream Vulkan 3D GPU runtime...");

        std::thread::spawn(move || {
            let res = install_gpu_runtime_with_progress(|done, total, phase| {
                if let Ok(mut st) = dl_arc.lock() {
                    st.done_bytes = done;
                    st.total_bytes = total.max(1);
                    st.phase = phase.to_string();
                }
            });
            let mut st = dl_arc.lock().unwrap();
            st.active = false;
            match res {
                Ok(exe) => {
                    st.phase = "Installed".into();
                    if let Ok(mut g) = logs.lock() {
                        g.push(format!("GPU 3D runtime ready: {}", exe.display()));
                    }
                }
                Err(e) => {
                    st.error = Some(e.clone());
                    if let Ok(mut g) = logs.lock() {
                        g.push(format!("GPU runtime install failed: {e}"));
                    }
                }
            }
        });
    }

    fn launch_selected(&mut self, pure_rust: bool) {
        if self.running.is_some() {
            self.log("An Android instance is already running — stop it before starting another.");
            return;
        }
        let Some(installed) = find_installed_image_flavor(self.selected_api, self.selected_flavor)
        else {
            self.log(format!(
                "Android {} · {} is not installed — download it first.",
                api_to_android_ver(self.selected_api),
                self.selected_flavor.label()
            ));
            return;
        };

        if pure_rust {
            let exe = match std::env::current_exe() {
                Ok(p) => p,
                Err(e) => {
                    self.log(format!("Cannot locate droidvm.exe: {e}"));
                    return;
                }
            };
            let mut cmd = Command::new(exe);
            cmd.args([
                "--android",
                &self.selected_api.to_string(),
                "--pure-rust",
                "--vcpus",
                &self.cpus.min(4).to_string(),
                "--ram-mb",
                &(self.ram_gb * 1024).to_string(),
            ]);
            if self.selected_flavor == ImageFlavor::PlayStore {
                cmd.arg("--playstore");
            }
            match cmd.spawn() {
                Ok(child) => {
                    self.log(format!(
                        "Started Pure-Rust WHPX VMM (PID {}) · ADB on 127.0.0.1:5555",
                        child.id()
                    ));
                    self.running = Some(RunningInstance {
                        api_level: self.selected_api,
                        flavor: self.selected_flavor,
                        console_port: 5554,
                        child,
                        km_stop: Arc::new(AtomicBool::new(false)),
                        km_handle: None,
                    });
                }
                Err(e) => self.log(format!("Pure-Rust launch failed: {e}")),
            }
            return;
        }

        let Some(ext) = detect_external_vmm() else {
            self.log("GPU 3D runtime not installed — install it from the sidebar or Hardware tab.");
            return;
        };
        let (width, height) = self.resolution.dims(self.landscape);
        let ram_mb = (self.ram_gb as usize) * 1024;
        let opts = GfxstreamAvdOptions {
            api_level: self.selected_api,
            flavor: self.selected_flavor,
            ram_mb,
            cpus: self.cpus,
            width,
            height,
            fps: self.fps,
            headless: false,
            gaming: true,
            cold_boot: !self.quick_boot,
            adb_port: 5555,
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
                    self.cpus,
                    5555,
                ),
                5554,
            )),
        };

        let (mut cmd, console_port) = match built {
            Ok(pair) => pair,
            Err(e) => {
                self.log(format!("Launch setup error: {e}"));
                return;
            }
        };

        match cmd.spawn() {
            Ok(child) => {
                let km_stop = Arc::new(AtomicBool::new(false));
                self.live_input_mode
                    .store(self.input_mode as u8, Ordering::Release);
                let km_handle = match load_or_create_profile(self.keymap_choice.slug()) {
                    Ok((prof, path)) => {
                        self.log(format!(
                            "Input connector armed: {} (preset '{}') · F8 cycle Joystick/External/Manual · F9 reload",
                            self.input_mode.label(),
                            prof.name
                        ));
                        Some(spawn_keymapper(
                            prof,
                            path,
                            console_port,
                            self.live_input_mode.clone(),
                            km_stop.clone(),
                        ))
                    }
                    Err(e) => {
                        self.log(format!("Keymap load warning: {e}"));
                        None
                    }
                };

                self.log(format!(
                    "Launched Android {} · {} (PID {}, {} vCPUs, {} GB, {} FPS, {}×{})",
                    api_to_android_ver(self.selected_api),
                    self.selected_flavor.label(),
                    child.id(),
                    self.cpus,
                    self.ram_gb,
                    self.fps,
                    width,
                    height
                ));
                self.running = Some(RunningInstance {
                    api_level: self.selected_api,
                    flavor: self.selected_flavor,
                    console_port,
                    child,
                    km_stop,
                    km_handle,
                });
            }
            Err(e) => self.log(format!("Failed to launch Android: {e}")),
        }
    }

    fn stop_running(&mut self) {
        if let Some(mut inst) = self.running.take() {
            inst.km_stop.store(true, Ordering::Release);
            if let Some(adb_exe) = adb::find_adb() {
                let serial = format!("emulator-{}", inst.console_port);
                let _ = Command::new(&adb_exe)
                    .args(["-s", &serial, "emu", "kill"])
                    .output();
            }
            let _ = inst.child.kill();
            let _ = inst.child.wait();
            if let Some(h) = inst.km_handle.take() {
                let _ = h.join();
            }
            self.log(format!(
                "Stopped Android {} · {}.",
                api_to_android_ver(inst.api_level),
                inst.flavor.label()
            ));
        }
    }

    fn poll_running(&mut self) {
        let exited = if let Some(ref mut inst) = self.running {
            matches!(inst.child.try_wait(), Ok(Some(_)))
        } else {
            false
        };
        if exited && let Some(mut inst) = self.running.take() {
            inst.km_stop.store(true, Ordering::Release);
            if let Some(h) = inst.km_handle.take() {
                let _ = h.join();
            }
            self.log(format!(
                "Android {} · {} exited.",
                api_to_android_ver(inst.api_level),
                inst.flavor.label()
            ));
        }
    }

    fn install_apk_dialog(&self) {
        let Some(apk_path) = rfd::FileDialog::new()
            .add_filter("Android Package", &["apk"])
            .set_title("Install APK into Valkyr")
            .pick_file()
        else {
            return;
        };
        let target = self
            .running
            .as_ref()
            .map(|r| format!("emulator-{}", r.console_port));
        let logs = self.logs.clone();
        self.log(format!("Installing {}...", apk_path.display()));
        std::thread::spawn(move || match adb::install_apk(&apk_path, target.as_deref()) {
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

    fn open_adb_shell(&self) {
        if let Some(adb_exe) = adb::find_adb() {
            let serial = self
                .running
                .as_ref()
                .map(|r| format!("emulator-{}", r.console_port))
                .unwrap_or_else(|| "127.0.0.1:5555".into());
            let _ = Command::new("cmd.exe")
                .args([
                    "/C",
                    "start",
                    "Valkyr ADB Shell",
                    &adb_exe.to_string_lossy(),
                    "-s",
                    &serial,
                    "shell",
                ])
                .spawn();
            self.log(format!("Opened ADB Shell ({serial})"));
        } else {
            self.log("adb.exe not found on PATH or platform-tools.");
        }
    }

    fn run_gaming_debloat(&self, debloat: bool) {
        if self.opt_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let target = self
            .running
            .as_ref()
            .map(|r| format!("emulator-{}", r.console_port));
        let logs = self.logs.clone();
        let busy = self.opt_busy.clone();
        if debloat {
            self.log("Applying gaming debloat (disabling non-essential bloat apps + 0x animations)...");
        } else {
            self.log("Restoring default Android apps and 1.0x animations...");
        }

        std::thread::spawn(move || {
            let res = if debloat {
                adb::optimize_for_gaming(target.as_deref())
            } else {
                adb::restore_default_apps(target.as_deref())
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

    fn launch_d3d11_demo(&self) {
        if let Ok(exe) = std::env::current_exe() {
            let _ = Command::new(exe).arg("--demo-window").spawn();
            self.log("Opened built-in WHPX + Direct3D 11 DXGI Flip-Model hardware demo.");
        }
    }
}

// --- Shared Precision UI Components ---

fn api_to_android_ver(api: u32) -> &'static str {
    match api {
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
        .inner_margin(Margin::same(14))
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
        IconKind::Hardware | IconKind::Cpu => {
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

fn keycap(ui: &mut egui::Ui, label: &str) {
    Frame::NONE
        .fill(bg_surface_2())
        .stroke(Stroke::new(1.0_f32, border_control()))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(label).font(mono_font(10.5)).color(TEXT_PRIMARY));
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
        BtnStyle::Primary | BtnStyle::Danger => bold_font(13.0),
        BtnStyle::Secondary | BtnStyle::Ghost => body_font(12.5),
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, TEXT_PRIMARY);
    let icon_w = if icon.is_some() { 20.0 } else { 0.0 };
    let desired = Vec2::new(
        fixed_width.unwrap_or_else(|| (galley.size().x + icon_w + 26.0).max(88.0)),
        34.0,
    );
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);

    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let (bg, border, fg) = match (style, enabled, resp.hovered(), resp.is_pointer_button_down_on()) {
        (BtnStyle::Primary, false, _, _) => (Color32::from_rgb(20, 62, 48), Color32::TRANSPARENT, Color32::from_rgb(100, 140, 126)),
        (BtnStyle::Primary, true, _, true) => (Color32::from_rgb(12, 160, 112), Color32::TRANSPARENT, Color32::from_rgb(7, 16, 12)),
        (BtnStyle::Primary, true, true, false) => (ACCENT_HOVER, Color32::TRANSPARENT, Color32::from_rgb(7, 16, 12)),
        (BtnStyle::Primary, true, false, false) => (ACCENT, Color32::TRANSPARENT, Color32::from_rgb(7, 16, 12)),

        (BtnStyle::Danger, false, _, _) => (SEMANTIC_RED_TINT, border_hairline(), TEXT_MUTED),
        (BtnStyle::Danger, true, true, _) => (SEMANTIC_RED_HOVER, Color32::TRANSPARENT, TEXT_PRIMARY),
        (BtnStyle::Danger, true, false, _) => (SEMANTIC_RED, Color32::TRANSPARENT, TEXT_PRIMARY),

        (BtnStyle::Secondary, false, _, _) => (bg_surface_2(), border_hairline(), TEXT_MUTED),
        (BtnStyle::Secondary, true, true, _) => (bg_surface_hover(), border_seg_active(), TEXT_PRIMARY),
        (BtnStyle::Secondary, true, false, _) => (bg_surface_2(), border_control(), TEXT_PRIMARY),

        (BtnStyle::Ghost, false, _, _) => (Color32::TRANSPARENT, border_hairline(), TEXT_MUTED),
        (BtnStyle::Ghost, true, true, _) => (bg_surface_2(), border_control(), TEXT_PRIMARY),
        (BtnStyle::Ghost, true, false, _) => (Color32::TRANSPARENT, border_hairline(), TEXT_SECONDARY),
    };

    let p = ui.painter();
    p.rect_filled(rect, 7.0, bg);
    if border != Color32::TRANSPARENT {
        p.rect_stroke(rect, 7.0, Stroke::new(1.0_f32, border), egui::StrokeKind::Inside);
    }

    let content_w = galley.size().x + if icon.is_some() { 19.0 } else { 0.0 };
    let mut x = rect.center().x - content_w * 0.5;
    if let Some(ic) = icon {
        draw_icon(p, Pos2::new(x + 6.5, rect.center().y), 12.5, ic, fg);
        x += 19.0;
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
        .fill(bg_surface_2())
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
                    let size = Vec2::new(galley.size().x + 18.0, 26.0);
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
) -> egui::Response {
    let desired = Vec2::new(ui.available_width(), 36.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let p = ui.painter();
    if active {
        p.rect_filled(rect, 7.0, bg_surface_2());
        p.rect_stroke(
            rect,
            7.0,
            Stroke::new(1.0_f32, border_control()),
            egui::StrokeKind::Inside,
        );
    } else if resp.hovered() {
        p.rect_filled(rect, 7.0, bg_surface());
    }

    let icon_color = if active { ACCENT } else if resp.hovered() { TEXT_PRIMARY } else { TEXT_MUTED };
    let text_color = if active || resp.hovered() { TEXT_PRIMARY } else { TEXT_SECONDARY };

    draw_icon(p, Pos2::new(rect.left() + 18.0, rect.center().y), 13.5, icon, icon_color);
    let font = if active { bold_font(13.0) } else { body_font(13.0) };
    let galley = p.layout_no_wrap(label.to_string(), font, text_color);
    p.galley(
        Pos2::new(rect.left() + 34.0, rect.center().y - galley.size().y * 0.5),
        galley,
        text_color,
    );
    resp
}

impl eframe::App for DroidVmLauncher {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_running();

        // Sync live mode changes triggered in-game by F8 back into the Launcher UI.
        let live_mode = InputMode::from_u8(self.live_input_mode.load(Ordering::Acquire));
        if self.running.is_some() && live_mode != self.input_mode {
            self.input_mode = live_mode;
            self.log(format!("Input mode switched -> {}", self.input_mode.label()));
        }

        if !self.dark_chrome_applied
            && let Some(hwnd) = find_launcher_hwnd()
        {
            apply_dark_titlebar(hwnd);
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
        if dl_active || opt_active || self.running.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }

        if !dl_active && self.hw.gpu_runtime_path.is_none() {
            self.hw.gpu_runtime_path = find_installed_gpu_runtime();
        }

        // --- Left Navigation Rail ---
        egui::SidePanel::left("droidvm_rail")
            .resizable(false)
            .exact_width(220.0)
            .frame(
                Frame::NONE
                    .fill(bg_rail())
                    .stroke(Stroke::new(1.0_f32, border_hairline()))
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                // Brand identity (Valkyr 3D Titanium Crest icon)
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if let Some(tex) = &self.logo_tex {
                        ui.add(
                            egui::Image::new(tex)
                                .fit_to_exact_size(Vec2::splat(36.0))
                                .corner_radius(CornerRadius::same(8)),
                        );
                    } else {
                        let (mark_rect, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
                        draw_brand_mark(ui.painter(), mark_rect);
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new("Valkyr")
                                .font(bold_font(16.5))
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new("WHPX · Vulkan Studio")
                                .font(body_font(11.0))
                                .color(TEXT_MUTED),
                        );
                    });
                });

                ui.add_space(22.0);

                for (tab, icon, label) in [
                    (NavTab::Instances, IconKind::Instances, "Instances"),
                    (NavTab::Keymaps, IconKind::Keymap, "Keymap Studio"),
                    (NavTab::Hardware, IconKind::Hardware, "Hardware & Engine"),
                ] {
                    if sidebar_nav_item(ui, icon, label, self.tab == tab).clicked() {
                        self.tab = tab;
                    }
                    ui.add_space(4.0);
                }

                // Bottom pinned utilities & hardware telemetry summary
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    ui.add_space(2.0);
                    if self.hw.gpu_runtime_path.is_some() {
                        status_badge(ui, "RTX 3D Runtime Ready", ACCENT, ACCENT_TINT, ACCENT);
                    } else if action_button_full(
                        ui,
                        Some(IconKind::Download),
                        "Install 3D Runtime",
                        BtnStyle::Primary,
                        !dl_active,
                    )
                    .clicked()
                    {
                        self.start_install_gpu_runtime();
                    }

                    ui.add_space(10.0);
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

                    ui.add_space(12.0);
                    hairline(ui);
                    ui.add_space(10.0);

                    if let Some((maj, min, _)) = self.hw.gpu.vulkan_version {
                        ui.label(
                            RichText::new(format!("Vulkan {maj}.{min} · WHPX XApic"))
                                .font(mono_font(11.0))
                                .color(TEXT_MUTED),
                        );
                    }
                    ui.label(
                        RichText::new(short_gpu_name(&self.hw.gpu.adapter_name))
                            .font(body_font(12.0))
                            .color(TEXT_SECONDARY),
                    );
                });
            });

        // --- Bottom Telemetry & Activity Strip ---
        egui::TopBottomPanel::bottom("droidvm_footer")
            .resizable(false)
            .exact_height(78.0)
            .frame(
                Frame::NONE
                    .fill(bg_footer())
                    .stroke(Stroke::new(1.0_f32, border_hairline()))
                    .inner_margin(Margin::symmetric(18, 9)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (dot_col, state_txt) = if dl_active {
                        (SEMANTIC_AMBER, "Downloading")
                    } else if opt_active {
                        (SEMANTIC_AMBER, "Optimizing")
                    } else if self.running.is_some() {
                        (ACCENT, "Android Running")
                    } else {
                        (ACCENT, "Idle")
                    };
                    let (drect, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                    ui.painter().circle_filled(drect.center(), 3.2, dot_col);
                    ui.label(
                        RichText::new(state_txt)
                            .font(bold_font(11.5))
                            .color(TEXT_SECONDARY),
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(RichText::new("FPS Look").font(body_font(11.0)).color(TEXT_MUTED));
                        keycap(ui, "RMB");
                        ui.add_space(6.0);
                        ui.label(RichText::new("Reload Keymap").font(body_font(11.0)).color(TEXT_MUTED));
                        keycap(ui, "F9");
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("Cycle Joystick / External / Manual")
                                .font(body_font(11.0))
                                .color(TEXT_MUTED),
                        );
                        keycap(ui, "F8");
                    });
                });
                ui.add_space(5.0);
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if let Ok(logs) = self.logs.lock() {
                            for line in logs.iter().rev().take(3).rev() {
                                ui.label(
                                    RichText::new(line)
                                        .font(mono_font(11.5))
                                        .color(TEXT_SECONDARY),
                                );
                            }
                        }
                    });
            });

        // --- Main Content Surface ---
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(bg_app()).inner_margin(Margin::symmetric(22, 16)))
            .show(ctx, |ui| {
                let dl_snap = {
                    let g = self.download.lock().unwrap();
                    (
                        g.active,
                        g.label.clone(),
                        g.phase.clone(),
                        g.done_bytes,
                        g.total_bytes,
                        g.error.clone(),
                    )
                };

                if dl_snap.0 {
                    surface_card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let frac = (dl_snap.3 as f32 / dl_snap.4.max(1) as f32).clamp(0.0, 1.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{} — {}", dl_snap.1, dl_snap.2))
                                    .font(bold_font(13.0))
                                    .color(TEXT_PRIMARY),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{:.0}% · {:.1} / {:.1} MiB",
                                        frac * 100.0,
                                        dl_snap.3 as f64 / 1_048_576.0,
                                        dl_snap.4 as f64 / 1_048_576.0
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
                } else if let Some(err) = dl_snap.5 {
                    Frame::NONE
                        .fill(SEMANTIC_RED_TINT)
                        .stroke(Stroke::new(1.0_f32, SEMANTIC_RED))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(format!("Action failed: {err}"))
                                    .font(body_font(12.5))
                                    .color(TEXT_PRIMARY),
                            );
                        });
                    ui.add_space(12.0);
                }

                egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                    NavTab::Instances => self.render_instances_tab(ui, dl_snap.0, opt_active),
                    NavTab::Keymaps => self.render_keymaps_tab(ui),
                    NavTab::Hardware => self.render_hardware_tab(ui, dl_snap.0),
                });
            });
    }
}

impl DroidVmLauncher {
    fn render_instances_tab(&mut self, ui: &mut egui::Ui, dl_active: bool, opt_active: bool) {
        // Page Header
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Android Instances")
                    .font(bold_font(20.0))
                    .color(TEXT_PRIMARY),
            );
        });
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            segmented_control(
                ui,
                &mut self.selected_api,
                &[
                    (32, "Android 12L"),
                    (33, "Android 13"),
                    (34, "Android 14"),
                    (35, "Android 15"),
                    (36, "Android 16"),
                ],
            );
            segmented_control(
                ui,
                &mut self.selected_flavor,
                &[
                    (ImageFlavor::PlayStore, "Google Play + ARM64"),
                    (ImageFlavor::Aosp, "AOSP"),
                ],
            );
        });

        ui.add_space(12.0);

        // --- Primary Instance Action Surface ---
        let is_installed =
            find_installed_image_flavor(self.selected_api, self.selected_flavor).is_some();
        let is_running_selected = self
            .running
            .as_ref()
            .is_some_and(|r| r.api_level == self.selected_api && r.flavor == self.selected_flavor);
        let any_running = self.running.is_some();
        let (w, h) = self.resolution.dims(self.landscape);

        surface_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "Android {} · {}",
                        api_to_android_ver(self.selected_api),
                        self.selected_flavor.label()
                    ))
                    .font(bold_font(17.0))
                    .color(TEXT_PRIMARY),
                );
                ui.add_space(8.0);
                if is_running_selected {
                    let run_lbl = format!("Running · {}", self.input_mode.label());
                    status_badge(ui, &run_lbl, ACCENT, ACCENT_TINT, ACCENT);
                } else if is_installed {
                    status_badge(ui, "Ready", ACCENT, ACCENT_TINT, ACCENT);
                } else {
                    status_badge(
                        ui,
                        "Not Downloaded",
                        SEMANTIC_AMBER,
                        SEMANTIC_AMBER_TINT,
                        SEMANTIC_AMBER,
                    );
                }
            });
            ui.add_space(5.0);
            ui.label(
                RichText::new(format!(
                    "API {}  ·  {} vCPUs  ·  {} GB RAM  ·  {} FPS  ·  {}×{}  ·  Input: {} ({})  ·  {}",
                    self.selected_api,
                    self.cpus,
                    self.ram_gb,
                    self.fps,
                    w,
                    h,
                    self.input_mode.label(),
                    self.keymap_choice.label(),
                    if self.quick_boot { "Quick-Boot" } else { "Cold Boot" }
                ))
                .font(mono_font(11.5))
                .color(TEXT_SECONDARY),
            );
            ui.add_space(14.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if is_running_selected {
                    if action_button(ui, Some(IconKind::Stop), "Stop Android", BtnStyle::Danger, true)
                        .clicked()
                    {
                        self.stop_running();
                    }
                    if action_button(
                        ui,
                        Some(IconKind::Tune),
                        if opt_active { "Optimizing..." } else { "Optimize & Debloat" },
                        BtnStyle::Secondary,
                        !opt_active,
                    )
                    .clicked()
                    {
                        self.run_gaming_debloat(true);
                    }
                    if action_button(
                        ui,
                        Some(IconKind::Reset),
                        "Restore Apps",
                        BtnStyle::Ghost,
                        !opt_active,
                    )
                    .clicked()
                    {
                        self.run_gaming_debloat(false);
                    }
                    if action_button(ui, Some(IconKind::Terminal), "ADB Shell", BtnStyle::Ghost, true)
                        .clicked()
                    {
                        self.open_adb_shell();
                    }
                } else if is_installed {
                    if action_button(
                        ui,
                        Some(IconKind::Play),
                        "Launch Android",
                        BtnStyle::Primary,
                        !any_running,
                    )
                    .clicked()
                    {
                        self.launch_selected(false);
                    }
                    if action_button(
                        ui,
                        Some(IconKind::Tune),
                        if opt_active { "Optimizing..." } else { "Gaming Debloat" },
                        BtnStyle::Secondary,
                        !opt_active,
                    )
                    .clicked()
                    {
                        self.run_gaming_debloat(true);
                    }
                    if action_button(
                        ui,
                        Some(IconKind::Cpu),
                        "Pure-Rust WHPX",
                        BtnStyle::Secondary,
                        !any_running,
                    )
                    .clicked()
                    {
                        self.launch_selected(true);
                    }
                    if action_button(ui, Some(IconKind::Terminal), "ADB Shell", BtnStyle::Ghost, true)
                        .clicked()
                    {
                        self.open_adb_shell();
                    }
                } else if action_button(
                    ui,
                    Some(IconKind::Download),
                    &format!("Download Android {}", api_to_android_ver(self.selected_api)),
                    BtnStyle::Primary,
                    !dl_active,
                )
                .clicked()
                {
                    self.start_download_android(self.selected_api, self.selected_flavor);
                }
            });
        });

        ui.add_space(12.0);

        // --- Performance & Gaming Configuration ---
        surface_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Performance & Display")
                    .font(bold_font(14.0))
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(8.0);

            egui::Grid::new("perf_grid_v2")
                .num_columns(4)
                .spacing([20.0, 8.0])
                .show(ui, |ui| {
                    let row_lbl = |ui: &mut egui::Ui, text: &str| {
                        ui.allocate_ui_with_layout(
                            Vec2::new(84.0, 32.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.label(RichText::new(text).font(body_font(12.5)).color(TEXT_SECONDARY));
                            },
                        );
                    };

                    row_lbl(ui, "CPU Cores");
                    segmented_control(
                        ui,
                        &mut self.cpus,
                        &[(2, "2"), (4, "4"), (6, "6"), (8, "8")],
                    );

                    row_lbl(ui, "Memory");
                    segmented_control(
                        ui,
                        &mut self.ram_gb,
                        &[(2, "2 GB"), (4, "4 GB"), (6, "6 GB"), (8, "8 GB")],
                    );
                    ui.end_row();

                    row_lbl(ui, "Resolution");
                    segmented_control(
                        ui,
                        &mut self.resolution,
                        &[
                            (ResolutionPreset::Hd720, "720p"),
                            (ResolutionPreset::Hd900, "900p"),
                            (ResolutionPreset::Fhd1080, "1080p"),
                        ],
                    );

                    row_lbl(ui, "Refresh Rate");
                    segmented_control(ui, &mut self.fps, &[(60, "60 FPS"), (120, "120 FPS")]);
                    ui.end_row();

                    row_lbl(ui, "Orientation");
                    segmented_control(
                        ui,
                        &mut self.landscape,
                        &[(true, "Landscape"), (false, "Portrait")],
                    );

                    row_lbl(ui, "Keymap Preset");
                    segmented_control(
                        ui,
                        &mut self.keymap_choice,
                        &[
                            (KeymapChoice::Fps, KeymapChoice::Fps.label()),
                            (KeymapChoice::Moba, KeymapChoice::Moba.label()),
                            (KeymapChoice::Action, KeymapChoice::Action.label()),
                        ],
                    );
                    ui.end_row();

                    row_lbl(ui, "Boot Mode");
                    segmented_control(
                        ui,
                        &mut self.quick_boot,
                        &[(true, "Quick-Boot (~4s)"), (false, "Cold Boot")],
                    );

                    row_lbl(ui, "Input Mode");
                    if segmented_control(
                        ui,
                        &mut self.input_mode,
                        &[
                            (InputMode::Joystick, "Joystick"),
                            (InputMode::Manual, "Manual"),
                            (InputMode::External, "External KB"),
                        ],
                    ) {
                        self.live_input_mode
                            .store(self.input_mode as u8, Ordering::Release);
                        let desc = match self.input_mode {
                            InputMode::Joystick => "WASD touch joystick + hotkeys active",
                            InputMode::Manual => "direct mouse touch & soft keyboard",
                            InputMode::External => {
                                "laptop connected as external USB/BT hardware keyboard"
                            }
                        };
                        self.log(format!("Input mode -> {} ({desc})", self.input_mode.label()));
                    }
                    ui.end_row();
                });
        });

        ui.add_space(12.0);

        // --- System Image Library (Clean Hairline-Divided List — Zero Nested Cards) ---
        surface_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("System Images")
                    .font(bold_font(14.0))
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(8.0);

            let rows: &[(u32, ImageFlavor, &str)] = &[
                (34, ImageFlavor::PlayStore, "Recommended for mobile games · Play Store + ARM64 + Vulkan 1.4"),
                (32, ImageFlavor::PlayStore, "Ultra-light gaming profile · Android 12L + Play Store + ARM64"),
                (33, ImageFlavor::PlayStore, "Lighter RAM footprint · Android 13 + Play Store + ARM64"),
                (35, ImageFlavor::PlayStore, "Android 15 desktop windowing · Play Store + ARM64"),
                (36, ImageFlavor::PlayStore, "Android 16 preview · Play Store + ARM64"),
                (34, ImageFlavor::Aosp, "Clean zero-GMS AOSP 14 · 687 MiB · Pure-Rust WHPX ready"),
                (32, ImageFlavor::Aosp, "Lightweight zero-GMS AOSP 12L · 637 MiB"),
            ];

            for (idx, &(api, flavor, desc)) in rows.iter().enumerate() {
                if idx > 0 {
                    hairline(ui);
                }
                let installed = find_installed_image_flavor(api, flavor).is_some();
                let selected = self.selected_api == api && self.selected_flavor == flavor;

                Frame::NONE
                    .fill(if selected { bg_row_selected() } else { Color32::TRANSPARENT })
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 9))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "Android {} (API {api}) · {}",
                                            api_to_android_ver(api),
                                            flavor.label()
                                        ))
                                        .font(bold_font(13.0))
                                        .color(TEXT_PRIMARY),
                                    );
                                    if installed {
                                        ui.add_space(6.0);
                                        status_badge(ui, "Installed", ACCENT, ACCENT_TINT, ACCENT);
                                    }
                                });
                                ui.label(
                                    RichText::new(desc)
                                        .font(body_font(11.5))
                                        .color(TEXT_MUTED),
                                );
                            });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if installed {
                                    if selected {
                                        ui.label(
                                            RichText::new("Active")
                                                .font(bold_font(12.0))
                                                .color(ACCENT),
                                        );
                                    } else if action_button(
                                        ui,
                                        None,
                                        "Select",
                                        BtnStyle::Ghost,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        self.selected_api = api;
                                        self.selected_flavor = flavor;
                                    }
                                } else if action_button(
                                    ui,
                                    Some(IconKind::Download),
                                    "Download",
                                    BtnStyle::Secondary,
                                    !dl_active,
                                )
                                .clicked()
                                {
                                    self.selected_api = api;
                                    self.selected_flavor = flavor;
                                    self.start_download_android(api, flavor);
                                }
                            });
                        });
                    });
            }
        });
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
                _ => "fps",
            };
            if segmented_control(
                ui,
                &mut preset_sel,
                &[("fps", "FPS"), ("moba", "MOBA"), ("action", "Action")],
            ) && let Ok((prof, path)) = load_or_create_profile(preset_sel)
            {
                self.editor_preset = preset_sel.into();
                self.editor_profile = prof;
                self.editor_path = path;
                self.editor_dirty = false;
                self.dragging = None;
            }

            if action_button(ui, Some(IconKind::Save), "Save Profile", BtnStyle::Primary, true)
                .clicked()
            {
                match save_profile(&self.editor_profile, &self.editor_path) {
                    Ok(()) => {
                        self.editor_dirty = false;
                        self.log(format!(
                            "Saved '{}' to {} — press F9 in-game to hot-reload.",
                            self.editor_profile.name,
                            self.editor_path.display()
                        ));
                    }
                    Err(e) => self.log(format!("Save failed: {e}")),
                }
            }

            if action_button(ui, Some(IconKind::Reset), "Reset Preset", BtnStyle::Ghost, true)
                .clicked()
            {
                self.editor_profile = KeymapProfile::preset(&self.editor_preset);
                self.editor_dirty = true;
                self.log(format!("Reset '{}' layout to defaults (click Save Profile to write).", self.editor_preset));
            }
        });

        ui.add_space(16.0);

        // --- Interactive Direct-Manipulation 16:9 Viewport ---
        surface_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Interactive Touch Canvas")
                        .font(bold_font(13.5))
                        .color(TEXT_PRIMARY),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new("Drag WASD, RMB Look, or any key badge to reposition")
                            .font(body_font(11.5))
                            .color(TEXT_MUTED),
                    );
                });
            });
            ui.add_space(10.0);

            let avail_w = ui.available_width().clamp(360.0, 820.0);
            let canvas_h = (avail_w * 9.0 / 16.0).clamp(240.0, 380.0);
            let (rect, resp) = ui.allocate_exact_size(
                Vec2::new(avail_w, canvas_h),
                Sense::click_and_drag(),
            );

            // Handle direct drag interaction on WASD, RMB Look, and every hotkey node
            if resp.drag_started()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let mut picked = None;
                for (i, tap) in self.editor_profile.taps.iter().enumerate() {
                    let tp = Pos2::new(
                        rect.left() + tap.x * rect.width(),
                        rect.top() + tap.y * rect.height(),
                    );
                    if pos.distance(tp) <= 24.0 {
                        picked = Some(DragTarget::Tap(i));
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
                        self.editor_profile.mouse_look.cx = nx;
                        self.editor_profile.mouse_look.cy = ny;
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
            painter.rect_filled(rect, 8.0, bg_app());
            painter.rect_stroke(
                rect,
                8.0,
                Stroke::new(1.0_f32, border_control()),
                egui::StrokeKind::Inside,
            );

            // Subtle precision 8x4 alignment grid
            for i in 1..8 {
                let gx = rect.left() + rect.width() * (i as f32 / 8.0);
                painter.line_segment(
                    [Pos2::new(gx, rect.top()), Pos2::new(gx, rect.bottom())],
                    Stroke::new(0.5_f32, Color32::from_rgb(24, 28, 38)),
                );
            }
            for i in 1..4 {
                let gy = rect.top() + rect.height() * (i as f32 / 4.0);
                painter.line_segment(
                    [Pos2::new(rect.left(), gy), Pos2::new(rect.right(), gy)],
                    Stroke::new(0.5_f32, Color32::from_rgb(24, 28, 38)),
                );
            }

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
            for (i, tap) in self.editor_profile.taps.iter().enumerate() {
                let tx = rect.left() + tap.x * rect.width();
                let ty = rect.top() + tap.y * rect.height();
                let active = self.dragging == Some(DragTarget::Tap(i));
                let key_lbl = vk_to_name(tap.vk).unwrap_or_else(|| "?".into());
                let badge = Rect::from_center_size(Pos2::new(tx, ty), Vec2::new(44.0, 23.0));
                painter.rect_filled(badge, 5.0, if active { ACCENT_TINT } else { bg_surface_2() });
                painter.rect_stroke(
                    badge,
                    5.0,
                    Stroke::new(
                        if active { 1.8_f32 } else { 1.0_f32 },
                        if active { ACCENT } else { border_seg_active() },
                    ),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    badge.center(),
                    egui::Align2::CENTER_CENTER,
                    &key_lbl,
                    bold_font(10.5),
                    if active { ACCENT } else { TEXT_PRIMARY },
                );
                painter.text(
                    Pos2::new(tx, ty + 18.0),
                    egui::Align2::CENTER_CENTER,
                    &tap.name,
                    body_font(10.0),
                    TEXT_MUTED,
                );
            }
        });

        ui.add_space(12.0);

        // --- Precision Numeric Controls ---
        surface_card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                if ui
                    .checkbox(
                        &mut self.editor_profile.mouse_look.enabled,
                        RichText::new("Right-Click FPS Mouse-Look")
                            .font(body_font(12.5))
                            .color(TEXT_PRIMARY),
                    )
                    .changed()
                {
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
                        0.05..=0.18,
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
        ui.label(
            RichText::new("Hardware & Engine")
                .font(bold_font(20.0))
                .color(TEXT_PRIMARY),
        );
        ui.add_space(14.0);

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
                ("3D gfxstream Runtime", rt_str, TEXT_SECONDARY),
                ("ADB Bridge", adb_str, TEXT_SECONDARY),
            ];

            for (i, (k, v, col)) in rows.iter().enumerate() {
                if i > 0 {
                    hairline(ui);
                }
                ui.add_space(7.0);
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(210.0, 20.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.label(RichText::new(*k).font(body_font(12.5)).color(TEXT_SECONDARY));
                        },
                    );
                    ui.label(RichText::new(v).font(mono_font(12.0)).color(*col));
                });
                ui.add_space(7.0);
            }

            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if action_button(ui, Some(IconKind::Reset), "Re-Probe Hardware", BtnStyle::Secondary, true)
                    .clicked()
                {
                    self.hw = HardwareSnapshot::probe();
                    self.log("Re-probed WHPX, XApic, DXGI GPU, Vulkan, and ADB.");
                }
                if action_button(
                    ui,
                    Some(IconKind::Cpu),
                    "WHPX + D3D11 Hardware Demo",
                    BtnStyle::Secondary,
                    true,
                )
                .clicked()
                {
                    self.launch_d3d11_demo();
                }
                if self.hw.gpu_runtime_path.is_none()
                    && action_button(
                        ui,
                        Some(IconKind::Download),
                        "Install 3D Runtime",
                        BtnStyle::Primary,
                        !dl_active,
                    )
                    .clicked()
                {
                    self.start_install_gpu_runtime();
                }
            });
        });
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

/// Launch the native Rust Valkyr Gaming Studio window.
pub fn run_launcher() -> Result<(), String> {
    let icon = egui::IconData {
        rgba: VALKYR_ICON_RGBA.to_vec(),
        width: 64,
        height: 64,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Valkyr · Android Gaming Studio")
            .with_inner_size([1120.0, 720.0])
            .with_min_inner_size([900.0, 580.0])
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
            Ok(Box::new(DroidVmLauncher::new()))
        }),
    )
    .map_err(|e| format!("Failed to start Valkyr Launcher: {e}"))
}
