//! Automatic GitHub release checker and self-updater for F-Terminal.
//!
//! Queries the official GitHub Releases API (`releases/latest`) on demand when
//! the user opens the About popup or runs *Check for Updates*, compares SemVer
//! versions, verifies the downloaded artifact's SHA-256 against `SHA256SUMS`,
//! and applies the update cleanly per platform:
//!
//! * **macOS**: mounts the `.dmg`, stages the new `F-Terminal.app` next to the
//!   running bundle with `ditto`, and spawns a detached helper that waits for
//!   exit, atomically swaps the bundle (with rollback on error), and relaunches
//!   via `open -n`. Falls back to opening the verified `.pkg`/`.dmg` when
//!   running outside a writable `.app` bundle (e.g. `cargo run`).
//! * **Windows**: verifies the Inno Setup `.exe` via `certutil`, spawns a
//!   detached PowerShell helper waiting for exit to run `/SILENT
//!   /CLOSEAPPLICATIONS /NORESTART`, and relaunches `f-terminal.exe`.
//! * **Linux**: verifies the matching `.deb` or `.rpm` via `sha256sum` and
//!   installs via `pkexec` (relaunching `f-terminal`) or opens the verified
//!   package when `pkexec` is unavailable.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::Value;

pub const RELEASES_LATEST_API: &str =
    "https://api.github.com/repos/fiopans1/F-Terminal/releases/latest";
const ALLOWED_REPO_DOWNLOAD_PREFIX: &str = "https://github.com/fiopans1/F-Terminal/";
const ALLOWED_GH_OBJECTS_PREFIX: &str = "https://objects.githubusercontent.com/";
const ALLOWED_GH_RELEASE_ASSETS_PREFIX: &str = "https://release-assets.githubusercontent.com/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub html_url: String,
    pub asset: Option<ReleaseAsset>,
    pub fallback_pkg: Option<ReleaseAsset>,
    pub checksums_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate { latest_version: String },
    Available(ReleaseInfo),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateStage {
    Downloading,
    Verifying,
    Installing,
    Restarting,
}

impl UpdateStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Downloading => "Downloading…",
            Self::Verifying => "Verifying…",
            Self::Installing => "Installing…",
            Self::Restarting => "Restarting…",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateInstallOutcome {
    /// Update was staged and a detached helper is waiting for F-Terminal to
    /// exit so it can swap the app and relaunch automatically.
    Restarting,
    /// Verified installer/package was opened for the user (e.g. non-writable
    /// `/Applications`, dev build outside `.app`, or Linux without `pkexec`).
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
    InstallerOpened { message: String },
}

/// Cross-platform release target variants (only the active host variant is
/// constructed at runtime; the rest are exercised by cross-platform unit tests).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetPlatform {
    MacOsArm64,
    MacOsX64,
    WindowsX64,
    LinuxDebAmd64,
    LinuxDebArm64,
    LinuxRpmX64,
    LinuxRpmArm64,
    Other,
}

impl TargetPlatform {
    pub fn current() -> Self {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            Self::MacOsArm64
        }
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        {
            Self::MacOsX64
        }
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            Self::WindowsX64
        }
        #[cfg(target_os = "linux")]
        {
            let prefer_deb = crate::agents::resolve_executable("dpkg").is_some();
            #[cfg(target_arch = "aarch64")]
            {
                if prefer_deb {
                    Self::LinuxDebArm64
                } else {
                    Self::LinuxRpmArm64
                }
            }
            #[cfg(target_arch = "x86_64")]
            {
                if prefer_deb {
                    Self::LinuxDebAmd64
                } else {
                    Self::LinuxRpmX64
                }
            }
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            {
                let _ = prefer_deb;
                Self::Other
            }
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "macos", target_arch = "x86_64"),
            all(target_os = "windows", target_arch = "x86_64"),
            target_os = "linux",
        )))]
        {
            Self::Other
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Option<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
        if trimmed.is_empty() {
            return None;
        }
        let (core, prerelease) = match trimmed.split_once('-') {
            Some((c, pre)) if !pre.is_empty() => (c, Some(pre.to_owned())),
            Some((c, _)) => (c, None),
            None => (trimmed, None),
        };
        // Ignore optional SemVer build metadata (`+...`)
        let core = core.split_once('+').map_or(core, |(c, _)| c);
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => Ordering::Equal,
                // A release without prerelease tag is newer than a prerelease
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut a_parts = a.split('.');
    let mut b_parts = b.split('.');
    loop {
        match (a_parts.next(), b_parts.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ap), Some(bp)) => {
                let ord = match (ap.parse::<u64>(), bp.parse::<u64>()) {
                    (Ok(an), Ok(bn)) => an.cmp(&bn),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => ap.cmp(bp),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

pub fn compare_versions(current: &str, latest: &str) -> Option<Ordering> {
    Some(SemVer::parse(current)?.cmp(&SemVer::parse(latest)?))
}

pub fn is_allowed_download_url(url: &str) -> bool {
    let trimmed = url.trim();
    (trimmed.starts_with(ALLOWED_REPO_DOWNLOAD_PREFIX)
        || trimmed.starts_with(ALLOWED_GH_OBJECTS_PREFIX)
        || trimmed.starts_with(ALLOWED_GH_RELEASE_ASSETS_PREFIX))
        && !trimmed.contains('\r')
        && !trimmed.contains('\n')
}

pub fn is_safe_asset_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains('\0')
        && !name.starts_with('.')
}

/// Query GitHub Releases for the latest stable F-Terminal release.
pub fn check_for_updates(current_version: &str) -> Result<UpdateCheckOutcome, String> {
    let mut cmd = crate::process::command("curl");
    cmd.args([
        "-sS",
        "--fail",
        "-L",
        "--max-time",
        "10",
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        &format!("User-Agent: F-Terminal/{current_version}"),
        RELEASES_LATEST_API,
    ]);
    let output = cmd
        .output()
        .map_err(|err| format!("Could not run curl: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("403") {
            return Err("GitHub API rate limit reached — try again later".to_owned());
        }
        if stderr.contains("404") {
            return Err("No published GitHub releases yet".to_owned());
        }
        return Err("Could not reach GitHub Releases".to_owned());
    }
    let body = String::from_utf8(output.stdout)
        .map_err(|_| "Invalid UTF-8 response from GitHub".to_owned())?;
    parse_latest_release(&body, current_version, TargetPlatform::current())
}

pub fn parse_latest_release(
    raw_json: &str,
    current_version: &str,
    platform: TargetPlatform,
) -> Result<UpdateCheckOutcome, String> {
    let root = serde_json::from_str::<Value>(raw_json)
        .map_err(|_| "Unexpected response from GitHub Releases".to_owned())?;

    if root.get("draft").and_then(Value::as_bool) == Some(true)
        || root.get("prerelease").and_then(Value::as_bool) == Some(true)
    {
        return Ok(UpdateCheckOutcome::UpToDate {
            latest_version: current_version.to_owned(),
        });
    }

    let tag_name = root
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "GitHub release is missing tag_name".to_owned())?
        .to_owned();
    let latest_version = tag_name.strip_prefix('v').unwrap_or(&tag_name).to_owned();

    let ord = compare_versions(current_version, &latest_version)
        .ok_or_else(|| format!("Unsupported release version: {tag_name}"))?;
    if ord != Ordering::Less {
        return Ok(UpdateCheckOutcome::UpToDate { latest_version });
    }

    let html_url = root
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|u| is_allowed_download_url(u))
        .unwrap_or("https://github.com/fiopans1/F-Terminal/releases/latest")
        .to_owned();

    let mut assets = Vec::new();
    let mut checksums_url = None;
    if let Some(arr) = root.get("assets").and_then(Value::as_array) {
        for item in arr {
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(url) = item.get("browser_download_url").and_then(Value::as_str) else {
                continue;
            };
            if !is_safe_asset_name(name) || !is_allowed_download_url(url) {
                continue;
            }
            if name == "SHA256SUMS" {
                checksums_url = Some(url.to_owned());
                continue;
            }
            let size = item.get("size").and_then(Value::as_u64).unwrap_or(0);
            assets.push(ReleaseAsset {
                name: name.to_owned(),
                download_url: url.to_owned(),
                size,
            });
        }
    }

    let asset = select_release_asset(&assets, platform);
    let fallback_pkg = match platform {
        TargetPlatform::MacOsArm64 | TargetPlatform::MacOsX64 => {
            select_macos_pkg_asset(&assets, platform)
        }
        _ => None,
    };

    Ok(UpdateCheckOutcome::Available(ReleaseInfo {
        tag_name,
        version: latest_version,
        html_url,
        asset,
        fallback_pkg,
        checksums_url,
    }))
}

pub fn select_release_asset(
    assets: &[ReleaseAsset],
    platform: TargetPlatform,
) -> Option<ReleaseAsset> {
    let find = |pred: &dyn Fn(&str) -> bool| -> Option<ReleaseAsset> {
        assets
            .iter()
            .find(|a| pred(&a.name.to_ascii_lowercase()))
            .cloned()
    };

    match platform {
        TargetPlatform::MacOsArm64 => find(&|n| n.ends_with("macos-universal.dmg"))
            .or_else(|| find(&|n| n.ends_with("macos-arm64.dmg")))
            .or_else(|| find(&|n| n.ends_with(".dmg")))
            .or_else(|| select_macos_pkg_asset(assets, platform)),
        TargetPlatform::MacOsX64 => find(&|n| n.ends_with("macos-universal.dmg"))
            .or_else(|| find(&|n| n.ends_with("macos-x86_64.dmg")))
            .or_else(|| find(&|n| n.ends_with(".dmg")))
            .or_else(|| select_macos_pkg_asset(assets, platform)),
        TargetPlatform::WindowsX64 => {
            find(&|n| n.ends_with("-x64.exe")).or_else(|| find(&|n| n.ends_with(".exe")))
        }
        TargetPlatform::LinuxDebAmd64 => find(&|n| n.ends_with("_amd64.deb"))
            .or_else(|| find(&|n| n.ends_with(".deb")))
            .or_else(|| find(&|n| n.ends_with(".x86_64.rpm"))),
        TargetPlatform::LinuxDebArm64 => find(&|n| n.ends_with("_arm64.deb"))
            .or_else(|| find(&|n| n.ends_with(".deb")))
            .or_else(|| find(&|n| n.ends_with(".aarch64.rpm"))),
        TargetPlatform::LinuxRpmX64 => find(&|n| n.ends_with(".x86_64.rpm"))
            .or_else(|| find(&|n| n.ends_with(".rpm")))
            .or_else(|| find(&|n| n.ends_with("_amd64.deb"))),
        TargetPlatform::LinuxRpmArm64 => find(&|n| n.ends_with(".aarch64.rpm"))
            .or_else(|| find(&|n| n.ends_with(".rpm")))
            .or_else(|| find(&|n| n.ends_with("_arm64.deb"))),
        TargetPlatform::Other => None,
    }
}

fn select_macos_pkg_asset(
    assets: &[ReleaseAsset],
    platform: TargetPlatform,
) -> Option<ReleaseAsset> {
    let arch_suffix = match platform {
        TargetPlatform::MacOsArm64 => "macos-arm64.pkg",
        TargetPlatform::MacOsX64 => "macos-x86_64.pkg",
        _ => return None,
    };
    assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with("macos-universal.pkg"))
        .or_else(|| {
            assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(arch_suffix))
        })
        .or_else(|| {
            assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".pkg"))
        })
        .cloned()
}

pub fn parse_sha256_for_asset(checksums_text: &str, asset_name: &str) -> Option<String> {
    for line in checksums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches(['*', '.', '/']);
        let file = file.strip_prefix("./").unwrap_or(file);
        if file == asset_name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Download, verify, stage, and launch the platform-appropriate updater.
pub fn download_and_install_update<F>(
    release: &ReleaseInfo,
    mut on_stage: F,
) -> Result<UpdateInstallOutcome, String>
where
    F: FnMut(UpdateStage),
{
    #[cfg(target_os = "macos")]
    {
        install_macos_update(release, &mut on_stage)
    }
    #[cfg(target_os = "windows")]
    {
        install_windows_update(release, &mut on_stage)
    }
    #[cfg(target_os = "linux")]
    {
        install_linux_update(release, &mut on_stage)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = (release, &mut on_stage);
        Err("Automatic updates are not supported on this platform".to_owned())
    }
}

fn update_work_dir(version: &str) -> Result<PathBuf, String> {
    let safe_ver: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-update-{safe_ver}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|err| format!("Could not create temp directory: {err}"))?;
    Ok(dir)
}

fn download_file(url: &str, dest: &Path) -> Result<(), String> {
    if !is_allowed_download_url(url) {
        return Err("Refusing to download from untrusted host".to_owned());
    }
    let mut cmd = crate::process::command("curl");
    cmd.args(["-sS", "--fail", "-L", "--max-time", "180", "--output"])
        .arg(dest)
        .arg(url);
    let output = cmd
        .output()
        .map_err(|err| format!("Failed to start curl download: {err}"))?;
    if !output.status.success() {
        let _ = fs::remove_file(dest);
        return Err("Failed to download release asset from GitHub".to_owned());
    }
    let meta = fs::metadata(dest).map_err(|_| "Downloaded file is missing".to_owned())?;
    if meta.len() == 0 {
        let _ = fs::remove_file(dest);
        return Err("Downloaded file was empty".to_owned());
    }
    Ok(())
}

fn verify_asset_checksum(
    file: &Path,
    asset_name: &str,
    checksums_url: Option<&str>,
) -> Result<(), String> {
    let Some(url) = checksums_url else {
        return Ok(());
    };
    if !is_allowed_download_url(url) {
        return Err("Refusing to download checksums from untrusted host".to_owned());
    }
    let mut cmd = crate::process::command("curl");
    cmd.args(["-sS", "--fail", "-L", "--max-time", "15", url]);
    let Ok(output) = cmd.output() else {
        return Err("Could not download SHA256SUMS to verify release".to_owned());
    };
    if !output.status.success() {
        return Err("Could not download SHA256SUMS to verify release".to_owned());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let Some(expected) = parse_sha256_for_asset(&text, asset_name) else {
        // Release published SHA256SUMS without this asset name; fail safe.
        return Err(format!("Asset {asset_name} missing from SHA256SUMS"));
    };
    let actual = compute_file_sha256(file)?;
    if actual != expected {
        let _ = fs::remove_file(file);
        return Err("Checksum mismatch — aborted update for safety".to_owned());
    }
    Ok(())
}

fn compute_file_sha256(file: &Path) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        let output = crate::process::command("/usr/bin/shasum")
            .args(["-a", "256"])
            .arg(file)
            .output()
            .map_err(|err| format!("Could not compute SHA-256: {err}"))?;
        if !output.status.success() {
            return Err("SHA-256 verification command failed".to_owned());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_hex_hash_token(&stdout).ok_or_else(|| "Unexpected output from shasum".to_owned())
    }
    #[cfg(target_os = "linux")]
    {
        let output = crate::process::command("sha256sum")
            .arg(file)
            .output()
            .map_err(|err| format!("Could not compute SHA-256: {err}"))?;
        if !output.status.success() {
            return Err("SHA-256 verification command failed".to_owned());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_hex_hash_token(&stdout).ok_or_else(|| "Unexpected output from sha256sum".to_owned())
    }
    #[cfg(target_os = "windows")]
    {
        let output = crate::process::command("certutil")
            .arg("-hashfile")
            .arg(file)
            .arg("SHA256")
            .output()
            .map_err(|err| format!("Could not compute SHA-256: {err}"))?;
        if !output.status.success() {
            return Err("SHA-256 verification command failed".to_owned());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_certutil_sha256(&stdout).ok_or_else(|| "Unexpected output from certutil".to_owned())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = file;
        Err("SHA-256 tool unavailable on this platform".to_owned())
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn parse_hex_hash_token(stdout: &str) -> Option<String> {
    let tok = stdout.split_whitespace().next()?;
    if tok.len() == 64 && tok.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(tok.to_ascii_lowercase())
    } else {
        None
    }
}

#[cfg(any(target_os = "windows", test))]
fn parse_certutil_sha256(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.len() == 64 && compact.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(compact.to_ascii_lowercase());
        }
    }
    None
}

/// Detect whether `exe_path` lives inside a macOS `.app` bundle
/// (`.../F-Terminal.app/Contents/MacOS/f-terminal`) and return the `.app` root.
#[cfg(any(target_os = "macos", test))]
pub fn detect_macos_app_bundle(exe_path: &Path) -> Option<PathBuf> {
    for ancestor in exe_path.ancestors() {
        if ancestor
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
            && ancestor.join("Contents").join("MacOS").is_dir()
        {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".f-terminal-write-test-{}", std::process::id()));
    match fs::File::create(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(target_os = "macos")]
fn install_macos_update(
    release: &ReleaseInfo,
    on_stage: &mut dyn FnMut(UpdateStage),
) -> Result<UpdateInstallOutcome, String> {
    let current_exe = std::env::current_exe().ok();
    let app_bundle = current_exe.as_deref().and_then(detect_macos_app_bundle);
    let can_replace_in_place = app_bundle
        .as_ref()
        .and_then(|b| b.parent())
        .is_some_and(dir_is_writable);

    // If running inside a non-writable `.app` (e.g. non-admin `/Applications`),
    // prefer `.pkg` so macOS Installer handles privilege elevation natively.
    let chosen_asset = if !can_replace_in_place && app_bundle.is_some() {
        release
            .fallback_pkg
            .as_ref()
            .or(release.asset.as_ref())
            .ok_or_else(|| "No macOS installer attached to this release".to_owned())?
    } else {
        release
            .asset
            .as_ref()
            .ok_or_else(|| "No macOS installer attached to this release".to_owned())?
    };

    let work_dir = update_work_dir(&release.version)?;
    let downloaded = work_dir.join(&chosen_asset.name);

    on_stage(UpdateStage::Downloading);
    download_file(&chosen_asset.download_url, &downloaded)?;

    on_stage(UpdateStage::Verifying);
    verify_asset_checksum(
        &downloaded,
        &chosen_asset.name,
        release.checksums_url.as_deref(),
    )?;

    let is_dmg = chosen_asset.name.to_ascii_lowercase().ends_with(".dmg");
    if can_replace_in_place
        && is_dmg
        && let Some(target_bundle) = app_bundle
        && let Some(parent_dir) = target_bundle.parent()
    {
        on_stage(UpdateStage::Installing);
        let mount_point = work_dir.join("mnt");
        fs::create_dir_all(&mount_point)
            .map_err(|err| format!("Could not create mount point: {err}"))?;

        let attach = crate::process::command("/usr/bin/hdiutil")
            .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
            .arg(&mount_point)
            .arg(&downloaded)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .map_err(|err| format!("Could not mount DMG: {err}"))?;
        if !attach.success() {
            return Err("Failed to mount downloaded DMG".to_owned());
        }

        let staged_bundle =
            parent_dir.join(format!(".F-Terminal-update-{}.app", std::process::id()));
        let stage_result = (|| -> Result<(), String> {
            let source_app = find_app_bundle_in_dir(&mount_point)
                .ok_or_else(|| "F-Terminal.app not found inside DMG".to_owned())?;
            let _ = fs::remove_dir_all(&staged_bundle);
            let copy = crate::process::command("/usr/bin/ditto")
                .arg(&source_app)
                .arg(&staged_bundle)
                .status()
                .map_err(|err| format!("Could not copy updated app: {err}"))?;
            if !copy.success() {
                let _ = fs::remove_dir_all(&staged_bundle);
                return Err("Failed to copy updated app bundle".to_owned());
            }
            Ok(())
        })();

        // Always detach the DMG before continuing or reporting errors.
        let _ = crate::process::command("/usr/bin/hdiutil")
            .args(["detach", "-force"])
            .arg(&mount_point)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = fs::remove_dir_all(&work_dir);

        stage_result?;

        on_stage(UpdateStage::Restarting);
        let backup_bundle =
            parent_dir.join(format!(".F-Terminal-backup-{}.app", std::process::id()));
        let helper = r#"
pid="$1"
target="$2"
staged="$3"
backup="$4"
i=0
while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 150 ]; do
    sleep 0.1
    i=$((i + 1))
done
rm -rf "$backup"
if mv "$target" "$backup"; then
    if mv "$staged" "$target"; then
        rm -rf "$backup"
        /usr/bin/open -n "$target"
    else
        mv "$backup" "$target" 2>/dev/null || true
    fi
fi
"#;
        crate::process::command("/bin/sh")
            .arg("-c")
            .arg(helper)
            .arg("f-terminal-updater")
            .arg(std::process::id().to_string())
            .arg(&target_bundle)
            .arg(&staged_bundle)
            .arg(&backup_bundle)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| {
                let _ = fs::remove_dir_all(&staged_bundle);
                format!("Could not launch updater helper: {err}")
            })?;

        return Ok(UpdateInstallOutcome::Restarting);
    }

    // Fallback when running from `cargo run` or non-writable `/Applications`:
    // open the verified `.pkg` or `.dmg` directly in macOS Installer / Finder.
    on_stage(UpdateStage::Installing);
    let opened = crate::process::command("/usr/bin/open")
        .arg(&downloaded)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|err| format!("Could not open downloaded installer: {err}"))?;
    if !opened.success() {
        return Err("Failed to open downloaded installer".to_owned());
    }
    let kind = if is_dmg { "DMG" } else { "installer" };
    Ok(UpdateInstallOutcome::InstallerOpened {
        message: format!("Verified v{} — opened {kind}", release.version),
    })
}

#[cfg(target_os = "macos")]
fn find_app_bundle_in_dir(dir: &Path) -> Option<PathBuf> {
    let preferred = dir.join("F-Terminal.app");
    if preferred.is_dir() {
        return Some(preferred);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        {
            return Some(path);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn install_windows_update(
    release: &ReleaseInfo,
    on_stage: &mut dyn FnMut(UpdateStage),
) -> Result<UpdateInstallOutcome, String> {
    let asset = release
        .asset
        .as_ref()
        .ok_or_else(|| "No Windows installer attached to this release".to_owned())?;
    let work_dir = update_work_dir(&release.version)?;
    let downloaded = work_dir.join(&asset.name);

    on_stage(UpdateStage::Downloading);
    download_file(&asset.download_url, &downloaded)?;

    on_stage(UpdateStage::Verifying);
    verify_asset_checksum(&downloaded, &asset.name, release.checksums_url.as_deref())?;

    on_stage(UpdateStage::Installing);
    let current_exe = std::env::current_exe().unwrap_or_default();
    let script = r#"
$pidToWait = [int]$env:FT_UPDATER_PID
$setup = $env:FT_UPDATER_SETUP
$relaunch = $env:FT_UPDATER_EXE
for ($i = 0; $i -lt 150; $i++) {
    if (-not (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 100
}
$p = Start-Process -FilePath $setup -ArgumentList '/SILENT','/CLOSEAPPLICATIONS','/NORESTART' -Wait -PassThru
if ($p -and $p.ExitCode -eq 0 -and $relaunch -and (Test-Path $relaunch)) {
    Start-Process -FilePath $relaunch
}
"#;
    crate::process::command("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", script])
        .env("FT_UPDATER_PID", std::process::id().to_string())
        .env("FT_UPDATER_SETUP", &downloaded)
        .env("FT_UPDATER_EXE", &current_exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("Could not launch Windows installer: {err}"))?;

    on_stage(UpdateStage::Restarting);
    Ok(UpdateInstallOutcome::Restarting)
}

#[cfg(target_os = "linux")]
fn install_linux_update(
    release: &ReleaseInfo,
    on_stage: &mut dyn FnMut(UpdateStage),
) -> Result<UpdateInstallOutcome, String> {
    let asset = release
        .asset
        .as_ref()
        .ok_or_else(|| "No Linux package attached to this release".to_owned())?;
    let work_dir = update_work_dir(&release.version)?;
    let downloaded = work_dir.join(&asset.name);

    on_stage(UpdateStage::Downloading);
    download_file(&asset.download_url, &downloaded)?;

    on_stage(UpdateStage::Verifying);
    verify_asset_checksum(&downloaded, &asset.name, release.checksums_url.as_deref())?;

    let is_deb = asset.name.to_ascii_lowercase().ends_with(".deb");
    let is_rpm = asset.name.to_ascii_lowercase().ends_with(".rpm");
    let has_pkexec = crate::agents::resolve_executable("pkexec").is_some();

    if has_pkexec && (is_deb || is_rpm) {
        on_stage(UpdateStage::Restarting);
        let install_mode = if is_deb {
            if crate::agents::resolve_executable("apt-get").is_some() {
                "apt"
            } else {
                "dpkg"
            }
        } else {
            "rpm"
        };
        let helper = r#"
pid="$1"
pkg="$2"
mode="$3"
i=0
while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 150 ]; do
    sleep 0.1
    i=$((i + 1))
done
ok=0
case "$mode" in
    apt) pkexec apt-get install -y "$pkg" && ok=1 ;;
    dpkg) pkexec dpkg -i "$pkg" && ok=1 ;;
    rpm) pkexec rpm -Uvh "$pkg" && ok=1 ;;
esac
if [ "$ok" -eq 1 ]; then
    nohup f-terminal >/dev/null 2>&1 &
fi
"#;
        crate::process::command("/bin/sh")
            .arg("-c")
            .arg(helper)
            .arg("f-terminal-updater")
            .arg(std::process::id().to_string())
            .arg(&downloaded)
            .arg(install_mode)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("Could not launch package updater: {err}"))?;

        return Ok(UpdateInstallOutcome::Restarting);
    }

    on_stage(UpdateStage::Installing);
    let _ = crate::process::command("xdg-open")
        .arg(&work_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    Ok(UpdateInstallOutcome::InstallerOpened {
        message: format!("Verified {} in temp folder", asset.name),
    })
}

#[cfg(test)]
#[path = "tests/updater.rs"]
mod tests;
