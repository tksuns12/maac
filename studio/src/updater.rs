//! Cross-platform self-updater for MaaC Studio using GitHub Releases + SHA-256 verification.
//!
//! Uses only the OS's native `curl` (HTTPS/TLS 1.2+) and `tar` / PowerShell `Expand-Archive`,
//! combined with `maac::bundle::sha256_digest` for cryptographic verification, keeping
//! `studio/` free of heavyweight HTTP/TLS crate dependencies.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use maac::bundle::sha256_digest;
use serde::Deserialize;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const RELEASES_API_URL: &str = "https://api.github.com/repos/tksuns12/maac/releases/latest";
pub const RELEASES_PAGE_PREFIX: &str = "https://github.com/tksuns12/maac/releases/";
pub const RELEASES_DOWNLOAD_PREFIX: &str = "https://github.com/tksuns12/maac/releases/download/";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateInfo {
    pub version: String,
    pub tag: String,
    pub release_url: String,
    pub release_summary: String,
    pub archive_name: Option<String>,
    pub archive_url: Option<String>,
    pub sha256_url: Option<String>,
    pub archive_size_bytes: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateCheckOutcome {
    UpToDate { current: String },
    Available(Box<UpdateInfo>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstallTarget {
    /// Packaged macOS `MaaC Studio.app` bundle (`.../MaaC Studio.app`).
    MacAppBundle(PathBuf),
    /// Standalone installed executable (`maac-studio` / `maac-studio.exe`).
    StandaloneBinary(PathBuf),
    /// Running directly out of a Cargo build directory (`target/debug` or `target/release`).
    DevBuild(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available,
    Installing(String),
    Error(String),
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// `true` for final releases (`0.7.7`), `false` for pre-releases (`0.7.7-rc.1`),
    /// matching SemVer precedence where final > pre-release.
    pub is_stable: bool,
    pub pre: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Returns `true` when automatic startup update checks are allowed.
pub fn auto_check_enabled() -> bool {
    match std::env::var("MAAC_STUDIO_NO_UPDATE_CHECK") {
        Ok(val) => {
            let v = val.trim();
            !(v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes"))
        }
        Err(_) => true,
    }
}

/// Parse a `vX.Y.Z` or `X.Y.Z[-pre]` semantic version string.
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let no_build = stripped.split('+').next().unwrap_or(stripped);
    let (core, pre) = match no_build.split_once('-') {
        Some((c, p)) => (c, p.to_owned()),
        None => (no_build, String::new()),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let is_stable = pre.is_empty();
    Some(SemVer {
        major,
        minor,
        patch,
        is_stable,
        pre,
    })
}

/// Returns `true` iff `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Return `(target_triple, archive_extension)` for prebuilt MaaC Studio archives.
pub fn current_platform_asset_spec() -> Option<(&'static str, &'static str)> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some(("aarch64-apple-darwin", ".tar.gz"))
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some(("x86_64-unknown-linux-gnu", ".tar.gz"))
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some(("x86_64-pc-windows-msvc", ".zip"))
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        None
    }
}

/// Parse GitHub `/releases/latest` JSON and check whether it is newer than `current_version`.
pub fn parse_github_release_json(
    json_bytes: &[u8],
    current_version: &str,
    platform_spec: Option<(&str, &str)>,
) -> Result<UpdateCheckOutcome, String> {
    let rel: GhRelease = serde_json::from_slice(json_bytes)
        .map_err(|err| format!("failed to parse GitHub release metadata: {err}"))?;
    if rel.draft || rel.prerelease {
        return Ok(UpdateCheckOutcome::UpToDate {
            current: current_version.to_owned(),
        });
    }
    let version = rel
        .tag_name
        .trim()
        .strip_prefix('v')
        .unwrap_or(rel.tag_name.trim())
        .to_owned();
    if !is_newer_version(current_version, &version) {
        return Ok(UpdateCheckOutcome::UpToDate {
            current: current_version.to_owned(),
        });
    }

    let release_url = if rel.html_url.starts_with(RELEASES_PAGE_PREFIX) {
        rel.html_url
    } else {
        format!("{RELEASES_PAGE_PREFIX}tag/{}", rel.tag_name.trim())
    };

    let release_summary = rel
        .body
        .as_deref()
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or("New MaaC Studio release available.")
        .chars()
        .take(140)
        .collect::<String>();

    let (mut archive_name, mut archive_url, mut sha256_url, mut archive_size_bytes) =
        (None, None, None, None);

    if let Some((triple, ext)) = platform_spec {
        let expected_archive = format!("maac-studio-v{version}-{triple}{ext}");
        let expected_sha = format!("{expected_archive}.sha256");
        let arch = rel.assets.iter().find(|a| a.name == expected_archive);
        let sha = rel.assets.iter().find(|a| a.name == expected_sha);
        if let (Some(a), Some(s)) = (arch, sha) {
            if a.browser_download_url.starts_with(RELEASES_DOWNLOAD_PREFIX)
                && s.browser_download_url.starts_with(RELEASES_DOWNLOAD_PREFIX)
            {
                archive_name = Some(a.name.clone());
                archive_url = Some(a.browser_download_url.clone());
                sha256_url = Some(s.browser_download_url.clone());
                archive_size_bytes = (a.size > 0).then_some(a.size);
            }
        }
    }

    Ok(UpdateCheckOutcome::Available(Box::new(UpdateInfo {
        version,
        tag: rel.tag_name.trim().to_owned(),
        release_url,
        release_summary,
        archive_name,
        archive_url,
        sha256_url,
        archive_size_bytes,
    })))
}

/// Parse a standard `.sha256` file (`"<64 hex>  <filename>"` or `"<64 hex>"`) into lowercase hex.
pub fn parse_sha256_file(text: &str) -> Result<String, String> {
    let token = text
        .split_whitespace()
        .next()
        .ok_or_else(|| "empty .sha256 checksum file".to_owned())?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid SHA-256 digest format: '{token}'"));
    }
    Ok(token.to_ascii_lowercase())
}

/// Verify an archive's bytes against the text of its `.sha256` file.
pub fn verify_archive_sha256(archive_bytes: &[u8], sha256_text: &str) -> Result<(), String> {
    let expected = parse_sha256_file(sha256_text)?;
    let actual_prefixed = sha256_digest(archive_bytes);
    let actual = actual_prefixed
        .strip_prefix("sha256:")
        .unwrap_or(&actual_prefixed);
    if actual.eq_ignore_ascii_case(&expected) {
        Ok(())
    } else {
        Err(format!(
            "SHA-256 mismatch: expected {expected}, got {actual}"
        ))
    }
}

/// Classify the currently running MaaC Studio executable path.
pub fn detect_install_target(exe_path: &Path) -> InstallTarget {
    if let Some(macos_dir) = exe_path.parent() {
        if macos_dir.file_name().and_then(|n| n.to_str()) == Some("MacOS") {
            if let Some(contents_dir) = macos_dir.parent() {
                if contents_dir.file_name().and_then(|n| n.to_str()) == Some("Contents") {
                    if let Some(app_dir) = contents_dir.parent() {
                        if app_dir
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
                        {
                            return InstallTarget::MacAppBundle(app_dir.to_path_buf());
                        }
                    }
                }
            }
        }
    }

    let components: Vec<String> = exe_path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    for win in components.windows(2) {
        if win[0] == "target" && (win[1] == "debug" || win[1] == "release") {
            return InstallTarget::DevBuild(exe_path.to_path_buf());
        }
    }

    InstallTarget::StandaloneBinary(exe_path.to_path_buf())
}

/// Check GitHub Releases for a newer MaaC Studio version (blocking; call off UI thread).
pub fn check_for_updates() -> Result<UpdateCheckOutcome, String> {
    let bytes = fetch_https_bytes(RELEASES_API_URL, true)?;
    parse_github_release_json(&bytes, CURRENT_VERSION, current_platform_asset_spec())
}

/// Open an official GitHub Release URL in the system default web browser.
pub fn open_release_url(url: &str) -> Result<(), String> {
    if !url.starts_with(RELEASES_PAGE_PREFIX) {
        return Err("refused to open unexpected URL".into());
    }
    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(url).status();
    #[cfg(target_os = "linux")]
    let status = Command::new("xdg-open").arg(url).status();
    #[cfg(target_os = "windows")]
    let status = Command::new("cmd").args(["/C", "start", "", url]).status();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let status: std::io::Result<std::process::ExitStatus> = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "unsupported platform",
    ));

    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("browser launcher exited with status {s}")),
        Err(err) => Err(format!("failed to open browser: {err}")),
    }
}

/// Download, SHA-256 verify, extract, and schedule an atomic self-update + relaunch.
///
/// When this returns `Ok(message)`, the detached swap helper is running and waiting for
/// the current process to exit; the caller should immediately stop audio and call `iced::exit()`.
pub fn download_and_schedule_update(
    info: &UpdateInfo,
    reopen_project: Option<&Path>,
) -> Result<String, String> {
    let archive_url = info
        .archive_url
        .as_deref()
        .ok_or_else(|| "no prebuilt MaaC Studio archive for this platform".to_owned())?;
    let sha256_url = info
        .sha256_url
        .as_deref()
        .ok_or_else(|| "release is missing a .sha256 checksum file".to_owned())?;
    let archive_name = info
        .archive_name
        .as_deref()
        .ok_or_else(|| "missing archive filename".to_owned())?;

    if !archive_url.starts_with(RELEASES_DOWNLOAD_PREFIX)
        || !sha256_url.starts_with(RELEASES_DOWNLOAD_PREFIX)
    {
        return Err("refused update URL outside github.com/tksuns12/maac/releases".into());
    }

    let current_exe = std::env::current_exe()
        .map_err(|err| format!("failed to locate current executable: {err}"))?;
    let target = detect_install_target(&current_exe);
    let target_replace_path = match &target {
        InstallTarget::MacAppBundle(app_dir) => app_dir.clone(),
        InstallTarget::StandaloneBinary(bin) => bin.clone(),
        InstallTarget::DevBuild(_) => {
            return Err(
                "Running a local cargo dev build — pull & rebuild from source, or click Notes to download a release."
                    .into(),
            );
        }
    };

    ensure_parent_writable(&target_replace_path)?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let staging_root =
        std::env::temp_dir().join(format!("maac-studio-update-{}-{stamp}", std::process::id()));
    let extract_dir = staging_root.join("extracted");
    fs::create_dir_all(&extract_dir)
        .map_err(|err| format!("failed to create update staging directory: {err}"))?;

    let result = (|| -> Result<String, String> {
        let sha_bytes = fetch_https_bytes(sha256_url, false)?;
        let sha_text = String::from_utf8(sha_bytes)
            .map_err(|err| format!("invalid UTF-8 in .sha256 file: {err}"))?;

        let archive_path = staging_root.join(archive_name);
        download_https_to_file(archive_url, &archive_path)?;

        let archive_bytes = fs::read(&archive_path)
            .map_err(|err| format!("failed to read downloaded archive: {err}"))?;
        verify_archive_sha256(&archive_bytes, &sha_text)?;

        extract_archive(&archive_path, &extract_dir)?;

        let staged_source = match &target {
            InstallTarget::MacAppBundle(_) => find_extracted_app_bundle(&extract_dir)
                .ok_or_else(|| "extracted archive did not contain MaaC Studio.app".to_owned())?,
            InstallTarget::StandaloneBinary(_) => {
                let exe_name = if cfg!(windows) {
                    "maac-studio.exe"
                } else {
                    "maac-studio"
                };
                find_extracted_binary(&extract_dir, exe_name)
                    .ok_or_else(|| format!("extracted archive did not contain {exe_name}"))?
            }
            InstallTarget::DevBuild(_) => unreachable!(),
        };

        spawn_swap_helper(
            &target,
            &target_replace_path,
            &staged_source,
            &staging_root,
            reopen_project,
        )?;

        Ok(format!(
            "Verified v{} (SHA-256 OK) — restarting MaaC Studio…",
            info.version
        ))
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(&staging_root);
    }
    result
}

fn ensure_parent_writable(target_path: &Path) -> Result<(), String> {
    let parent = target_path.parent().ok_or_else(|| {
        format!(
            "target path has no parent directory: {}",
            target_path.display()
        )
    })?;
    let probe = parent.join(format!(".maac-update-probe-{}", std::process::id()));
    match fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(err) => Err(format!(
            "Install folder '{}' is not writable ({err}). Move MaaC Studio to a writable folder (e.g. /Applications or your home directory) and retry.",
            parent.display()
        )),
    }
}

fn curl_binary() -> &'static str {
    #[cfg(windows)]
    {
        "curl.exe"
    }
    #[cfg(not(windows))]
    {
        "curl"
    }
}

fn fetch_https_bytes(url: &str, github_api: bool) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(curl_binary());
    cmd.args([
        "-fsSL",
        "--proto",
        "=https",
        "--tlsv1.2",
        "--connect-timeout",
        "8",
        "--max-time",
        "20",
        "-H",
        &format!("User-Agent: MaaC-Studio/{CURRENT_VERSION}"),
    ]);
    if github_api {
        cmd.args([
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "X-GitHub-Api-Version: 2022-11-28",
        ]);
    }
    cmd.arg(url);

    let out = cmd
        .output()
        .map_err(|err| format!("failed to run {}: {err}", curl_binary()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("HTTP request failed ({})", out.status)
        } else {
            stderr
        });
    }
    Ok(out.stdout)
}

fn download_https_to_file(url: &str, dest: &Path) -> Result<(), String> {
    let out = Command::new(curl_binary())
        .args([
            "-fsSL",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--connect-timeout",
            "10",
            "--max-time",
            "300",
            "-H",
            &format!("User-Agent: MaaC-Studio/{CURRENT_VERSION}"),
            "-o",
        ])
        .arg(dest)
        .arg(url)
        .output()
        .map_err(|err| format!("failed to run {}: {err}", curl_binary()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("download failed ({})", out.status)
        } else {
            format!("download failed: {stderr}")
        });
    }
    Ok(())
}

fn extract_archive(archive_path: &Path, extract_dir: &Path) -> Result<(), String> {
    let lower = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        let out = Command::new("tar")
            .arg("-xzf")
            .arg(archive_path)
            .arg("-C")
            .arg(extract_dir)
            .output()
            .map_err(|err| format!("failed to invoke tar: {err}"))?;
        if !out.status.success() {
            return Err(format!(
                "tar extraction failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(())
    } else if lower.ends_with(".zip") {
        #[cfg(windows)]
        {
            let out = Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "param($src,$dst) Expand-Archive -LiteralPath $src -DestinationPath $dst -Force",
                ])
                .arg(archive_path)
                .arg(extract_dir)
                .output()
                .map_err(|err| format!("failed to invoke PowerShell Expand-Archive: {err}"))?;
            if !out.status.success() {
                return Err(format!(
                    "zip extraction failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let out = Command::new("unzip")
                .arg("-q")
                .arg(archive_path)
                .arg("-d")
                .arg(extract_dir)
                .output()
                .map_err(|err| format!("failed to invoke unzip: {err}"))?;
            if !out.status.success() {
                return Err(format!(
                    "unzip failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(())
        }
    } else {
        Err(format!(
            "unsupported update archive format: {}",
            archive_path.display()
        ))
    }
}

fn find_extracted_app_bundle(root: &Path) -> Option<PathBuf> {
    find_in_tree(root, 3, &|p| {
        p.is_dir()
            && p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("app"))
            && p.join("Contents/MacOS/maac-studio").is_file()
    })
}

fn find_extracted_binary(root: &Path, exe_name: &str) -> Option<PathBuf> {
    find_in_tree(root, 3, &|p| {
        p.is_file() && p.file_name().and_then(|n| n.to_str()) == Some(exe_name)
    })
}

fn find_in_tree(dir: &Path, max_depth: usize, pred: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    if pred(dir) {
        return Some(dir.to_path_buf());
    }
    if max_depth == 0 {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if pred(&p) {
            return Some(p);
        }
        if p.is_dir() {
            if let Some(found) = find_in_tree(&p, max_depth - 1, pred) {
                return Some(found);
            }
        }
    }
    None
}

/// POSIX helper script that waits for the old PID to exit, swaps the bundle/binary
/// with backup & rollback, removes macOS quarantine if applicable, and relaunches.
#[cfg(any(unix, test))]
pub fn posix_swap_script() -> &'static str {
    r#"pid="$1"
target="$2"
src="$3"
tmpdir="$4"
mode="$5"
proj="$6"

i=0
while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 150 ]; do
  sleep 0.1
  i=$((i + 1))
done

backup="${target}.maac-update-bak"
rm -rf "$backup"
if [ -e "$target" ]; then
  mv "$target" "$backup" || exit 1
fi
if mv "$src" "$target"; then
  rm -rf "$backup"
else
  if [ -e "$backup" ]; then
    mv "$backup" "$target"
  fi
  exit 1
fi

if [ "$mode" = "macos_app" ]; then
  xattr -dr com.apple.quarantine "$target" 2>/dev/null || true
  rm -rf "$tmpdir"
  if [ -n "$proj" ]; then
    open -n "$target" --args "$proj"
  else
    open -n "$target"
  fi
else
  chmod +x "$target" 2>/dev/null || true
  rm -rf "$tmpdir"
  if [ -n "$proj" ]; then
    "$target" "$proj" >/dev/null 2>&1 &
  else
    "$target" >/dev/null 2>&1 &
  fi
fi
"#
}

/// Windows PowerShell helper script that waits for the old PID to exit, swaps
/// `maac-studio.exe` with backup & rollback, and relaunches cleanly.
#[cfg(any(windows, test))]
pub fn windows_swap_script() -> &'static str {
    r#"param(
    [Parameter(Mandatory = $true)][int]$OldPid,
    [Parameter(Mandatory = $true)][string]$TargetPath,
    [Parameter(Mandatory = $true)][string]$SourcePath,
    [Parameter(Mandatory = $true)][string]$StagingRoot,
    [string]$ProjectPath = ""
)
$ErrorActionPreference = "Stop"

for ($i = 0; $i -lt 150; $i++) {
    if (-not (Get-Process -Id $OldPid -ErrorAction SilentlyContinue)) {
        break
    }
    Start-Sleep -Milliseconds 100
}

$Backup = "$TargetPath.maac-update-bak"
if (Test-Path -LiteralPath $Backup) {
    Remove-Item -LiteralPath $Backup -Force -ErrorAction SilentlyContinue
}
try {
    if (Test-Path -LiteralPath $TargetPath) {
        Move-Item -LiteralPath $TargetPath -Destination $Backup -Force
    }
    Move-Item -LiteralPath $SourcePath -Destination $TargetPath -Force
    if (Test-Path -LiteralPath $Backup) {
        Remove-Item -LiteralPath $Backup -Force -ErrorAction SilentlyContinue
    }
}
catch {
    if ((Test-Path -LiteralPath $Backup) -and (-not (Test-Path -LiteralPath $TargetPath))) {
        Move-Item -LiteralPath $Backup -Destination $TargetPath -Force -ErrorAction SilentlyContinue
    }
    exit 1
}

if ($ProjectPath -ne "") {
    Start-Process -FilePath $TargetPath -ArgumentList @($ProjectPath)
}
else {
    Start-Process -FilePath $TargetPath
}
Start-Sleep -Milliseconds 500
Remove-Item -LiteralPath $StagingRoot -Recurse -Force -ErrorAction SilentlyContinue
"#
}

fn spawn_swap_helper(
    target: &InstallTarget,
    target_replace_path: &Path,
    staged_source: &Path,
    staging_root: &Path,
    reopen_project: Option<&Path>,
) -> Result<(), String> {
    let pid_str = std::process::id().to_string();
    let proj_str = reopen_project
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    #[cfg(unix)]
    {
        let mode = match target {
            InstallTarget::MacAppBundle(_) => "macos_app",
            InstallTarget::StandaloneBinary(_) => "binary",
            InstallTarget::DevBuild(_) => return Err("cannot self-update dev build".into()),
        };
        Command::new("sh")
            .arg("-c")
            .arg(posix_swap_script())
            .arg("maac-studio-updater")
            .arg(&pid_str)
            .arg(target_replace_path)
            .arg(staged_source)
            .arg(staging_root)
            .arg(mode)
            .arg(&proj_str)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("failed to launch update helper: {err}"))?;
        Ok(())
    }

    #[cfg(windows)]
    {
        let _ = target;
        let script_path = staging_root.join("apply-update.ps1");
        fs::write(&script_path, windows_swap_script())
            .map_err(|err| format!("failed to write Windows update helper: {err}"))?;
        Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&script_path)
            .arg("-OldPid")
            .arg(&pid_str)
            .arg("-TargetPath")
            .arg(target_replace_path)
            .arg("-SourcePath")
            .arg(staged_source)
            .arg("-StagingRoot")
            .arg(staging_root)
            .arg("-ProjectPath")
            .arg(&proj_str)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("failed to launch Windows update helper: {err}"))?;
        Ok(())
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (
            target,
            target_replace_path,
            staged_source,
            staging_root,
            pid_str,
            proj_str,
        );
        Err("in-place self-update is not supported on this OS".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_compares_semver_cleanly() {
        assert!(is_newer_version("0.7.6", "v0.7.7"));
        assert!(is_newer_version("0.7.6", "0.10.0"));
        assert!(is_newer_version("0.7.7-rc.1", "0.7.7"));
        assert!(!is_newer_version("0.7.6", "0.7.6"));
        assert!(!is_newer_version("0.7.7", "0.7.6"));
        assert!(!is_newer_version("0.7.7", "0.7.7-rc.2"));
        assert_eq!(parse_semver("not-a-version"), None);
    }

    #[test]
    fn parses_github_release_json_and_matches_platform_assets() {
        let payload = br###"{
          "tag_name": "v0.8.0",
          "html_url": "https://github.com/tksuns12/maac/releases/tag/v0.8.0",
          "body": "## Highlights\nBuilt-in self-updater for MaaC Studio.\n- macOS/Linux/Windows",
          "draft": false,
          "prerelease": false,
          "assets": [
            {
              "name": "maac-studio-v0.8.0-aarch64-apple-darwin.tar.gz",
              "browser_download_url": "https://github.com/tksuns12/maac/releases/download/v0.8.0/maac-studio-v0.8.0-aarch64-apple-darwin.tar.gz",
              "size": 12345678
            },
            {
              "name": "maac-studio-v0.8.0-aarch64-apple-darwin.tar.gz.sha256",
              "browser_download_url": "https://github.com/tksuns12/maac/releases/download/v0.8.0/maac-studio-v0.8.0-aarch64-apple-darwin.tar.gz.sha256",
              "size": 110
            },
            {
              "name": "maac-studio-v0.8.0-x86_64-pc-windows-msvc.zip",
              "browser_download_url": "https://github.com/tksuns12/maac/releases/download/v0.8.0/maac-studio-v0.8.0-x86_64-pc-windows-msvc.zip",
              "size": 11000000
            },
            {
              "name": "maac-studio-v0.8.0-x86_64-pc-windows-msvc.zip.sha256",
              "browser_download_url": "https://github.com/tksuns12/maac/releases/download/v0.8.0/maac-studio-v0.8.0-x86_64-pc-windows-msvc.zip.sha256",
              "size": 108
            }
          ]
        }"###;

        let mac =
            parse_github_release_json(payload, "0.7.6", Some(("aarch64-apple-darwin", ".tar.gz")))
                .expect("parse mac release");
        match mac {
            UpdateCheckOutcome::Available(info) => {
                assert_eq!(info.version, "0.8.0");
                assert_eq!(
                    info.archive_name.as_deref(),
                    Some("maac-studio-v0.8.0-aarch64-apple-darwin.tar.gz")
                );
                assert!(info.sha256_url.is_some());
                assert_eq!(info.archive_size_bytes, Some(12345678));
                assert!(info.release_summary.contains("Built-in self-updater"));
            }
            other => panic!("expected Available, got {other:?}"),
        }

        let up_to_date =
            parse_github_release_json(payload, "0.8.0", Some(("aarch64-apple-darwin", ".tar.gz")))
                .expect("parse same version");
        assert_eq!(
            up_to_date,
            UpdateCheckOutcome::UpToDate {
                current: "0.8.0".into()
            }
        );

        let win =
            parse_github_release_json(payload, "0.7.6", Some(("x86_64-pc-windows-msvc", ".zip")))
                .expect("parse win release");
        assert!(
            matches!(win, UpdateCheckOutcome::Available(info) if info.archive_name.as_deref() == Some("maac-studio-v0.8.0-x86_64-pc-windows-msvc.zip"))
        );
    }

    #[test]
    fn rejects_untrusted_download_host_in_release_metadata() {
        let payload = br#"{
          "tag_name": "v0.9.0",
          "html_url": "https://evil.example/release",
          "assets": [
            {
              "name": "maac-studio-v0.9.0-x86_64-unknown-linux-gnu.tar.gz",
              "browser_download_url": "https://evil.example/maac-studio.tar.gz",
              "size": 100
            },
            {
              "name": "maac-studio-v0.9.0-x86_64-unknown-linux-gnu.tar.gz.sha256",
              "browser_download_url": "https://evil.example/maac-studio.tar.gz.sha256",
              "size": 70
            }
          ]
        }"#;
        let out = parse_github_release_json(
            payload,
            "0.7.6",
            Some(("x86_64-unknown-linux-gnu", ".tar.gz")),
        )
        .expect("parse untrusted host");
        match out {
            UpdateCheckOutcome::Available(info) => {
                assert!(info.archive_url.is_none());
                assert!(info.sha256_url.is_none());
                assert_eq!(
                    info.release_url,
                    "https://github.com/tksuns12/maac/releases/tag/v0.9.0"
                );
            }
            other => panic!("expected Available without untrusted download URL, got {other:?}"),
        }
    }

    #[test]
    fn verifies_sha256_checksum_file_and_detects_tampering() {
        let bytes = b"maac studio release payload";
        let digest = sha256_digest(bytes);
        let hex = digest.strip_prefix("sha256:").unwrap();
        let sha_file = format!("{}  maac-studio-v0.7.7.tar.gz\n", hex.to_ascii_uppercase());
        assert!(verify_archive_sha256(bytes, &sha_file).is_ok());
        assert!(verify_archive_sha256(b"tampered payload", &sha_file).is_err());
        assert!(verify_archive_sha256(bytes, "not-a-valid-hash").is_err());
    }

    #[test]
    fn detects_macos_app_bundle_dev_build_and_standalone_binary() {
        let mac_app = Path::new("/Applications/MaaC Studio.app/Contents/MacOS/maac-studio");
        assert_eq!(
            detect_install_target(mac_app),
            InstallTarget::MacAppBundle(PathBuf::from("/Applications/MaaC Studio.app"))
        );

        let dev = Path::new("/repo/studio/target/debug/maac-studio");
        assert_eq!(
            detect_install_target(dev),
            InstallTarget::DevBuild(dev.to_path_buf())
        );

        let standalone = Path::new("/home/user/.local/bin/maac-studio");
        assert_eq!(
            detect_install_target(standalone),
            InstallTarget::StandaloneBinary(standalone.to_path_buf())
        );
    }

    #[test]
    fn finds_extracted_app_bundle_and_standalone_binary() {
        let tmp = std::env::temp_dir().join(format!("maac-updater-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let app_exe = tmp.join(
            "maac-studio-v0.7.7-aarch64-apple-darwin/MaaC Studio.app/Contents/MacOS/maac-studio",
        );
        fs::create_dir_all(app_exe.parent().unwrap()).unwrap();
        fs::write(&app_exe, b"bin").unwrap();

        let found_app = find_extracted_app_bundle(&tmp).expect("find .app bundle");
        assert!(found_app.ends_with("MaaC Studio.app"));

        let linux_exe = tmp.join("maac-studio-v0.7.7-x86_64-unknown-linux-gnu/maac-studio");
        fs::create_dir_all(linux_exe.parent().unwrap()).unwrap();
        fs::write(&linux_exe, b"elf").unwrap();
        let found_bin =
            find_extracted_binary(linux_exe.parent().unwrap().parent().unwrap(), "maac-studio")
                .expect("find binary");
        assert!(found_bin.is_file());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn swap_scripts_include_backup_rollback_and_relaunch() {
        let sh = posix_swap_script();
        assert!(sh.contains("maac-update-bak"));
        assert!(sh.contains("com.apple.quarantine"));
        assert!(sh.contains("open -n"));

        let ps = windows_swap_script();
        assert!(ps.contains("maac-update-bak"));
        assert!(ps.contains("Start-Process"));
        assert!(ps.contains("catch"));
    }

    #[cfg(unix)]
    #[test]
    fn end_to_end_tar_gz_verify_and_extract_roundtrip() {
        let tmp =
            std::env::temp_dir().join(format!("maac-updater-tgz-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let stage_app = tmp.join(
            "stage/maac-studio-v0.8.0-aarch64-apple-darwin/MaaC Studio.app/Contents/MacOS/maac-studio",
        );
        fs::create_dir_all(stage_app.parent().unwrap()).unwrap();
        fs::write(&stage_app, b"fake-macho-binary").unwrap();

        let tgz_path = tmp.join("maac-studio-v0.8.0-aarch64-apple-darwin.tar.gz");
        let tar_ok = Command::new("tar")
            .arg("-C")
            .arg(tmp.join("stage"))
            .arg("-czf")
            .arg(&tgz_path)
            .arg("maac-studio-v0.8.0-aarch64-apple-darwin")
            .status()
            .expect("run tar")
            .success();
        assert!(tar_ok, "tar creation should succeed");

        let archive_bytes = fs::read(&tgz_path).unwrap();
        let hex = sha256_digest(&archive_bytes)
            .strip_prefix("sha256:")
            .unwrap()
            .to_owned();
        let sha_text = format!("{hex}  maac-studio-v0.8.0-aarch64-apple-darwin.tar.gz\n");
        verify_archive_sha256(&archive_bytes, &sha_text).expect("sha256 verify");

        let extract_dir = tmp.join("out");
        fs::create_dir_all(&extract_dir).unwrap();
        extract_archive(&tgz_path, &extract_dir).expect("extract tar.gz");
        let app = find_extracted_app_bundle(&extract_dir).expect("locate extracted .app");
        assert_eq!(
            fs::read(app.join("Contents/MacOS/maac-studio")).unwrap(),
            b"fake-macho-binary"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
