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
           --list-android              Fetch official Google Play Store + ARM64 (Android 11–16) x86_64 image catalog\n\
           --download-android <30..36> Download & extract official Android 11–16 Google Play + ARM64 x86_64 image\n\
           --install-gpu-runtime       Download official Windows WHPX + gfxstream Vulkan/ANGLE 3D runtime\n\
           --android <30..36>          Boot an installed Android 11–16 Google Play + ARM64 x86_64 image\n\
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
    for api in [30u32, 32, 33, 34, 35, 36] {
        if let Some(img) = images::find_installed_image_flavor(api, images::ImageFlavor::PlayStore) {
            println!("Installed Android {api} PS: {}", img.dir.display());
        }
    }
    Ok(())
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
    // opens the Studio GUI with zero black console window. When invoked from a terminal
    // with CLI flags, re-attach to the parent console so stdout/stderr print normally.
    if std::env::args_os().len() > 1 {
        unsafe extern "system" {
            fn AttachConsole(dw_process_id: u32) -> i32;
        }
        unsafe {
            let _ = AttachConsole(u32::MAX);
        }
    }
    if let Err(e) = real_main() {
        eprintln!("valkyr error: {e}");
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
    let mut device_profile = android::DeviceProfile::RogPhone8;
    let mut input_mode_opt: Option<keymapper::InputMode> = None;
    let mut hud_on = true;
    let mut keymap_spec: Option<String> = None;
    let mut width_set = false;
    let mut height_set = false;
    let mut ram_set = false;
    let mut vcpus_set = false;
    let mut download_api: Option<u32> = None;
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
            "--playstore" => {} // All Valkyr images are Google Play + ARM64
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
                    .ok_or("--download-android requires API level (34 or 35)")?;
                download_api = Some(v.parse().map_err(|_| "invalid API level")?);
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
        println!("Official Google Play Store + ARM64 (libndk_translation) x86_64 Images (Android 11–16):");
        for e in images::fetch_catalog(images::ImageFlavor::PlayStore)? {
            println!(
                "  API {:<2} | {:<40} | {:>7.1} MiB | {}",
                e.api_level,
                e.display_name,
                e.size_mib(),
                e.zip_filename
            );
        }
        println!(
            "\nRecommended for mobile gaming:\n  valkyr --download-android 34\n  valkyr --android 34 --gaming"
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

    if let Some(api) = download_api {
        let flavor = images::ImageFlavor::PlayStore;
        let installed = images::download_and_extract(api, flavor)?;
        println!(
            "Installed Android API {api} [{}]:\n  Kernel : {}\n  System : {}",
            flavor.label(),
            installed.kernel.display(),
            installed.system_img.display()
        );
        return Ok(());
    }

    if do_debloat {
        let rep = adb::optimize_for_gaming(None)?;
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
        let rep = adb::restore_default_apps(None)?;
        println!(
            "Restored {}/{} default Android packages and 1.0x UI animations.",
            rep.modified_count, rep.total_checked
        );
        return Ok(());
    }

    if let Some(api) = root_magisk_api {
        let installed = images::find_installed_image(api).ok_or_else(|| {
            format!("Android API {api} is not downloaded yet. Run: valkyr --download-android {api}")
        })?;
        let running = adb::first_running_emulator();
        let msg =
            magisk::root_image_with_magisk(&installed, api, running.as_deref(), |phase, _, _| {
                println!("  {phase}");
            })?;
        println!("{msg}");
        return Ok(());
    }

    if let Some(api) = unroot_api {
        let installed = images::find_installed_image(api).ok_or_else(|| {
            format!("Android API {api} is not downloaded yet.")
        })?;
        let running = adb::first_running_emulator();
        let msg = magisk::unroot_image(&installed, api, running.as_deref())?;
        println!("{msg}");
        return Ok(());
    }

    if let Some(apk_path) = apk {
        let out = adb::install_apk(&apk_path, None)?;
        println!("{out}");
        return Ok(());
    }

    let mut mode_label = String::from("WHPX + DXGI Flip-Model");

    if let Some(api) = boot_api {
        let flavor = images::ImageFlavor::PlayStore;
        let installed = images::find_installed_image_flavor(api, flavor).ok_or_else(|| {
            format!(
                "Android API {api} Google Play + ARM64 image is not downloaded yet.\nRun: valkyr --download-android {api}"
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
                        instance_slot: 1,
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
                    5554,
                ),
            };

            let effective_mode = input_mode_opt.unwrap_or(if gaming || keymap_spec.is_some() {
                keymapper::InputMode::Joystick
            } else {
                keymapper::InputMode::Manual
            });
            let effective_keymap = keymap_spec.unwrap_or_else(|| "fps".to_string());
            // Load keymap BEFORE spawning emulator so invalid `--keymap` never leaks a child process!
            let loaded_keymap = if !headless {
                Some(keymapper::load_or_create_profile(&effective_keymap)?)
            } else {
                None
            };
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Failed to start 3D GPU VMM: {e}"))?;
            let emu_pid = child.id();

            let km_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let km_mode = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(effective_mode as u8));
            let km_hud = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(hud_on));
            let km_reload = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let km_swap = std::sync::Arc::new(std::sync::Mutex::new(None));

            // Apply post-boot tuning, `resetprop` spoofing (if rooted), and pending Magisk APK install.
            let pending_magisk_apk = magisk::pending_apk_install(&installed.dir);
            adb::run_after_boot(
                console_port,
                km_stop.clone(),
                format!(
                    "settings put global device_name '{}'; \
                     cmd power set-fixed-performance-mode-enabled true; \
                     settings put system peak_refresh_rate {fps}.0; \
                     settings put system min_refresh_rate {fps}.0; \
                     settings put global animator_duration_scale 0; \
                     if command -v su >/dev/null 2>&1; then \
                       su -c \"resetprop ro.product.model '{}' && resetprop ro.product.manufacturer '{}' && resetprop ro.product.brand '{}' && resetprop ro.product.device '{}'\"; \
                     fi",
                    device_profile.friendly_name(),
                    device_profile.model(),
                    device_profile.manufacturer(),
                    device_profile.brand(),
                    device_profile.device_code(),
                ),
                pending_magisk_apk,
            );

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
                    mode: km_mode.clone(),
                    hud_enabled: km_hud.clone(),
                    reload_signal: km_reload.clone(),
                    swap_profile: km_swap,
                    stop: km_stop.clone(),
                }))
            } else {
                None
            };

            let status = child
                .wait()
                .map_err(|e| format!("Failed waiting for 3D GPU VMM: {e}"))?;
            km_stop.store(true, Ordering::Release);
            if let Some(h) = km_handle {
                let _ = h.join();
            }
            if !status.success() {
                return Err(format!("3D GPU VMM exited with {status}"));
            }
            return Ok(());
        }
        // Boot real Android GKI `kernel-ranchu` + `ramdisk.img` + VirtIO-PCI Modern disks
        // (`system.img` = vbmeta+super, `metadata-rw.img` @ PCI 00:06.0, `userdata-rw.img` = vdc, `vendor.img`)
        // directly on Valkyr's pure-Rust WHPX VMM!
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
        assert_eq!(&fb.pixels()[0..4], &[0x11, 0x22, 0x33, 0xFF]);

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
        let px = &fb.pixels()[px_off..px_off + 4];
        assert_eq!(px, &[0x00, 0xC4, 0xF5, 0xFF], "crosshair pixel mismatch");
    }
}
