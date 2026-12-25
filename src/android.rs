//! Official Google Android Emulator (`WHPX` + `gfxstream` Vulkan 1.4) orchestrator:
//! - Managed Google Android Emulator runtime (`%LOCALAPPDATA%\Valkyr\gpu-runtime`)
//! - Optional `crosvm.exe` or `qemu-system-x86_64.exe` on `PATH`
//! - Automatic Windows High-Performance discrete GPU preference + P-core priority tuning

use crate::images::{
    ImageFlavor, InstalledAndroidImage, find_installed_gpu_runtime, valkyr_data_dir,
};
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;

static GPU_PREF_SET: OnceLock<()> = OnceLock::new();

/// Register `emulator.exe` and `qemu-system-x86_64.exe` in Windows 11's DirectX
/// `UserGpuPreferences` with `GpuPreference=2;SwapEffectUpgradeEnable=1;` once per session
/// off the UI thread so hybrid laptops ALWAYS render Android on the discrete GPU!
fn ensure_high_perf_gpu_preference(emulator_exe: &Path) {
    let exe_owned = emulator_exe.to_path_buf();
    GPU_PREF_SET.get_or_init(|| {
        std::thread::spawn(move || {
            let mut targets = vec![exe_owned.clone()];
            if let Some(emu_dir) = exe_owned.parent() {
                let qemu = emu_dir
                    .join("qemu")
                    .join("windows-x86_64")
                    .join("qemu-system-x86_64.exe");
                if qemu.is_file() {
                    targets.push(qemu);
                }
            }
            for exe in targets {
                let _ = Command::new("reg.exe")
                    .creation_flags(CREATE_NO_WINDOW)
                    .args([
                        "add",
                        r"HKCU\Software\Microsoft\DirectX\UserGpuPreferences",
                        "/v",
                        &exe.to_string_lossy(),
                        "/t",
                        "REG_SZ",
                        "/d",
                        "GpuPreference=2;SwapEffectUpgradeEnable=1;",
                        "/f",
                    ])
                    .output();
            }
        });
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalVmm {
    GfxstreamEmulator,
    Crosvm,
    QemuWhpx,
}

pub struct DetectedBackend {
    pub kind: ExternalVmm,
    pub path: PathBuf,
}

/// Selectable flagship phone identity profile for device spoofing & high-FPS game presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceProfile {
    RogPhone8,
    GalaxyS24Ultra,
    RedMagic9Pro,
    OnePlus12,
    Pixel8Pro,
}

impl DeviceProfile {
    pub fn slug(self) -> &'static str {
        match self {
            Self::RogPhone8 => "rog8",
            Self::GalaxyS24Ultra => "s24u",
            Self::RedMagic9Pro => "redmagic9",
            Self::OnePlus12 => "oneplus12",
            Self::Pixel8Pro => "pixel8",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rog" | "rog8" | "asus" => Some(Self::RogPhone8),
            "s24" | "s24u" | "samsung" => Some(Self::GalaxyS24Ultra),
            "redmagic" | "redmagic9" | "nubia" => Some(Self::RedMagic9Pro),
            "oneplus" | "oneplus12" | "op12" => Some(Self::OnePlus12),
            "pixel" | "pixel8" | "google" => Some(Self::Pixel8Pro),
            _ => None,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::RogPhone8 => "ROG Phone 8",
            Self::GalaxyS24Ultra => "S24 Ultra",
            Self::RedMagic9Pro => "RedMagic 9",
            Self::OnePlus12 => "OnePlus 12",
            Self::Pixel8Pro => "Pixel 8 Pro",
        }
    }

    pub fn manufacturer(self) -> &'static str {
        match self {
            Self::RogPhone8 => "asus",
            Self::GalaxyS24Ultra => "samsung",
            Self::RedMagic9Pro => "nubia",
            Self::OnePlus12 => "OnePlus",
            Self::Pixel8Pro => "Google",
        }
    }

    pub fn brand(self) -> &'static str {
        match self {
            Self::RogPhone8 => "asus",
            Self::GalaxyS24Ultra => "samsung",
            Self::RedMagic9Pro => "nubia",
            Self::OnePlus12 => "OnePlus",
            Self::Pixel8Pro => "google",
        }
    }

    pub fn model(self) -> &'static str {
        match self {
            Self::RogPhone8 => "ASUS_AI2401_D",
            Self::GalaxyS24Ultra => "SM-S928B",
            Self::RedMagic9Pro => "NX769J",
            Self::OnePlus12 => "CPH2581",
            Self::Pixel8Pro => "Pixel 8 Pro",
        }
    }

    pub fn device_code(self) -> &'static str {
        match self {
            Self::RogPhone8 => "AI2401",
            Self::GalaxyS24Ultra => "e3q",
            Self::RedMagic9Pro => "NX769J",
            Self::OnePlus12 => "OP594DL1",
            Self::Pixel8Pro => "husky",
        }
    }

    pub fn product_name(self) -> &'static str {
        match self {
            Self::RogPhone8 => "WW_AI2401",
            Self::GalaxyS24Ultra => "e3qxxx",
            Self::RedMagic9Pro => "NX769J",
            Self::OnePlus12 => "CPH2581EEA",
            Self::Pixel8Pro => "husky",
        }
    }

    pub fn friendly_name(self) -> &'static str {
        match self {
            Self::RogPhone8 => "ROG Phone 8 Pro",
            Self::GalaxyS24Ultra => "Galaxy S24 Ultra",
            Self::RedMagic9Pro => "RedMagic 9 Pro",
            Self::OnePlus12 => "OnePlus 12",
            Self::Pixel8Pro => "Pixel 8 Pro",
        }
    }
}

pub struct GfxstreamAvdOptions {
    pub api_level: u32,
    pub flavor: ImageFlavor,
    pub ram_mb: usize,
    pub cpus: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub headless: bool,
    pub gaming: bool,
    pub cold_boot: bool,
    pub adb_port: u16,
    pub instance_slot: u32,
    pub device_profile: DeviceProfile,
}

/// Detect installed 3D GPU VMM runtime (managed DroidVM `gpu-runtime` preferred,
/// followed by `crosvm.exe` and `qemu-system-x86_64.exe`).
pub fn detect_external_vmm() -> Option<DetectedBackend> {
    if let Some(emu) = find_installed_gpu_runtime() {
        return Some(DetectedBackend {
            kind: ExternalVmm::GfxstreamEmulator,
            path: emu,
        });
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for (exe, kind) in [
            ("crosvm.exe", ExternalVmm::Crosvm),
            ("qemu-system-x86_64.exe", ExternalVmm::QemuWhpx),
        ] {
            for dir in std::env::split_paths(&path_var) {
                let cand = dir.join(exe);
                if cand.is_file() {
                    return Some(DetectedBackend { kind, path: cand });
                }
            }
        }
    }
    let qemu_default = PathBuf::from(r"C:\Program Files\qemu\qemu-system-x86_64.exe");
    if qemu_default.is_file() {
        return Some(DetectedBackend {
            kind: ExternalVmm::QemuWhpx,
            path: qemu_default,
        });
    }
    None
}

/// Provision a self-contained AVD folder in `%LOCALAPPDATA%\Valkyr\avd\`
/// backed by `installed` (Google Play Store + ARM64 `libndk_translation`)
/// and build the official Google Android Emulator WHPX + Vulkan launch command.
pub fn build_gfxstream_avd_command(
    emulator_exe: &Path,
    installed: &InstalledAndroidImage,
    opts: &GfxstreamAvdOptions,
) -> Result<(Command, u16), String> {
    ensure_high_perf_gpu_preference(emulator_exe);

    let sdk_root = valkyr_data_dir().join("sdk");
    let avd_home = valkyr_data_dir().join("avd");
    let flavor_tag = opts.flavor.sdk_tag();
    let base_avd = match opts.flavor {
        ImageFlavor::PlayStore => format!("valkyr_api{}_playstore", opts.api_level),
    };
    let avd_name = if opts.instance_slot <= 1 {
        base_avd.clone()
    } else {
        format!("{base_avd}_i{}", opts.instance_slot)
    };
    let avd_dir = avd_home.join(format!("{avd_name}.avd"));

    // Seamlessly migrate legacy `droidvm_api*` AVD folders so existing Play Store logins & games stay intact.
    if opts.instance_slot <= 1 && !avd_dir.exists() {
        let legacy_name = match opts.flavor {
            ImageFlavor::PlayStore => format!("droidvm_api{}_playstore", opts.api_level),
        };
        let legacy_dir = avd_home.join(format!("{legacy_name}.avd"));
        let legacy_ini = avd_home.join(format!("{legacy_name}.ini"));
        if legacy_dir.exists() {
            let _ = fs::rename(&legacy_dir, &avd_dir);
            let _ = fs::remove_file(&legacy_ini);
        }
    }

    let sysimg_rel = format!("system-images\\android-{}\\{flavor_tag}\\x86_64", opts.api_level);
    let sysimg_link = sdk_root.join(&sysimg_rel);

    fs::create_dir_all(&avd_dir)
        .map_err(|e| format!("Failed to create AVD dir {}: {e}", avd_dir.display()))?;
    fs::create_dir_all(
        sdk_root
            .join("platforms")
            .join(format!("android-{}", opts.api_level)),
    )
    .map_err(|e| format!("Failed to create SDK platforms dir: {e}"))?;
    fs::create_dir_all(sdk_root.join("platform-tools"))
        .map_err(|e| format!("Failed to create SDK platform-tools dir: {e}"))?;
    if let Some(parent) = sysimg_link.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create system-images parent dir: {e}"))?;
    }

    // Replace broken/stale NTFS junctions (e.g. after migrating DroidVM -> Valkyr).
    // Note: `Path::exists()` returns `false` on broken junctions, so use `symlink_metadata`!
    ensure_junction(&sysimg_link, &installed.dir)?;

    if let Some(emu_dir) = emulator_exe.parent() {
        let emu_link = sdk_root.join("emulator");
        let _ = ensure_junction(&emu_link, emu_dir);
    }

    let playstore_enabled = opts.flavor == ImageFlavor::PlayStore;
    let data_mb = if opts.gaming || playstore_enabled {
        8192
    } else {
        2048
    };
    let orientation = if opts.width > opts.height {
        "landscape"
    } else {
        "portrait"
    };
    // Set native framebuffer dimensions directly to match the chosen orientation (e.g. 1920x1080
    // for Landscape, 1080x1920 for Portrait) and pass `-skin WxH` + lowercase
    // `hw.initialOrientation` so Google's emulator opens directly in true Landscape (including
    // Home Screen & Play Store) instead of falling back to a portrait phone window.
    let lcd_w = opts.width;
    let lcd_h = opts.height;
    let lcd_dpi = recommended_lcd_density(lcd_w, lcd_h);
    let skin_spec = format!("{lcd_w}x{lcd_h}");
    let tag_display = match opts.flavor {
        ImageFlavor::PlayStore => "Google Play",
    };

    let dp = opts.device_profile;

    // Detect if VM hardware configuration (resolution, orientation, vCPUs, RAM, FPS, or spoofed
    // phone profile) changed since the last launch of this AVD, or if the saved Quick-Boot
    // snapshot is dirty/corrupted (e.g., force-killed mid-save or empty GPU `textures.bin`).
    // In either case, clear only `snapshots/default_boot` (preserving `userdata-qemu.img`, apps,
    // and Play Store logins) and cold-boot once so a healthy matching snapshot is saved.
    let vm_sig = format!(
        "{skin_spec}|{}|{}|{}|{}|mk1",
        opts.cpus,
        opts.ram_mb,
        opts.fps.clamp(30, 240),
        dp.slug()
    );
    let sig_marker = avd_dir.join(".valkyr_vm_sig");
    let prev_sig = fs::read_to_string(&sig_marker).ok();
    let vm_sig_changed = prev_sig.as_deref().map(str::trim) != Some(vm_sig.as_str());
    let _ = fs::write(&sig_marker, &vm_sig);
    let snapshot_corrupt = !opts.cold_boot && is_quickboot_snapshot_corrupt(&avd_dir);

    let ini_path = avd_home.join(format!("{avd_name}.ini"));
    let ini_body = format!(
        "avd.ini.encoding=UTF-8\n\
         path={}\n\
         path.rel=avd/{avd_name}.avd\n\
         target=android-{}\n",
        avd_dir.display(),
        opts.api_level
    );
    fs::write(&ini_path, ini_body)
        .map_err(|e| format!("Failed to write {}: {e}", ini_path.display()))?;

    let cfg_path = avd_dir.join("config.ini");
    // Strip unused emulated phone peripherals (cameras, mic, GPS, environmental sensors)
    // and double ART/Dalvik heap to 1024 MB to eliminate micro-stutters in Unity/ARM64 games!
    let cfg_body = format!(
        "AvdId={avd_name}\n\
         PlayStore.enabled={playstore_enabled}\n\
         abi.type=x86_64\n\
         avd.ini.displayname=Valkyr {} · API {} #{}\n\
         avd.ini.encoding=UTF-8\n\
         disk.dataPartition.size={data_mb}M\n\
         fastboot.forceColdBoot=no\n\
         hw.accelerometer=yes\n\
         hw.arc=false\n\
         hw.audioInput=no\n\
         hw.battery=yes\n\
         hw.camera.back=none\n\
         hw.camera.front=none\n\
         hw.cpu.arch=x86_64\n\
         hw.cpu.ncore={}\n\
         hw.dPad=no\n\
         hw.device.manufacturer={}\n\
         hw.device.name={}\n\
         hw.gps=no\n\
         hw.gpu.enabled=yes\n\
         hw.gpu.mode=host\n\
         hw.initialOrientation={orientation}\n\
         hw.keyboard=yes\n\
         hw.lcd.density={lcd_dpi}\n\
         hw.lcd.height={lcd_h}\n\
         hw.lcd.vsync={}\n\
         hw.lcd.width={lcd_w}\n\
         hw.mainKeys=yes\n\
         hw.ramSize={}\n\
         hw.sdCard=yes\n\
         hw.sensors.light=no\n\
         hw.sensors.magnetic_field=no\n\
         hw.sensors.orientation=yes\n\
         hw.sensors.pressure=no\n\
         hw.sensors.proximity=no\n\
         hw.trackBall=no\n\
         image.sysdir.1={sysimg_rel}\\\n\
         runtime.network.latency=none\n\
         runtime.network.speed=full\n\
         showDeviceFrame=no\n\
         skin.dynamic=yes\n\
         skin.name={skin_spec}\n\
         skin.path=_no_skin\n\
         tag.display={tag_display}\n\
         tag.id={flavor_tag}\n\
         vm.heapSize=1024\n",
        dp.friendly_name(),
        opts.api_level,
        opts.instance_slot.max(1),
        opts.cpus,
        dp.manufacturer(),
        dp.device_code(),
        opts.fps.clamp(30, 240),
        opts.ram_mb
    );
    fs::write(&cfg_path, cfg_body)
        .map_err(|e| format!("Failed to write {}: {e}", cfg_path.display()))?;

    let console_port = if opts.adb_port > 5554 && opts.adb_port % 2 == 1 {
        opts.adb_port - 1
    } else {
        5554
    };

    // Finalize any staged Magisk ramdisk swap / unroot restore and check if a one-shot
    // Cold Boot is needed for this AVD so Quick-Boot snapshots don't skip the updated ramdisk.img.
    let magisk_force_cold = crate::magisk::prepare_before_launch(&installed.dir, &avd_dir);

    let mut cmd = Command::new(emulator_exe);
    // Above-normal process priority keeps guest vCPUs scheduled on high-clock P-cores,
    // while CREATE_NO_WINDOW hides the raw terminal window (Valkyr streams it in its toggleable Console).
    cmd.creation_flags(ABOVE_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW)
        .env("ANDROID_SDK_ROOT", &sdk_root)
        .env("ANDROID_HOME", &sdk_root)
        .env("ANDROID_AVD_HOME", &avd_home)
        .args([
            "-avd",
            &avd_name,
            "-skin",
            &skin_spec,
            "-accel",
            "on",
            "-gpu",
            "host",
            "-memory",
            &opts.ram_mb.to_string(),
            "-cores",
            &opts.cpus.to_string(),
            "-port",
            &console_port.to_string(),
            "-feature",
            "Vulkan,GLDirectMem,VulkanQueueSubmitWithCommands,FastSnapshotV1",
            "-no-boot-anim",
            "-no-metrics",
            "-prop",
            &format!("ro.product.model={}", dp.model().replace(' ', "_")),
            "-prop",
            &format!("ro.product.manufacturer={}", dp.manufacturer()),
            "-prop",
            &format!("ro.product.brand={}", dp.brand()),
            "-prop",
            &format!("ro.product.device={}", dp.device_code()),
            "-prop",
            &format!("ro.product.name={}", dp.product_name()),
            "-prop",
            &format!("persist.sys.device_name={}", dp.friendly_name().replace(' ', "_")),
            "-prop",
            "qemu.hw.mainkeys=1",
        ]);
    if opts.cold_boot {
        cmd.args(["-no-snapshot-load", "-no-snapshot-save"]);
    } else if magisk_force_cold || vm_sig_changed || snapshot_corrupt {
        // Remove stale/corrupt `default_boot` snapshot (never touches userdata/apps) and cold-boot
        // once so the emulator boots cleanly and saves a fresh, matching Quick-Boot snapshot.
        let _ = fs::remove_dir_all(avd_dir.join("snapshots").join("default_boot"));
        cmd.arg("-no-snapshot-load");
    }
    if opts.headless {
        cmd.args(["-no-window", "-no-audio"]);
    }
    Ok((cmd, console_port))
}

/// Detect a corrupted or incomplete Quick-Boot `default_boot` snapshot that would hang on a black
/// screen on restore:
/// - `ram.img.dirty` left behind by a crash or force-kill during load/save
/// - missing or empty `snapshot.pb`
/// - `textures.bin` <= 64 bytes (empty GPU texture table saved from an uninitialized/black session)
pub fn is_quickboot_snapshot_corrupt(avd_dir: &Path) -> bool {
    let snap_dir = avd_dir.join("snapshots").join("default_boot");
    if !snap_dir.is_dir() {
        return false;
    }
    if snap_dir.join("ram.img.dirty").exists() {
        return true;
    }
    let pb_len = fs::metadata(snap_dir.join("snapshot.pb"))
        .map(|m| m.len())
        .unwrap_or(0);
    if pb_len == 0 {
        return true;
    }
    if let Ok(tex_meta) = fs::metadata(snap_dir.join("textures.bin"))
        && tex_meta.len() <= 64
    {
        return true;
    }
    false
}

/// Choose a crisp, proportional Android LCD density (`hw.lcd.density`) for any display size
/// (based on the shorter edge so Landscape and Portrait orientations scale identically):
/// - <= 1080p (720p / 900p / 1080p) -> 320 dpi
/// - <= 1440p (QHD 2560x1440)       -> 420 dpi
/// - >  1440p (4K UHD 3840x2160)    -> 560 dpi
pub fn recommended_lcd_density(width: u32, height: u32) -> u32 {
    let short_edge = width.min(height);
    if short_edge <= 1080 {
        320
    } else if short_edge <= 1440 {
        420
    } else {
        560
    }
}

fn ensure_junction(link: &Path, target: &Path) -> Result<(), String> {
    if fs::symlink_metadata(link).is_ok() {
        // Keep intact junctions that already point to the right target; remove broken or stale ones.
        let valid_same = fs::read_dir(link).is_ok()
            && fs::canonicalize(link).ok() == fs::canonicalize(target).ok();
        if valid_same {
            return Ok(());
        }
        let _ = fs::remove_dir(link);
        if fs::symlink_metadata(link).is_ok() {
            let _ = Command::new("cmd.exe")
                .creation_flags(CREATE_NO_WINDOW)
                .args(["/C", "rmdir", &link.to_string_lossy()])
                .status();
        }
    }
    let status = Command::new("cmd.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "/C",
            "mklink",
            "/J",
            &link.to_string_lossy(),
            &target.to_string_lossy(),
        ])
        .status()
        .map_err(|e| format!("mklink /J failed: {e}"))?;
    if !status.success() {
        return Err(format!(
            "Failed to create junction {} -> {} ({status})",
            link.display(),
            target.display()
        ));
    }
    Ok(())
}

/// Build the optimal low-latency WHPX + VirtIO command line for launching via `crosvm` / QEMU.
pub fn build_android_launch_command(
    backend: &DetectedBackend,
    kernel: &Path,
    initrd: Option<&Path>,
    system_img: &Path,
    ram_mb: usize,
    cpus: u32,
    adb_port: u16,
) -> Command {
    let mut cmd = Command::new(&backend.path);
    match backend.kind {
        ExternalVmm::GfxstreamEmulator => {
            cmd.args(["-accel", "on", "-gpu", "host"]);
        }
        ExternalVmm::Crosvm => {
            cmd.args([
                "run",
                "--hypervisor",
                "whpx",
                "--cpus",
                &cpus.to_string(),
                "--mem",
                &ram_mb.to_string(),
                "--gpu",
                "backend=gfxstream,context-types=gfxstream-vulkan:gfxstream-gles",
                "--block",
                &format!("path={},ro", system_img.display()),
                "--params",
                "console=ttyS0 androidboot.hardware=cutf_cvm androidboot.hardware.vulkan=ranchu androidboot.hardware.egl=angle",
            ]);
            if let Some(rd) = initrd {
                cmd.args(["--initrd", &rd.to_string_lossy()]);
            }
            cmd.arg(kernel);
        }
        ExternalVmm::QemuWhpx => {
            cmd.args([
                "-accel",
                "whpx",
                "-cpu",
                "host",
                "-smp",
                &cpus.to_string(),
                "-m",
                &format!("{ram_mb}M"),
                "-device",
                "virtio-vga-gl",
                "-display",
                "sdl,gl=on",
                "-device",
                "virtio-keyboard-pci",
                "-device",
                "virtio-tablet-pci",
                "-drive",
                &format!(
                    "file={},if=virtio,format=raw,aio=threads",
                    system_img.display()
                ),
                "-netdev",
                &format!("user,id=net0,hostfwd=tcp:127.0.0.1:{adb_port}-:5555"),
                "-device",
                "virtio-net-pci,netdev=net0",
                "-kernel",
                &kernel.to_string_lossy(),
                "-append",
                "console=ttyS0 androidboot.hardware=ranchu",
            ]);
            if let Some(rd) = initrd {
                cmd.args(["-initrd", &rd.to_string_lossy()]);
            }
        }
    }
    cmd
}
