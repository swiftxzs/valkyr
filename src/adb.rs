//! ADB discovery, APK installation, and 1-click Gaming Debloat & Optimization engine.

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

/// Locate `adb.exe` on `PATH`, `ANDROID_HOME`/`ANDROID_SDK_ROOT`, or common Windows directories.
pub fn find_adb() -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("adb.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let mut candidates = Vec::new();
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

/// Detect the first online `emulator-*` serial via `adb devices` (used by CLI helpers).
pub fn first_running_emulator() -> Option<String> {
    let adb = find_adb()?;
    let out = Command::new(&adb)
        .creation_flags(CREATE_NO_WINDOW)
        .arg("devices")
        .output()
        .ok()?;
    for line in String::from_utf8_lossy(&out.stdout).lines().skip(1) {
        let mut parts = line.split_whitespace();
        if let (Some(serial), Some(state)) = (parts.next(), parts.next())
            && serial.starts_with("emulator-")
            && state == "device"
        {
            return Some(serial.to_string());
        }
    }
    None
}

pub fn install_apk(apk_path: &Path, target: Option<&str>) -> Result<String, String> {
    let adb = find_adb().ok_or_else(|| "adb.exe not found in PATH or platform-tools".to_string())?;
    if !apk_path.is_file() {
        return Err(format!("APK file not found: {}", apk_path.display()));
    }
    let mut cmd = Command::new(&adb);
    cmd.creation_flags(CREATE_NO_WINDOW);
    if let Some(serial) = target {
        cmd.args(["-s", serial]);
    }
    let out = cmd
        .arg("install")
        .arg("-r")
        .arg(apk_path)
        .output()
        .map_err(|e| format!("Failed to invoke adb: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.success() {
        Ok(stdout.trim().to_string())
    } else {
        Err(format!("adb install failed: {} {}", stdout.trim(), stderr.trim()))
    }
}

/// Apply MuMu/LDPlayer-style gaming optimization on a running Android instance via ADB:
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
    let pkg_list = GAMING_BLOAT_PACKAGES.join(" ");

    let script = if debloat {
        format!(
            "MEM_BEFORE=$(awk '/MemAvailable/ {{print $2}}' /proc/meminfo); \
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
             MEM_AFTER=$(awk '/MemAvailable/ {{print $2}}' /proc/meminfo); \
             echo \"VALKYR_OPT:$COUNT:$MEM_BEFORE:$MEM_AFTER\""
        )
    } else {
        format!(
            "MEM_BEFORE=$(awk '/MemAvailable/ {{print $2}}' /proc/meminfo); \
             COUNT=0; \
             for p in {pkg_list}; do \
               if pm path \"$p\" >/dev/null 2>&1; then \
                 if pm enable \"$p\" >/dev/null 2>&1; then \
                   COUNT=$((COUNT+1)); \
                 fi; \
               fi; \
             done; \
             settings put global window_animation_scale 1.0 >/dev/null 2>&1; \
             settings put global transition_animation_scale 1.0 >/dev/null 2>&1; \
             settings put global animator_duration_scale 1.0 >/dev/null 2>&1; \
             settings put global stay_on_while_plugged_in 0 >/dev/null 2>&1; \
             cmd power set-fixed-performance-mode-enabled false >/dev/null 2>&1; \
             bmgr enable true >/dev/null 2>&1; \
             MEM_AFTER=$(awk '/MemAvailable/ {{print $2}}' /proc/meminfo); \
             echo \"VALKYR_OPT:$COUNT:$MEM_BEFORE:$MEM_AFTER\""
        )
    };

    let mut cmd = Command::new(&adb);
    cmd.creation_flags(CREATE_NO_WINDOW);
    if let Some(serial) = target {
        cmd.args(["-s", serial]);
    }
    let out = cmd
        .args(["shell", &script])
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

/// Wait up to 90s for an emulator ADB target to finish booting (`sys.boot_completed = 1`),
/// respecting `stop` cancellation, then apply a shell command and optionally install a queued APK
/// (removing `apk_marker` ONLY after `adb install -r` succeeds).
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
        let deadline = Instant::now() + Duration::from_secs(90);
        while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
            if let Ok(out) = Command::new(&adb_exe)
                .creation_flags(CREATE_NO_WINDOW)
                .args(["-s", &serial, "shell", "getprop", "sys.boot_completed"])
                .output()
                && out.status.success()
                && String::from_utf8_lossy(&out.stdout).trim() == "1"
            {
                let _ = Command::new(&adb_exe)
                    .creation_flags(CREATE_NO_WINDOW)
                    .args(["-s", &serial, "shell", &shell_cmd])
                    .output();
                if let Some((apk, marker)) = apk_and_marker
                    && apk.is_file()
                    && let Ok(res) = Command::new(&adb_exe)
                        .creation_flags(CREATE_NO_WINDOW)
                        .args(["-s", &serial, "install", "-r"])
                        .arg(&apk)
                        .output()
                    && res.status.success()
                {
                    let _ = std::fs::remove_file(&marker);
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(800));
        }
    });
}

/// Live-rotate a running Google Android Emulator instance deterministically to Portrait (`false`)
/// or Landscape (`true`), accounting for whether the AVD's native framebuffer is landscape or portrait.
pub fn set_live_orientation(console_port: u16, landscape: bool) -> Result<(), String> {
    let adb_exe = find_adb().ok_or_else(|| "adb.exe not found".to_string())?;
    let serial = format!("emulator-{console_port}");

    // Detect native physical display orientation (`Physical size: WxH`) so rotation 0 vs 1
    // maps accurately for both native-landscape (1920x1080) and native-portrait (1080x1920) AVDs.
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
        .unwrap_or(false);

    let target_rot = if landscape == native_landscape { "0" } else { "1" };

    // Query current user_rotation so we only issue `emu rotate` when orientation actually differs.
    let cur_rot = Command::new(&adb_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-s", &serial, "shell", "settings get system user_rotation"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let rot_is_90 = cur_rot == "1" || cur_rot == "3";
    let cur_is_landscape = if native_landscape { !rot_is_90 } else { rot_is_90 };

    if cur_is_landscape != landscape {
        let _ = Command::new(&adb_exe)
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-s", &serial, "emu", "rotate"])
            .output();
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
