use std::cmp::Ordering;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use super::*;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, AtomicOrdering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-updater-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn parses_and_compares_semver_versions() {
    assert_eq!(compare_versions("0.1.1", "0.1.2"), Some(Ordering::Less));
    assert_eq!(compare_versions("0.1.1", "v0.1.1"), Some(Ordering::Equal));
    assert_eq!(compare_versions("0.2.0", "0.1.9"), Some(Ordering::Greater));
    assert_eq!(compare_versions("0.2.0", "0.10.0"), Some(Ordering::Less));
    assert_eq!(
        compare_versions("0.1.2-alpha.1", "0.1.2"),
        Some(Ordering::Less)
    );
    assert_eq!(
        compare_versions("0.1.2-alpha.2", "0.1.2-alpha.10"),
        Some(Ordering::Less)
    );
    assert_eq!(
        compare_versions("0.1.2-beta.1", "0.1.2-alpha.9"),
        Some(Ordering::Greater)
    );
    assert_eq!(compare_versions("not-a-version", "0.1.2"), None);
    assert_eq!(SemVer::parse("1.2"), None);
    assert_eq!(SemVer::parse("1.2.3.4"), None);
}

#[test]
fn parses_github_latest_release_and_selects_platform_assets() {
    let sample = r#"{
        "tag_name": "v0.2.0",
        "html_url": "https://github.com/fiopans1/F-Terminal/releases/tag/v0.2.0",
        "draft": false,
        "prerelease": false,
        "assets": [
            {"name": "SHA256SUMS", "size": 512, "browser_download_url": "https://github.com/fiopans1/F-Terminal/releases/download/v0.2.0/SHA256SUMS"},
            {"name": "F-Terminal-0.2.0-macos-universal.dmg", "size": 12000000, "browser_download_url": "https://github.com/fiopans1/F-Terminal/releases/download/v0.2.0/F-Terminal-0.2.0-macos-universal.dmg"},
            {"name": "F-Terminal-0.2.0-macos-universal.pkg", "size": 12500000, "browser_download_url": "https://github.com/fiopans1/F-Terminal/releases/download/v0.2.0/F-Terminal-0.2.0-macos-universal.pkg"},
            {"name": "F-Terminal-Setup-0.2.0-x64.exe", "size": 10000000, "browser_download_url": "https://github.com/fiopans1/F-Terminal/releases/download/v0.2.0/F-Terminal-Setup-0.2.0-x64.exe"},
            {"name": "f-terminal_0.2.0-1_amd64.deb", "size": 9000000, "browser_download_url": "https://github.com/fiopans1/F-Terminal/releases/download/v0.2.0/f-terminal_0.2.0-1_amd64.deb"},
            {"name": "f-terminal-0.2.0-1.x86_64.rpm", "size": 9100000, "browser_download_url": "https://github.com/fiopans1/F-Terminal/releases/download/v0.2.0/f-terminal-0.2.0-1.x86_64.rpm"},
            {"name": "../evil.dmg", "size": 100, "browser_download_url": "https://github.com/fiopans1/F-Terminal/releases/download/v0.2.0/evil.dmg"},
            {"name": "spoofed.exe", "size": 100, "browser_download_url": "https://evil.example.com/spoofed.exe"}
        ]
    }"#;

    let mac = parse_latest_release(sample, "0.1.1", TargetPlatform::MacOsArm64)
        .expect("parse mac release");
    let UpdateCheckOutcome::Available(info) = mac else {
        panic!("expected update available");
    };
    assert_eq!(info.version, "0.2.0");
    assert_eq!(
        info.asset.as_ref().map(|a| a.name.as_str()),
        Some("F-Terminal-0.2.0-macos-universal.dmg")
    );
    assert_eq!(
        info.fallback_pkg.as_ref().map(|a| a.name.as_str()),
        Some("F-Terminal-0.2.0-macos-universal.pkg")
    );
    assert!(info.checksums_url.is_some());

    let win = parse_latest_release(sample, "0.1.1", TargetPlatform::WindowsX64)
        .expect("parse win release");
    let UpdateCheckOutcome::Available(win_info) = win else {
        panic!("expected win update available");
    };
    assert_eq!(
        win_info.asset.as_ref().map(|a| a.name.as_str()),
        Some("F-Terminal-Setup-0.2.0-x64.exe")
    );

    let deb = parse_latest_release(sample, "0.1.1", TargetPlatform::LinuxDebAmd64)
        .expect("parse deb release");
    let UpdateCheckOutcome::Available(deb_info) = deb else {
        panic!("expected deb update available");
    };
    assert_eq!(
        deb_info.asset.as_ref().map(|a| a.name.as_str()),
        Some("f-terminal_0.2.0-1_amd64.deb")
    );

    let rpm = parse_latest_release(sample, "0.1.1", TargetPlatform::LinuxRpmX64)
        .expect("parse rpm release");
    let UpdateCheckOutcome::Available(rpm_info) = rpm else {
        panic!("expected rpm update available");
    };
    assert_eq!(
        rpm_info.asset.as_ref().map(|a| a.name.as_str()),
        Some("f-terminal-0.2.0-1.x86_64.rpm")
    );

    let mac_x64 = parse_latest_release(sample, "0.1.1", TargetPlatform::MacOsX64)
        .expect("parse mac x64 release");
    let UpdateCheckOutcome::Available(mac_x64_info) = mac_x64 else {
        panic!("expected mac x64 update available");
    };
    assert_eq!(
        mac_x64_info.asset.as_ref().map(|a| a.name.as_str()),
        Some("F-Terminal-0.2.0-macos-universal.dmg")
    );

    let other =
        parse_latest_release(sample, "0.1.1", TargetPlatform::Other).expect("parse other release");
    let UpdateCheckOutcome::Available(other_info) = other else {
        panic!("expected other update available");
    };
    assert_eq!(other_info.asset, None);

    let arm64_assets = vec![
        ReleaseAsset {
            name: "f-terminal_0.2.0-1_arm64.deb".to_owned(),
            download_url: "https://github.com/fiopans1/F-Terminal/releases/download/v0.2.0/f-terminal_0.2.0-1_arm64.deb".to_owned(),
            size: 1,
        },
        ReleaseAsset {
            name: "f-terminal-0.2.0-1.aarch64.rpm".to_owned(),
            download_url: "https://github.com/fiopans1/F-Terminal/releases/download/v0.2.0/f-terminal-0.2.0-1.aarch64.rpm".to_owned(),
            size: 1,
        },
    ];
    assert_eq!(
        select_release_asset(&arm64_assets, TargetPlatform::LinuxDebArm64)
            .as_ref()
            .map(|a| a.name.as_str()),
        Some("f-terminal_0.2.0-1_arm64.deb")
    );
    assert_eq!(
        select_release_asset(&arm64_assets, TargetPlatform::LinuxRpmArm64)
            .as_ref()
            .map(|a| a.name.as_str()),
        Some("f-terminal-0.2.0-1.aarch64.rpm")
    );

    // Same or newer local version reports UpToDate
    assert_eq!(
        parse_latest_release(sample, "0.2.0", TargetPlatform::MacOsArm64).unwrap(),
        UpdateCheckOutcome::UpToDate {
            latest_version: "0.2.0".to_owned()
        }
    );
    assert_eq!(
        parse_latest_release(sample, "0.3.0", TargetPlatform::MacOsArm64).unwrap(),
        UpdateCheckOutcome::UpToDate {
            latest_version: "0.2.0".to_owned()
        }
    );

    // Prerelease is ignored
    let pre = r#"{"tag_name": "v0.3.0-rc.1", "prerelease": true, "assets": []}"#;
    assert_eq!(
        parse_latest_release(pre, "0.2.0", TargetPlatform::MacOsArm64).unwrap(),
        UpdateCheckOutcome::UpToDate {
            latest_version: "0.2.0".to_owned()
        }
    );
}

#[test]
fn parses_sha256sums_and_platform_hash_outputs() {
    let hash_a = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let hash_b = "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789";
    let sums = format!(
        "{hash_a}  ./F-Terminal-0.2.0-macos-universal.dmg\n\
         {hash_b} *F-Terminal-Setup-0.2.0-x64.exe\n"
    );
    assert_eq!(
        parse_sha256_for_asset(&sums, "F-Terminal-0.2.0-macos-universal.dmg").as_deref(),
        Some(hash_a)
    );
    assert_eq!(
        parse_sha256_for_asset(&sums, "F-Terminal-Setup-0.2.0-x64.exe").as_deref(),
        Some(hash_b.to_ascii_lowercase().as_str())
    );
    assert_eq!(parse_sha256_for_asset(&sums, "missing.dmg"), None);

    assert_eq!(
        parse_hex_hash_token(&format!("{hash_b}  /tmp/file.dmg\n")).as_deref(),
        Some(hash_b.to_ascii_lowercase().as_str())
    );
    let certutil = format!(
        "SHA256 hash of F-Terminal-Setup-0.2.0-x64.exe:\r\n\
         {hash_b}\r\n\
         CertUtil: -hashfile command completed successfully.\r\n"
    );
    assert_eq!(
        parse_certutil_sha256(&certutil).as_deref(),
        Some(hash_b.to_ascii_lowercase().as_str())
    );
}

#[test]
fn validates_download_urls_and_asset_names() {
    assert!(is_allowed_download_url(
        "https://github.com/fiopans1/F-Terminal/releases/download/v0.2.0/F-Terminal.dmg"
    ));
    assert!(is_allowed_download_url(
        "https://objects.githubusercontent.com/github-production-release-asset/foo"
    ));
    assert!(is_allowed_download_url(
        "https://release-assets.githubusercontent.com/github-production-release-asset/bar"
    ));
    assert!(!is_allowed_download_url("https://evil.example.com/a.dmg"));
    assert!(!is_allowed_download_url(
        "https://github.com/other/repo/releases/download/v1.0.0/a.dmg"
    ));
    assert!(!is_allowed_download_url(
        "https://github.com/fiopans1/F-Terminal/a\nb"
    ));

    assert!(is_safe_asset_name("F-Terminal-0.2.0-macos-universal.dmg"));
    assert!(!is_safe_asset_name(""));
    assert!(!is_safe_asset_name("../escape.dmg"));
    assert!(!is_safe_asset_name("sub/dir.dmg"));
    assert!(!is_safe_asset_name(".hidden"));
}

#[test]
fn detects_macos_app_bundle_from_executable_path() {
    let root = temp_dir("bundle");
    let app = root.join("F-Terminal.app");
    let macos_dir = app.join("Contents").join("MacOS");
    fs::create_dir_all(&macos_dir).unwrap();
    let exe = macos_dir.join("f-terminal");
    fs::write(&exe, b"").unwrap();

    assert_eq!(
        detect_macos_app_bundle(&exe).as_deref(),
        Some(app.as_path())
    );

    let dev_exe = root.join("target").join("debug").join("f-terminal");
    fs::create_dir_all(dev_exe.parent().unwrap()).unwrap();
    fs::write(&dev_exe, b"").unwrap();
    assert_eq!(detect_macos_app_bundle(&dev_exe), None);

    let _ = fs::remove_dir_all(&root);
}
