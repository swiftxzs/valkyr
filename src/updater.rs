//! Zero-dependency GitHub Releases auto-updater for Valkyr.
//!
//! - Queries `https://api.github.com/repos/swiftxzs/valkyr/releases/latest` over native WinHTTP.
//! - Compares semantic versions against `CARGO_PKG_VERSION`.
//! - Downloads the matching per-user `Valkyr-<version>.msi` (for MSI installs) or portable
//!   `valkyr.exe` (for standalone installs) using Valkyr's resumable downloader.
//! - Spawns a detached post-exit updater script that waits for `valkyr.exe` to close cleanly,
//!   applies the update with zero UAC prompt, and automatically relaunches the new version.

use crate::images::{download_https_to_file_resumable, http_get_string, valkyr_data_dir};
use std::collections::HashMap;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_URL: &str = "https://github.com/swiftxzs/valkyr";
pub const RELEASES_URL: &str = "https://github.com/swiftxzs/valkyr/releases";
const GITHUB_API_HOST: &str = "api.github.com";
const LATEST_RELEASE_PATH: &str = "/repos/swiftxzs/valkyr/releases/latest";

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

/// Detect whether the running `valkyr.exe` was installed via the per-user MSI
/// (`%LOCALAPPDATA%\Programs\Valkyr\valkyr.exe`) or launched as a portable binary.
pub fn detect_install_kind() -> InstallKind {
    let Ok(exe) = std::env::current_exe() else {
        return InstallKind::Portable;
    };
    let exe_lower = exe.to_string_lossy().to_ascii_lowercase();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let msi_dir = PathBuf::from(local)
            .join("Programs")
            .join("Valkyr")
            .to_string_lossy()
            .to_ascii_lowercase();
        if exe_lower.starts_with(&msi_dir) {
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
    // Remove previously applied installers from older versions.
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

/// Parse `"v0.4.6"` or `"0.4.6-beta.1"` into `(major, minor, patch, is_prerelease)`.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let (core, is_pre) = match trimmed.split_once('-') {
        Some((c, _)) => (c, true),
        None => (trimmed, false),
    };
    let core = core.split('+').next().unwrap_or(core);
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch, is_pre))
}

/// Returns `true` strictly when `candidate` is a newer semantic version than `current`.
pub fn is_version_newer(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };
    let cur_num = (cur.0, cur.1, cur.2);
    let cand_num = (cand.0, cand.1, cand.2);
    if cand_num != cur_num {
        return cand_num > cur_num;
    }
    // Same numeric triple: stable release is newer than a pre-release.
    cur.3 && !cand.3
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
    if host.is_empty() {
        return Err(format!("Missing host in URL: {url}"));
    }
    Ok((host.to_string(), path.to_string()))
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

/// Download the appropriate update artifact (MSI for installed Valkyr, EXE for portable Valkyr)
/// using Valkyr's resumable WinHTTP downloader.
pub fn download_update<F: FnMut(u64, u64, &str)>(
    release: &ReleaseInfo,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<DownloadedUpdate, String> {
    let kind = detect_install_kind();
    let (asset, is_msi) = match kind {
        InstallKind::MsiPerUser => {
            if let Some(msi) = &release.msi_asset {
                (msi, true)
            } else if let Some(exe) = &release.exe_asset {
                (exe, false)
            } else {
                return Err("Latest GitHub release has no downloadable Windows asset.".into());
            }
        }
        InstallKind::Portable => {
            if let Some(exe) = &release.exe_asset {
                (exe, false)
            } else if let Some(msi) = &release.msi_asset {
                (msi, true)
            } else {
                return Err("Latest GitHub release has no downloadable Windows asset.".into());
            }
        }
    };

    let (host, path) = parse_https_url(&asset.download_url)?;
    let dir = updates_dir();
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    let filename = if is_msi {
        format!("Valkyr-{}.msi", release.version)
    } else {
        format!("valkyr-{}.exe", release.version)
    };
    let dest = dir.join(filename);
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
    if actual_size < 100_000 {
        let _ = fs::remove_file(&dest);
        return Err(format!(
            "Downloaded update file looks corrupt ({actual_size} bytes)"
        ));
    }

    Ok(DownloadedUpdate {
        version: release.version.clone(),
        path: dest,
        is_msi,
    })
}

/// Spawn a detached post-exit updater script that waits for the current `valkyr.exe` PID to close,
/// installs the update (MSI `/passive` or portable EXE atomic swap), and relaunches Valkyr.
pub fn launch_update_installer(downloaded: &DownloadedUpdate) -> Result<(), String> {
    let cur_exe = std::env::current_exe()
        .map_err(|e| format!("Could not resolve current valkyr.exe path: {e}"))?;
    let pid = std::process::id();
    let dir = updates_dir();
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    let script_path = dir.join("apply_update.ps1");

    let ps_quote = |s: &str| s.replace('\'', "''");
    let script = if downloaded.is_msi {
        let msi_q = ps_quote(&downloaded.path.to_string_lossy());
        let installed_exe = std::env::var("LOCALAPPDATA")
            .map(|l| PathBuf::from(l).join("Programs").join("Valkyr").join("valkyr.exe"))
            .unwrap_or_else(|_| cur_exe.clone());
        let launch_q = ps_quote(&installed_exe.to_string_lossy());
        let fallback_q = ps_quote(&cur_exe.to_string_lossy());
        format!(
            r#"$ErrorActionPreference = 'SilentlyContinue'
$pidToWait = {pid}
for ($i = 0; $i -lt 200; $i++) {{
    if (-not (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue)) {{ break }}
    Start-Sleep -Milliseconds 100
}}
Start-Sleep -Milliseconds 300
$msi = '{msi_q}'
$proc = Start-Process -FilePath 'msiexec.exe' -ArgumentList @('/i', $msi, '/passive', '/norestart') -PassThru -Wait
Start-Sleep -Milliseconds 400
$exe = '{launch_q}'
if (-not (Test-Path $exe)) {{ $exe = '{fallback_q}' }}
if (Test-Path $exe) {{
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
$pidToWait = {pid}
for ($i = 0; $i -lt 200; $i++) {{
    if (-not (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue)) {{ break }}
    Start-Sleep -Milliseconds 100
}}
Start-Sleep -Milliseconds 300
$cur = '{cur_q}'
$old = '{old_q}'
$new = '{new_q}'
if (Test-Path $old) {{ Remove-Item -Force $old -ErrorAction SilentlyContinue }}
Move-Item -Force $cur $old
try {{
    Move-Item -Force $new $cur
}} catch {{
    Move-Item -Force $old $cur -ErrorAction SilentlyContinue
    throw
}}
Start-Process -FilePath $cur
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

/// Open a URL or local folder in Windows Explorer / default browser.
pub fn open_shell_target(target: &str) {
    let _ = Command::new("cmd.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["/C", "start", "", target])
        .spawn();
}

// --- Minimal Zero-Dependency RFC 8259 JSON Parser (for GitHub Releases API) ---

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
            Self::Num(n) if *n >= 0.0 => Some(*n as u64),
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
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n') {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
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
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                        {
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            let combined =
                                0x10000 + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            if let Some(ch) = char::from_u32(combined) {
                                out.push(ch);
                            }
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    _ => out.push(esc as char),
                }
            } else {
                // Advance one UTF-8 character safely.
                let rest = std::str::from_utf8(&self.bytes[self.pos..])
                    .map_err(|e| format!("Invalid UTF-8 in JSON string: {e}"))?;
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
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "Bad number")?;
        let n = s
            .parse::<f64>()
            .map_err(|_| format!("Invalid JSON number '{s}'"))?;
        Ok(JsonVal::Num(n))
    }

    fn parse_arr(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(JsonVal::Arr(items));
            }
            items.push(self.parse_val()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(format!("Expected ',' or ']' at {}", self.pos)),
            }
        }
    }

    fn parse_obj(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '{'
        let mut map = HashMap::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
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
                    return Ok(JsonVal::Obj(map));
                }
                _ => return Err(format!("Expected ',' or '}}' at {}", self.pos)),
            }
        }
    }
}

pub fn parse_github_release_json(json: &str) -> Result<ReleaseInfo, String> {
    let root = JsonParser::new(json).parse_val()?;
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
            let lower = name.to_ascii_lowercase();
            let asset = ReleaseAsset {
                name: name.to_string(),
                download_url: url.to_string(),
                size,
            };
            if lower.ends_with(".msi") && msi_asset.is_none() {
                msi_asset = Some(asset);
            } else if lower.ends_with(".exe") && exe_asset.is_none() {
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
        assert!(!is_version_newer("0.4.6", "0.4.6-rc.1"));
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
