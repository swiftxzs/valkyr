#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Valkyr — High-performance Windows Android gaming emulator & WHPX hypervisor in pure Rust.
//!
//! Architecture:
//! - Hardware virtualization via Windows Hypervisor Platform (`WHPX` / `WinHvPlatform.dll`)
//!   with SMP multi-vCPU, in-hypervisor XApic, IOAPIC (`0xFEC0_0000`), Dual 8259 PIC,
//!   ACPI 2.0+ tables (RSDP/XSDT/FADT/MADT/DSDT), and `WinHvEmulation.dll` emulation
//! - Spec-compliant Split VirtIO-MMIO v2 devices (`virtio-blk`, `virtio-gpu` 2D/3D
//!   `virgl`/`gfxstream`, `virtio-input`, `virtio-console`) + 16550A COM1 UART
//! - Linux/Android GKI x86_64 `bzImage` loader + built-in 64-bit WHPX hardware demo
//! - Interactive native Win32 + Direct3D 11 DXGI Flip-Model studio frontend
//! - Official Google Play Store + ARM64 Android 11–16 `x86_64` image catalog/downloader + ADB integration

mod acpi;
mod adb;
mod android;
mod boot;
mod display;
mod gfxstream;
mod images;
mod irq;
mod keymapper;
mod launcher;
mod magisk;
mod memory;
mod overlay;
mod pc_devices;
mod pci;
mod serial;
mod taskbar;
mod updater;
mod virtio;
mod vmm;
mod whpx;

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use virtio::input::SharedInput;
use vmm::{SharedFramebuffer, VmConfig, VmTelemetry, WhpxVm, default_linux_cmdline};

fn print_help() {
    println!(
        "Valkyr v{} — Pure-Rust Windows WHPX + Vulkan Android Emulator\n\
         \n\
         USAGE:\n\
           valkyr                      Open the Valkyr Android Emulator GUI\n\
           valkyr [OPTIONS]\n\
         \n\
         OPTIONS:\n\
           -V, --version               Show Valkyr app version\n\
           --check-update              Check GitHub Releases for a newer Valkyr version\n\
           --launcher                  Explicitly open the Valkyr Launcher GUI\n\
           --demo-window               Open built-in WHPX + Direct3D 11 DXGI Flip-Model hardware demo\n\
           --probe                     Check WHPX, XApic, GPU/Vulkan/gfxstream, ADB, and Android images\n\
           --list-android              Fetch official Android 11–16 x86_64 image catalog (add --clean for No Play Store)\n\
           --download-android <30..36> Download & extract official Android 11–16 x86_64 image (use --clean for No Play Store)\n\
           --remove-android <30..36>   Delete an unused downloaded Android 11–16 image to free disk space (use --clean for Clean ROM)\n\
           --install-gpu-runtime       Download official Windows WHPX + gfxstream Vulkan/ANGLE 3D runtime\n\
           --android <30..36>          Boot an installed Android 11–16 x86_64 image\n\
           --flavor <playstore|clean>  ROM flavor: 'playstore' (default) or 'clean' (google_apis, no Play Store + ARM64 + adb root)\n\
           --clean                     Shorthand for --flavor clean (official google_apis, no Play Store + ARM64 + userdebug)\n\
           --gpu-3d                    Use full Vulkan gfxstream 3D Home Screen runtime (with --android)\n\
           --gaming                    Gaming preset: Play Store + ARM64, 4 GB RAM, 6 vCPUs, 120 FPS, 1600×900, keymapper ON\n\
           --debloat                   Optimize a running Android instance for gaming (disables ~30 bloat apps + 0x animations)\n\
           --restore-bloat             Re-enable default Android apps & 1.0x animations on a running instance\n\
           --root-magisk <30..36>      1-click Magisk v31.1 root for an installed Android 11–16 image (reversible)\n\
           --unroot <30..36>           Restore stock unrooted ramdisk.img for an installed Android 11–16 image\n\
           --fps <60|120>              Display VSync refresh rate for --android --gpu-3d (default: 120 in gaming, 60 otherwise)\n\
           --cold-boot                 Skip Quick-Boot snapshot load/save for a clean cold boot\n\
           --device <rog8|s24u|redmagic9|oneplus12|pixel8>  Phone model spoof profile (default: rog8)\n\
           --input-mode <joystick|manual|external>  Initial input mode (F8 cycles live in-game)\n\
           --no-hud                    Start with transparent in-game HUD overlay hidden (F10 toggles)\n\
           --keymap <fps|moba|action|PATH>  Keymap profile for Joystick mode (F9 hot-reload)\n\
           --pure-rust                 Force Valkyr's built-in pure-Rust WHPX VMM (with --android)\n\
           --headless                  Run WHPX guest headless (serial console / benchmark mode)\n\
           --timeout-secs <N>          Stop headless Linux/Android guest cleanly after N seconds\n\
           --frames <N>                Stop built-in WHPX guest after N rendered frames (0 = continuous)\n\
           --ram-mb <MB>               Guest RAM in MiB (default: 128 for demo, 1024+ for Android)\n\
           --vcpus <N>                 Virtual CPU count (default: 2)\n\
           --width <PX>                Framebuffer width (default: 960)\n\
           --height <PX>               Framebuffer height (default: 540)\n\
           --kernel <PATH>             Boot an x86_64 Linux/Android GKI bzImage directly on WHPX\n\
           --initrd <PATH>             Optional initramfs/ramdisk for --kernel\n\
           --disk <PATH>               Attach a raw disk image to VirtIO-BLK 0\n\
           --cmdline <STR>             Override Linux kernel command line\n\
           --adb-port <PORT>           Host TCP port bridged to guest adbd via VirtIO-Vsock (default: 5555)\n\
           --apk <PATH>                Install an APK via discovered adb.exe\n\
           -h, --help                  Show this help",
        env!("CARGO_PKG_VERSION")
    );
}

fn run_probe() -> Result<(), String> {
    let whpx_ok = whpx::is_whpx_present()?;
    let feats = whpx::whpx_features_raw().unwrap_or(0);
    let xapic_ok = whpx::Partition::new(1)
        .map(|p| p.xapic_enabled())
        .unwrap_or(false);
    let gpu = gfxstream::probe_host_gpu();

    println!("WHPX HypervisorPresent : {whpx_ok}");
    println!("WHPX Features Bitmask  : {feats:#018x}");
    println!("WHPX In-Kernel XApic   : {xapic_ok}");
    println!(
        "Host GPU (DXGI)        : {} ({} MiB VRAM)",
        gpu.adapter_name, gpu.dedicated_vram_mb
    );
    match gpu.vulkan_version {
        Some((maj, min, pat)) => println!("Host Vulkan Runtime    : {maj}.{min}.{pat} (vulkan-1.dll)"),
        None => println!("Host Vulkan Runtime    : not found"),
    }
    match gpu.gfxstream_dll {
        Some(dll) => println!("Native 3D Bridge DLL   : {dll}"),
        None => println!("Native 3D Bridge DLL   : built-in VirtIO-GPU 2D/3D + D3D11 scanout"),
    }
    match adb::find_adb() {
        Some(p) => println!("ADB                    : {}", p.display()),
        None => println!("ADB                    : not found"),
    }
    match android::detect_external_vmm() {
        Some(b) => println!("External 3D VMM        : {:?} ({})", b.kind, b.path.display()),
        None => println!("External 3D VMM        : none (using built-in Rust WHPX VMM)"),
    }
    for flavor in [images::ImageFlavor::PlayStore, images::ImageFlavor::GoogleApis] {
        let tag = match flavor {
            images::ImageFlavor::PlayStore => "PS   ",
            images::ImageFlavor::GoogleApis => "Clean",
        };
        for api in [30u32, 32, 33, 34, 35, 36] {
            if let Some(img) = images::find_installed_image_flavor(api, flavor) {
                println!("Installed Android {api} {tag}: {}", img.dir.display());
            }
        }
    }
    Ok(())
}

static CLI_CTRL_PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
static CLI_CTRL_HIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe extern "system" fn cli_ctrl_handler(_ctrl_type: u32) -> windows_core::BOOL {
    CLI_CTRL_HIT.store(true, Ordering::Release);
    let port = CLI_CTRL_PORT.load(Ordering::Acquire);
    if port != 0
        && let Some(adb_exe) = adb::find_adb()
    {
        let serial = format!("emulator-{port}");
        let _ = std::process::Command::new(&adb_exe)
            .args(["-s", &serial, "emu", "kill"])
            .output();
    }
    windows_core::BOOL(1)
}

fn main() {
    // Unify Valkyr Launcher and all child Android Emulator windows under one Windows taskbar icon.
    taskbar::init_process_aumid();

    // Enable Per-Monitor DPI Awareness v2 for both GUI and CLI modes so overlay & cursor coordinates
    // match Qt6 `emulator.exe` identically on 125%/150%/200% Windows scaling!
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    // Release builds use `windows_subsystem = "windows"` so double-clicking `valkyr.exe`
    // opens the GUI with zero black console window. Only attach to a parent console for real
    // CLI invocations when stdout isn't already redirected to a file/pipe.
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    let is_gui_launch = cli_args.is_empty()
        || (cli_args.len() == 1 && cli_args[0] == "--launcher");
    let mut has_console = cfg!(debug_assertions);
    if !is_gui_launch {
        use windows::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
        use windows::Win32::System::Console::{AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};
        unsafe {
            let need_attach = GetStdHandle(STD_OUTPUT_HANDLE)
                .map(|h| GetFileType(h) == FILE_TYPE_UNKNOWN)
                .unwrap_or(true);
            if need_attach {
                has_console = AttachConsole(u32::MAX).is_ok();
            } else {
                has_console = true;
            }
        }
    }
    if let Err(e) = real_main() {
        if has_console {
            eprintln!("valkyr error: {e}");
        } else {
            use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
            let title: Vec<u16> = "Valkyr Error\0".encode_utf16().collect();
            let body: Vec<u16> = format!("{e}\0").encode_utf16().collect();
            unsafe {
                MessageBoxW(
                    None,
                    windows_core::PCWSTR(body.as_ptr()),
                    windows_core::PCWSTR(title.as_ptr()),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
        std::process::exit(1);
    }
}

fn real_main() -> Result<(), String> {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.is_empty() {
        return launcher::run_launcher();
    }
    let mut args = raw_args.into_iter();
    let mut cfg = VmConfig::default();
    let mut headless = false;
    let mut open_launcher = false;
    let mut check_update = false;
    let mut _demo_window = false;
    let mut probe = false;
    let mut list_android = false;
    let mut install_gpu_rt = false;
    let mut force_gpu_3d = false;
    let mut force_pure_rust = false;
    let mut gaming = false;
    let mut cold_boot = false;
    let mut do_debloat = false;
    let mut do_restore_bloat = false;
    let mut root_magisk_api: Option<u32> = None;
    let mut unroot_api: Option<u32> = None;
    let mut fps_opt: Option<u32> = None;
    let mut selected_flavor = images::ImageFlavor::PlayStore;
    let mut device_profile = android::DeviceProfile::RogPhone8;
    let mut input_mode_opt: Option<keymapper::InputMode> = None;
    let mut hud_on = true;
    let mut keymap_spec: Option<String> = None;
    let mut width_set = false;
    let mut height_set = false;
    let mut ram_set = false;
    let mut vcpus_set = false;
    let mut adb_port_set = false;
    let mut download_api: Option<u32> = None;
    let mut remove_api: Option<u32> = None;
    let mut boot_api: Option<u32> = None;
    let mut apk: Option<PathBuf> = None;
    let mut custom_cmdline: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            "-V" | "--version" => {
                println!("Valkyr v{}", updater::CURRENT_VERSION);
                return Ok(());
            }
            "--check-update" => check_update = true,
            "--launcher" => open_launcher = true,
            "--demo-window" => _demo_window = true,
            "--probe" => probe = true,
            "--list-android" => list_android = true,
            "--install-gpu-runtime" => install_gpu_rt = true,
            "--gpu-3d" => force_gpu_3d = true,
            "--playstore" => selected_flavor = images::ImageFlavor::PlayStore,
            "--clean" => selected_flavor = images::ImageFlavor::GoogleApis,
            "--flavor" => {
                let v = args
                    .next()
                    .ok_or("--flavor requires 'playstore' or 'clean'")?;
                selected_flavor = images::ImageFlavor::parse_str(&v).ok_or_else(|| {
                    format!("Unknown --flavor '{v}' (use: playstore | clean)")
                })?;
            }
            "--cold-boot" => cold_boot = true,
            "--debloat" => do_debloat = true,
            "--restore-bloat" => do_restore_bloat = true,
            "--root-magisk" => {
                let v = args
                    .next()
                    .ok_or("--root-magisk requires API level (30..36)")?;
                root_magisk_api = Some(v.parse().map_err(|_| "invalid API level")?);
            }
            "--unroot" => {
                let v = args
                    .next()
                    .ok_or("--unroot requires API level (30..36)")?;
                unroot_api = Some(v.parse().map_err(|_| "invalid API level")?);
            }
            "--fps" => {
                let v = args.next().ok_or("--fps requires a number (e.g. 60 or 120)")?;
                fps_opt = Some(v.parse().map_err(|_| "invalid --fps value")?);
            }
            "--gaming" => {
                gaming = true;
                force_gpu_3d = true;
            }
            "--device" => {
                let v = args
                    .next()
                    .ok_or("--device requires rog8, s24u, redmagic9, oneplus12, or pixel8")?;
                device_profile = android::DeviceProfile::parse_str(&v).ok_or(
                    "invalid --device (expected rog8, s24u, redmagic9, oneplus12, or pixel8)",
                )?;
            }
            "--no-hud" => hud_on = false,
            "--input-mode" => {
                let v = args
                    .next()
                    .ok_or("--input-mode requires joystick, manual, or external")?;
                input_mode_opt = Some(
                    keymapper::InputMode::parse_str(&v)
                        .ok_or("invalid --input-mode (expected joystick, manual, or external)")?,
                );
            }
            "--keymap" => {
                keymap_spec = Some(
                    args.next()
                        .ok_or("--keymap requires fps, moba, action, or a .cfg file path")?,
                );
            }
            "--pure-rust" => force_pure_rust = true,
            "--download-android" => {
                let v = args
                    .next()
                    .ok_or("--download-android requires API level (30..36)")?;
                download_api = Some(v.parse().map_err(|_| "invalid API level")?);
            }
            "--remove-android" => {
                let v = args
                    .next()
                    .ok_or("--remove-android requires API level (30..36)")?;
                remove_api = Some(v.parse().map_err(|_| "invalid API level")?);
            }
            "--android" => {
                let v = args
                    .next()
                    .ok_or("--android requires API level (34 or 35)")?;
                boot_api = Some(v.parse().map_err(|_| "invalid API level")?);
            }
            "--headless" => headless = true,
            "--timeout-secs" => {
                let v = args
                    .next()
                    .ok_or("--timeout-secs requires a number")?;
                cfg.timeout_secs = v.parse().map_err(|_| "invalid --timeout-secs value")?;
            }
            "--frames" => {
                let v = args.next().ok_or("--frames requires a number")?;
                cfg.max_frames = v.parse().map_err(|_| "invalid --frames value")?;
            }
            "--ram-mb" => {
                let v = args.next().ok_or("--ram-mb requires a number")?;
                cfg.ram_mb = v.parse().map_err(|_| "invalid --ram-mb value")?;
                ram_set = true;
            }
            "--vcpus" => {
                let v = args.next().ok_or("--vcpus requires a number")?;
                cfg.vcpus = v.parse().map_err(|_| "invalid --vcpus value")?;
                vcpus_set = true;
            }
            "--width" => {
                let v = args.next().ok_or("--width requires a number")?;
                cfg.width = v.parse().map_err(|_| "invalid --width value")?;
                width_set = true;
            }
            "--height" => {
                let v = args.next().ok_or("--height requires a number")?;
                cfg.height = v.parse().map_err(|_| "invalid --height value")?;
                height_set = true;
            }
            "--kernel" => {
                cfg.kernel_path = Some(PathBuf::from(
                    args.next().ok_or("--kernel requires a path")?,
                ));
            }
            "--initrd" => {
                cfg.initrd_path = Some(PathBuf::from(
                    args.next().ok_or("--initrd requires a path")?,
                ));
            }
            "--disk" => {
                cfg.disk_path = Some(PathBuf::from(
                    args.next().ok_or("--disk requires a path")?,
                ));
            }
            "--cmdline" => {
                custom_cmdline = Some(args.next().ok_or("--cmdline requires a string")?);
            }
            "--adb-port" => {
                let v = args.next().ok_or("--adb-port requires a port number")?;
                cfg.adb_port = v.parse().map_err(|_| "invalid --adb-port value")?;
                adb_port_set = true;
            }
            "--apk" => {
                apk = Some(PathBuf::from(args.next().ok_or("--apk requires a path")?));
            }
            other => return Err(format!("Unknown argument: {other}")),
        }
    }

    if open_launcher {
        return launcher::run_launcher();
    }

    if check_update {
        let chk = updater::check_for_updates()?;
        if chk.is_newer {
            println!(
                "Update available: Valkyr v{} (installed: v{})\n  Release: {}",
                chk.latest.version, chk.current, chk.latest.html_url
            );
        } else {
            println!("Valkyr v{} is up to date.", chk.current);
        }
        return Ok(());
    }

    if probe {
        return run_probe();
    }

    if list_android {
        println!(
            "Official {} (libndk_translation) x86_64 Images (Android 11–16):",
            selected_flavor.label()
        );
        for e in images::fetch_catalog(selected_flavor)? {
            println!(
                "  API {:<2} | {:<40} | {:>7.1} MiB | {}",
                e.api_level,
                e.display_name,
                e.size_mib(),
                e.zip_filename
            );
        }
        let flag = if selected_flavor == images::ImageFlavor::GoogleApis {
            " --clean"
        } else {
            ""
        };
        println!(
            "\nRecommended for mobile gaming:\n  valkyr --download-android 34{flag}\n  valkyr --android 34{flag} --gaming"
        );
        return Ok(());
    }

    if install_gpu_rt {
        let exe = images::install_gpu_runtime()?;
        println!(
            "Installed official Google Android Emulator (WHPX + Vulkan):\n  Binary : {}\n\nLaunch Android 14 Gaming Mode with:\n  valkyr --android 34 --gaming",
            exe.display()
        );
        return Ok(());
    }

    if let Some(api) = remove_api {
        let flavor = selected_flavor;
        if adb::find_running_emulator_for_api(api).is_some() {
            return Err(format!(
                "Cannot remove Android API {api} ({}) while an emulator for API {api} is running.",
                flavor.short_label()
            ));
        }
        let freed = images::remove_installed_image(api, flavor)?;
        println!(
            "Removed Android API {api} [{}] (freed {:.2} GiB).",
            flavor.label(),
            freed as f64 / (1024.0 * 1024.0 * 1024.0)
        );
        return Ok(());
    }

    if let Some(api) = download_api {
        let flavor = selected_flavor;
        let installed = images::download_and_extract(api, flavor)?;
        println!(
            "Installed Android API {api} [{}]:\n  Kernel : {}\n  System : {}",
            flavor.label(),
            installed.kernel.display(),
            installed.system_img.display()
        );
        return Ok(());
    }

    // Validate numeric CLI bounds before acting on any flag.
    if width_set && !(320..=7680).contains(&cfg.width) {
        return Err(format!("Invalid --width {} (expected 320..=7680)", cfg.width));
    }
    if height_set && !(240..=4320).contains(&cfg.height) {
        return Err(format!("Invalid --height {} (expected 240..=4320)", cfg.height));
    }
    if ram_set && !(64..=65536).contains(&cfg.ram_mb) {
        return Err(format!("Invalid --ram-mb {} (expected 64..=65536)", cfg.ram_mb));
    }
    if vcpus_set && !(1..=64).contains(&cfg.vcpus) {
        return Err(format!("Invalid --vcpus {} (expected 1..=64)", cfg.vcpus));
    }
    if let Some(f) = fps_opt
        && !(30..=240).contains(&f)
    {
        return Err(format!("Invalid --fps {f} (expected 30..=240)"));
    }

    let explicit_serial = if adb_port_set {
        let cport = android::normalize_emulator_console_port(cfg.adb_port)?;
        Some(format!("emulator-{cport}"))
    } else {
        None
    };

    if do_debloat {
        let rep = adb::optimize_for_gaming(explicit_serial.as_deref())?;
        println!(
            "Gaming optimization complete: disabled {}/{} bloat packages, animations=0x, stay-awake=ON (RAM available: {:?} MiB -> {:?} MiB)",
            rep.modified_count,
            rep.total_checked,
            rep.ram_avail_before_mb,
            rep.ram_avail_after_mb
        );
        return Ok(());
    }

    if do_restore_bloat {
        let rep = adb::restore_default_apps(explicit_serial.as_deref())?;
        println!(
            "Restored {}/{} default Android packages and 1.0x UI animations.",
            rep.modified_count, rep.total_checked
        );
        return Ok(());
    }

    if let Some(api) = root_magisk_api {
        let flavor = selected_flavor;
        let installed = images::find_installed_image_flavor(api, flavor).ok_or_else(|| {
            let flag = if flavor == images::ImageFlavor::GoogleApis {
                " --clean"
            } else {
                ""
            };
            format!(
                "Android API {api} ({}) is not downloaded yet. Run: valkyr --download-android {api}{flag}",
                flavor.short_label()
            )
        })?;
        // Only target a running emulator whose guest SDK matches `api` (never patch/install on wrong API!).
        let running = adb::find_running_emulator_for_api(api);
        let msg = magisk::root_image_with_magisk(
            &installed,
            api,
            flavor,
            running.as_deref(),
            |phase, _, _| {
                println!("  {phase}");
            },
        )?;
        println!("{msg}");
        return Ok(());
    }

    if let Some(api) = unroot_api {
        let flavor = selected_flavor;
        let installed = images::find_installed_image_flavor(api, flavor).ok_or_else(|| {
            format!(
                "Android API {api} ({}) is not downloaded yet.",
                flavor.short_label()
            )
        })?;
        let running = adb::find_running_emulator_for_api(api);
        let msg = magisk::unroot_image(&installed, api, flavor, running.as_deref())?;
        println!("{msg}");
        return Ok(());
    }

    if let Some(apk_path) = apk
        && boot_api.is_none()
    {
        let out = adb::install_apk(&apk_path, explicit_serial.as_deref())?;
        println!("{out}");
        return Ok(());
    }

    let mut mode_label = String::from("WHPX + DXGI Flip-Model");

    if let Some(api) = boot_api {
        let flavor = selected_flavor;
        let installed = images::find_installed_image_flavor(api, flavor).ok_or_else(|| {
            let flag = if flavor == images::ImageFlavor::GoogleApis {
                " --clean"
            } else {
                ""
            };
            format!(
                "Android API {api} ({}) image is not downloaded yet.\nRun: valkyr --download-android {api}{flag}",
                flavor.label()
            )
        })?;

        let use_external = if force_pure_rust {
            false
        } else if force_gpu_3d {
            true
        } else {
            !headless && android::detect_external_vmm().is_some()
        };
        if use_external {
            let ext = android::detect_external_vmm().ok_or_else(|| {
                "Google Android Emulator runtime not installed yet. Run: valkyr --install-gpu-runtime".to_string()
            })?;
            let ram_mb = if ram_set {
                cfg.ram_mb
            } else if gaming {
                4096
            } else {
                cfg.ram_mb.max(2048)
            };
            let cpus = if vcpus_set {
                cfg.vcpus
            } else if gaming {
                6
            } else {
                cfg.vcpus.max(4)
            };
            let width = if width_set {
                cfg.width
            } else if gaming {
                1600
            } else {
                720
            };
            let height = if height_set {
                cfg.height
            } else if gaming {
                900
            } else {
                1280
            };
            let fps = fps_opt.unwrap_or(if gaming { 120 } else { 60 });
            println!(
                "Launching Android API {api} [{}] via {:?} (WHPX {} vCPUs, {} MiB RAM, {} FPS, {}×{}, host Vulkan GPU)...",
                flavor.label(),
                ext.kind,
                cpus,
                ram_mb,
                fps,
                width,
                height
            );
            let desired_cport = android::normalize_emulator_console_port(cfg.adb_port)?;
            let instance_slot = ((desired_cport.saturating_sub(5554)) / 2) as u32 + 1;
            let (mut cmd, console_port) = match ext.kind {
                android::ExternalVmm::GfxstreamEmulator => android::build_gfxstream_avd_command(
                    &ext.path,
                    &installed,
                    &android::GfxstreamAvdOptions {
                        api_level: api,
                        flavor,
                        ram_mb,
                        cpus,
                        width,
                        height,
                        fps,
                        headless,
                        gaming,
                        cold_boot,
                        adb_port: cfg.adb_port,
                        instance_slot,
                        device_profile,
                    },
                )?,
                _ => (
                    android::build_android_launch_command(
                        &ext,
                        &installed.kernel,
                        installed.ramdisk.as_deref(),
                        &installed.system_img,
                        ram_mb,
                        cpus,
                        cfg.adb_port,
                    ),
                    desired_cport,
                ),
            };

            let is_gfxstream = ext.kind == android::ExternalVmm::GfxstreamEmulator;
            let effective_mode = input_mode_opt.unwrap_or(if gaming || keymap_spec.is_some() {
                keymapper::InputMode::Joystick
            } else {
                keymapper::InputMode::Manual
            });
            let effective_keymap = keymap_spec.unwrap_or_else(|| "fps".to_string());
            // Load keymap BEFORE spawning emulator so invalid `--keymap` never leaks a child process!
            let loaded_keymap = if !headless && is_gfxstream {
                Some(keymapper::load_or_create_profile(&effective_keymap)?)
            } else {
                None
            };
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Failed to start 3D GPU VMM: {e}"))?;
            let emu_pid = child.id();

            if is_gfxstream {
                CLI_CTRL_PORT.store(console_port, Ordering::Release);
                unsafe {
                    let _ = windows::Win32::System::Console::SetConsoleCtrlHandler(
                        Some(cli_ctrl_handler),
                        true,
                    );
                }
            }

            let km_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let km_mode = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(effective_mode as u8));
            let km_hud = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(hud_on));
            let km_land = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(width > height));
            let km_reload = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let km_swap = std::sync::Arc::new(std::sync::Mutex::new(None));

            if is_gfxstream {
                let avd_name = android::avd_name_for(api, flavor, instance_slot);
                let avd_dir = images::valkyr_data_dir()
                    .join("avd")
                    .join(format!("{avd_name}.avd"));
                let pending_magisk_apk = magisk::pending_apk_install(&installed.dir, &avd_dir);
                let mut boot_cmd = format!(
                    "settings put global device_name '{}'; \
                     settings put system peak_refresh_rate {fps}.0; \
                     settings put system min_refresh_rate {fps}.0; ",
                    device_profile.friendly_name(),
                );
                if gaming {
                    boot_cmd.push_str(
                        "cmd power set-fixed-performance-mode-enabled true; \
                         settings put global animator_duration_scale 0; ",
                    );
                }
                boot_cmd.push_str(&format!(
                    "if command -v su >/dev/null 2>&1; then \
                       su -c \"resetprop ro.product.model '{}' && resetprop ro.product.manufacturer '{}' && resetprop ro.product.brand '{}' && resetprop ro.product.device '{}' && resetprop ro.product.name '{}' && resetprop ro.product.system.model '{}' && resetprop ro.product.vendor.model '{}'\"; \
                     fi",
                    device_profile.model(),
                    device_profile.manufacturer(),
                    device_profile.brand(),
                    device_profile.device_code(),
                    device_profile.product_name(),
                    device_profile.model(),
                    device_profile.model(),
                ));
                adb::run_after_boot(
                    console_port,
                    km_stop.clone(),
                    boot_cmd,
                    pending_magisk_apk,
                );
            }

            let km_handle = if let Some((profile, cfg_path)) = loaded_keymap {
                println!(
                    "  Device : {} ({})\n  Input  : {} | Keymap: {} ({})",
                    device_profile.friendly_name(),
                    device_profile.model(),
                    effective_mode.label(),
                    profile.name,
                    cfg_path.display()
                );
                Some(keymapper::spawn_keymapper(keymapper::InputBridgeConfig {
                    profile,
                    cfg_path,
                    console_port,
                    emulator_pid: Some(emu_pid),
                    native_landscape: width > height,
                    live_landscape: km_land,
                    mode: km_mode.clone(),
                    hud_enabled: km_hud.clone(),
                    reload_signal: km_reload.clone(),
                    swap_profile: km_swap,
                    stop: km_stop.clone(),
                }))
            } else {
                None
            };

            let wait_res = child.wait();
            CLI_CTRL_PORT.store(0, Ordering::Release);
            km_stop.store(true, Ordering::Release);
            if let Some(h) = km_handle {
                let _ = h.join();
            }
            let status = wait_res.map_err(|e| format!("Failed waiting for 3D GPU VMM: {e}"))?;
            if !status.success() && !CLI_CTRL_HIT.load(Ordering::Acquire) {
                return Err(format!("3D GPU VMM exited with {status}"));
            }
            return Ok(());
        }
        // Boot real Android GKI `kernel-ranchu` + `ramdisk.img` + VirtIO-PCI Modern disks
        // (`system.img` = vbmeta+super, `metadata-rw.img` @ PCI 00:06.0, `userdata-rw.img` = vdc, `vendor.img`)
        // directly on Valkyr's pure-Rust WHPX VMM!
        if gaming {
            if !ram_set {
                cfg.ram_mb = 4096;
            }
            if !vcpus_set {
                cfg.vcpus = 6;
            }
            if !width_set {
                cfg.width = 1600;
            }
            if !height_set {
                cfg.height = 900;
            }
        }
        cfg.ram_mb = cfg.ram_mb.max(2048);
        let metadata_rw = installed.ensure_writable_disk(
            installed.encryptionkey_img.as_deref(),
            "metadata-rw.img",
            18 * 1024 * 1024,
        )?;
        let userdata_rw = installed.ensure_formatted_userdata()?;
        cfg.kernel_path = Some(installed.kernel);
        cfg.initrd_path = installed.ramdisk;
        cfg.disk_path = Some(installed.system_img);
        cfg.metadata_disk_path = Some(metadata_rw);
        cfg.userdata_disk_path = Some(userdata_rw);
        cfg.vendor_disk_path = installed.vendor_img;
        let mut extra = vec![
            "androidboot.hardware=ranchu".to_string(),
            "androidboot.selinux=permissive".to_string(),
            "androidboot.console=ttyS0".to_string(),
            "androidboot.serialconsole=1".to_string(),
            "androidboot.boot_devices=pci0000:00/0000:00:04.0,pci0000:00/0000:00:06.0".to_string(),
            "androidboot.verifiedbootstate=orange".to_string(),
            "androidboot.vbmeta.device_state=unlocked".to_string(),
            "androidboot.hardwareegl=angle".to_string(),
            "androidboot.hardware.vulkan=pastel".to_string(),
            "androidboot.qemu.cpuvulkan.version=4202496".to_string(),
            "androidboot.opengles.version=196608".to_string(),
        ];
        extra.extend(installed.verified_boot_params);
        cfg.cmdline = default_linux_cmdline(cfg.vendor_disk_path.is_some(), &extra);
        mode_label = format!("Android API {api} GKI · WHPX SMP ({} vCPUs)", cfg.vcpus);
    }

    if let Some(cmd) = custom_cmdline {
        cfg.cmdline = cmd;
    }

    let fb = SharedFramebuffer::new(cfg.width, cfg.height)?;
    let input = SharedInput::new((cfg.width / 2) as u16, (cfg.height / 2) as u16, cfg.width, cfg.height);
    let telemetry = VmTelemetry::new();

    if headless {
        if cfg.kernel_path.is_none() && cfg.max_frames == 0 {
            cfg.max_frames = 120;
        }
        let vm = WhpxVm::create(&cfg, fb.clone(), input, telemetry)?;
        let summary = vm.run()?;
        let fps = if summary.elapsed_ms > 0 {
            (summary.frames as f64) * 1000.0 / (summary.elapsed_ms as f64)
        } else {
            0.0
        };
        println!(
            "\n--- WHPX Run Summary ---\n\
             Exit reason : {}\n\
             XApic / SMP : {} ({} vCPU)\n\
             Frames      : {} ({}×{})\n\
             Elapsed     : {} ms ({:.1} guest FPS)\n\
             VM exits    : {} (PIO: {}, MMIO: {}, IRQs: {})",
            summary.exit_reason,
            summary.xapic_enabled,
            summary.vcpus,
            summary.frames,
            cfg.width,
            cfg.height,
            summary.elapsed_ms,
            fps,
            summary.vm_exits,
            summary.pio_exits,
            summary.mmio_exits,
            summary.irqs_injected
        );
        return Ok(());
    }

    // Interactive studio mode: WHPX VMM runs on worker threads while main thread
    // drives the native Win32 + Direct3D 11 DXGI Flip-Model studio window.
    let vm = WhpxVm::create(&cfg, fb.clone(), input.clone(), telemetry.clone())?;
    let vm_ctrl = vm.control();
    let vmm_telemetry = telemetry.clone();
    let vmm_handle = std::thread::Builder::new()
        .name("valkyr-whpx-vcpu0".into())
        .spawn(move || vm.run())
        .map_err(|e| format!("Failed to spawn WHPX vCPU thread: {e}"))?;

    let display_res = display::run_window(fb, input, telemetry, vm_ctrl.clone(), &mode_label);
    vmm_telemetry.stop_requested.store(true, Ordering::Release);
    vm_ctrl.cancel_all();

    match vmm_handle.join() {
        Ok(Ok(summary)) => {
            println!(
                "Valkyr exited ({}): {} frames in {} ms ({} VM exits, {} IRQs, xapic={})",
                summary.exit_reason,
                summary.frames,
                summary.elapsed_ms,
                summary.vm_exits,
                summary.irqs_injected,
                summary.xapic_enabled
            );
        }
        Ok(Err(e)) => eprintln!("WHPX worker error: {e}"),
        Err(_) => eprintln!("WHPX worker thread panicked"),
    }
    display_res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acpi::{RSDP_GPA, write_acpi_tables};
    use crate::irq::IrqController;
    use crate::memory::GuestMemory;
    use crate::pc_devices::PcPlatform;
    use crate::virtio::blk::VirtioBlk;
    use crate::virtio::console::VirtioConsole;
    use crate::virtio::gpu::VirtioGpu;
    use crate::virtio::input::{KEY_HOME, VirtioInput, win32_vk_to_linux_key};
    use crate::virtio::{
        DEVICE_ID_BLK, DEVICE_ID_CONSOLE, DEVICE_ID_GPU, DEVICE_ID_INPUT, VIRTIO_MMIO_MAGIC,
        VirtioMmio,
    };

    #[test]
    fn virtio_mmio_magic_and_device_ids() {
        let fb = SharedFramebuffer::new(64, 64).unwrap();
        let tel = VmTelemetry::new();
        let blk = VirtioMmio::new(VirtioBlk::empty(), 1);
        let gpu = VirtioMmio::new(VirtioGpu::new(1280, 720, fb, tel), 2);
        let input = VirtioMmio::new(VirtioInput::new(SharedInput::new(320, 240, 1280, 720)), 2);
        let console = VirtioMmio::new(VirtioConsole::new(false), 2);

        assert_eq!(blk.read(0x000), VIRTIO_MMIO_MAGIC);
        assert_eq!(blk.read(0x004), 2);
        assert_eq!(blk.read(0x008), DEVICE_ID_BLK);

        assert_eq!(gpu.read(0x000), VIRTIO_MMIO_MAGIC);
        assert_eq!(gpu.read(0x008), DEVICE_ID_GPU);
        assert_eq!(gpu.read(0x108), 1); // num_scanouts = 1
        assert_eq!(gpu.read(0x10C), 2); // num_capsets = 2 (gfxstream + virgl)

        assert_eq!(input.read(0x000), VIRTIO_MMIO_MAGIC);
        assert_eq!(input.read(0x008), DEVICE_ID_INPUT);
        assert_eq!(input.read(0x100), (320u32) | (240u32 << 16));
        assert_eq!(win32_vk_to_linux_key(0x24), Some(KEY_HOME));

        assert_eq!(console.read(0x000), VIRTIO_MMIO_MAGIC);
        assert_eq!(console.read(0x008), DEVICE_ID_CONSOLE);

        let vsock = VirtioMmio::new(virtio::vsock::VirtioVsock::new(0, 960, 540), 3);
        assert_eq!(vsock.read(0x000), VIRTIO_MMIO_MAGIC);
        assert_eq!(vsock.read(0x008), virtio::DEVICE_ID_VSOCK);
        assert_eq!(vsock.read(0x100), virtio::vsock::GUEST_CID as u32);
    }

    #[test]
    fn acpi_tables_and_ioapic_routing_are_spec_valid() {
        let mut mem = GuestMemory::new(2 * 1024 * 1024).unwrap();
        let rsdp = write_acpi_tables(&mut mem, 4).unwrap();
        assert_eq!(rsdp, RSDP_GPA);

        let mut hdr = [0u8; 36];
        mem.read_bytes(RSDP_GPA, &mut hdr).unwrap();
        assert_eq!(&hdr[0..8], b"RSD PTR ");
        assert_eq!(hdr[..20].iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0);
        assert_eq!(hdr.iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0);

        let mut irq = IrqController::new();
        // Program IOAPIC redirection entry for GSI 5 -> vector 0x35 on APIC 0 (unmasked).
        irq.ioapic.write(0x00, 0x10 + 5 * 2);
        irq.ioapic.write(0x10, 0x0000_0035);
        irq.ioapic.write(0x00, 0x10 + 5 * 2 + 1);
        irq.ioapic.write(0x10, 0x0000_0000);
        let d = irq.resolve_gsi(5).expect("GSI 5 should route via IOAPIC");
        assert_eq!(d.vector, 0x35);
        assert_eq!(d.dest_apic_id, 0);
    }

    #[test]
    fn virtio_gpu_2d_and_3d_command_ring_flushes_to_framebuffer() {
        let fb = SharedFramebuffer::new(4, 4).unwrap();
        let tel = VmTelemetry::new();
        let mut gpu = VirtioGpu::new(4, 4, fb.clone(), tel.clone());
        let mut mem = GuestMemory::new(64 * 1024).unwrap();

        // Populate guest backing memory with a solid BGRA pixel (0x11, 0x22, 0x33, 0xFF).
        let pixel_gpa = 0x4000u64;
        let mut src = Vec::with_capacity(64);
        for _ in 0..16 {
            src.extend_from_slice(&[0x11, 0x22, 0x33, 0xFF]);
        }
        mem.write_bytes(pixel_gpa, &src).unwrap();

        assert!(gpu.backend.create_resource_2d(1, 1, 4, 4));
        assert!(gpu.backend.attach_backing(
            1,
            vec![gfxstream::BackingSegment {
                gpa: pixel_gpa,
                len: 64
            }]
        ));
        assert!(gpu.backend.transfer_to_host_2d(1, 0, 0, 4, 4, 0, &mem));
        assert!(gpu.backend.set_scanout(0, 1));
        assert!(gpu.backend.flush_resource(1));
        assert_eq!(tel.frames.load(Ordering::Relaxed), 1);
        assert_eq!(&fb.pixels_copy()[0..4], &[0x11, 0x22, 0x33, 0xFF]);

        // Exercise 3D context lifecycle & submit.
        assert!(gpu.backend.ctx_create(7, 0, "gfxstream-vk".into()));
        assert!(gpu.backend.create_resource_3d(2, 1, 4, 4));
        assert!(gpu.backend.ctx_attach(7, 2));
        assert!(gpu.backend.submit_3d(7, &[1, 2, 3, 4]));
        assert_eq!(gpu.backend.submitted_3d_cmds, 1);
    }

    #[test]
    fn pc_platform_pit_rtc_and_pci_stubs() {
        let mut pc = PcPlatform::new();
        assert!(pc.write_port(0x70, 0x0D));
        assert_eq!(pc.read_port(0x71), Some(0x80));
        assert!(pc.read_port(acpi::ACPI_PM_TIMER_PORT).is_some());
        assert!(pc.write_port(0x64, 0xFE));
        assert!(pc.reset_requested);

        // Verify VirtIO-PCI Modern host bridge + device enumeration + BAR0 sizing.
        let mut pci = pci::PciBus::new();
        pci.add_device(Box::new(pci::VirtioPciDevice::new(
            4,
            13,
            0x01_00_00,
            1,
            VirtioBlk::empty(),
            false,
        )));
        // 00:00.0 -> Intel 8086:1237 host bridge
        assert!(pci.write_port(0xCF8, 4, 0x8000_0000));
        assert_eq!(pci.read_port(0xCFC, 4), Some(0x1237_8086));
        // 00:04.0 -> VirtIO-BLK Modern (1AF4:1042)
        assert!(pci.write_port(0xCF8, 4, 0x8000_2000));
        assert_eq!(pci.read_port(0xCFC, 4), Some(0x1042_1AF4));
        // BAR0 sizing probe at reg 0x10
        assert!(pci.write_port(0xCF8, 4, 0x8000_2010));
        assert!(pci.write_port(0xCFC, 4, 0xFFFF_FFFF));
        assert_eq!(pci.read_port(0xCFC, 4), Some(0xFFFF_0004));
    }

    #[test]
    fn keymapper_profile_roundtrip_and_presets() {
        let fps = keymapper::KeymapProfile::preset("fps");
        let text = fps.serialize();
        let parsed = keymapper::KeymapProfile::parse("fps", &text);
        assert_eq!(parsed.taps.len(), fps.taps.len());
        assert!(parsed.mouse_look.enabled);
        assert_eq!(keymapper::name_to_vk("SPACE"), Some(0x20));
        assert_eq!(keymapper::name_to_vk("Q"), Some(0x51));

        let moba = keymapper::KeymapProfile::preset("moba");
        assert!(!moba.mouse_look.enabled);
        assert!(moba.taps.iter().any(|t| t.name == "ult" && t.skill_shot));
        let moba_rt = keymapper::KeymapProfile::parse("moba", &moba.serialize());
        assert!(moba_rt.taps.iter().any(|t| t.name == "ult" && t.skill_shot));

        // Verify Phone Model Spoofer profiles
        assert_eq!(
            android::DeviceProfile::parse_str("rog8"),
            Some(android::DeviceProfile::RogPhone8)
        );
        assert_eq!(android::DeviceProfile::RogPhone8.model(), "ASUS_AI2401_D");
        assert_eq!(android::DeviceProfile::GalaxyS24Ultra.model(), "SM-S928B");

        // Verify dynamic multi-touch slot pool allocates 8 distinct slots (2..=9) without collision.
        let mut pool = keymapper::TapSlotPool::new();
        let s0 = pool.acquire(0).unwrap();
        let s8 = pool.acquire(8).unwrap();
        assert_ne!(s0, s8);
        assert_eq!(pool.release(0), Some(s0));
        assert_eq!(pool.acquire(9), Some(s0)); // freed slot cleanly reused
        assert_eq!(pool.release_all().len(), 2);

        // Verify 3-mode InputMode cycle (Joystick -> External -> Manual -> Joystick), hook passthrough, & Linux EV_KEY map.
        use keymapper::{InputMode, should_swallow_key, vk_to_linux_keycode};
        assert_eq!(InputMode::Joystick.next(), InputMode::External);
        assert_eq!(InputMode::External.next(), InputMode::Manual);
        assert_eq!(InputMode::Manual.next(), InputMode::Joystick);
        assert_eq!(InputMode::parse_str("external"), Some(InputMode::External));
        assert_eq!(InputMode::parse_str("manual"), Some(InputMode::Manual));
        let mut w_mask = [0u64; 4];
        w_mask[0x57 / 64] |= 1u64 << (0x57 % 64);
        assert!(!should_swallow_key(InputMode::External, 0x57, false, &w_mask));
        assert!(!should_swallow_key(InputMode::External, 0x41, false, &w_mask));
        assert!(!should_swallow_key(InputMode::Manual, 0x57, false, &w_mask));
        assert!(should_swallow_key(InputMode::Joystick, 0x57, false, &w_mask));
        assert!(!should_swallow_key(InputMode::Joystick, 0x41, false, &w_mask));
        assert!(should_swallow_key(InputMode::Joystick, 0x1B, true, &w_mask));
        assert!(!should_swallow_key(InputMode::Joystick, 0x1B, false, &w_mask));
        assert_eq!(vk_to_linux_keycode(0x57), Some(17)); // W
        assert_eq!(vk_to_linux_keycode(0x41), Some(30)); // A
        assert_eq!(vk_to_linux_keycode(0x53), Some(31)); // S
        assert_eq!(vk_to_linux_keycode(0x44), Some(32)); // D
        assert_eq!(vk_to_linux_keycode(0x20), Some(57)); // SPACE
        assert_eq!(vk_to_linux_keycode(0x0D), Some(28)); // ENTER
        assert_eq!(vk_to_linux_keycode(0x1B), Some(1));  // ESC
        assert_eq!(vk_to_linux_keycode(0x26), Some(103)); // UP
    }

    #[test]
    fn playstore_manifest_parser_extracts_android_11_through_16_x86_64() {
        let sample = r#"
        <remotePackage path="system-images;android-30;google_apis_playstore;x86_64">
          <type-details><api-level>30</api-level><abi>x86_64</abi></type-details>
          <display-name>Google Play Android 11 x86_64</display-name>
          <archives>
            <archive><complete><size>1200</size><url>x86_64-30_r10-windows.zip</url></complete><host-os>windows</host-os></archive>
          </archives>
        </remotePackage>
        <remotePackage path="system-images;android-32;google_apis_playstore;x86_64">
          <type-details><api-level>32</api-level><base-extension>true</base-extension><abi>x86_64</abi></type-details>
          <display-name>Google Play Android 12L x86_64</display-name>
          <archives>
            <archive><complete><size>1500</size><url>x86_64-32_r04-linux.zip</url></complete><host-os>linux</host-os></archive>
            <archive><complete><size>1500</size><url>x86_64-32_r04-windows.zip</url></complete><host-os>windows</host-os></archive>
          </archives>
        </remotePackage>
        <remotePackage path="system-images;android-33-ext4;google_apis_playstore;x86_64">
          <type-details><api-level>33</api-level><abi>x86_64</abi></type-details>
          <archives><archive><complete><size>1600</size><url>x86_64-33_ext4.zip</url></complete></archive></archives>
        </remotePackage>
        <remotePackage path="system-images;android-34;google_apis_playstore;x86_64">
          <type-details><api-level>34</api-level><abi>x86_64</abi></type-details>
          <display-name>Google Play Intel x86_64 Atom System Image</display-name>
          <archives><archive><complete>
            <size>1073741824</size>
            <checksum type="sha1">abc123</checksum>
            <url>x86_64-34_r14.zip</url>
          </complete></archive></archives>
        </remotePackage>
        <remotePackage path="system-images;android-35;google_apis_playstore;arm64-v8a">
          <type-details><api-level>35</api-level><abi>arm64-v8a</abi></type-details>
          <archives><archive><complete><size>999</size><url>arm64.zip</url></complete></archive></archives>
        </remotePackage>
        "#;
        let list = images::parse_playstore_manifest(sample);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].api_level, 30);
        assert_eq!(list[0].zip_filename, "x86_64-30_r10-windows.zip");
        assert_eq!(list[1].api_level, 32);
        assert_eq!(list[1].zip_filename, "x86_64-32_r04-windows.zip");
        assert_eq!(list[2].api_level, 34);
        assert_eq!(list[2].zip_filename, "x86_64-34_r14.zip");
        assert_eq!(list[2].size_bytes, 1_073_741_824);
    }

    #[test]
    fn content_range_parser_handles_resume_headers() {
        assert_eq!(
            images::parse_content_range("bytes 224501760-1404346367/1404346368"),
            Some((224_501_760, Some(1_404_346_368)))
        );
        assert_eq!(
            images::parse_content_range("bytes 0-99/*"),
            Some((0, None))
        );
        assert_eq!(images::parse_content_range("invalid"), None);
    }

    #[test]
    fn quickboot_snapshot_health_check_detects_dirty_and_empty_gpu_snapshots() {
        let base = std::env::temp_dir().join(format!("valkyr_snap_test_{}", std::process::id()));
        let snap = base.join("snapshots").join("default_boot");
        let _ = std::fs::remove_dir_all(&base);
        // No snapshot dir yet -> not corrupt
        assert!(!android::is_quickboot_snapshot_corrupt(&base));

        // Healthy snapshot: non-empty snapshot.pb + >64B textures.bin + no ram.img.dirty
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::write(snap.join("snapshot.pb"), [1u8; 512]).unwrap();
        std::fs::write(snap.join("textures.bin"), [2u8; 4096]).unwrap();
        assert!(!android::is_quickboot_snapshot_corrupt(&base));

        // Empty/black GPU textures.bin (16 bytes) -> corrupt!
        std::fs::write(snap.join("textures.bin"), [0u8; 16]).unwrap();
        assert!(android::is_quickboot_snapshot_corrupt(&base));

        // Restore textures.bin, add ram.img.dirty -> corrupt!
        std::fs::write(snap.join("textures.bin"), [2u8; 4096]).unwrap();
        std::fs::write(snap.join("ram.img.dirty"), [1u8]).unwrap();
        assert!(android::is_quickboot_snapshot_corrupt(&base));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn lcd_density_scales_cleanly_up_to_1440p_and_4k() {
        assert_eq!(android::recommended_lcd_density(1280, 720), 320);
        assert_eq!(android::recommended_lcd_density(1920, 1080), 320);
        assert_eq!(android::recommended_lcd_density(2560, 1440), 420);
        assert_eq!(android::recommended_lcd_density(1440, 2560), 420);
        assert_eq!(android::recommended_lcd_density(3840, 2160), 560);
        assert_eq!(android::recommended_lcd_density(2160, 3840), 560);
    }

    #[test]
    fn v050_keymapper_port_checksum_semver_and_vmm_regressions() {
        // 1. Visual-to-evdev mapping: native landscape AVD in landscape is unrotated;
        //    native portrait AVD rotated to landscape applies the 90° transform.
        let (x_same, y_same) = keymapper::map_visual_to_evdev(0.25, 0.75, true, true);
        let (x_p_same, y_p_same) = keymapper::map_visual_to_evdev(0.25, 0.75, false, false);
        assert_eq!((x_same, y_same), (x_p_same, y_p_same));
        let (x_rot, y_rot) = keymapper::map_visual_to_evdev(0.25, 0.75, false, true);
        assert_ne!((x_rot, y_rot), (x_same, y_same));
        assert!((0..=32767).contains(&x_rot) && (0..=32767).contains(&y_rot));

        // 2. Emulator console port normalization (even ports 5554..=5680, rejects odd/out-of-range).
        assert_eq!(android::normalize_emulator_console_port(5554).unwrap(), 5554);
        assert_eq!(android::normalize_emulator_console_port(5555).unwrap(), 5554);
        assert_eq!(android::normalize_emulator_console_port(5556).unwrap(), 5556);
        assert!(android::normalize_emulator_console_port(80).is_err());
        assert!(android::normalize_emulator_console_port(6000).is_err());

        // 3. Hardware CNG SHA-1 & SHA-256 checksum verification.
        let tmp = std::env::temp_dir().join(format!("valkyr_cng_test_{}.bin", std::process::id()));
        std::fs::write(&tmp, b"hello valkyr").unwrap();
        let sha1 = images::compute_file_hash_hex(&tmp, "SHA1").unwrap();
        let sha256 = images::compute_file_hash_hex(&tmp, "SHA256").unwrap();
        assert_eq!(sha1.len(), 40);
        assert_eq!(sha256.len(), 64);
        assert!(images::verify_file_checksum(&tmp, &sha1).is_ok());
        assert!(images::verify_file_checksum(&tmp, &sha256).is_ok());
        assert!(images::verify_file_checksum(&tmp, "0000000000000000000000000000000000000000").is_err());
        let _ = std::fs::remove_file(&tmp);

        // 4. Case-insensitive Content-Range parsing.
        assert_eq!(
            images::parse_content_range("BYTES 100-199/200"),
            Some((100, Some(200)))
        );

        // 5. Strict SemVer 2.0.0 parsing & ordering (prerelease < stable, build metadata ignored).
        let v_pre = updater::parse_semver("v0.5.0-rc.1+build.42").unwrap();
        let v_rel = updater::parse_semver("0.5.0").unwrap();
        assert!(v_rel > v_pre);
        assert!(updater::parse_semver("0.5.0\" & calc").is_none());

        // 6. 128-bit ACPI PM & PIT timers never saturate past 5 hours uptime.
        let five_hours_ns: u128 = 5 * 3600 * 1_000_000_000;
        let six_hours_ns: u128 = 6 * 3600 * 1_000_000_000;
        assert_ne!(
            PcPlatform::acpi_pm_ticks_from_nanos(five_hours_ns),
            PcPlatform::acpi_pm_ticks_from_nanos(six_hours_ns)
        );
        assert!(
            PcPlatform::pit_ticks_from_nanos(six_hours_ns)
                > PcPlatform::pit_ticks_from_nanos(five_hours_ns)
        );

        // 7. 16550A loopback MSR mirrors MCR control bits.
        let mut ser = serial::Serial16550::new(false);
        ser.write(serial::COM1_BASE + 4, 0x10 | 0x03); // Loopback + DTR + RTS
        assert_eq!(ser.read(serial::COM1_BASE + 6), 0x30); // CTS | DSR

        // 8. IOAPIC masked programmed pin does not fall through to legacy PIC;
        //    unprogrammed GSI 2 maps to PIC IRQ 0 (vector_offset + 0), not cascade IRQ 2.
        let mut irq = IrqController::new();
        irq.write_pic_port(0x20, 0x11); // ICW1
        irq.write_pic_port(0x21, 0x20); // ICW2: offset 0x20
        irq.write_pic_port(0x21, 0x04); // ICW3
        irq.write_pic_port(0x21, 0x01); // ICW4
        irq.write_pic_port(0x21, 0xFE); // unmask only IRQ 0
        assert_eq!(irq.resolve_gsi(2).map(|d| d.vector), Some(0x20));
        // Now explicitly program and mask GSI 2 in IOAPIC -> must stay masked!
        irq.ioapic.write(0x00, 0x10 + 2 * 2);
        irq.ioapic.write(0x10, (1 << 16) | 0x32);
        assert!(irq.resolve_gsi(2).is_none());

        // 9. VirtIO queue enforces power-of-2 size and bounds-checked collect_readable.
        let mem = GuestMemory::new(64 * 1024).unwrap();
        let bad_chain = [virtio::queue::Descriptor {
            addr: 0xFFFF_FFFF,
            len: 64,
            flags: 0,
            next: 0,
        }];
        assert!(virtio::queue::collect_readable(&bad_chain, &mem).is_empty());
        assert!(SharedFramebuffer::new(0, 100).is_err());
    }

    #[test]
    fn google_apis_clean_flavor_manifest_and_avd_naming() {
        let sample = r#"
        <remotePackage path="system-images;android-34;google_apis;x86_64">
          <type-details><api-level>34</api-level><abi>x86_64</abi></type-details>
          <display-name>Google APIs Intel x86_64 Atom System Image</display-name>
          <archives><archive><complete><size>1563000000</size><url>x86_64-34_r14.zip</url></complete></archive></archives>
        </remotePackage>
        <remotePackage path="system-images;android-35;google_apis_ps16k;x86_64">
          <type-details><api-level>35</api-level><abi>x86_64</abi></type-details>
          <archives><archive><complete><size>1700000000</size><url>x86_64-35_ps16k.zip</url></complete></archive></archives>
        </remotePackage>
        <remotePackage path="system-images;android-36.1;google_apis;x86_64">
          <type-details><api-level>36</api-level><abi>x86_64</abi></type-details>
          <archives><archive><complete><size>1700000000</size><url>x86_64-36_1.zip</url></complete></archive></archives>
        </remotePackage>
        <remotePackage path="system-images;android-36;google_apis;x86_64">
          <type-details><api-level>36</api-level><abi>x86_64</abi></type-details>
          <archives><archive><complete><size>1750000000</size><url>x86_64-36_r02.zip</url></complete></archive></archives>
        </remotePackage>
        "#;
        let list = images::parse_manifest(sample, images::ImageFlavor::GoogleApis);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].api_level, 34);
        assert_eq!(list[0].flavor, images::ImageFlavor::GoogleApis);
        assert_eq!(list[0].zip_filename, "x86_64-34_r14.zip");
        assert_eq!(list[1].api_level, 36);
        assert_eq!(list[1].zip_filename, "x86_64-36_r02.zip");

        assert_eq!(
            images::ImageFlavor::parse_str("clean"),
            Some(images::ImageFlavor::GoogleApis)
        );
        assert_eq!(
            images::ImageFlavor::parse_str("playstore"),
            Some(images::ImageFlavor::PlayStore)
        );
        assert_eq!(
            android::avd_name_for(34, images::ImageFlavor::PlayStore, 1),
            "valkyr_api34_playstore"
        );
        assert_eq!(
            android::avd_name_for(34, images::ImageFlavor::GoogleApis, 1),
            "valkyr_api34_clean"
        );
        assert_eq!(
            android::avd_name_for(34, images::ImageFlavor::GoogleApis, 2),
            "valkyr_api34_clean_i2"
        );
    }

    #[test]
    fn saved_instances_roundtrip_and_dir_size_helper() {
        let sample = vec![
            launcher::SavedInstance {
                id: 1,
                name: "Gaming A14".into(),
                api_level: 34,
                flavor: images::ImageFlavor::GoogleApis,
                avd_slot: 1,
                cpus: 6,
                ram_gb: 8,
                fps: 120,
                resolution: launcher::ResolutionPreset::Fhd1080,
                landscape: true,
                quick_boot: true,
                device_profile: android::DeviceProfile::RogPhone8,
                input_mode: keymapper::InputMode::External,
                keymap_choice: launcher::KeymapChoice::Fps,
                hud_overlay: false,
            },
            launcher::SavedInstance {
                id: 2,
                name: "Alt Account".into(),
                api_level: 34,
                flavor: images::ImageFlavor::GoogleApis,
                avd_slot: 2,
                cpus: 4,
                ram_gb: 4,
                fps: 60,
                resolution: launcher::ResolutionPreset::Hd720,
                landscape: false,
                quick_boot: false,
                device_profile: android::DeviceProfile::Pixel8Pro,
                input_mode: keymapper::InputMode::Manual,
                keymap_choice: launcher::KeymapChoice::Runner,
                hud_overlay: true,
            },
        ];
        let text = launcher::serialize_instances(&sample);
        let parsed = launcher::parse_instances(&text);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "Gaming A14");
        assert_eq!(parsed[0].flavor, images::ImageFlavor::GoogleApis);
        assert_eq!(parsed[0].ram_gb, 8);
        assert_eq!(parsed[1].avd_slot, 2);
        assert!(!parsed[1].landscape);
        assert!(parsed[1].hud_overlay);

        let tmp = std::env::temp_dir().join(format!("valkyr_sz_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        std::fs::write(tmp.join("a.bin"), [1u8; 1024]).unwrap();
        std::fs::write(tmp.join("sub").join("b.bin"), [2u8; 2048]).unwrap();
        assert_eq!(images::dir_size_bytes(&tmp), 3072);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn whpx_hardware_executes_64bit_guest_with_winhvemulation_and_xapic() {
        if !whpx::is_whpx_present().unwrap_or(false) {
            return;
        }
        let cfg = VmConfig {
            ram_mb: 32,
            vcpus: 1,
            width: 320,
            height: 180,
            max_frames: 10,
            echo_serial: false,
            ..Default::default()
        };
        let fb = SharedFramebuffer::new(cfg.width, cfg.height).unwrap();
        let input = SharedInput::new(160, 90, cfg.width, cfg.height);
        let telemetry = VmTelemetry::new();

        let vm = WhpxVm::create(&cfg, fb.clone(), input, telemetry).unwrap();
        assert!(vm.xapic_enabled(), "expected WHPX XApic emulation active");
        let summary = vm.run().unwrap();

        assert_eq!(summary.exit_reason, "guest_shutdown");
        assert_eq!(summary.frames, 10);
        assert!(summary.xapic_enabled);
        assert!(
            summary
                .serial_output
                .contains("[valkyr-guest] x86_64 WHPX Long Mode active")
        );
        assert!(summary.mmio_exits >= 11);
        assert!(summary.pio_exits > 60);

        let px_off = ((90 * 320 + 160) * 4) as usize;
        let pixels = fb.pixels_copy();
        let px = &pixels[px_off..px_off + 4];
        assert_eq!(px, &[0x00, 0xC4, 0xF5, 0xFF], "crosshair pixel mismatch");
    }
}
