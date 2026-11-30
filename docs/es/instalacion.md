# Instalación y compilación

> [Documentación](../README.md) · [English](../en/installation.md)

F-Terminal se distribuye como binario nativo y se empaqueta de forma
independiente para macOS, Linux y Windows. Esta página cubre los requisitos, la
compilación local y la generación de instaladores.

## Requisitos

- Rust estable, mínimo **1.95**. El proyecto usa `edition = "2024"` y se ha
  probado con Rust 1.100.
- Un backend gráfico disponible: Metal en macOS, Vulkan/GL en Linux, DX12 en
  Windows.
- Git instalado para Code Review, el gestor Git y el footer por terminal.
- `curl` para listar y descargar PRs de GitHub o MRs de GitLab.
- Opcional: `gh` o `glab` autenticados para reutilizar sus tokens.
- En Windows, los shells se detectan automáticamente. Git Bash debe usar
  `...\Git\bin\bash.exe`, no `git-bash.exe`.

## Compilar y ejecutar

```bash
# Desarrollo
cargo run

# Release optimizado
cargo run --release

# Logs de depuración
RUST_LOG=debug cargo run
```

El binario se llama `f-terminal`.

```bash
cargo fmt
cargo clippy --all-targets
cargo test
cargo build --release
```

La app arranca en el directorio actual cuando se lanza desde una terminal; si
se abre desde Finder, el menú Inicio o un lanzador gráfico, usa el directorio
home del usuario. Las terminales nuevas heredan el cwd del pane enfocado y los
splits heredan también su perfil de shell.

## Instaladores y releases

F-Terminal se empaqueta de forma nativa para cada plataforma. Los artefactos
se generan en `dist/` y **no descargan nada durante la instalación**.

### GitHub Actions: solo tags

El workflow [`.github/workflows/installers.yml`](../../.github/workflows/installers.yml)
se ejecuta únicamente cuando se empuja un tag `v*`:

```bash
git tag v0.1.0
git push origin v0.1.0
```

Antes de compilar, valida que el tag coincida exactamente con el campo
`version` de `Cargo.toml`. Después compila en runners nativos y publica un
GitHub Release con:

- `F-Terminal-0.1.0-macos-universal.dmg`
- `F-Terminal-0.1.0-macos-universal.pkg`
- `F-Terminal-Setup-0.1.0-x64.exe`
- `f-terminal_0.1.0-1_amd64.deb`
- `f-terminal-0.1.0-1.x86_64.rpm`
- `SHA256SUMS`

El workflow no se ejecuta en cada push ni mediante `workflow_dispatch`.

Para probar el pipeline sin publicar una versión estable, usa una prerelease:

```bash
git tag v0.1.0-alpha-001-test
git push origin v0.1.0-alpha-001-test
```

El workflow valida que `v0.1.0` coincida con `Cargo.toml`, genera todos los
instaladores y publica el resultado como **prerelease** de GitHub.

macOS se compila en `macos-latest`. Si el runner de macOS no está disponible
(por ejemplo, por límites de minutos en un repositorio privado), la release
publica los artefactos de Linux/Windows y deja un warning; para generar el DMG
y el PKG hace falta un runner macOS, una cuenta con minutos o un runner
self-hosted.

### Build local

```bash
# macOS
./scripts/package.sh macos

# macOS con instalador .pkg además del .dmg
./scripts/package.sh macos --pkg

# Linux (Debian/Ubuntu o Fedora/RHEL)
./scripts/package.sh linux

# Windows
powershell -ExecutionPolicy Bypass -File scripts/package-windows.ps1
```

Requisitos de build:

- macOS: Xcode Command Line Tools, Rust y los targets
  `aarch64-apple-darwin` y `x86_64-apple-darwin`.
- Windows: Rust MSVC, Visual Studio Build Tools e Inno Setup 6.
- Linux: Rust, `dpkg-deb`, `rpmbuild` y `file`.

El script de macOS genera un binario universal `arm64 + x86_64`. Si no hay
identidad de firma configurada, firma en modo ad-hoc; para distribución pública
se puede usar una identidad Developer ID y notarización:

```bash
CODESIGN_IDENTITY="Developer ID Application: ..." \
PKG_SIGN_IDENTITY="Developer ID Installer: ..." \
APPLE_ID="..." APPLE_TEAM_ID="..." APPLE_APP_PASSWORD="..." \
./scripts/package.sh macos --pkg
```

Para que las releases no muestren el aviso de Gatekeeper hace falta una cuenta
de **Apple Developer Program** (de pago) y dos certificados: **Developer ID
Application** para la app y el DMG, y **Developer ID Installer** para el PKG.
El workflow de instaladores importa ambos desde secrets, firma la app, el DMG y
el PKG, y notariza y grapa los dos instaladores.

Secrets necesarios en GitHub:

| Secret | Contenido |
|---|---|
| `MACOS_CERTIFICATES_P12` | `.p12` con ambos certificados y claves privadas, en base64 |
| `MACOS_CERTIFICATES_PASSWORD` | Contraseña del `.p12` |
| `MACOS_CODESIGN_IDENTITY` | `Developer ID Application: Nombre (TEAMID)` |
| `MACOS_PKG_SIGN_IDENTITY` | `Developer ID Installer: Nombre (TEAMID)` |
| `APPLE_ID` | Apple ID de la cuenta |
| `APPLE_TEAM_ID` | Team ID del Apple Developer Program |
| `APPLE_APP_PASSWORD` | Contraseña específica de app para `notarytool` |

Para generar el secreto del certificado en macOS:

```bash
base64 -i certificates.p12 | pbcopy
```

La contraseña específica de app se crea en
[appleid.apple.com](https://appleid.apple.com). El alta en el programa y la
aceptación de los acuerdos los debe completar el titular de la cuenta.

El instalador de Windows se ejecuta **siempre para todos los usuarios**, con
UAC y destino en `C:\Program Files\F-Terminal`. Se publica sin firma
Authenticode, así que SmartScreen puede mostrar un aviso de editor desconocido.
Para evitarlo hace falta un certificado OV/EV emitido por una CA de confianza.

### Instalación para usuarios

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

Los instaladores de Windows se publican sin firma, así que SmartScreen puede
mostrar sus avisos habituales. Los `.deb`/`.rpm` usan las librerías base del
sistema; no se incluye AppImage en esta iteración.

### macOS: releases sin firma

Cuando no hay certificados de firma configurados, las releases públicas de
macOS se generan en modo **ad-hoc**: no están firmadas con Developer ID ni
notarizadas por Apple. Por eso macOS puede mostrar el aviso **«Apple no puede
verificar…»**. Esto no significa que el paquete contenga malware; significa que
Apple no ha podido comprobar su firma. Si la release está firmada y notarizada,
este aviso no aparece.

Continúa solo si has descargado el paquete desde la página oficial de releases
de F-Terminal. Para instalar el PKG:

1. Abre el `.pkg`. Si aparece el aviso, pulsa **OK**.
2. Ve a **Ajustes del Sistema → Privacidad y seguridad**, baja hasta
   **Seguridad** y pulsa **Abrir de todos modos** junto a F-Terminal.
3. Autentica con Touch ID o tu contraseña y vuelve a abrir el instalador.

También puedes quitar la cuarentena y abrirlo desde Terminal:

```bash
# Ajusta la versión si es distinta de 0.0.4
pkg="$HOME/Downloads/F-Terminal-0.0.4-macos-universal.pkg"
xattr -d com.apple.quarantine "$pkg"
open "$pkg"
```

Si el instalador gráfico sigue bloqueado, instala desde la línea de comandos:

```bash
sudo installer -allowUntrusted \
  -pkg "$HOME/Downloads/F-Terminal-0.0.4-macos-universal.pkg" \
  -target /
```

Si después de instalar la app también aparece el aviso, quita la cuarentena de
la app y ábrela:

```bash
sudo xattr -dr com.apple.quarantine /Applications/F-Terminal.app
open /Applications/F-Terminal.app
```

Con el DMG puedes hacer lo mismo: quita la cuarentena del `.dmg`, móntalo,
arrastra la app a `/Applications` y ejecuta el último comando.

No desactives Gatekeeper globalmente con `spctl --master-disable`; no es
necesario y reduce la seguridad de todo el sistema. Si prefieres evitar el aviso
por completo, compila F-Terminal desde el código fuente en tu Mac: los
artefactos generados localmente no llevan cuarentena.

---

[← Volver al índice](../README.md)
