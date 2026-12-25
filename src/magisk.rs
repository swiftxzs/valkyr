//! 1-Click Magisk Root / Unroot engine for Valkyr Android 11–16 images.
//!
//! Uses official `Magisk-v31.1.apk` (`topjohnwu/Magisk`) `x86_64` binaries (`magiskboot`,
//! `magiskinit`, `magisk`, `init-ld`) to patch each image's standalone `ramdisk.img`
//! in-place while leaving AVB-verified `system.img` and `vendor.img` 100% untouched.
//!
//! - Works on **both** running Android instances (via ADB `shell`, zero WSL needed)
//!   and stopped images on Windows machines with WSL2/WSL (`wsl.exe`).
//! - Always preserves the stock ramdisk at `ramdisk.img.orig` for instant 1-click Unroot.
//! - Automatically forces a one-shot Cold Boot on next start so Quick-Boot snapshots
//!   never bypass the freshly patched (or restored stock) `ramdisk.img`.

use crate::adb;
use crate::images::{ImageFlavor, InstalledAndroidImage, download_https_to_file, valkyr_data_dir};
use std::fs;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const MAGISK_VERSION: &str = "v31.1";
const MAGISK_HOST: &str = "github.com";
const MAGISK_URL_PATH: &str = "/topjohnwu/Magisk/releases/download/v31.1/Magisk-v31.1.apk";
const MAGISK_APK_EXPECTED_BYTES: u64 = 10_679_283;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootStatus {
    Stock,
    Rooted,
    PendingRestart,
}

pub fn tools_dir() -> PathBuf {
    valkyr_data_dir().join("tools")
}

pub fn magisk_apk_path() -> PathBuf {
    tools_dir().join(format!("Magisk-{MAGISK_VERSION}.apk"))
}

fn magisk_bin_dir() -> PathBuf {
    tools_dir().join(format!("magisk-{MAGISK_VERSION}"))
}

/// Inspect the Magisk root state of an installed Android image directory.
pub fn root_status(image_dir: &Path) -> RootStatus {
    if image_dir.join("ramdisk.img.magisk").is_file()
        || image_dir.join(".restore_stock_ramdisk").is_file()
        || image_dir.join(".pending_root_restart").is_file()
    {
        return RootStatus::PendingRestart;
    }
    if image_dir.join("ramdisk.img.orig").is_file() {
        RootStatus::Rooted
    } else {
        RootStatus::Stock
    }
}

/// Atomic copy-to-temp + rename replacement so `ramdisk.img` is never truncated in-place.
fn atomic_replace_file(src: &Path, dst: &Path) -> Result<(), String> {
    let tmp = dst.with_extension("img.swap");
    let _ = fs::remove_file(&tmp);
    fs::copy(src, &tmp).map_err(|e| format!("Copy {} -> {} failed: {e}", src.display(), tmp.display()))?;
    if let Err(e) = fs::rename(&tmp, dst) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Rename {} -> {} failed: {e}", tmp.display(), dst.display()));
    }
    Ok(())
}

/// Called right before `emulator.exe` launches to finalize any staged ramdisk swap
/// and determine whether a one-shot Cold Boot is required for this AVD directory.
pub fn prepare_before_launch(image_dir: &Path, avd_dir: &Path) -> bool {
    let mut force_cold = false;
    let mut swap_failed = false;
    let ramdisk = image_dir.join("ramdisk.img");
    let orig = image_dir.join("ramdisk.img.orig");
    let staged = image_dir.join("ramdisk.img.magisk");
    let restore_flag = image_dir.join(".restore_stock_ramdisk");
    let pending_restart = image_dir.join(".pending_root_restart");
    let img_cold_flag = image_dir.join(".force_cold_boot");
    let avd_cold_flag = avd_dir.join(".force_cold_boot");

    if restore_flag.is_file() {
        if orig.is_file() {
            if atomic_replace_file(&orig, &ramdisk).is_ok() {
                let _ = fs::remove_file(&orig);
                let _ = fs::remove_file(&staged);
                let _ = fs::remove_file(&restore_flag);
                force_cold = true;
            } else {
                swap_failed = true;
            }
        }
    } else if staged.is_file() {
        // Safety guard: NEVER overwrite stock `ramdisk.img` unless `ramdisk.img.orig` backup exists!
        if orig.is_file() {
            if atomic_replace_file(&staged, &ramdisk).is_ok() {
                let _ = fs::remove_file(&staged);
                force_cold = true;
            } else {
                swap_failed = true;
            }
        } else {
            let _ = fs::remove_file(&staged);
        }
    }

    if !swap_failed {
        if pending_restart.is_file() {
            let _ = fs::remove_file(&pending_restart);
            force_cold = true;
        }
        if avd_cold_flag.is_file() {
            let _ = fs::remove_file(&avd_cold_flag);
            force_cold = true;
        }
        if img_cold_flag.is_file() {
            let _ = fs::remove_file(&img_cold_flag);
            force_cold = true;
        }
    }
    force_cold
}

/// Returns `Some((magisk_apk, marker_path))` when Magisk Manager APK still needs to be installed
/// on `avd_dir` after boot (per-AVD marker so multi-instance slots each receive Magisk Manager!).
pub fn pending_apk_install(image_dir: &Path, avd_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let avd_marker = avd_dir.join(".install_magisk_apk");
    if avd_marker.is_file() {
        return Some((magisk_apk_path(), avd_marker));
    }
    let img_marker = image_dir.join(".install_magisk_apk");
    if img_marker.is_file() {
        return Some((magisk_apk_path(), img_marker));
    }
    None
}

/// Mark every existing AVD folder for `(api_level, flavor)` (including multi-instance slots) with a marker file.
fn mark_all_avds_flag(api_level: u32, flavor: ImageFlavor, filename: &str) {
    let avd_home = valkyr_data_dir().join("avd");
    let prefix = format!("valkyr_api{api_level}_{}", flavor.avd_slug());
    if let Ok(entries) = fs::read_dir(&avd_home) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir()
                && let Some(name) = p.file_name().and_then(|n| n.to_str())
                && name.starts_with(&prefix)
                && name.ends_with(".avd")
            {
                let _ = fs::write(p.join(filename), b"1");
            }
        }
    }
}

/// Mark every existing AVD folder for `(api_level, flavor)` (including multi-instance slots) for a one-shot Cold Boot.
fn mark_all_avds_cold_boot(image_dir: &Path, api_level: u32, flavor: ImageFlavor) {
    let _ = fs::write(image_dir.join(".force_cold_boot"), b"1");
    mark_all_avds_flag(api_level, flavor, ".force_cold_boot");
}

/// Detect the compression format of `ramdisk.img` from its magic header bytes.
pub fn detect_ramdisk_format(ramdisk_path: &Path) -> Result<&'static str, String> {
    let mut f = fs::File::open(ramdisk_path)
        .map_err(|e| format!("Failed to open {}: {e}", ramdisk_path.display()))?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic)
        .map_err(|e| format!("Failed to read header of {}: {e}", ramdisk_path.display()))?;
    match magic {
        [0x02, 0x21, 0x4C, 0x18] => Ok("lz4_legacy"),
        [0x04, 0x22, 0x4D, 0x18] => Ok("lz4"),
        [0x1F, 0x8B, _, _] => Ok("gzip"),
        [0xFD, 0x37, 0x7A, 0x58] => Ok("xz"),
        [0x42, 0x5A, 0x68, _] => Ok("bzip2"),
        [0x28, 0xB5, 0x2F, 0xFD] => Ok("zstd"),
        [0x30, 0x37, 0x30, 0x37] => Ok("raw"),
        other => Err(format!(
            "Unrecognized ramdisk.img compression magic {:02X} {:02X} {:02X} {:02X}",
            other[0], other[1], other[2], other[3]
        )),
    }
}

/// Download official `Magisk-v31.1.apk` if not already cached locally (verified by exact byte size).
pub fn ensure_magisk_apk<F: FnMut(u64, u64)>(on_bytes: F) -> Result<PathBuf, String> {
    let dest = magisk_apk_path();
    if dest.is_file()
        && fs::metadata(&dest).map(|m| m.len() == MAGISK_APK_EXPECTED_BYTES).unwrap_or(false)
    {
        return Ok(dest);
    }
    let dir = tools_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    download_https_to_file(
        MAGISK_HOST,
        MAGISK_URL_PATH,
        &dest,
        MAGISK_APK_EXPECTED_BYTES,
        on_bytes,
    )?;
    let actual = fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    if actual != MAGISK_APK_EXPECTED_BYTES {
        let _ = fs::remove_file(&dest);
        return Err(format!(
            "Magisk APK size mismatch (expected {MAGISK_APK_EXPECTED_BYTES} bytes, got {actual})"
        ));
    }
    Ok(dest)
}

/// Extract the 4 official `x86_64` Magisk v31.1 ELF binaries from `Magisk.apk`.
fn extract_magisk_x86_64_bins(apk: &Path) -> Result<PathBuf, String> {
    let out_dir = magisk_bin_dir();
    let required = ["magiskboot", "magiskinit", "magisk", "init-ld"];
    if required
        .iter()
        .all(|name| fs::metadata(out_dir.join(name)).map(|m| m.len() > 0).unwrap_or(false))
    {
        return Ok(out_dir);
    }
    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("Failed to create {}: {e}", out_dir.display()))?;

    let ps = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::OpenRead($env:VALKYR_APK)
try {
    $pairs = @(
        @('lib/x86_64/libmagiskboot.so', 'magiskboot'),
        @('lib/x86_64/libmagiskinit.so', 'magiskinit'),
        @('lib/x86_64/libmagisk.so', 'magisk'),
        @('lib/x86_64/libinit-ld.so', 'init-ld')
    )
    foreach ($p in $pairs) {
        $entry = $zip.GetEntry($p[0])
        if (-not $entry) { throw "Missing $($p[0]) in Magisk APK" }
        $dst = Join-Path $env:VALKYR_OUT $p[1]
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dst, $true)
    }
} finally {
    $zip.Dispose()
}
"#;
    let out = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-Command", ps])
        .env("VALKYR_APK", apk)
        .env("VALKYR_OUT", &out_dir)
        .output()
        .map_err(|e| format!("Failed to extract Magisk x86_64 binaries: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "Failed to extract Magisk x86_64 binaries: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out_dir)
}

fn build_patch_script(compression: &str, api_level: u32) -> String {
    let compress_cmd = if compression == "raw" {
        "cp -f ramdisk.cpio ramdisk-patched.img".to_string()
    } else {
        format!("./magiskboot compress={compression} ramdisk.cpio ramdisk-patched.img")
    };
    let preinit_fallback = if api_level >= 33 { "metadata" } else { "" };
    format!(
        "#!/bin/sh\n\
         set -e\n\
         cd \"$(dirname \"$0\")\"\n\
         chmod 755 magiskboot magiskinit magisk init-ld\n\
         if [ \"{compression}\" = \"raw\" ]; then\n\
           cp -f ramdisk.img ramdisk.cpio\n\
         else\n\
           ./magiskboot decompress ramdisk.img ramdisk.cpio\n\
         fi\n\
         cp -f ramdisk.cpio ramdisk.cpio.orig\n\
         ./magiskboot compress=xz magisk magisk.xz\n\
         ./magiskboot compress=xz init-ld init-ld.xz\n\
         PREINIT=\"$(./magisk --preinit-device 2>/dev/null || true)\"\n\
         if [ -z \"$PREINIT\" ] && [ -n \"{preinit_fallback}\" ]; then\n\
           PREINIT=\"{preinit_fallback}\"\n\
         fi\n\
         {{\n\
           echo \"KEEPVERITY=true\"\n\
           echo \"KEEPFORCEENCRYPT=true\"\n\
           echo \"RECOVERYMODE=false\"\n\
           echo \"VENDORBOOT=false\"\n\
           if [ -n \"$PREINIT\" ]; then echo \"PREINITDEVICE=$PREINIT\"; fi\n\
         }} > config\n\
         export KEEPVERITY=true\n\
         export KEEPFORCEENCRYPT=true\n\
         ./magiskboot cpio ramdisk.cpio \\\n\
           \"add 0750 init magiskinit\" \\\n\
           \"mkdir 0750 overlay.d\" \\\n\
           \"mkdir 0750 overlay.d/sbin\" \\\n\
           \"add 0644 overlay.d/sbin/magisk.xz magisk.xz\" \\\n\
           \"add 0644 overlay.d/sbin/init-ld.xz init-ld.xz\" \\\n\
           \"patch\" \\\n\
           \"backup ramdisk.cpio.orig\" \\\n\
           \"mkdir 000 .backup\" \\\n\
           \"add 000 .backup/.magisk config\"\n\
         {compress_cmd}\n\
         set +e\n\
         ./magiskboot cpio ramdisk.cpio test\n\
         RC=$?\n\
         if [ $((RC & 3)) -ne 1 ]; then\n\
           echo \"Magisk verification failed (status=$RC)\" >&2\n\
           exit 1\n\
         fi\n\
         exit 0\n"
    )
}

fn patch_via_adb(
    adb_exe: &Path,
    serial: &str,
    bins_dir: &Path,
    stock_ramdisk: &Path,
    patch_script: &str,
    out_patched: &Path,
) -> Result<(), String> {
    let tmp_script = tools_dir().join("valkyr_magisk_patch.sh");
    fs::write(&tmp_script, patch_script.as_bytes())
        .map_err(|e| format!("Write patch script failed: {e}"))?;

    let remote_dir = "/data/local/tmp/valkyr-magisk";
    let run_adb = |args: &[&str]| -> Result<String, String> {
        let mut cmd = Command::new(adb_exe);
        cmd.creation_flags(CREATE_NO_WINDOW).args(["-s", serial]).args(args);
        let out = cmd.output().map_err(|e| format!("adb failed: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "adb {} failed: {} {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stdout).trim(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };

    let res = (|| -> Result<(), String> {
        run_adb(&["shell", &format!("rm -rf {remote_dir} && mkdir -p {remote_dir}")])?;

        for name in ["magiskboot", "magiskinit", "magisk", "init-ld"] {
            let local = bins_dir.join(name);
            let local_s = local.to_string_lossy().to_string();
            let remote = format!("{remote_dir}/{name}");
            run_adb(&["push", &local_s, &remote])?;
        }
        let stock_s = stock_ramdisk.to_string_lossy().to_string();
        let script_s = tmp_script.to_string_lossy().to_string();
        let out_s = out_patched.to_string_lossy().to_string();

        run_adb(&["push", &stock_s, &format!("{remote_dir}/ramdisk.img")])?;
        run_adb(&["push", &script_s, &format!("{remote_dir}/patch.sh")])?;
        run_adb(&["shell", &format!("sh {remote_dir}/patch.sh")])?;
        run_adb(&["pull", &format!("{remote_dir}/ramdisk-patched.img"), &out_s])?;
        Ok(())
    })();
    let _ = run_adb(&["shell", &format!("rm -rf {remote_dir}")]);
    let _ = fs::remove_file(&tmp_script);
    res
}

fn win_path_to_wsl(p: &Path) -> Option<String> {
    let s = p.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() >= 3 && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/') {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = s[3..].replace('\\', "/");
        Some(format!("/mnt/{drive}/{rest}"))
    } else {
        None
    }
}

fn patch_via_wsl(
    bins_dir: &Path,
    stock_ramdisk: &Path,
    patch_script: &str,
    out_patched: &Path,
) -> Result<(), String> {
    let work = tools_dir().join("magisk-work");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|e| format!("Create work dir failed: {e}"))?;

    for name in ["magiskboot", "magiskinit", "magisk", "init-ld"] {
        fs::copy(bins_dir.join(name), work.join(name))
            .map_err(|e| format!("Copy {name} failed: {e}"))?;
    }
    fs::copy(stock_ramdisk, work.join("ramdisk.img"))
        .map_err(|e| format!("Copy stock ramdisk failed: {e}"))?;
    let script_path = work.join("patch.sh");
    fs::write(&script_path, patch_script.as_bytes())
        .map_err(|e| format!("Write patch.sh failed: {e}"))?;

    let wsl_script = win_path_to_wsl(&script_path)
        .ok_or_else(|| "Unsupported Windows path for WSL offline patching".to_string())?;
    let out = Command::new("wsl.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-e", "sh", &wsl_script])
        .output()
        .map_err(|e| format!("WSL unavailable: {e}"))?;
    if !out.status.success() {
        let _ = fs::remove_dir_all(&work);
        return Err(format!(
            "Offline WSL Magisk patch failed: {} {}",
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let patched = work.join("ramdisk-patched.img");
    fs::copy(&patched, out_patched)
        .map_err(|e| format!("Failed to save patched ramdisk: {e}"))?;
    let _ = fs::remove_dir_all(&work);
    Ok(())
}

/// 1-click Magisk Root for an installed Android 11–16 image.
pub fn root_image_with_magisk<F: FnMut(&str, u64, u64)>(
    installed: &InstalledAndroidImage,
    api_level: u32,
    flavor: ImageFlavor,
    running_serial: Option<&str>,
    mut on_progress: F,
) -> Result<String, String> {
    let ramdisk = installed
        .ramdisk
        .as_ref()
        .filter(|p| p.is_file())
        .ok_or_else(|| "Selected Android image has no ramdisk.img to patch".to_string())?;
    let img_dir = &installed.dir;
    let orig = img_dir.join("ramdisk.img.orig");

    on_progress("Downloading official Magisk v31.1...", 0, MAGISK_APK_EXPECTED_BYTES);
    let apk = ensure_magisk_apk(|done, total| {
        on_progress("Downloading official Magisk v31.1...", done, total);
    })?;

    on_progress("Extracting Magisk x86_64 binaries...", 1, 1);
    let bins_dir = extract_magisk_x86_64_bins(&apk)?;

    // Write patched output to a temporary `.tmp` file first so a failed/partial patch NEVER
    // leaves a bogus `ramdisk.img.magisk` that could overwrite stock `ramdisk.img` without backup!
    let stock_src = if orig.is_file() { orig.as_path() } else { ramdisk.as_path() };
    let fmt = detect_ramdisk_format(stock_src)?;
    let script = build_patch_script(fmt, api_level);
    let staged_tmp = img_dir.join("ramdisk.img.magisk.tmp");
    let staged = img_dir.join("ramdisk.img.magisk");
    let _ = fs::remove_file(&staged_tmp);

    let mut installed_apk_now = false;
    let patch_res = if let Some(serial) = running_serial {
        if let Some(adb_exe) = adb::find_adb() {
            on_progress("Patching ramdisk.img inside Android via Magisk...", 1, 1);
            patch_via_adb(&adb_exe, serial, &bins_dir, stock_src, &script, &staged_tmp)?;
            on_progress("Installing Magisk Manager APK...", 1, 1);
            if adb::install_apk(&apk, Some(serial)).is_ok() {
                installed_apk_now = true;
            }
            Ok(())
        } else {
            Err("adb.exe not found — cannot patch running Android instance".into())
        }
    } else {
        on_progress("Patching ramdisk.img offline via Magisk...", 1, 1);
        patch_via_wsl(&bins_dir, stock_src, &script, &staged_tmp).map_err(|e| {
            format!(
                "Offline patch failed ({e}). Launch Android first and click Root (Magisk) once booted."
            )
        })
    };
    if let Err(e) = patch_res {
        let _ = fs::remove_file(&staged_tmp);
        return Err(e);
    }
    if fs::metadata(&staged_tmp).map(|m| m.len() < 4096).unwrap_or(true) {
        let _ = fs::remove_file(&staged_tmp);
        return Err("Patched ramdisk.img is unexpectedly empty/truncated".into());
    }

    // Back up stock `ramdisk.img` atomically (`orig.tmp` -> `orig`) BEFORE committing staged output.
    if !orig.is_file() {
        let orig_tmp = img_dir.join("ramdisk.img.orig.tmp");
        let _ = fs::remove_file(&orig_tmp);
        if let Err(e) = fs::copy(ramdisk, &orig_tmp).and_then(|_| fs::rename(&orig_tmp, &orig)) {
            let _ = fs::remove_file(&orig_tmp);
            let _ = fs::remove_file(&staged_tmp);
            return Err(format!("Failed to back up stock ramdisk.img: {e}"));
        }
    }
    fs::rename(&staged_tmp, &staged)
        .map_err(|e| format!("Failed to stage patched ramdisk: {e}"))?;
    let _ = fs::remove_file(img_dir.join(".restore_stock_ramdisk"));

    // Mark per-AVD `.install_magisk_apk` so every multi-instance slot receives Magisk Manager
    // (and also keep image-wide fallback for newly created future slots).
    mark_all_avds_flag(api_level, flavor, ".install_magisk_apk");
    if !installed_apk_now {
        let _ = fs::write(img_dir.join(".install_magisk_apk"), b"1");
    }
    mark_all_avds_cold_boot(img_dir, api_level, flavor);

    // Try atomic swap immediately; if emulator holds a file lock on ramdisk.img,
    // leave `ramdisk.img.magisk` staged for `prepare_before_launch` on next boot.
    let swapped_now = if atomic_replace_file(&staged, ramdisk).is_ok() {
        let _ = fs::remove_file(&staged);
        true
    } else {
        false
    };

    if running_serial.is_some() {
        let _ = fs::write(img_dir.join(".pending_root_restart"), b"1");
        if installed_apk_now {
            Ok(format!(
                "Magisk {MAGISK_VERSION} rooted ({fmt}) & Manager installed! Stop and re-launch Android to activate root."
            ))
        } else {
            Ok(format!(
                "Magisk {MAGISK_VERSION} rooted ({fmt})! Stop and re-launch Android to activate root & auto-install Manager."
            ))
        }
    } else if swapped_now {
        Ok(format!(
            "Magisk {MAGISK_VERSION} rooted ({fmt})! Launch Android now — it will Cold Boot with root & auto-install Magisk Manager."
        ))
    } else {
        Ok(format!(
            "Magisk {MAGISK_VERSION} staged ({fmt})! Restart Android to activate root."
        ))
    }
}

/// 1-click lossless Unroot — restores stock `ramdisk.img.orig` and clears Magisk state.
pub fn unroot_image(
    installed: &InstalledAndroidImage,
    api_level: u32,
    flavor: ImageFlavor,
    running_serial: Option<&str>,
) -> Result<String, String> {
    let img_dir = &installed.dir;
    let ramdisk = img_dir.join("ramdisk.img");
    let orig = img_dir.join("ramdisk.img.orig");
    let staged = img_dir.join("ramdisk.img.magisk");

    let _ = fs::remove_file(&staged);
    let _ = fs::remove_file(img_dir.join("ramdisk.img.magisk.tmp"));
    let _ = fs::remove_file(img_dir.join(".install_magisk_apk"));

    if !orig.is_file() {
        let _ = fs::remove_file(img_dir.join(".pending_root_restart"));
        return Ok("Image is already on stock unrooted ramdisk.".into());
    }

    if let Some(serial) = running_serial
        && let Some(adb_exe) = adb::find_adb()
    {
        let _ = Command::new(&adb_exe)
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-s", serial, "uninstall", "com.topjohnwu.magisk"])
            .output();
    }

    mark_all_avds_cold_boot(img_dir, api_level, flavor);
    if atomic_replace_file(&orig, &ramdisk).is_ok() {
        let _ = fs::remove_file(&orig);
        let _ = fs::remove_file(img_dir.join(".restore_stock_ramdisk"));
        if running_serial.is_some() {
            let _ = fs::write(img_dir.join(".pending_root_restart"), b"1");
            Ok("Restored stock ramdisk.img — restart Android to finish unrooting.".into())
        } else {
            let _ = fs::remove_file(img_dir.join(".pending_root_restart"));
            Ok("Unrooted cleanly — stock ramdisk.img restored.".into())
        }
    } else {
        let _ = fs::write(img_dir.join(".restore_stock_ramdisk"), b"1");
        Ok("Stock ramdisk restore queued — stop and re-launch Android to finish unrooting.".into())
    }
}
