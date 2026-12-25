//! Zero-dependency GitHub Releases auto-updater for Valkyr.
//!
//! - Queries `https://api.github.com/repos/swiftxzs/valkyr/releases/latest` over native WinHTTP.
//! - Compares strict SemVer 2.0.0 versions against `CARGO_PKG_VERSION`.
//! - Downloads the matching per-user `Valkyr-<version>.msi` (for MSI installs) or portable
//!   `valkyr.exe` (for standalone installs) strictly from trusted GitHub release hosts, verifying
//!   exact file size and optional SHA-256 `digest`.
//! - Spawns a detached post-exit updater script with `-LiteralPath`, logging (`update.log`),
//!   exit-code checks, and same-volume atomic staging for portable updates.

use crate::images::{
    download_https_to_file_resumable, http_get_string, valkyr_data_dir, verify_file_checksum,
};
use std::cmp::Ordering as CmpOrdering;
use std::collections::HashMap;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows_core::PCWSTR;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_URL: &str = "https://github.com/swiftxzs/valkyr";
pub const RELEASES_URL: &str = "https://github.com/swiftxzs/valkyr/releases";
const GITHUB_API_HOST: &str = "api.github.com";
const LATEST_RELEASE_PATH: &str = "/repos/swiftxzs/valkyr/releases/latest";

const ALLOWED_DOWNLOAD_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    MsiPerUser,
    Portable,
}

impl InstallKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::MsiPerUser => "Windows Installer (Per-User MSI)",
            Self::Portable => "Portable Executable",
        }
    }
}

fn normalize_win_path_lower(p: &std::path::Path) -> String {
    let s = p.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    stripped
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase()
}

/// Detect whether the running `valkyr.exe` was installed via the per-user MSI
/// (`%LOCALAPPDATA%\Programs\Valkyr\valkyr.exe`) or launched as a portable binary.
pub fn detect_install_kind() -> InstallKind {
    let Ok(exe) = std::env::current_exe() else {
        return InstallKind::Portable;
    };
    let Some(parent) = exe.parent() else {
        return InstallKind::Portable;
    };
    let exe_dir = normalize_win_path_lower(parent);
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let msi_dir = normalize_win_path_lower(&PathBuf::from(local).join("Programs").join("Valkyr"));
        if exe_dir == msi_dir {
            return InstallKind::MsiPerUser;
        }
    }
    InstallKind::Portable
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    /// Optional hex SHA-256 digest from GitHub API (`"digest": "sha256:..."`).
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub title: String,
    pub notes: String,
    pub html_url: String,
    pub published_at: String,
    pub msi_asset: Option<ReleaseAsset>,
    pub exe_asset: Option<ReleaseAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheck {
    pub current: String,
    pub latest: ReleaseInfo,
    pub is_newer: bool,
}

#[derive(Debug, Clone)]
pub struct DownloadedUpdate {
    #[allow(dead_code)]
    pub version: String,
    pub path: PathBuf,
    pub is_msi: bool,
}

pub fn updates_dir() -> PathBuf {
    valkyr_data_dir().join("updates")
}

/// Clean up any leftover `.old` portable binary or old installer scripts on startup.
pub fn cleanup_old_updater_files() {
    if let Ok(exe) = std::env::current_exe() {
        let old = exe.with_extension("exe.old");
        if old.is_file() {
            let _ = fs::remove_file(old);
        }
    }
    let dir = updates_dir();
    let script = dir.join("apply_update.ps1");
    if script.is_file() {
        let _ = fs::remove_file(script);
    }
    if let Ok(entries) = fs::read_dir(&dir) {
        let cur_msi = format!("Valkyr-{CURRENT_VERSION}.msi");
        let cur_exe = format!("valkyr-{CURRENT_VERSION}.exe");
        for e in entries.flatten() {
            let p = e.path();
            if let Some(name) = p.file_name().and_then(|n| n.to_str())
                && (name == cur_msi || name == cur_exe)
            {
                let _ = fs::remove_file(p);
            }
        }
    }
}

/// Strict SemVer 2.0.0 representation (validates no path traversal, whitespace, or shell chars).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        compare_semver(self, other)
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

/// Parse `"v0.4.6"`, `"0.4.6-rc.1"`, or `"0.4.6+2026-12-25"` strictly per SemVer 2.0.0.
/// Rejects malformed strings, path separators, `..`, quotes, or whitespace.
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
        || trimmed.contains("..")
    {
        return None;
    }
    // Strip `+build` metadata FIRST per SemVer 2.0.0 so `+2026-12-25` is not mistaken for `-pre`!
    let without_build = trimmed.split('+').next()?;
    let (core, pre_str) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let major = parts[0].parse::<u64>().ok()?;
    let minor = parts[1].parse::<u64>().ok()?;
    let patch = parts[2].parse::<u64>().ok()?;
    let pre = if let Some(ps) = pre_str {
        if ps.is_empty() {
            return None;
        }
        let ids: Vec<String> = ps.split('.').map(str::to_string).collect();
        if ids.iter().any(|s| s.is_empty()) {
            return None;
        }
        ids
    } else {
        Vec::new()
    };
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

fn compare_semver(a: &SemVer, b: &SemVer) -> CmpOrdering {
    let num_cmp = (a.major, a.minor, a.patch).cmp(&(b.major, b.minor, b.patch));
    if num_cmp != CmpOrdering::Equal {
        return num_cmp;
    }
    match (a.pre.is_empty(), b.pre.is_empty()) {
        (true, true) => CmpOrdering::Equal,
        (true, false) => CmpOrdering::Greater, // stable > prerelease
        (false, true) => CmpOrdering::Less,
        (false, false) => {
            for (pa, pb) in a.pre.iter().zip(b.pre.iter()) {
                let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => CmpOrdering::Less, // numeric < alphanumeric
                    (Err(_), Ok(_)) => CmpOrdering::Greater,
                    (Err(_), Err(_)) => pa.cmp(pb),
                };
                if ord != CmpOrdering::Equal {
                    return ord;
                }
            }
            a.pre.len().cmp(&b.pre.len())
        }
    }
}

/// Returns `true` strictly when `candidate` is a newer semantic version than `current`.
pub fn is_version_newer(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };
    compare_semver(&cand, &cur) == CmpOrdering::Greater
}

/// Split an `https://host/path` URL into `(host, path)`.
pub fn parse_https_url(url: &str) -> Result<(String, String), String> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .ok_or_else(|| format!("Expected https:// URL, got: {url}"))?;
    let (host, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host.is_empty() || host.contains('@') || host.contains(' ') {
        return Err(format!("Invalid host in URL: {url}"));
    }
    Ok((host.to_string(), path.to_string()))
}

fn is_allowed_download_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    ALLOWED_DOWNLOAD_HOSTS.iter().any(|&h| lower == h)
}

/// Query GitHub Releases for the latest Valkyr release and compare against `CURRENT_VERSION`.
pub fn check_for_updates() -> Result<UpdateCheck, String> {
    let body = http_get_string(
        GITHUB_API_HOST,
        LATEST_RELEASE_PATH,
        &[
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
        ],
    )?;
    let latest = parse_github_release_json(&body)?;
    let is_newer = is_version_newer(CURRENT_VERSION, &latest.version);
    Ok(UpdateCheck {
        current: CURRENT_VERSION.to_string(),
        latest,
        is_newer,
    })
}

/// Download the matching update artifact (MSI for installed Valkyr, EXE for portable Valkyr)
/// strictly from trusted GitHub hosts and verify exact size + optional SHA-256 digest.
pub fn download_update<F: FnMut(u64, u64, &str)>(
    release: &ReleaseInfo,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<DownloadedUpdate, String> {
    let sv = parse_semver(&release.version)
        .ok_or_else(|| format!("Refusing update with invalid version '{}'", release.version))?;
    let safe_ver = if sv.pre.is_empty() {
        format!("{}.{}.{}", sv.major, sv.minor, sv.patch)
    } else {
        format!("{}.{}.{}-{}", sv.major, sv.minor, sv.patch, sv.pre.join("."))
    };

    let kind = detect_install_kind();
    let (asset, is_msi) = match kind {
        InstallKind::MsiPerUser => (
            release.msi_asset.as_ref().ok_or_else(|| {
                "Latest GitHub release has no Windows .msi installer asset for this MSI install."
                    .to_string()
            })?,
            true,
        ),
        InstallKind::Portable => (
            release.exe_asset.as_ref().ok_or_else(|| {
                "Latest GitHub release has no portable valkyr.exe asset for this portable install."
                    .to_string()
            })?,
            false,
        ),
    };

    let (host, path) = parse_https_url(&asset.download_url)?;
    if !is_allowed_download_host(&host) {
        return Err(format!(
            "Refusing update download from untrusted host '{host}'"
        ));
    }

    // For portable updates, stage into the executable's own directory so final swap is atomic
    // and we detect read-only / UAC-protected folders BEFORE closing Valkyr!
    let dest = if is_msi {
        let dir = updates_dir();
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
        dir.join(format!("Valkyr-{safe_ver}.msi"))
    } else {
        let cur_exe = std::env::current_exe()
            .map_err(|e| format!("Could not resolve current valkyr.exe path: {e}"))?;
        let parent = cur_exe
            .parent()
            .ok_or_else(|| "Invalid current executable directory".to_string())?;
        // Verify write permission before downloading/exiting.
        let probe = parent.join(".valkyr_write_test");
        fs::write(&probe, b"ok").map_err(|e| {
            format!(
                "Cannot write to {} ({e}) — move portable valkyr.exe to a writable folder or use the MSI installer.",
                parent.display()
            )
        })?;
        let _ = fs::remove_file(&probe);
        parent.join(format!("valkyr-{safe_ver}.new.exe"))
    };

    let label = format!("Downloading {}...", asset.name);
    on_progress(0, asset.size.max(1), &label);

    download_https_to_file_resumable(
        &host,
        &path,
        &dest,
        asset.size,
        &[],
        cancel,
        |done, total, status| {
            on_progress(done, total, status.unwrap_or(&label));
        },
    )?;

    let actual_size = fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    if actual_size < 100_000 || (asset.size > 0 && actual_size != asset.size) {
        let _ = fs::remove_file(&dest);
        return Err(format!(
            "Downloaded update size mismatch (expected {} bytes, got {actual_size})",
            asset.size
        ));
    }
    if let Some(ref expected_sha) = asset.sha256 {
        on_progress(actual_size, actual_size, "Verifying SHA-256 checksum...");
        if let Err(e) = verify_file_checksum(&dest, expected_sha) {
            let _ = fs::remove_file(&dest);
            return Err(format!("Update integrity verification failed: {e}"));
        }
    }

    Ok(DownloadedUpdate {
        version: safe_ver,
        path: dest,
        is_msi,
    })
}

/// Spawn a detached post-exit updater script that waits for the current `valkyr.exe` PID to close,
/// logs all output to `%LOCALAPPDATA%\Valkyr\updates\update.log`, installs the update, and relaunches.
pub fn launch_update_installer(downloaded: &DownloadedUpdate) -> Result<(), String> {
    let cur_exe = std::env::current_exe()
        .map_err(|e| format!("Could not resolve current valkyr.exe path: {e}"))?;
    let pid = std::process::id();
    let dir = updates_dir();
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    let script_path = dir.join("apply_update.ps1");
    let log_path = dir.join("update.log");
    let msi_log_path = dir.join("msiexec.log");

    let ps_quote = |s: &str| s.replace('\'', "''");
    let log_q = ps_quote(&log_path.to_string_lossy());
    let script = if downloaded.is_msi {
        let msi_q = ps_quote(&downloaded.path.to_string_lossy());
        let msi_log_q = ps_quote(&msi_log_path.to_string_lossy());
        let installed_exe = std::env::var("LOCALAPPDATA")
            .map(|l| PathBuf::from(l).join("Programs").join("Valkyr").join("valkyr.exe"))
            .unwrap_or_else(|_| cur_exe.clone());
        let launch_q = ps_quote(&installed_exe.to_string_lossy());
        let fallback_q = ps_quote(&cur_exe.to_string_lossy());
        format!(
            r#"$ErrorActionPreference = 'Stop'
$log = '{log_q}'
function Log($m) {{ Add-Content -LiteralPath $log -Value ("$(Get-Date -Format o) $m") -ErrorAction SilentlyContinue }}
Log "Updater starting for PID {pid}"
$origStart = (Get-Process -Id {pid} -ErrorAction SilentlyContinue).StartTime
for ($i = 0; $i -lt 300; $i++) {{
    $p = Get-Process -Id {pid} -ErrorAction SilentlyContinue
    if (-not $p -or ($origStart -and $p.StartTime -ne $origStart)) {{ break }}
    Start-Sleep -Milliseconds 100
}}
Start-Sleep -Milliseconds 300
$msi = '{msi_q}'
$msiLog = '{msi_log_q}'
$proc = Start-Process -FilePath 'msiexec.exe' -ArgumentList "/i `"$msi`" /passive /norestart /l*v `"$msiLog`"" -PassThru -Wait
Log "msiexec exited with code $($proc.ExitCode)"
Start-Sleep -Milliseconds 400
$exe = '{launch_q}'
if (-not (Test-Path -LiteralPath $exe)) {{ $exe = '{fallback_q}' }}
if (Test-Path -LiteralPath $exe) {{
    Start-Process -FilePath $exe
}}
"#
        )
    } else {
        let new_q = ps_quote(&downloaded.path.to_string_lossy());
        let cur_q = ps_quote(&cur_exe.to_string_lossy());
        let old_q = ps_quote(&cur_exe.with_extension("exe.old").to_string_lossy());
        format!(
            r#"$ErrorActionPreference = 'Stop'
$log = '{log_q}'
function Log($m) {{ Add-Content -LiteralPath $log -Value ("$(Get-Date -Format o) $m") -ErrorAction SilentlyContinue }}
Log "Portable updater starting for PID {pid}"
$origStart = (Get-Process -Id {pid} -ErrorAction SilentlyContinue).StartTime
for ($i = 0; $i -lt 300; $i++) {{
    $p = Get-Process -Id {pid} -ErrorAction SilentlyContinue
    if (-not $p -or ($origStart -and $p.StartTime -ne $origStart)) {{ break }}
    Start-Sleep -Milliseconds 100
}}
Start-Sleep -Milliseconds 300
$cur = '{cur_q}'
$old = '{old_q}'
$new = '{new_q}'
try {{
    if (Test-Path -LiteralPath $old) {{ Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue }}
    Move-Item -LiteralPath $cur -Destination $old -Force
    try {{
        Move-Item -LiteralPath $new -Destination $cur -Force
    }} catch {{
        Log "Swap failed: $_ — restoring backup"
        Move-Item -LiteralPath $old -Destination $cur -Force -ErrorAction SilentlyContinue
        throw
    }}
    Log "Portable swap succeeded"
    Start-Process -FilePath $cur
}} catch {{
    Log "Portable update error: $_"
}}
"#
        )
    };

    fs::write(&script_path, script)
        .map_err(|e| format!("Failed to write {}: {e}", script_path.display()))?;

    Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script_path)
        .spawn()
        .map_err(|e| format!("Failed to launch update helper: {e}"))?;

    Ok(())
}

/// Safely open an `https://` URL or existing local folder via Win32 `ShellExecuteW` (never `cmd.exe`!).
pub fn open_shell_target(target: &str) {
    let trimmed = target.trim();
    let is_https = trimmed.starts_with("https://") && !trimmed.contains(['\r', '\n', '"']);
    let is_local_dir = !is_https && std::path::Path::new(trimmed).exists();
    if !is_https && !is_local_dir {
        return;
    }
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let file: Vec<u16> = trimmed.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

// --- Minimal Zero-Dependency RFC 8259 JSON Parser (O(N), depth-bounded, safe surrogates) ---

const MAX_JSON_DEPTH: usize = 64;

#[derive(Debug, Clone)]
enum JsonVal {
    Null,
    Bool,
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(HashMap<String, JsonVal>),
}

impl JsonVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Num(n) if n.is_finite() && *n >= 0.0 && *n <= (u64::MAX as f64) => Some(*n as u64),
            _ => None,
        }
    }

    fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            Self::Arr(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&JsonVal> {
        match self {
            Self::Obj(m) => m.get(key),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_root(&mut self) -> Result<JsonVal, String> {
        let v = self.parse_val()?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(format!("Trailing JSON garbage at byte {}", self.pos));
        }
        Ok(v)
    }

    fn parse_val(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_obj(),
            Some(b'[') => self.parse_arr(),
            Some(b'"') => self.parse_str().map(JsonVal::Str),
            Some(b't') => self.expect_lit(b"true", JsonVal::Bool),
            Some(b'f') => self.expect_lit(b"false", JsonVal::Bool),
            Some(b'n') => self.expect_lit(b"null", JsonVal::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_num(),
            other => Err(format!("Unexpected JSON byte {:?} at {}", other, self.pos)),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], val: JsonVal) -> Result<JsonVal, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("Invalid JSON literal at {}", self.pos))
        }
    }

    fn parse_str(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("Expected '\"' at {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos).ok_or("Unterminated escape")?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                let saved = self.pos;
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + (((code as u32 - 0xD800) << 10)
                                            | (low as u32 - 0xDC00));
                                    out.push(char::from_u32(combined).unwrap_or('\u{FFFD}'));
                                } else {
                                    // Unpaired high surrogate: emit replacement char & rewind so next \u parses cleanly.
                                    out.push('\u{FFFD}');
                                    self.pos = saved;
                                }
                            } else {
                                out.push('\u{FFFD}');
                            }
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            out.push('\u{FFFD}');
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    _ => return Err(format!("Invalid JSON escape byte 0x{esc:02X}")),
                }
            } else {
                // O(1) UTF-8 slice directly from already-validated `&str` (no O(N^2) re-validation!).
                let rest = &self.input[self.pos..];
                let ch = rest.chars().next().ok_or("Unexpected EOF in JSON string")?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("Unterminated JSON string".into())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or("Truncated \\u escape")?;
        let s = std::str::from_utf8(slice).map_err(|_| "Invalid \\u escape")?;
        let v = u16::from_str_radix(s, 16).map_err(|_| "Invalid hex in \\u escape")?;
        self.pos += 4;
        Ok(v)
    }

    fn parse_num(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
            )
        {
            self.pos += 1;
        }
        let s = &self.input[start..self.pos];
        let n = s
            .parse::<f64>()
            .map_err(|_| format!("Invalid JSON number '{s}'"))?;
        if !n.is_finite() {
            return Err(format!("Non-finite JSON number '{s}'"));
        }
        Ok(JsonVal::Num(n))
    }

    fn parse_arr(&mut self) -> Result<JsonVal, String> {
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err("JSON nesting depth exceeded".into());
        }
        self.pos += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                self.depth -= 1;
                return Ok(JsonVal::Arr(items));
            }
            items.push(self.parse_val()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(format!("Expected ',' or ']' at {}", self.pos)),
            }
        }
    }

    fn parse_obj(&mut self) -> Result<JsonVal, String> {
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err("JSON nesting depth exceeded".into());
        }
        self.pos += 1; // '{'
        let mut map = HashMap::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                self.depth -= 1;
                return Ok(JsonVal::Obj(map));
            }
            let key = self.parse_str()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("Expected ':' after key '{key}' at {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_val()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonVal::Obj(map));
                }
                _ => return Err(format!("Expected ',' or '}}' at {}", self.pos)),
            }
        }
    }
}

pub fn parse_github_release_json(json: &str) -> Result<ReleaseInfo, String> {
    let root = JsonParser::new(json).parse_root()?;
    let tag = root
        .get("tag_name")
        .and_then(JsonVal::as_str)
        .ok_or("GitHub release JSON missing tag_name")?
        .to_string();
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    let title = root
        .get("name")
        .and_then(JsonVal::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Valkyr {tag}"));
    let notes = root
        .get("body")
        .and_then(JsonVal::as_str)
        .unwrap_or("")
        .replace("\r\n", "\n");
    let html_url = root
        .get("html_url")
        .and_then(JsonVal::as_str)
        .filter(|u| u.starts_with("https://github.com/swiftxzs/valkyr/"))
        .map(str::to_string)
        .unwrap_or_else(|| RELEASES_URL.to_string());
    let published_at = root
        .get("published_at")
        .and_then(JsonVal::as_str)
        .unwrap_or("")
        .to_string();

    let mut msi_asset: Option<ReleaseAsset> = None;
    let mut exe_asset: Option<ReleaseAsset> = None;
    if let Some(assets) = root.get("assets").and_then(JsonVal::as_arr) {
        for item in assets {
            let Some(name) = item.get("name").and_then(JsonVal::as_str) else {
                continue;
            };
            let Some(url) = item.get("browser_download_url").and_then(JsonVal::as_str) else {
                continue;
            };
            let size = item.get("size").and_then(JsonVal::as_u64).unwrap_or(0);
            let sha256 = item
                .get("digest")
                .and_then(JsonVal::as_str)
                .and_then(|d| d.strip_prefix("sha256:"))
                .filter(|h| h.len() == 64)
                .map(str::to_string);
            let lower = name.to_ascii_lowercase();
            if lower.contains("arm64") || lower.contains("aarch64") {
                continue;
            }
            let asset = ReleaseAsset {
                name: name.to_string(),
                download_url: url.to_string(),
                size,
                sha256,
            };
            if lower.starts_with("valkyr") && lower.ends_with(".msi") && msi_asset.is_none() {
                msi_asset = Some(asset);
            } else if lower.starts_with("valkyr") && lower.ends_with(".exe") && exe_asset.is_none() {
                exe_asset = Some(asset);
            }
        }
    }

    Ok(ReleaseInfo {
        version,
        tag,
        title,
        notes,
        html_url,
        published_at,
        msi_asset,
        exe_asset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_tags_and_prereleases() {
        assert!(is_version_newer("0.4.5", "0.4.6"));
        assert!(is_version_newer("0.4.5", "v0.5.0"));
        assert!(is_version_newer("0.4.5", "1.0.0"));
        assert!(!is_version_newer("0.4.6", "0.4.6"));
        assert!(!is_version_newer("0.4.6", "0.4.5"));
        assert!(is_version_newer("0.4.6-rc.1", "0.4.6"));
        assert!(is_version_newer("0.4.6-rc.1", "0.4.6-rc.2"));
        assert!(!is_version_newer("0.4.6", "0.4.6-rc.1"));
        assert!(!is_version_newer("0.4.6", "0.4.6+2026-12-25"));
        assert!(parse_semver("9.9.9+..\\evil").is_none());
        assert!(parse_semver("9.9.9-a\" /qn").is_none());
    }

    #[test]
    fn json_parser_handles_unpaired_surrogates_and_depth_limit() {
        let s = r#"{"tag_name":"v1.0.0","body":"bad \uD83D\u0041 ok"}"#;
        let rel = parse_github_release_json(s).expect("should not panic on unpaired surrogate");
        assert!(rel.notes.contains('\u{FFFD}'));
        assert!(rel.notes.contains('A'));

        let deep = format!("{}{}", "[".repeat(100), "]".repeat(100));
        assert!(JsonParser::new(&deep).parse_root().is_err());
    }

    #[test]
    fn parses_github_latest_release_payload() {
        let sample = r###"{
            "tag_name": "v0.4.6",
            "name": "Valkyr v0.4.6",
            "html_url": "https://github.com/swiftxzs/valkyr/releases/tag/v0.4.6",
            "published_at": "2026-12-25T08:00:00Z",
            "body": "## What's New\r\n- Auto-updater\r\n- Resumable \"downloads\" \u2713",
            "assets": [
                {
                    "name": "Valkyr-0.4.6.msi",
                    "size": 2547712,
                    "browser_download_url": "https://github.com/swiftxzs/valkyr/releases/download/v0.4.6/Valkyr-0.4.6.msi"
                },
                {
                    "name": "valkyr.exe",
                    "size": 4360704,
                    "browser_download_url": "https://github.com/swiftxzs/valkyr/releases/download/v0.4.6/valkyr.exe"
                }
            ]
        }"###;
        let rel = parse_github_release_json(sample).expect("parse release");
        assert_eq!(rel.version, "0.4.6");
        assert_eq!(rel.tag, "v0.4.6");
        assert!(rel.notes.contains("Resumable \"downloads\" ✓"));
        assert_eq!(rel.msi_asset.as_ref().unwrap().name, "Valkyr-0.4.6.msi");
        assert_eq!(rel.msi_asset.as_ref().unwrap().size, 2_547_712);
        assert_eq!(rel.exe_asset.as_ref().unwrap().name, "valkyr.exe");
    }

    #[test]
    fn parses_https_urls() {
        let (h, p) = parse_https_url("https://github.com/swiftxzs/valkyr/releases/download/v0.4.6/Valkyr-0.4.6.msi")
            .unwrap();
        assert_eq!(h, "github.com");
        assert_eq!(p, "/swiftxzs/valkyr/releases/download/v0.4.6/Valkyr-0.4.6.msi");
    }
}
