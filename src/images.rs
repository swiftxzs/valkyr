//! Official Google Play Store + ARM64 (`libndk_translation`) Android 11–16 `x86_64`
//! system image catalog, WinHTTP downloader (zero extra crates), and local extractor.

use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_CUSTOM, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows_core::PCWSTR;

const REPO_HOST: &str = "dl.google.com";
const PLAYSTORE_BASE_PATH: &str = "/android/repository/sys-img/google_apis_playstore/";
const PLAYSTORE_MANIFEST_PATH: &str =
    "/android/repository/sys-img/google_apis_playstore/sys-img2-3.xml";
const TOOLS_BASE_PATH: &str = "/android/repository/";
const TOOLS_MANIFEST_PATH: &str = "/android/repository/repository2-3.xml";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFlavor {
    PlayStore,
}

impl ImageFlavor {
    pub fn repo_base_path(self) -> &'static str {
        match self {
            Self::PlayStore => PLAYSTORE_BASE_PATH,
        }
    }

    pub fn manifest_path(self) -> &'static str {
        match self {
            Self::PlayStore => PLAYSTORE_MANIFEST_PATH,
        }
    }

    pub fn dir_slug(self) -> &'static str {
        match self {
            Self::PlayStore => "playstore-x86_64",
        }
    }

    pub fn sdk_tag(self) -> &'static str {
        match self {
            Self::PlayStore => "google_apis_playstore",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PlayStore => "Google Play + ARM64",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidImageEntry {
    pub api_level: u32,
    pub flavor: ImageFlavor,
    pub display_name: String,
    pub abi: String,
    pub size_bytes: u64,
    pub zip_filename: String,
    pub sha1: String,
}

impl AndroidImageEntry {
    pub fn download_url(&self) -> String {
        format!(
            "https://{REPO_HOST}{}{}",
            self.flavor.repo_base_path(),
            self.zip_filename
        )
    }

    pub fn size_mib(&self) -> f64 {
        self.size_bytes as f64 / (1024.0 * 1024.0)
    }
}

pub struct InstalledAndroidImage {
    pub dir: PathBuf,
    pub kernel: PathBuf,
    pub ramdisk: Option<PathBuf>,
    pub system_img: PathBuf,
    pub vendor_img: Option<PathBuf>,
    #[allow(dead_code)]
    pub userdata_img: Option<PathBuf>,
    pub encryptionkey_img: Option<PathBuf>,
    pub verified_boot_params: Vec<String>,
}

impl InstalledAndroidImage {
    /// Ensure a writable copy of a disk image (e.g. `userdata-rw.img`, `metadata-rw.img`)
    /// exists in the image directory so Android can mount/format `/data` and `/metadata`
    /// without mutating the extracted AOSP originals.
    pub fn ensure_writable_disk(&self, src: Option<&Path>, dst_name: &str, min_bytes: u64) -> Result<PathBuf, String> {
        let dst = self.dir.join(dst_name);
        if !dst.is_file() {
            if let Some(s) = src
                && s.is_file()
            {
                fs::copy(s, &dst).map_err(|e| format!("Failed to copy {} -> {}: {e}", s.display(), dst.display()))?;
            } else {
                File::create(&dst)
                    .map_err(|e| format!("Failed to create {}: {e}", dst.display()))?;
            }
            let cur_len = fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
            if cur_len < min_bytes {
                let f = fs::OpenOptions::new()
                    .write(true)
                    .open(&dst)
                    .map_err(|e| format!("Failed to resize {}: {e}", dst.display()))?;
                f.set_len(min_bytes)
                    .map_err(|e| format!("Failed to set_len on {}: {e}", dst.display()))?;
            }
        }
        Ok(dst)
    }

    /// Ensure a formatted ext4 `userdata-rw.img` (1 GiB, `encrypt,verity,quota`) exists
    /// so Android 14's `fstab.ranchu` mounts `/dev/block/vdc` -> `/data` cleanly.
    pub fn ensure_formatted_userdata(&self) -> Result<PathBuf, String> {
        let dst = self.dir.join("userdata-rw.img");
        let needs_format = if dst.is_file() {
            // Check ext4 superblock magic 0xEF53 at byte offset 1024 + 56 = 1080.
            let mut magic = [0u8; 2];
            fs::File::open(&dst)
                .and_then(|mut f| {
                    use std::io::{Read, Seek, SeekFrom};
                    f.seek(SeekFrom::Start(1080))?;
                    f.read_exact(&mut magic)
                })
                .map(|_| magic != [0x53, 0xEF])
                .unwrap_or(true)
        } else {
            true
        };

        if needs_format {
            let f = File::create(&dst)
                .map_err(|e| format!("Failed to create {}: {e}", dst.display()))?;
            f.set_len(1024 * 1024 * 1024)
                .map_err(|e| format!("Failed to size userdata-rw.img: {e}"))?;
            drop(f);

            // Convert any Windows drive path (`C:\...`, `D:\...`) to WSL path (`/mnt/c/...`).
            let win_str = dst.to_string_lossy();
            let wb = win_str.as_bytes();
            if wb.len() >= 3 && wb[1] == b':' && (wb[2] == b'\\' || wb[2] == b'/') {
                let drive = (wb[0] as char).to_ascii_lowercase();
                let wsl_path = format!("/mnt/{drive}/{}", win_str[3..].replace('\\', "/"));
                let _ = Command::new("wsl.exe")
                    .creation_flags(CREATE_NO_WINDOW)
                    .args([
                        "-e",
                        "/usr/sbin/mkfs.ext4",
                        "-F",
                        "-q",
                        "-b",
                        "4096",
                        "-O",
                        "encrypt,verity,quota",
                        &wsl_path,
                    ])
                    .status();
            }
        }
        Ok(dst)
    }
}

pub fn images_root_dir() -> PathBuf {
    valkyr_data_dir().join("images")
}

pub fn valkyr_data_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local);
        let valkyr = base.join("Valkyr");
        if valkyr.exists() {
            return valkyr;
        }
        let legacy = base.join("DroidVM");
        if legacy.exists() {
            if fs::rename(&legacy, &valkyr).is_ok() {
                return valkyr;
            }
            return legacy;
        }
        valkyr
    } else {
        PathBuf::from("valkyr-data")
    }
}

pub fn gpu_runtime_dir() -> PathBuf {
    valkyr_data_dir().join("gpu-runtime")
}

#[derive(Debug, Clone)]
pub struct GpuRuntimePackage {
    pub version: String,
    pub size_bytes: u64,
    pub zip_filename: String,
}

impl GpuRuntimePackage {
    pub fn size_mib(&self) -> f64 {
        self.size_bytes as f64 / (1024.0 * 1024.0)
    }
}

/// Fetch Google's official stable Windows x64 WHPX + Vulkan/ANGLE `gfxstream` GPU runtime.
pub fn fetch_stable_gpu_runtime() -> Result<GpuRuntimePackage, String> {
    let xml = winhttp_get_string(REPO_HOST, TOOLS_MANIFEST_PATH)?;
    parse_gpu_runtime_manifest(&xml)
        .ok_or_else(|| "Could not find stable Windows x64 emulator/gfxstream runtime in repository2-3.xml".into())
}

pub fn parse_gpu_runtime_manifest(xml: &str) -> Option<GpuRuntimePackage> {
    let mut best_stable: Option<GpuRuntimePackage> = None;
    let mut best_any: Option<GpuRuntimePackage> = None;
    let mut cursor = xml;

    while let Some(start) = cursor.find("<remotePackage ") {
        let rest = &cursor[start..];
        let Some(end) = rest.find("</remotePackage>") else {
            break;
        };
        let block = &rest[..end];
        cursor = &rest[end + "</remotePackage>".len()..];

        if !block.starts_with("<remotePackage path=\"emulator\"") {
            continue;
        }
        let is_stable = block.contains("channelRef ref=\"channel-0\"");
        let maj_s = extract_tag(block, "major").unwrap_or_default();
        let min_s = extract_tag(block, "minor").unwrap_or_default();
        let mic_s = extract_tag(block, "micro").unwrap_or_default();
        let ver_tuple = (
            maj_s.parse::<u32>().unwrap_or(0),
            min_s.parse::<u32>().unwrap_or(0),
            mic_s.parse::<u32>().unwrap_or(0),
        );
        let version = format!("{maj_s}.{min_s}.{mic_s}");

        // Scan <archive> entries inside this remotePackage for Windows x64.
        let mut a_cur = block;
        while let Some(a_start) = a_cur.find("<archive>") {
            let a_rest = &a_cur[a_start..];
            let Some(a_end) = a_rest.find("</archive>") else {
                break;
            };
            let ab = &a_rest[..a_end];
            a_cur = &a_rest[a_end + "</archive>".len()..];

            let host_os = extract_tag(ab, "host-os").unwrap_or_default();
            let host_arch = extract_tag(ab, "host-arch").unwrap_or_default();
            let Some(url) = extract_tag(ab, "url") else {
                continue;
            };
            if host_os != "windows" || (!host_arch.is_empty() && host_arch != "x64") {
                continue;
            }
            if !url.contains("x64") || !url.ends_with(".zip") {
                continue;
            }
            let size_bytes = extract_tag(ab, "size")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let pkg = GpuRuntimePackage {
                version: version.clone(),
                size_bytes,
                zip_filename: url,
            };
            let parse_ver = |v: &str| -> (u32, u32, u32) {
                let mut it = v.split('.');
                (
                    it.next().and_then(|s| s.parse().ok()).unwrap_or(0),
                    it.next().and_then(|s| s.parse().ok()).unwrap_or(0),
                    it.next().and_then(|s| s.parse().ok()).unwrap_or(0),
                )
            };
            if is_stable && best_stable.as_ref().is_none_or(|b| ver_tuple > parse_ver(&b.version)) {
                best_stable = Some(pkg.clone());
            }
            if best_any.as_ref().is_none_or(|b| ver_tuple > parse_ver(&b.version)) {
                best_any = Some(pkg);
            }
        }
    }
    best_stable.or(best_any)
}

/// Download & extract Google's official Windows x64 WHPX + `gfxstream` / Vulkan 3D runtime
/// with progress reporting and optional cancellation for the GUI launcher.
pub fn install_gpu_runtime_cancellable<F: FnMut(u64, u64, &str)>(
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<PathBuf, String> {
    if let Some(existing) = find_installed_gpu_runtime() {
        return Ok(existing);
    }
    on_progress(0, 1, "Fetching Google Android Emulator manifest...");
    let pkg = fetch_stable_gpu_runtime()?;
    let dest_dir = gpu_runtime_dir();
    fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("Failed to create {}: {e}", dest_dir.display()))?;
    let zip_path = dest_dir.join(&pkg.zip_filename);

    println!(
        "Downloading official Google Android Emulator v{} ({:.1} MiB)\n  URL : https://{REPO_HOST}{TOOLS_BASE_PATH}{}\n  Dest: {}",
        pkg.version,
        pkg.size_mib(),
        pkg.zip_filename,
        zip_path.display()
    );
    let url_path = format!("{TOOLS_BASE_PATH}{}", pkg.zip_filename);
    download_https_to_file_resumable(
        REPO_HOST,
        &url_path,
        &zip_path,
        pkg.size_bytes,
        &[],
        cancel,
        |done, total, status| {
            on_progress(
                done,
                total,
                status.unwrap_or("Downloading Google Android Emulator..."),
            );
        },
    )?;

    on_progress(
        pkg.size_bytes,
        pkg.size_bytes.max(1),
        "Extracting Google Android Emulator...",
    );
    println!("Extracting Google Android Emulator...");
    let extract_res = fast_extract_zip(&zip_path, &dest_dir);
    let _ = fs::remove_file(&zip_path);
    extract_res?;
    on_progress(pkg.size_bytes, pkg.size_bytes.max(1), "Done");

    find_installed_gpu_runtime().ok_or_else(|| {
        format!(
            "Extracted GPU runtime into {} but could not locate emulator.exe",
            dest_dir.display()
        )
    })
}

pub fn install_gpu_runtime_with_progress<F: FnMut(u64, u64, &str)>(
    on_progress: F,
) -> Result<PathBuf, String> {
    install_gpu_runtime_cancellable(None, on_progress)
}

pub fn install_gpu_runtime() -> Result<PathBuf, String> {
    install_gpu_runtime_with_progress(|_, _, _| {})
}

pub fn find_installed_gpu_runtime() -> Option<PathBuf> {
    let base = gpu_runtime_dir();
    [
        base.join("emulator").join("emulator.exe"),
        base.join("emulator.exe"),
    ]
    .into_iter()
    .find(|cand| cand.is_file())
}

/// Fetch and parse Google's official public `x86_64` system image manifest
/// for Android 11–16 (Google Play Store + ARM64 `libndk_translation`).
pub fn fetch_catalog(flavor: ImageFlavor) -> Result<Vec<AndroidImageEntry>, String> {
    let xml = winhttp_get_string(REPO_HOST, flavor.manifest_path())?;
    Ok(parse_manifest(&xml, flavor))
}

#[cfg(test)]
pub fn parse_playstore_manifest(xml: &str) -> Vec<AndroidImageEntry> {
    parse_manifest(xml, ImageFlavor::PlayStore)
}

/// Parse `sys-img2-3.xml` remotePackage blocks for standard 4 KB `x86_64` Android 11–16 images
/// (API 30–36), selecting the Windows-compatible archive when OS-specific archives exist.
pub fn parse_manifest(xml: &str, flavor: ImageFlavor) -> Vec<AndroidImageEntry> {
    let mut results: Vec<AndroidImageEntry> = Vec::new();
    let mut cursor = xml;
    while let Some(start) = cursor.find("<remotePackage ") {
        let rest = &cursor[start..];
        let Some(end) = rest.find("</remotePackage>") else {
            break;
        };
        let block = &rest[..end];
        cursor = &rest[end + "</remotePackage>".len()..];

        // Skip extension-level add-ons (e.g. path="system-images;android-33-ext4;...") and obsolete images.
        let header = block.split('>').next().unwrap_or("");
        if header.contains("-ext") || header.contains("obsolete=\"true\"") {
            continue;
        }
        let abi = extract_tag(block, "abi").unwrap_or_default();
        if abi != "x86_64" {
            continue;
        }
        let api_str = extract_tag(block, "api-level").unwrap_or_default();
        let Ok(api_level) = api_str.parse::<u32>() else {
            continue;
        };
        if !(30..=36).contains(&api_level) {
            continue;
        }

        // Pick the Windows archive (or OS-agnostic archive with no <host-os> tag).
        let Some((zip_filename, size_bytes, sha1)) = select_windows_archive(block) else {
            continue;
        };
        if !zip_filename.ends_with(".zip") || zip_filename.contains("ps16k") {
            continue;
        }
        let display_name = extract_tag(block, "display-name")
            .unwrap_or_else(|| format!("Android API {api_level} x86_64"));

        // Keep one entry per API level (preferring newer revision if duplicated).
        if let Some(existing) = results.iter_mut().find(|e| e.api_level == api_level) {
            *existing = AndroidImageEntry {
                api_level,
                flavor,
                display_name,
                abi,
                size_bytes,
                zip_filename,
                sha1,
            };
        } else {
            results.push(AndroidImageEntry {
                api_level,
                flavor,
                display_name,
                abi,
                size_bytes,
                zip_filename,
                sha1,
            });
        }
    }
    results.sort_by_key(|e| e.api_level);
    results
}

fn select_windows_archive(block: &str) -> Option<(String, u64, String)> {
    let mut fallback: Option<(String, u64, String)> = None;
    let mut cur = block;
    while let Some(a_start) = cur.find("<archive>") {
        let a_rest = &cur[a_start..];
        let Some(a_end) = a_rest.find("</archive>") else {
            break;
        };
        let ab = &a_rest[..a_end];
        cur = &a_rest[a_end + "</archive>".len()..];

        let Some(url) = extract_tag(ab, "url") else {
            continue;
        };
        let size = extract_tag(ab, "size")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let sha1 = extract_tag(ab, "checksum").unwrap_or_default();
        let host_os = extract_tag(ab, "host-os");

        match host_os.as_deref() {
            Some("windows") => return Some((url, size, sha1)),
            None => {
                if fallback.is_none() {
                    fallback = Some((url, size, sha1));
                }
            }
            Some(_) => {}
        }
    }
    if fallback.is_some() {
        return fallback;
    }
    // Compatibility fallback for minimal unit-test XML without <archive> wrappers.
    let url = extract_tag(block, "url")?;
    let size = extract_tag(block, "size")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let sha1 = extract_tag(block, "checksum").unwrap_or_default();
    Some((url, size, sha1))
}

fn extract_tag(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let mut search = block;
    while let Some(idx) = search.find(&open) {
        let after_open = &search[idx + open.len()..];
        let next_ch = after_open.chars().next()?;
        if next_ch == '>' || next_ch.is_ascii_whitespace() {
            let gt = after_open.find('>')?;
            let body = &after_open[gt + 1..];
            let close = format!("</{tag}>");
            let end = body.find(&close)?;
            return Some(body[..end].trim().to_string());
        }
        search = after_open;
    }
    None
}

/// Fast `.NET System.IO.Compression.ZipFile` extraction (5–10× faster than PowerShell `Expand-Archive`).
fn fast_extract_zip(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let ps = r#"
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::OpenRead($env:VALKYR_ZIP)
try {
    $dstRoot = [System.IO.Path]::GetFullPath($env:VALKYR_DST)
    foreach ($entry in $zip.Entries) {
        $target = [System.IO.Path]::GetFullPath((Join-Path $dstRoot $entry.FullName))
        if (-not $target.StartsWith($dstRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
            continue
        }
        if ([string]::IsNullOrEmpty($entry.Name)) {
            [System.IO.Directory]::CreateDirectory($target) | Out-Null
        } else {
            [System.IO.Directory]::CreateDirectory([System.IO.Path]::GetDirectoryName($target)) | Out-Null
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $target, $true)
        }
    }
} finally {
    $zip.Dispose()
}
"#;
    let out = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-Command", ps])
        .env("VALKYR_ZIP", zip_path)
        .env("VALKYR_DST", dest_dir)
        .output()
        .map_err(|e| format!("Failed to extract archive: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "Archive extraction failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// Download and unpack an official `x86_64` image for `api_level` (30–36) and `flavor`,
/// reporting `(downloaded_bytes, total_bytes, phase)` to `on_progress` with optional cancellation
/// and automatic HTTP Range resume on network stalls/drops.
pub fn download_and_extract_cancellable<F: FnMut(u64, u64, &str)>(
    api_level: u32,
    flavor: ImageFlavor,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<InstalledAndroidImage, String> {
    on_progress(0, 1, "Fetching Google catalog...");
    let catalog = fetch_catalog(flavor)?;
    let entry = catalog
        .into_iter()
        .find(|e| e.api_level == api_level)
        .ok_or_else(|| {
            format!(
                "No official {} x86_64 image found for API {api_level} (try 30, 32, 33, 34, 35, or 36)",
                flavor.label()
            )
        })?;

    let dest_dir = images_root_dir().join(format!("android-{api_level}-{}", flavor.dir_slug()));
    fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("Failed to create {}: {e}", dest_dir.display()))?;
    let zip_path = dest_dir.join(&entry.zip_filename);

    println!(
        "Downloading {} [{}] ({:.1} MiB)\n  URL : {}\n  Dest: {}",
        entry.display_name,
        flavor.label(),
        entry.size_mib(),
        entry.download_url(),
        zip_path.display()
    );
    let url_path = format!("{}{}", flavor.repo_base_path(), entry.zip_filename);
    download_https_to_file_resumable(
        REPO_HOST,
        &url_path,
        &zip_path,
        entry.size_bytes,
        &[],
        cancel,
        |done, total, status| {
            on_progress(done, total, status.unwrap_or("Downloading system image..."));
        },
    )?;

    on_progress(
        entry.size_bytes,
        entry.size_bytes.max(1),
        "Extracting system image...",
    );
    println!("Extracting system image...");
    let extract_res = fast_extract_zip(&zip_path, &dest_dir);
    let _ = fs::remove_file(&zip_path);
    extract_res?;
    on_progress(entry.size_bytes, entry.size_bytes.max(1), "Done");

    find_installed_image_flavor(api_level, flavor).ok_or_else(|| {
        format!(
            "Extracted {} but could not locate kernel-ranchu and system.img",
            dest_dir.display()
        )
    })
}

/// Download and unpack an official `x86_64` image for `api_level` (30–36) and `flavor`,
/// reporting `(downloaded_bytes, total_bytes, phase)` to `on_progress`.
pub fn download_and_extract_with_progress<F: FnMut(u64, u64, &str)>(
    api_level: u32,
    flavor: ImageFlavor,
    on_progress: F,
) -> Result<InstalledAndroidImage, String> {
    download_and_extract_cancellable(api_level, flavor, None, on_progress)
}

/// Download and unpack an official `x86_64` image for `api_level` (34–36) and `flavor`.
pub fn download_and_extract(
    api_level: u32,
    flavor: ImageFlavor,
) -> Result<InstalledAndroidImage, String> {
    download_and_extract_with_progress(api_level, flavor, |_, _, _| {})
}

/// Locate an already-installed Android `x86_64` image for `flavor`.
pub fn find_installed_image_flavor(
    api_level: u32,
    flavor: ImageFlavor,
) -> Option<InstalledAndroidImage> {
    let base = images_root_dir().join(format!("android-{api_level}-{}", flavor.dir_slug()));
    for cand in [base.clone(), base.join("x86_64")] {
        let kernel = cand.join("kernel-ranchu");
        let system_img = cand.join("system.img");
        if kernel.is_file() && system_img.is_file() {
            let ramdisk = cand.join("ramdisk.img");
            let vendor = cand.join("vendor.img");
            let userdata = cand.join("userdata.img");
            let enc = cand.join("encryptionkey.img");
            let vb_path = cand.join("VerifiedBootParams.textproto");
            let verified_boot_params = fs::read_to_string(&vb_path)
                .map(|txt| {
                    txt.lines()
                        .filter_map(|line| {
                            let l = line.trim();
                            let rest = l.strip_prefix("param:")?.trim();
                            Some(rest.trim_matches('"').to_string())
                        })
                        .collect()
                })
                .unwrap_or_default();
            return Some(InstalledAndroidImage {
                dir: cand,
                kernel,
                ramdisk: ramdisk.is_file().then_some(ramdisk),
                system_img,
                vendor_img: vendor.is_file().then_some(vendor),
                userdata_img: userdata.is_file().then_some(userdata),
                encryptionkey_img: enc.is_file().then_some(enc),
                verified_boot_params,
            });
        }
    }
    None
}

/// Locate an already-installed Android `x86_64` Google Play + ARM64 image.
pub fn find_installed_image(api_level: u32) -> Option<InstalledAndroidImage> {
    find_installed_image_flavor(api_level, ImageFlavor::PlayStore)
}

// --- Zero-dependency HTTPS WinHTTP Client ---

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct WinHttpHandle(*mut core::ffi::c_void);
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn open_https_request_opts(
    host: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    receive_timeout_ms: i32,
) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle, u32), String> {
    let ua = to_wide(&format!("Valkyr/{}", env!("CARGO_PKG_VERSION")));
    let session = unsafe {
        WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Err("WinHttpOpen failed".into());
    }
    let session = WinHttpHandle(session);
    unsafe {
        let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 20_000, receive_timeout_ms);
    }

    let host_w = to_wide(host);
    let conn = unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443, 0) };
    if conn.is_null() {
        return Err(format!("WinHttpConnect({host}) failed"));
    }
    let conn = WinHttpHandle(conn);

    let verb_w = to_wide("GET");
    let path_w = to_wide(path);
    let req = unsafe {
        WinHttpOpenRequest(
            conn.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if req.is_null() {
        return Err(format!("WinHttpOpenRequest({path}) failed"));
    }
    let req = WinHttpHandle(req);

    let headers_w: Option<Vec<u16>> = if extra_headers.is_empty() {
        None
    } else {
        let mut joined = String::new();
        for (k, v) in extra_headers {
            joined.push_str(k);
            joined.push_str(": ");
            joined.push_str(v);
            joined.push_str("\r\n");
        }
        Some(joined.encode_utf16().collect())
    };

    unsafe {
        WinHttpSendRequest(req.0, headers_w.as_deref(), None, 0, 0, 0)
            .map_err(|e| format!("WinHttpSendRequest failed: {e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())
            .map_err(|e| format!("WinHttpReceiveResponse failed: {e}"))?;
    }

    let mut status_code = 0u32;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("WinHttpQueryHeaders failed: {e}"))?;
    }

    Ok((session, conn, req, status_code))
}

fn query_header_string(req: *mut core::ffi::c_void, query: u32, custom_name: Option<&str>) -> Option<String> {
    let name_w = custom_name.map(to_wide);
    let name_ptr = name_w
        .as_ref()
        .map(|w| PCWSTR(w.as_ptr()))
        .unwrap_or_else(PCWSTR::null);
    let mut buf = [0u16; 256];
    let mut byte_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
    unsafe {
        WinHttpQueryHeaders(
            req,
            query,
            name_ptr,
            Some(buf.as_mut_ptr().cast()),
            &mut byte_len,
            std::ptr::null_mut(),
        )
        .ok()?;
    }
    let u16_len = (byte_len as usize) / std::mem::size_of::<u16>();
    let slice = &buf[..u16_len.min(buf.len())];
    let trimmed = slice
        .iter()
        .position(|&c| c == 0)
        .map(|i| &slice[..i])
        .unwrap_or(slice);
    Some(String::from_utf16_lossy(trimmed).trim().to_string())
}

fn query_content_length(req: *mut core::ffi::c_void) -> Option<u64> {
    query_header_string(req, WINHTTP_QUERY_CONTENT_LENGTH, None)
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0)
}

/// Parse an HTTP `Content-Range` header such as `"bytes 1048576-2097151/10485760"` into `(start, total)`.
pub(crate) fn parse_content_range(header: &str) -> Option<(u64, Option<u64>)> {
    let rest = header.trim().strip_prefix("bytes ")?.trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_str, _end_str) = range_part.split_once('-')?;
    let start = start_str.trim().parse::<u64>().ok()?;
    let total = if total_part.trim() == "*" {
        None
    } else {
        total_part.trim().parse::<u64>().ok()
    };
    Some((start, total))
}

/// Public zero-dependency HTTPS GET returning UTF-8 text (reused for manifests and GitHub Releases API).
pub fn http_get_string(
    host: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
) -> Result<String, String> {
    let mut last_err = String::new();
    for attempt in 0..3u32 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(600 * attempt as u64));
        }
        match http_get_string_once(host, path, extra_headers) {
            Ok(s) => return Ok(s),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn http_get_string_once(
    host: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
) -> Result<String, String> {
    let (_s, _c, req, status_code) = open_https_request_opts(host, path, extra_headers, 25_000)?;
    if !(200..300).contains(&status_code) {
        return Err(format!(
            "HTTPS GET https://{host}{path} returned HTTP {status_code}"
        ));
    }
    let mut out = Vec::with_capacity(64 * 1024);
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        let mut read = 0u32;
        unsafe {
            WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
                .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
        }
        if read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..read as usize]);
        if out.len() > 16 * 1024 * 1024 {
            return Err("Response exceeded 16 MiB cap".into());
        }
    }
    String::from_utf8(out).map_err(|e| format!("Invalid UTF-8 response: {e}"))
}

fn winhttp_get_string(host: &str, path: &str) -> Result<String, String> {
    http_get_string(host, path, &[])
}

/// Public zero-dependency HTTPS file downloader (reused for system images, runtime, Magisk APK, and auto-updater).
pub fn download_https_to_file<F: FnMut(u64, u64)>(
    host: &str,
    path: &str,
    dest: &Path,
    expected_bytes: u64,
    mut on_bytes: F,
) -> Result<(), String> {
    download_https_to_file_resumable(host, path, dest, expected_bytes, &[], None, |done, total, _| {
        on_bytes(done, total);
    })
}

/// Stall-proof, auto-resuming HTTPS file downloader using HTTP `Range: bytes=N-` requests.
///
/// - Uses a 20-second per-read receive timeout so stalled TCP streams recover promptly instead of
///   hanging silently for minutes.
/// - Preserves the `.part` file across transient drops, resets, and cancellations so progress is
///   never lost and automatically resumes from the exact last flushed byte.
/// - Resets the consecutive-retry budget whenever forward progress is made, allowing multi-gigabyte
///   downloads to complete reliably over unstable connections.
pub fn download_https_to_file_resumable<F: FnMut(u64, u64, Option<&str>)>(
    host: &str,
    path: &str,
    dest: &Path,
    expected_bytes: u64,
    extra_headers: &[(&str, &str)],
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<(), String> {
    const MAX_CONSECUTIVE_RETRIES: u32 = 12;
    const RECEIVE_TIMEOUT_MS: i32 = 20_000;

    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::Acquire));
    if is_cancelled() {
        return Err("Download cancelled".into());
    }

    let tmp = dest.with_extension("part");
    let mut offset = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    if expected_bytes > 0 && offset > expected_bytes {
        let _ = fs::remove_file(&tmp);
        offset = 0;
    }

    let mut total_expected = expected_bytes;
    let mut buf = vec![0u8; 256 * 1024];
    let mut consecutive_failures = 0u32;
    let mut last_pct = 999u64;

    loop {
        if is_cancelled() {
            return Err("Download cancelled".into());
        }

        let range_val = (offset > 0).then(|| format!("bytes={offset}-"));
        let mut req_headers: Vec<(&str, &str)> = extra_headers.to_vec();
        if let Some(ref rv) = range_val {
            req_headers.push(("Range", rv.as_str()));
        }

        let attempt_res: Result<bool, String> = (|| {
            let (_s, _c, req, status_code) =
                open_https_request_opts(host, path, &req_headers, RECEIVE_TIMEOUT_MS)?;

            if status_code == 416 {
                // Range Not Satisfiable — either the `.part` file is already complete or stale.
                if total_expected > 0 && offset == total_expected {
                    return Ok(true);
                }
                let _ = fs::remove_file(&tmp);
                offset = 0;
                return Err("Server rejected resume offset (HTTP 416); restarting from 0".into());
            }

            if status_code != 200 && status_code != 206 {
                return Err(format!(
                    "HTTPS GET https://{host}{path} returned HTTP {status_code}"
                ));
            }

            let resp_content_len = query_content_length(req.0);
            let mut file = if status_code == 206 && offset > 0 {
                if let Some(cr) = query_header_string(req.0, WINHTTP_QUERY_CUSTOM, Some("Content-Range"))
                    && let Some((cr_start, cr_total)) = parse_content_range(&cr)
                {
                    if cr_start != offset {
                        return Err(format!(
                            "Resume offset mismatch (wanted {offset}, got {cr_start})"
                        ));
                    }
                    if let Some(t) = cr_total {
                        total_expected = t;
                    }
                } else if let Some(cl) = resp_content_len {
                    total_expected = offset.saturating_add(cl);
                }
                let mut f = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(false)
                    .open(&tmp)
                    .map_err(|e| format!("Open {} failed: {e}", tmp.display()))?;
                f.seek(SeekFrom::Start(offset))
                    .map_err(|e| format!("Seek {} failed: {e}", tmp.display()))?;
                f
            } else {
                // Server sent full 200 OK — start cleanly from byte 0.
                offset = 0;
                if let Some(cl) = resp_content_len {
                    total_expected = cl;
                }
                File::create(&tmp).map_err(|e| format!("Create {} failed: {e}", tmp.display()))?
            };

            let effective_total = total_expected.max(offset).max(1);
            if offset > 0 {
                on_progress(offset, effective_total, None);
            }

            let start_offset = offset;
            loop {
                if is_cancelled() {
                    let _ = file.flush();
                    return Err("Download cancelled".into());
                }
                let mut read = 0u32;
                let read_res = unsafe {
                    WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
                };
                if let Err(e) = read_res {
                    let _ = file.flush();
                    return Err(format!("Connection interrupted: {e}"));
                }
                if read == 0 {
                    break;
                }
                file.write_all(&buf[..read as usize])
                    .map_err(|e| format!("Disk write failed: {e}"))?;
                offset += read as u64;
                if offset > start_offset {
                    consecutive_failures = 0;
                }
                let denom = total_expected.max(offset).max(1);
                on_progress(offset, denom, None);

                if total_expected > 0
                    && let Some(raw_pct) = (offset * 100).checked_div(total_expected)
                {
                    let pct = raw_pct.min(100);
                    if pct >= last_pct + 5 || last_pct == 999 || pct == 100 {
                        print!(
                            "\r  Progress: {pct}% ({:.1} / {:.1} MiB)",
                            offset as f64 / 1_048_576.0,
                            total_expected as f64 / 1_048_576.0
                        );
                        let _ = std::io::stdout().flush();
                        last_pct = pct;
                    }
                }
            }

            file.flush().map_err(|e| format!("Flush failed: {e}"))?;
            if total_expected > 0 && offset < total_expected {
                return Err(format!(
                    "Stream ended early at {:.1} / {:.1} MiB",
                    offset as f64 / 1_048_576.0,
                    total_expected as f64 / 1_048_576.0
                ));
            }
            if total_expected > 0 && offset > total_expected {
                let got = offset;
                let _ = fs::remove_file(&tmp);
                offset = 0;
                return Err(format!(
                    "Downloaded size ({got} B) exceeded expected ({total_expected} B)"
                ));
            }
            println!();
            Ok(true)
        })();

        match attempt_res {
            Ok(true) => break,
            Ok(false) => continue,
            Err(e) => {
                if is_cancelled() {
                    return Err("Download cancelled (partial progress saved for resume)".into());
                }
                // Don't retry permanent client errors (except 416 handled above) or disk failures.
                let non_retryable = e.starts_with("Disk write failed")
                    || e.starts_with("Create ")
                    || e.contains("returned HTTP 404")
                    || e.contains("returned HTTP 403")
                    || e.contains("returned HTTP 401");
                if non_retryable || consecutive_failures >= MAX_CONSECUTIVE_RETRIES {
                    return Err(format!(
                        "{e} (after {consecutive_failures} retries; partial file kept for resume)"
                    ));
                }
                consecutive_failures += 1;
                let backoff_secs = (consecutive_failures as u64).min(6);
                let msg = format!(
                    "Connection stalled — resuming from {:.1} MiB (retry {consecutive_failures}/{MAX_CONSECUTIVE_RETRIES})...",
                    offset as f64 / 1_048_576.0
                );
                on_progress(offset, total_expected.max(offset).max(1), Some(&msg));
                // Sleep in small increments so Cancel responds immediately.
                for _ in 0..(backoff_secs * 10) {
                    if is_cancelled() {
                        return Err("Download cancelled (partial progress saved for resume)".into());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }

    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    if let Err(e) = fs::rename(&tmp, dest) {
        return Err(format!("Rename to {} failed: {e}", dest.display()));
    }
    Ok(())
}
