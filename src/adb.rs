//! ADB discovery, APK installation, 1-click Gaming Debloat & Optimization, and deterministic live rotation.

use crate::images::valkyr_data_dir;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Non-essential consumer/telephony bloat packages safe to disable on gaming Android images.
/// Deliberately preserves Google Play Store (`com.android.vending`), Play Services
/// (`com.google.android.gms`), GSF, WebView, Launcher, Settings, SystemUI, and ARM64 translation.
pub const GAMING_BLOAT_PACKAGES: &[&str] = &[
    "com.android.chrome",
    "com.google.android.youtube",
    "com.google.android.gm",
    "com.google.android.apps.maps",
    "com.google.android.apps.photos",
    "com.google.android.apps.docs",
    "com.google.android.calendar",
    "com.google.android.contacts",
    "com.google.android.dialer",
    "com.google.android.apps.messaging",
    "com.google.android.apps.tachyon",
    "com.google.android.apps.youtube.music",
    "com.google.android.videos",
    "com.google.android.googlequicksearchbox",
    "com.google.android.apps.wellbeing",
    "com.google.android.apps.safetyhub",
    "com.google.android.apps.nbu.files",
    "com.google.android.apps.recorder",
    "com.google.android.deskclock",
    "com.google.android.calculator",
    "com.google.android.marvin.talkback",
    "com.google.android.tts",
    "com.google.android.projection.gearhead",
    "com.google.android.feedback",
    "com.google.android.partnersetup",
    "com.android.bips",
    "com.android.printspooler",
    "com.android.wallpaper.livepicker",
    "com.android.dreams.basic",
    "com.android.cellbroadcastreceiver.module",
];

#[derive(Debug, Clone)]
pub struct GamingOptimizeReport {
    pub modified_count: usize,
    pub total_checked: usize,
    pub ram_avail_before_mb: Option<u64>,
    pub ram_avail_after_mb: Option<u64>,
}

/// Locate `adb.exe` on `PATH`, `ANDROID_HOME`/`ANDROID_SDK_ROOT`, `valkyr_data_dir()`, or common dirs.
pub fn find_adb() -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("adb.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let mut candidates = vec![valkyr_data_dir().join("sdk").join("platform-tools").join("adb.exe")];
    for env_key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(sdk) = std::env::var(env_key) {
            candidates.push(PathBuf::from(sdk).join("platform-tools").join("adb.exe"));
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let lp = PathBuf::from(local);
        candidates.push(lp.join("Valkyr").join("sdk").join("platform-tools").join("adb.exe"));
        candidates.push(lp.join("Android").join("Sdk").join("platform-tools").join("adb.exe"));
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(&profile);
        candidates.push(p.join("platform-tools").join("adb.exe"));
        candidates.push(p.join("Android").join("Sdk").join("platform-tools").join("adb.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// List all online `emulator-*` serials currently attached to `adb`.
pub fn list_running_emulators() -> Vec<String> {
    let Some(adb) = find_adb() else {
        return Vec::new();
    };
    let Ok(out) = Command::new(&adb)
        .creation_flags(CREATE_NO_WINDOW)
        .arg("devices")
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let (serial, state) = (parts.next()?, parts.next()?);
            if serial.starts_with("emulator-") && state == "device" {
                Some(serial.to_string())
            } else {
                None
            }
        })
        .collect()
}

/// Detect the first online `emulator-*` serial via `adb devices` (never returns USB physical phones).
pub fn first_running_emulator() -> Option<String> {
    list_running_emulators().into_iter().next()
}

/// Find an online `emulator-*` serial whose guest Android SDK version matches `api_level`.
pub fn find_running_emulator_for_api(api_level: u32) -> Option<String> {
    let adb = find_adb()?;
    let target_sdk = api_level.to_string();
    for serial in list_running_emulators() {
        if let Ok(out) = Command::new(&adb)
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-s", &serial, "shell", "getprop", "ro.build.version.sdk"])
            .output()
            && out.status.success()
            && String::from_utf8_lossy(&out.stdout).trim() == target_sdk
        {
            return Some(serial);
        }
    }
    None
}

pub fn install_apk(apk_path: &Path, target: Option<&str>) -> Result<String, String> {
    let adb = find_adb().ok_or_else(|| "adb.exe not found in PATH or platform-tools".to_string())?;
    if !apk_path.is_file() {
        return Err(format!("APK file not found: {}", apk_path.display()));
    }
    let resolved;
    let serial = match target {
        Some(s) => s,
        None => {
            resolved = first_running_emulator().ok_or_else(|| {
                "No running Android emulator found (launch Android first)".to_string()
            })?;
            &resolved
        }
    };
    let out = Command::new(&adb)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-s", serial, "install", "-r"])
        .arg(apk_path)
        .output()
        .map_err(|e| format!("Failed to invoke adb: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Verify `Success` explicitly because some `adb` builds exit 0 on `Failure [INSTALL_FAILED_*]`.
    if out.status.success() && stdout.contains("Success") {
        Ok(stdout.trim().to_string())
    } else {
        Err(format!(
            "adb install failed: {} {}",
            stdout.trim(),
            stderr.trim()
        ))
    }
}

/// Apply MuMu/LDPlayer-style gaming optimization on a running Android emulator via ADB:
/// - Disables ~30 non-essential Google/phone bloat packages for user 0 (reversible)
/// - Keeps Google Play Store, Play Services, WebView, and ARM64 `libndk_translation` intact
/// - Sets 0x UI animations, stay-awake while plugged in, and disables cloud backup/location/BT
pub fn optimize_for_gaming(target: Option<&str>) -> Result<GamingOptimizeReport, String> {
    run_gaming_profile(target, true)
}

/// Re-enable all packages disabled by `optimize_for_gaming` and restore 1.0x UI animations.
pub fn restore_default_apps(target: Option<&str>) -> Result<GamingOptimizeReport, String> {
    run_gaming_profile(target, false)
}

fn run_gaming_profile(target: Option<&str>, debloat: bool) -> Result<GamingOptimizeReport, String> {
    let adb = find_adb().ok_or_else(|| "adb.exe not found in PATH or platform-tools".to_string())?;
    let resolved;
    let serial = match target {
        Some(s) => s,
        None => {
            // Never run without `-s` (would accidentally target a user's USB-connected phone!).
            resolved = first_running_emulator().ok_or_else(|| {
                "No running Android emulator found (launch Android first)".to_string()
            })?;
            &resolved
        }
    };
    let pkg_list = GAMING_BLOAT_PACKAGES.join(" ");

    // Pure POSIX shell MemAvailable parser (Android 11–14 Toybox does not ship `awk`!).
    let mem_fn = "mem_kb() { while read -r k v _; do [ \"$k\" = \"MemAvailable:\" ] && { echo \"$v\"; return; }; done < /proc/meminfo; }";

    let script = if debloat {
        format!(
            "{mem_fn}; \
             MEM_BEFORE=$(mem_kb); \
             COUNT=0; \
             for p in {pkg_list}; do \
               if pm path \"$p\" >/dev/null 2>&1; then \
                 if pm disable-user --user 0 \"$p\" >/dev/null 2>&1; then \
                   am force-stop \"$p\" >/dev/null 2>&1; \
                   COUNT=$((COUNT+1)); \
                 fi; \
               fi; \
             done; \
             settings put global window_animation_scale 0 >/dev/null 2>&1; \
             settings put global transition_animation_scale 0 >/dev/null 2>&1; \
             settings put global animator_duration_scale 0 >/dev/null 2>&1; \
             settings put global stay_on_while_plugged_in 3 >/dev/null 2>&1; \
             settings put secure location_mode 0 >/dev/null 2>&1; \
             settings put global bluetooth_on 0 >/dev/null 2>&1; \
             cmd power set-fixed-performance-mode-enabled true >/dev/null 2>&1; \
             bmgr enable false >/dev/null 2>&1; \
             sleep 1; \
             MEM_AFTER=$(mem_kb); \
             echo \"VALKYR_OPT:$COUNT:$MEM_BEFORE:$MEM_AFTER\""
        )
    } else {
        format!(
            "{mem_fn}; \
             MEM_BEFORE=$(mem_kb); \
             COUNT=0; \
             for p in {pkg_list}; do \
               if pm path \"$p\" >/dev/null 2>&1; then \
                 if pm enable --user 0 \"$p\" >/dev/null 2>&1; then \
                   COUNT=$((COUNT+1)); \
                 fi; \
               fi; \
             done; \
             settings put global window_animation_scale 1.0 >/dev/null 2>&1; \
             settings put global transition_animation_scale 1.0 >/dev/null 2>&1; \
             settings put global animator_duration_scale 1.0 >/dev/null 2>&1; \
             settings put global stay_on_while_plugged_in 0 >/dev/null 2>&1; \
             settings put secure location_mode 3 >/dev/null 2>&1; \
             settings put global bluetooth_on 1 >/dev/null 2>&1; \
             cmd power set-fixed-performance-mode-enabled false >/dev/null 2>&1; \
             bmgr enable true >/dev/null 2>&1; \
             MEM_AFTER=$(mem_kb); \
             echo \"VALKYR_OPT:$COUNT:$MEM_BEFORE:$MEM_AFTER\""
        )
    };

    let out = Command::new(&adb)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-s", serial, "shell", &script])
        .output()
        .map_err(|e| format!("Failed to invoke adb: {e}"))?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(format!(
            "ADB not ready (launch Android first and wait for Home Screen): {}",
            stderr.trim()
        ));
    }

    for line in stdout.lines() {
        if let Some(rest) = line.trim().strip_prefix("VALKYR_OPT:") {
            let parts: Vec<&str> = rest.split(':').collect();
            let modified_count = parts.first().and_then(|s| s.parse().ok()).unwrap_or(0);
            let ram_before = parts.get(1).and_then(|s| s.parse::<u64>().ok()).map(|kb| kb / 1024);
            let ram_after = parts.get(2).and_then(|s| s.parse::<u64>().ok()).map(|kb| kb / 1024);
            return Ok(GamingOptimizeReport {
                modified_count,
                total_checked: GAMING_BLOAT_PACKAGES.len(),
                ram_avail_before_mb: ram_before,
                ram_avail_after_mb: ram_after,
            });
        }
    }

    Err(format!(
        "Unexpected ADB response (is Android fully booted?): {} {}",
        stdout.trim(),
        stderr.trim()
    ))
}

/// Wait up to 180s for an emulator ADB target to finish booting (`sys.boot_completed = 1`),
/// respecting `stop` cancellation, then optionally install a queued APK (before `su -c` runs,
/// retrying if PackageManager is still warming up, removing `marker` ONLY on `Success`) and
/// finally apply `shell_cmd`.
pub fn run_after_boot(
    console_port: u16,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    shell_cmd: String,
    apk_and_marker: Option<(PathBuf, PathBuf)>,
) {
    let Some(adb_exe) = find_adb() else {
        return;
    };
    let serial = format!("emulator-{console_port}");
    std::thread::spawn(move || {
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(180);
        while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
            if let Ok(out) = Command::new(&adb_exe)
                .creation_flags(CREATE_NO_WINDOW)
                .args(["-s", &serial, "shell", "getprop", "sys.boot_completed"])
                .output()
                && out.status.success()
                && String::from_utf8_lossy(&out.stdout).trim() == "1"
            {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                // Install pending Magisk Manager APK BEFORE running `shell_cmd` (which may invoke `su`).
                if let Some((apk, marker)) = apk_and_marker
                    && apk.is_file()
                {
                    for _ in 0..3 {
                        if stop.load(Ordering::Acquire) {
                            return;
                        }
                        if let Ok(res) = Command::new(&adb_exe)
                            .creation_flags(CREATE_NO_WINDOW)
                            .args(["-s", &serial, "install", "-r"])
                            .arg(&apk)
                            .output()
                            && res.status.success()
                            && String::from_utf8_lossy(&res.stdout).contains("Success")
                        {
                            let _ = std::fs::remove_file(&marker);
                            break;
                        }
                        std::thread::sleep(Duration::from_secs(2));
                    }
                }
                if !stop.load(Ordering::Acquire) && !shell_cmd.is_empty() {
                    let _ = Command::new(&adb_exe)
                        .creation_flags(CREATE_NO_WINDOW)
                        .args(["-s", &serial, "shell", &shell_cmd])
                        .output();
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(800));
        }
    });
}

/// Query Android's live `SurfaceOrientation` (`0|1|2|3`) from `dumpsys input` / `dumpsys display`.
fn query_surface_orientation(adb_exe: &Path, serial: &str) -> Option<u8> {
    if let Ok(out) = Command::new(adb_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-s", serial, "shell", "dumpsys input"])
        .output()
        && out.status.success()
    {
        let txt = String::from_utf8_lossy(&out.stdout);
        for line in txt.lines() {
            if let Some(rest) = line.split("SurfaceOrientation:").nth(1)
                && let Ok(v) = rest.trim().parse::<u8>()
                && v <= 3
            {
                return Some(v);
            }
        }
    }
    None
}

/// Live-rotate a running Google Android Emulator instance deterministically to Portrait (`false`)
/// or Landscape (`true`), accounting for the AVD's native framebuffer orientation AND exact
/// current `SurfaceOrientation` so toggling back never flips the window 180° upside-down!
pub fn set_live_orientation(console_port: u16, landscape: bool) -> Result<(), String> {
    let adb_exe = find_adb().ok_or_else(|| "adb.exe not found".to_string())?;
    let serial = format!("emulator-{console_port}");

    let native_landscape = Command::new(&adb_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-s", &serial, "shell", "wm size"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            let txt = String::from_utf8_lossy(&o.stdout);
            let line = txt.lines().find(|l| l.contains("Physical size:"))?;
            let dims = line.split("Physical size:").nth(1)?.trim();
            let (w_s, h_s) = dims.split_once('x')?;
            let w: u32 = w_s.trim().parse().ok()?;
            let h: u32 = h_s.trim().parse().ok()?;
            Some(w > h)
        })
        .ok_or_else(|| "Failed to query Android display size via `wm size`".to_string())?;

    let target_rot: u8 = if landscape == native_landscape { 0 } else { 1 };
    let cur_rot: u8 = query_surface_orientation(&adb_exe, &serial).unwrap_or(0);

    // `adb emu rotate` always steps +1 (90° CCW) mod 4. Step `(target - current) mod 4` times
    // (e.g. 3 steps from 1 -> 0) so toggling Landscape <-> Portrait NEVER leaves the window upside-down!
    let steps = (target_rot + 4 - (cur_rot % 4)) % 4;
    for _ in 0..steps {
        let rot_out = Command::new(&adb_exe)
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-s", &serial, "emu", "rotate"])
            .output()
            .map_err(|e| format!("adb emu rotate failed: {e}"))?;
        if !rot_out.status.success() {
            return Err(format!(
                "adb emu rotate failed: {}",
                String::from_utf8_lossy(&rot_out.stderr).trim()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
    }

    let out = Command::new(&adb_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "-s",
            &serial,
            "shell",
            &format!(
                "settings put system accelerometer_rotation 0; settings put system user_rotation {target_rot}"
            ),
        ])
        .output()
        .map_err(|e| format!("adb rotate failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "adb rotate failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}
