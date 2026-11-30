# Installation and build

> [Documentation](README.md) · [Español](../es/instalacion.md)

F-Terminal is distributed as a native binary and packaged independently for
macOS, Linux and Windows. This page covers requirements, local builds and
installer generation.

## Requirements

- Stable Rust, minimum **1.95**. The project uses `edition = "2024"` and has
  been tested with Rust 1.100.
- An available graphics backend: Metal on macOS, Vulkan/GL on Linux, DX12 on
  Windows.
- Git installed for Code Review, the Git manager and the per-terminal footer.
- `curl` to list and download GitHub PRs or GitLab MRs.
- Optional: authenticated `gh` or `glab` to reuse their tokens.
- On Windows, shells are detected automatically. Git Bash must use
  `...\Git\bin\bash.exe`, not `git-bash.exe`.

## Build and run

```bash
# Development
cargo run

# Optimized release
cargo run --release

# Debug logs
RUST_LOG=debug cargo run
```

The binary is called `f-terminal`.

```bash
cargo fmt
cargo clippy --all-targets
cargo test
cargo build --release
```

The app starts in the current directory when launched from a terminal; if it
is opened from Finder, the Start menu or a graphical launcher, it uses the
user's home directory. New terminals inherit the focused pane's cwd, and splits
also inherit its shell profile.

## Installers and releases

F-Terminal is packaged natively for each platform. Artifacts are generated in
`dist/` and **nothing is downloaded during installation**.

### GitHub Actions: tags only

The [`.github/workflows/installers.yml`](../../.github/workflows/installers.yml)
workflow runs only when a `v*` tag is pushed:

```bash
git tag v0.1.0
git push origin v0.1.0
```

Before building, it validates that the tag matches the `version` field in
`Cargo.toml` exactly. It then builds on native runners and publishes a GitHub
Release with:

- `F-Terminal-0.1.0-macos-universal.dmg`
- `F-Terminal-0.1.0-macos-universal.pkg`
- `F-Terminal-Setup-0.1.0-x64.exe`
- `f-terminal_0.1.0-1_amd64.deb`
- `f-terminal-0.1.0-1.x86_64.rpm`
- `SHA256SUMS`

The workflow does not run on every push or through `workflow_dispatch`.

To test the pipeline without publishing a stable version, use a prerelease:

```bash
git tag v0.1.0-alpha-001-test
git push origin v0.1.0-alpha-001-test
```

The workflow validates that `v0.1.0` matches `Cargo.toml`, generates all
installers and publishes the result as a GitHub **prerelease**.

macOS is built on `macos-latest`. If the macOS runner is unavailable (for
example, due to minute limits on a private repository), the release publishes
the Linux/Windows artifacts and leaves a warning; generating the DMG and PKG
requires a macOS runner, an account with minutes or a self-hosted runner.

### Local build

```bash
# macOS
./scripts/package.sh macos

# macOS with a .pkg installer in addition to the .dmg
./scripts/package.sh macos --pkg

# Linux (Debian/Ubuntu or Fedora/RHEL)
./scripts/package.sh linux

# Windows
powershell -ExecutionPolicy Bypass -File scripts/package-windows.ps1
```

Build requirements:

- macOS: Xcode Command Line Tools, Rust and the `aarch64-apple-darwin` and
  `x86_64-apple-darwin` targets.
- Windows: Rust MSVC, Visual Studio Build Tools and Inno Setup 6.
- Linux: Rust, `dpkg-deb`, `rpmbuild` and `file`.

The macOS script generates a universal `arm64 + x86_64` binary. If no signing
identity is configured, it signs in ad-hoc mode; for public distribution you can
use a Developer ID identity and notarization:

```bash
CODESIGN_IDENTITY="Developer ID Application: ..." \
PKG_SIGN_IDENTITY="Developer ID Installer: ..." \
APPLE_ID="..." APPLE_TEAM_ID="..." APPLE_APP_PASSWORD="..." \
./scripts/package.sh macos --pkg
```

To keep Gatekeeper from warning on releases you need an **Apple Developer
Program** membership (paid) and two certificates: **Developer ID Application**
for the app and DMG, and **Developer ID Installer** for the PKG. The installer
workflow imports both from secrets, signs the app, DMG and PKG, and notarizes
and staples both installers.

Required GitHub secrets:

| Secret | Contents |
|---|---|
| `MACOS_CERTIFICATES_P12` | `.p12` with both certificates and private keys, base64-encoded |
| `MACOS_CERTIFICATES_PASSWORD` | Password for the `.p12` |
| `MACOS_CODESIGN_IDENTITY` | `Developer ID Application: Name (TEAMID)` |
| `MACOS_PKG_SIGN_IDENTITY` | `Developer ID Installer: Name (TEAMID)` |
| `APPLE_ID` | Apple ID for the account |
| `APPLE_TEAM_ID` | Apple Developer Program Team ID |
| `APPLE_APP_PASSWORD` | App-specific password for `notarytool` |

To create the certificate secret on macOS:

```bash
base64 -i certificates.p12 | pbcopy
```

Create the app-specific password at
[appleid.apple.com](https://appleid.apple.com). Enrolling in the program and
accepting its agreements must be completed by the account holder.

The Windows installer **always runs for all users**, with UAC and a target of
`C:\Program Files\F-Terminal`. It is published without an Authenticode
signature, so SmartScreen may show an unknown-publisher warning. Avoiding it
requires an OV/EV certificate issued by a trusted CA.

### User installation

```bash
# macOS
open dist/macos/F-Terminal-0.1.0-macos-universal.dmg

# Windows
dist\windows\F-Terminal-Setup-0.1.0-x64.exe

# Debian / Ubuntu
sudo apt install ./dist/linux/f-terminal_0.1.0-1_amd64.deb

# Fedora / RHEL
sudo dnf install ./dist/linux/f-terminal-0.1.0-1.x86_64.rpm
```

Windows installers are published unsigned, so SmartScreen may show its usual
warnings. The `.deb`/`.rpm` packages use the system's base libraries; AppImage
is not included in this iteration.

### macOS: unsigned releases

When no signing certificates are configured, public macOS releases are built
in **ad-hoc** mode: they are not signed with a Developer ID or notarized by
Apple. macOS may therefore show the **“Apple cannot verify…”** warning. This
does not mean the package contains malware; it means Apple could not check its
signature. If the release is signed and notarized, this warning does not appear.

Only continue if you downloaded the package from F-Terminal's official releases
page. To install the PKG:

1. Open the `.pkg`. If the warning appears, click **OK**.
2. Open **System Settings → Privacy & Security**, scroll down to **Security**
   and click **Open Anyway** next to F-Terminal.
3. Authenticate with Touch ID or your password and open the installer again.

You can also remove the quarantine flag and open it from Terminal:

```bash
# Adjust the version if it is not 0.0.4
pkg="$HOME/Downloads/F-Terminal-0.0.4-macos-universal.pkg"
xattr -d com.apple.quarantine "$pkg"
open "$pkg"
```

If the graphical installer is still blocked, install it from the command line:

```bash
sudo installer -allowUntrusted \
  -pkg "$HOME/Downloads/F-Terminal-0.0.4-macos-universal.pkg" \
  -target /
```

If the app is also blocked after installation, remove the app's quarantine flag
and open it:

```bash
sudo xattr -dr com.apple.quarantine /Applications/F-Terminal.app
open /Applications/F-Terminal.app
```

With the DMG you can do the same: remove the quarantine flag from the `.dmg`,
mount it, drag the app to `/Applications` and run the last command.

Do not disable Gatekeeper globally with `spctl --master-disable`; it is not
necessary and reduces the security of the whole system. If you want to avoid the
warning entirely, build F-Terminal from source on your Mac: locally generated
artifacts are not quarantined.

---

[← Back to the index](README.md)
