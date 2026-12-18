# Changelog

Todos los cambios relevantes de este proyecto se documentan aquí. El formato
sigue [Keep a Changelog](https://keepachangelog.com/es-ES/1.1.0/) y el proyecto
usa [Versionado Semántico](https://semver.org/lang/es/).

## Unreleased

### Added

- **Gran actualización de Agent IDE, visores nativos de formatos y editor**:
  - **24 nuevas gramáticas TextMate y resaltado adaptado al tema**: TypeScript,
    TSX/JSX, TOML, Dockerfile, Vue, Svelte, Astro, Kotlin, Zig, Terraform/HCL,
    PowerShell, Fish, GraphQL, SCSS, WGSL, Protobuf, Nix, Prisma, Dart, Swift,
    Elixir, INI/Dotenv/EditorConfig, CMake y Justfile, con colores derivados
    dinámicamente del tema activo de F-Terminal y límite ampliado a **2 MB** /
    40.000 líneas (saltando únicamente líneas individuales > 8 KB).
  - **Visores especializados y pipeline GPU de imágenes (`wgpu`)**: visor de
    imágenes (`PNG`, `BMP`, `ICO`, `TGA`, `PPM/PGM`, `QOI`, `GIF`, `JPEG`, `SVG`
    con botón *Source*, metadatos `WebP`, zoom, paneo y fondo ajedrez), vista
    previa de **Markdown** (*Source* / *Split* / *Preview* con bloques de código
    resaltados, tablas y checklists), tabla estructurada **CSV/TSV** (RFC 4180),
    validador y formateador **JSON**, visor en streaming para archivos de texto
    > 2 MB y visor **Hexadecimal** paginado con detección de tipo binario.
  - **Editor profesional multi-formato**: soporte de codificaciones (`UTF-8`,
    `UTF-8 BOM`, `UTF-16 LE`, `UTF-16 BE`, `Latin-1`), detección/preservación y
    cambio en vivo de `LF`/`CRLF`, detección de sangría de 2/4 espacios/tabs con
    resolución de `.editorconfig`, comentarios de bloque (`<!-- -->`, `/* */`),
    **multicursor** (`Cmd/Ctrl+D`, `Alt+Click`, deshacer atómico), ajuste de
    línea suave (`Alt+Z`), **plegado de código** (`Alt+[`/`]`), editores
    divididos lado a lado (`Cmd/Ctrl+\`), pestañas reordenables por arrastre y
    marcas en la barra de scroll (*overview ruler*).
  - **Inteligencia de código, búsqueda avanzada, LSP, Git gutter, formateador y
    puente con agentes**: búsqueda y reemplazo en archivo y proyecto con Regex
    (`.*`), palabra completa (`ab`) y filtros glob (`*.rs, !tests/*`);
    *Outline* (`Cmd/Ctrl+Shift+O`) e Ir a definición integrado en 10 lenguajes
    (Rust, Go, C/C++, C#, Kotlin, Ruby, PHP, Java, JS/TS, Python); cliente **LSP
    stdio** opcional (`[ide.lsp]`) con diagnósticos, definición, referencias
    (`Shift+F12`), hover (`Alt+H`), autocompletado (`Ctrl+Espacio`) y renombrado
    (`F2`); marcadores de **Git gutter** por línea con reversión de hunk
    (`Alt+Shift+R`); formateador externo (`Shift+Alt+F` y `format_on_save`);
    vigilancia de archivos en vivo con recarga limpia y banner de conflicto;
    persistencia de sesión (`ide-session.json`) y puente **Editor ↔ Agente**
    (`Cmd/Ctrl+Shift+L` y modo *Follow Agent*), todo configurable en caliente
    bajo `[ide]` y `[ide.lsp]` en `config.toml`.
- **Notificaciones nativas del sistema operativo** sin dependencias externas:
  avisos nativos en Windows (WinRT Toast con `CREATE_NO_WINDOW`), macOS
  (`osascript` con argumentos seguros vía `on run argv`) y Linux (`notify-send`)
  más solicitud de atención en la barra de tareas/Dock cuando la ventana no
  tiene foco, disparados al cambiar el estado de agentes (permiso/pregunta,
  finalizado, error) tanto en la ventana principal como en **Agent IDE**,
  además de secuencias `OSC 9` / `OSC 777` y opcionalmente `BEL` (`\x07`).
  Configurable en caliente en `[notifications]` de `config.toml` con
  antirrebotes por pane (`cooldown_ms`).
- **Enlaces clicables `archivo:línea[:columna]` y `file://` + Drag & Drop**:
  al mantener `Cmd` (macOS) o `Ctrl` (Windows/Linux) sobre rutas locales en el
  terminal (formatos `path:line:col`, `path(line,col)`, `#LlineCcol`,
  tracebacks de Python, rutas Windows/UNC, `file://`, WSL y prefijos `a/`/`b/`
  de `git diff`, incluyendo líneas envueltas) se subrayan y abren centradas en
  la línea exacta del editor integrado o de **Agent IDE**; arrastrar y soltar
  archivos o carpetas desde el sistema sobre la terminal pega sus rutas
  escapadas según el shell activo (POSIX, Fish, PowerShell, CMD, Git Bash/MSYS2,
  Cygwin y WSL) y soltar un archivo sobre el panel del editor lo abre
  directamente.
- **Stage / Unstage / Discard por hunk y Diff Side-by-Side con resaltado de
  sintaxis**: el **Gestor Git** separa ahora los diffs de cambios *Staged* y
  *Unstaged* con botones por hunk (`Stage`, `Discard` con confirmación,
  `Unstage`) vía `git apply` preservando CRLF y sin-salto-final; además,
  **Gestor Git**, **Code Review**, **Agent IDE** y el panel de diff local
  incorporan resaltado de sintaxis TextMate y modo **Split** (lado a lado)
  alternable con botón o `Cmd+Shift+V` / `Ctrl+Shift+V` y configurable por
  defecto con `[appearance] diff_view = "unified" | "side-by-side"`.
- **Buscar y Reemplazar en el editor, operaciones de explorador y tabulaciones
  reales (`\t`)**: el editor integrado (ventana principal y **Agent IDE**)
  incorpora barra de **Buscar y Reemplazar** (`Cmd+F` / `Cmd+Alt+F` en macOS,
  `Ctrl+F` / `Ctrl+H` en Linux/Windows) con reemplazo individual y *Replace All*
  como un único paso atómico en el historial de deshacer; el explorador de
  archivos añade menú contextual con clic derecho (**New File**, **New Folder**,
  **Rename**, **Duplicate**, **Copy Path**, **Copy Relative Path**, **Delete**
  con confirmación y seguro frente a enlaces simbólicos) preservando carpetas
  expandidas y sincronizando pestañas/búferes abiertos; y el editor conserva
  tabulaciones literales `\t` (autodetectando `Makefile` y archivos con tabs)
  renderizándolas visualmente en paradas de 4 columnas.
- **Integración de shell (`OSC 133`) y búsqueda avanzada en scrollback (Regex,
  `Aa`, `ab`)**: auto-inyección configurable (`[shell] integration = true`) de
  marcas `OSC 133;A/B/C/D` para PowerShell, CMD, Git Bash/MSYS2/Cygwin, Bash y
  Zsh (y soporte nativo para Fish 4 / Ghostty / Kitty), habilitando salto al
  prompt anterior/siguiente (`Cmd+↑`/`Cmd+↓` en macOS,
  `Ctrl+Shift+PgUp`/`Ctrl+Shift+PgDn` en Linux/Windows) y copia de la salida
  del último comando (`Cmd+Shift+L` / `Ctrl+Shift+L`), también desde la Paleta
  de Comandos; la barra de búsqueda en scrollback añade los botones **Aa**
  (mayúsculas), **ab** (palabra completa) y **.\*** (expresión regular con
  indicador de patrón inválido) y atajos `Cmd+Alt+C/W/R` (macOS) o `Alt+C/W/R`
  (Linux/Windows).

## 0.1.3 - 2026-12-17

### Added

- Soporte de cuota de suscripción en vivo y consumo local para **Junie** en la
  vista **Subscriptions** de **Agent Center** (`U`): consulta automáticamente tu
  cuota mensual y recargas (*top-up*) de **JetBrains AI / Junie** mediante
  `central limit --json` (con fallback a la caché local
  `AIAssistantQuotaManager2.xml` de JetBrains IDE), mostrando los tokens y
  créditos restantes por consumir y la cuenta atrás de reinicio junto con la
  analítica local de sesiones y modelos de `~/.junie/sessions`.

### Fixed

- Alineación del cursor y del texto con prompts personalizados (Oh My Posh,
  Starship, Powerlevel10k, Nerd Fonts, emojis y caracteres anchos) y al
  restaurar sesiones:
  - El renderizador de filas de terminal ancla ahora los glifos con avances
    distintos al ancho de celda (iconos de fuentes de respaldo, Powerline,
    emojis, CJK o pesos negrita/cursiva) a su columna exacta del grid, evitando
    que el texto, el cursor, los fondos SGR y los prompts derechos se desfasen
    o se recorten en el borde derecho.
  - Al restaurar sesiones se recortan filas en blanco finales sobre el cursor,
    se garantiza un inicio limpio en columna 0 con cursor visible al final del
    historial, las respuestas de protocolo VT (como DSR `\x1b[6n`) se envían
    de forma síncrona antes de cualquier entrada en cola o evento de foco, y en
    Windows ConPTY se sincroniza el handshake inicial de herencia de cursor y
    el redimensionado vertical con el scrollback restaurado.
- Detección de la suscripción de **OpenCode Go** en **Subscriptions** (`U`): en
  Windows `resolve_executable` ya no selecciona el shim POSIX sin extensión que
  `npm`/`pnpm`/`yarn` colocan junto a `<bin>.cmd` (lo que impedía ejecutar
  `opencode auth export` y `opencode stats --json`), se consulta el endpoint
  oficial `https://opencode.ai/zen/go/v1/usage` (con fallback a
  `/inference/go/v1/usage`), se prueban en orden de prioridad todas las
  credenciales candidatas (`opencode auth export`, `OPENCODE_GO_API_KEY` /
  `OPENCODE_API_KEY` y `account.json` / `auth.json` tanto en datos como en
  `~/.config/opencode` / `%APPDATA%\opencode`) para que una clave caducada en
  `auth.json` no oculte la sesión activa, y se añade la ventana de 7 días con
  `opencode stats --json --days 7` cuando `sqlite3` no está instalado.

## 0.1.2 - 2026-12-15

### Added

- **Comprobación y actualización automática desde GitHub Releases** en la
  ventana **About** (y comando *Check for Updates* en la Paleta de Comandos):
  al abrir **About** consulta automáticamente el último release en GitHub,
  compara la versión por SemVer y, si hay actualización disponible, permite
  instalarla con un clic tras verificar su huella en `SHA256SUMS` (en macOS
  monta el `.dmg`, sustituye `F-Terminal.app` atómicamente y relanza la app; en
  Windows lanza el instalador silencioso y relanza; en Linux actualiza el
  `.deb`/`.rpm` con `pkexec` o abre el paquete verificado si no está disponible).
- Detección automática sin configuración de cuotas de suscripción en vivo al
  abrir la vista **Subscriptions** de **Agent Center** (`U`): ahora consulta
  automáticamente **Claude Code** (cuotas de 5 h / 7 d / por modelo y detección
  de plan desde su sesión OAuth activa, con caché en memoria frente a límites de
  peticiones), **Codex CLI** (cuotas en vivo desde `~/.codex/auth.json` y
  fallback a `codex app-server` `account/rateLimits/read` además de los logs de
  sesión), **Gemini CLI** (cuotas por familia `Pro` / `Flash` / `Lite` desde
  `~/.gemini/oauth_creds.json`) y **GitHub Copilot** (cuota mensual de
  solicitudes premium y chat cuando el CLI o su configuración están presentes),
  sumándose a **Antigravity** y **OpenCode Go**; además se amplía la búsqueda de
  binarios y `PATH` de los probes (nvm, fnm, mise, asdf, bun, pnpm, Homebrew y
  rutas de usuario en Windows) para que funcione también al abrir la app desde
  lanzadores gráficos.

### Fixed

- El campo de mensaje del **Gestor Git** ahora admite pegar texto desde el
  portapapeles con `Cmd+V`/`Ctrl+V` o `Shift+Insert`, convirtiendo saltos de
  línea y tabulaciones en espacios para mantener el mensaje en una sola línea.

## 0.1.1 - 2026-12-10

### Added

- **Ir a definición (*Go to Definition*)** en **Agent IDE** para **Java**,
  **JavaScript/TypeScript** y **Python** sin dependencias externas ni servidores
  LSP: al mantener `Cmd` (macOS) o `Ctrl` (Linux/Windows) sobre una clase,
  método, función, campo o ruta de `import` se subraya y cambia el cursor a
  puntero; al hacer clic (`Cmd+Click`/`Ctrl+Click`) o pulsar `F12` resuelve en
  segundo plano `import`s (incluyendo re-exports de archivos *barrel* e
  `__init__.py`), herencia (`this`/`self`/`super`), tipos de receptor inferidos
  y búferes abiertos sin guardar, mostrando un selector rápido cuando existen
  varios candidatos y añadiendo historial de navegación atrás/adelante
  (`Cmd+[`/`Cmd+]` en macOS, `Ctrl+[`/`Ctrl+]` en Linux/Windows y botones
  atrás/adelante del ratón).

### Fixed

- En el árbol de archivos (tanto en **Agent IDE** como en la barra lateral de
  la ventana principal), se amplía el límite de profundidad de carpetas de `8` a
  `64` (con protección contra ciclos de enlaces simbólicos) y el de filas de
  `800` a `20 000`, se acota la sangría visual para que los nombres muy anidados
  no desaparezcan por el borde derecho, y se corrige la barra de desplazamiento
  y el acotado de scroll en la pestaña *Files* de **Agent IDE**.
- `SessionWriter` libera explícitamente el bloqueo de `session.lock` (`unlock()`)
  al cerrarse tras terminar su hilo escritor, evitando que un proceso hijo
  recién bifurcado (*fork* antes de *exec*) retenga temporalmente el `flock` e
  impida reabrir la sesión en modo escritura.

## 0.1.0 - 2026-12-06

### Added

- Vista de **Suscripciones y Harnesses** dentro de **Agent Center** (pestaña
  `Subscriptions` o tecla `U`, y accesible desde la Paleta de Comandos como
  *Agent Subscriptions & Harness Usage*): recopila en segundo plano y en paralelo
  el consumo y cuotas de tus harnesses de agentes —cuotas en vivo de 5 h y
  semanales por grupo de modelos en **Antigravity** (`agy usage --json`), cuotas
  en vivo de 5 h / semanal / mensual de **OpenCode Go** + analítica local de
  `opencode.db` v2 (`session_message`) y v1 (`message`), cuotas en vivo de 5 h /
  7 d en **Codex CLI** (`~/.codex/sessions`), tokens deduplicados y caché en
  **Claude Code** (`~/.claude/projects` + `stats-cache.json`), sesiones de
  **Gemini CLI** (`~/.gemini/tmp`) y cualquier harness instalado en `PATH`
  (incluyendo `~/.opencode/bin`)—, mostrando cuadrícula de barras de cuota con
  cuenta atrás de reinicio, ventanas de 5 h / 7 d / 30 d, eficiencia de caché,
  modelos más usados, valor estimado en API y soporte de planes/cuotas en
  `[agents.subscriptions.<harness>]`.
- Nueva ventana dedicada de **Agent IDE** (`Cmd+Shift+I` en macOS;
  `Ctrl+Shift+I` en Linux/Windows) con diseño estilo Orca para orquestar
  múltiples agentes CLI en paralelo sin consumir memoria cuando está cerrada:
  detección automática de agentes instalados en local (incluyendo **Antigravity
  (`agy`)**, Claude Code, Codex, OpenCode, Junie, Gemini, Cursor, Aider, Goose,
  Qwen, Crush y Amp, además de presets personalizados en `[agents.presets.*]`),
  modo carpeta directa o **Git worktree aislado** opcional (`[agents].worktree_dir`,
  `branch_prefix`, `worktree_setup_command`), barra superior de pestañas
  desplazable horizontalmente y cerrable (ocultando agentes sin matar su PTY en
  segundo plano), **Quick Open** (`Cmd/Ctrl+P`) con búsqueda difusa y `:línea`,
  **Ir a línea** (`Ctrl+G`), **Buscar en archivo** (`Cmd/Ctrl+F`) y **Buscar en
  proyecto** (`Cmd/Ctrl+Shift+F`), modal de confirmación ante cambios sin guardar,
  recarga automática de archivos modificados en disco por agentes, creación de
  archivos y carpetas (`+File`/`+Dir`) e insignias de estado Git en el árbol,
  editor central con resaltado de sintaxis, guías de indentación, emparejado de
  paréntesis/llaves, autocierre de pares, comentar/duplicar/mover líneas,
  selección desde el margen de líneas y desplazamiento suave en ambos ejes, diff
  interactivo con comentarios en cualquier línea y botón **Open File**,
  commit/merge (`Merge`, `Squash`, `Rebase & FF`) y creación de Pull Requests /
  Merge Requests en GitHub y GitLab en un clic.
- **Paleta de Comandos y selector de temas en vivo** (`Cmd+Shift+P` en macOS;
  `Ctrl+Shift+P` en Linux/Windows) en la ventana principal con vista previa
  instantánea de los 10 temas integrados y persistencia automática en `config.toml`;
  los ajustes directos pasan a `Cmd+,` / `Ctrl+,`.
- **Experiencia de usuario renovada en la terminal principal**: atenuación sutil
  de panes inactivos con cursor hueco en layouts divididos, divisores de split con
  resaltado al pasar el cursor y cursores de redimensionado, barra de scrollback
  interactiva con chip flotante `↓ N lines` para volver al final, barra de título
  con accesos rápidos (`Cmd`, `Git`, `Review`, `Agents` con indicador de atención
  e `IDE`), tarjetas redondeadas en la barra lateral con indicador de pestañas
  fijadas y botón `×` solo al pasar el cursor, pie de pane interactivo con ruta
  actual, estado Git y estado de agente en vivo, notificaciones *toast* unificadas
  y pulso visual breve en `BEL`.
- El editor integrado incluye un margen izquierdo con números de línea (con
  resaltado de la línea activa y selección de línea al hacer clic), selección de
  texto (ratón, doble/triple clic, `Shift+flechas`/`Home`/`End`/`PgUp`/`PgDn`,
  `Cmd/Ctrl+A`), cortar/copiar/pegar sobre la selección, historial acotado de
  deshacer/rehacer por deltas (`Cmd+Z`/`Cmd+Shift+Z` en macOS;
  `Ctrl+Z`/`Ctrl+Shift+Z`/`Ctrl+Y` en Linux/Windows), navegación y borrado por
  palabras, indentación/desindentación de bloques (`Tab`/`Shift+Tab`) y
  auto-indentación al pulsar `Enter`.
- La barra lateral de sesiones y archivos se puede redimensionar arrastrando su
  borde derecho, con indicador visual al pasar el cursor y persistencia del
  ancho en la sesión.

### Fixed

- En **Agent IDE**, las barras de desplazamiento del editor, diff, búsqueda y
  lista de cambios ahora calculan correctamente la proporción visible/total.
- En la ventana principal, arrastrar divisores horizontales (`Up`/`Down`) usa la
  altura del divisor en lugar de su ancho para calcular la proporción del split.
- El editor integrado ya no oculta caracteres recién escritos mientras el
  resaltado de sintaxis está pendiente: al editar se invalidan los rangos
  obsoletos de la línea afectada, se alinean las líneas siguientes y el
  renderizador cubre siempre el 100 % del texto visible.
- El desplazamiento en el editor ahora acumula eventos de trackpad de alta
  frecuencia, rota los búferes de texto ya conformados para dar forma solo a
  las filas nuevas y evita reconstruir el fotograma cuando solo cambia el
  cursor o la selección.
- Una segunda instancia no sobrescribe las pestañas ni el scrollback de la
  primera: restaura la sesión en modo de solo lectura y la barra de título
  avisa cuando la sesión es temporal. Un directorio de sesión de solo lectura
  tampoco impide restaurar el estado guardado.
- Los pegados que exceden la capacidad de la cola se rechazan por completo y
  muestran un aviso. Los avisos de rechazo se retiran tras un pegado correcto.
- Los reportes de foco no se pierden si la cola de entrada está llena, y los
  botones de ratón extendidos siguen enviándose.
- Las pestañas restauradas en Windows conservan la distribución de WSL elegida.
- La terminal muestra negrita, cursiva, subrayado, tachado y la composición del
  IME. Las aplicaciones de terminal reciben los arrastres del ratón y los
  cambios de foco entre pestañas y paneles.
- Las acciones de Git sobre archivos seleccionados usan rutas literales.
  La revisión muestra los cambios preparados antes del primer commit.
- La revisión conserva rutas con espacios y nombres que empiezan por `b/`, y
  calcula las estadísticas de un repositorio sin commits contra el árbol vacío.
- Revertir un archivo preparado antes del primer commit ya no falla, y
  descartar una entrada *intent-to-add* elimina el archivo sin truncarlo.
- El guardado del scrollback conserva las filas recientes dentro del límite
  de restauración y recupera las filas recientes de exportaciones anteriores
  que lo superaban.
- El editor pide guardar, descartar o cancelar antes de abrir otro archivo
  cuando hay cambios pendientes. Cancelar conserva el diff visible.
- Si el archivo abierto cambia en disco, volver a abrirlo recarga el búfer
  limpio sin pisar cambios sin guardar.
- El resaltado de Python cierra los comentarios `#` al final de cada línea, así
  que dejan de colorear el resto del archivo. `.py3`, `.pyw` y `.pyi` también
  usan la gramática de Python.
- La barra de búsqueda del scrollback ahora ocluye correctamente el texto de la
  terminal subyacente e incorpora botones interactivos de anterior, siguiente y cierre.
- El texto de la terminal y el editor se actualiza al recuperarse de un
  fotograma omitido.

### Changed

- Las escrituras al PTY se envían a un hilo dedicado con una cola acotada y la
  salida pendiente se vacía también al cerrar la ventana.
- El editor pega bloques de texto en una operación. La terminal actualiza
  las filas modificadas directamente y agrupa las búsquedas de scrollback
  durante ráfagas de salida y al escribir en el buscador.
- Las búsquedas literales en el scrollback son más rápidas en filas ASCII
  sin ajuste de línea, incluso cuando el prompt visible contiene Unicode.
- El explorador calcula una sola vez la clave de ordenación de cada entrada.
  Los panes en el mismo *worktree* comparten el cálculo del estado Git en
  cada sondeo.
- Optimizaciones adicionales de memoria y CPU en reposo: el dispositivo GPU
  usa `wgpu::MemoryHints::MemoryUsage` con `desired_maximum_frame_latency = 1`,
  las cachés de texto (`pane_buffers`, `label_buffers`, `measure_cache` y
  `swash_cache`) se acotan con límites más bajos y se liberan cuando una ventana
  queda oculta (`Occluded(true)`), los búferes de vértices GPU y scratch de
  fotograma se encogen tras ráfagas, el resaltador de sintaxis y `sysinfo` para
  CWDs se inicializan bajo demanda, el escaneo de procesos de agentes usa dos
  pasadas (evitando leer argumentos/rutas de procesos ajenos al árbol del
  terminal y omitiendo procesos externos mientras Agent Center está cerrado) y
  **Agent Center** reutiliza sus búferes de escena y evita repintados continuos
  al mover el ratón o sin agentes activos.
- Se reutilizan los búferes de salida del PTY durante ráfagas prolongadas y se
  encogen tras picos de tráfico; las gramáticas de resaltado de sintaxis se
  comparten a nivel de proceso (`OnceLock`), las cachés de medición y etiquetas
  evitan asignaciones por búsqueda, la caché de bitmaps `swash` se acota
  periódicamente, el modo Agent IDE usa renderizado incremental por filas y
  scrollback reducido en pestañas ocultas, y el rastreador de procesos evita
  re-leer líneas de comandos en cada ciclo.

## 0.0.5 - 2026-11-30

### Added

- Topbar por pane con título, botón de maximizar/restaurar y `×` de cerrar.
  Maximizar ocupa el área de terminal sin ocultar la sidebar ni el editor
  (`Cmd+Shift+Enter` / `Ctrl+Shift+Enter` o doble clic en la topbar). Arrastrar
  la topbar reorganiza el layout: soltar en el centro de otro pane los
  intercambia, soltar en un borde lo mueve a ese lado y soltar sobre una sesión
  de la sidebar lo mueve a esa pestaña; `Esc` cancela el arrastre. El foco y el
  estado Git de cada pane se conservan.
- Firma y notarización de macOS automatizadas en el workflow de instaladores:
  importa los certificados Developer ID desde secrets, firma la app, el DMG y
  el PKG, y notariza y grapa ambos instaladores. Requiere Apple Developer
  Program y los secrets documentados en `docs/es/instalacion.md`.

### Changed

- La documentación de instalación explica cómo abrir los PKG/DMG de macOS sin
  firma (cuarentena, **Abrir de todos modos** e `installer -allowUntrusted`), y
  los README y las notas de release avisan del límite de Gatekeeper.

### Fixed

- En macOS, los alias de sidebar y splits usan `Cmd+Shift+H`, `Cmd+Shift+D` y
  `Cmd+Shift+S` en lugar de `Ctrl+Shift`, siguiendo el modificador nativo de la
  aplicación en macOS. En Linux/Windows se mantienen con `Ctrl+Shift`.

## 0.0.4 - 2026-11-30

### Added

- `Ctrl+Shift+H` cambia entre Sesiones y Archivos en todas las plataformas como
  alternativa a `Ctrl+Shift+E`, que AMD Adrenalin captura en Windows para
  iniciar o detener la grabación. En macOS convive con `Cmd+Shift+E`, y en
  Linux/Windows `Ctrl+Shift+E` se mantiene como alias cuando el driver no lo
  intercepta.
- Diff del working tree embebido rediseñado: cada archivo es un bloque con
  cabecera destacada, regla separadora y acción `⟲ revert` por archivo. El
  segundo clic (o `Enter`) confirma, `Esc` cancela, los untracked se eliminan y
  el resto vuelve a `HEAD`. Code Review añade el mismo revert en **Cambios
  locales** con botón, `Supr` o `Backspace`.
- `Ctrl+Shift+X` / `Cmd+Shift+X` cierra la sesión completa (todos sus panes),
  incluso con el editor enfocado y sin diálogo de confirmación; `Ctrl+Shift+W`
  cierra el pane enfocado y, si es el último, la sesión. En macOS
  `Cmd+Shift+W` sigue funcionando como alias.
- Búsqueda en el scrollback del pane enfocado con `Cmd+Shift+F` (macOS) o
  `Ctrl+Shift+F` (Linux/Windows): texto literal con *smart case*, resaltado de
  todas las coincidencias, contador, navegación con `Enter`/`Shift+Enter` y
  salto automático al resultado. Límite de 2000 coincidencias para no penalizar
  la interfaz.
- Enlaces clicables: se detectan hipervínculos `OSC 8` y URLs planas
  (`http://`, `https://`, `www.`, `mailto:`), se subrayan al pasar el ratón y se
  abren con `Ctrl+Click` / `Cmd+Click` en el navegador del sistema. Los esquemas
  no permitidos (`file://`, etc.) se ignoran.
- Reordenación de sesiones arrastrando su fila en la sidebar, con línea de
  inserción, pane enfocado preservado y orden persistido en la sesión guardada.
- Sesiones fijadas desde el menú contextual (clic derecho → **Pin tab** /
  **Unpin tab**): quedan agrupadas arriba, el arrastre no las mezcla con las no
  fijadas y el estado se guarda con la sesión.
- Renombrado en línea desde el menú contextual (**Rename**) o con `F2`: `Enter`
  confirma, `Esc` cancela y un título vacío recupera el nombre automático. El
  nombre personalizado se guarda y tiene prioridad sobre el título que reporta
  el shell.
- Barra de título propia en Windows y Linux: icono de la aplicación, título de
  la sesión activa, controles de minimizar/maximizar/cerrar, arrastre, doble
  clic para maximizar y redimensionado desde los bordes. En macOS, una única
  barra superior de altura nativa integra los semáforos del sistema, el icono,
  **F-Terminal** y el botón **?**; Sessions queda como cabecera de la sidebar y
  la terminal empieza justo debajo de la barra.
- Botón **?** en la barra de título con un desplegable About: desarrollador,
  versión actual, enlace al repositorio y una fila reservada para el futuro
  botón de actualizaciones. En macOS, About también aparece en el menú nativo.
- Recarga en caliente de `config.toml`: al guardar el fichero se aplican sin
  reiniciar el tema, tipografías, márgenes, scrollback, shell por defecto,
  agentes y opciones de comportamiento. `font_family` y `render.mode` siguen
  requiriendo reinicio. Si el fichero está a medio escribir, se conserva la
  configuración anterior.
- Restauración de sesión al reabrir F-Terminal: pestañas, splits, perfiles,
  directorios, geometría de la ventana y scrollback con atributos de texto. El
  guardado se hace en segundo plano, la carga del historial en paralelo y la
  exportación se reparte entre frames. Puede desactivarse con
  `[session] restore = false`.
- Autocompletado inline y popup: historial, comandos del `PATH`, subcomandos de
  Git, rutas y ramas/tags, con cachés acotadas y sin procesos por pulsación.
- Agent Mode: ventana independiente con agentes detectados dentro y fuera de
  F-Terminal, estados en tiempo real vía `OSC 7501`, watcher de procesos y
  soporte opcional de hooks de Junie.
- Agent Mode permite forzar un escaneo inmediato con `R`/`F5` o el botón
  **Actualizar**, y terminar el proceso seleccionado con `X`/`Supr` o
  **Matar PID** (confirmación en dos pasos; `SIGTERM` y después `SIGKILL` si es
  necesario).
- Agent Mode se convierte en un **Centro de Agentes**: KPIs de activos,
  atención, CPU/RAM y diff Git; buscador por nombre, rama, ruta, PID o comando;
  filtros de estado y origen; orden por prioridad, CPU, RAM, tiempo o nombre;
  inspector con resumen, consola desplazable (hasta 60 líneas visibles) y
  subagentes; mensajes rápidos con `I`, aprobación con `Y`, botones
  `Enter`/`Ctrl+C`, copiar ruta o PID, marcar visto y lanzador de
  Claude/Codex/OpenCode/Junie en una pestaña nueva.
- Zoom del terminal con `Cmd/Ctrl+=`, `Cmd/Ctrl+-` y `Cmd/Ctrl+0`; el valor se
  guarda en `font_size` y se aplica sin reiniciar.
- `Shift+Enter` envía `LF` para insertar saltos de línea en agentes como
  OpenCode, Claude Code y Codex; `Ctrl+Insert`/`Shift+Insert` copian y pegan.
- Rediseño de las ventanas Git, Code Review y Agentes: carcasa común, escala
  tipográfica legible, botones y foco consistentes, scrollbars, estados vacíos
  accionables y copy en español. El tema Foundry estrena la nueva identidad.
- Optimización del camino caliente de terminal: frames por pane reutilizados,
  actualización por líneas dañadas, buffers de texto por fila, caché de
  etiquetas/medidas y autocompletado cacheado. Git, Code Review, explorador y
  agentes reducen procesos, polling y clones; Code Review y los snapshots Git
  cargan en segundo plano y los PR/MR se piden de forma lazy.
- El explorador de archivos tiene un botón para subir al directorio padre y
  mantiene la navegación manual hasta que cambie el cwd del pane.
- Nueva sección `[agents]` en `config.toml` (`enabled`, `show_external`,
  `poll_interval_ms`).
- `Cmd+Shift+←/→/↑/↓` / `Ctrl+Shift+←/→/↑/↓` crea splits en la dirección
  indicada; `Cmd+Shift+P` / `Ctrl+Shift+P` abre `config.toml` en el editor
  integrado y el elemento de menú «Abrir configuración…» hace lo mismo.
- Temas: Foundry, Catppuccin Mocha, Dracula, Nord, Gruvbox Dark, One Dark,
  Solarized Dark, GitHub Dark y Kanagawa, además de Tokyo Night.
- `padding_left` añade un margen izquierdo configurable al texto del terminal
  sin recuperar el marco en los demás lados.
- El editor resalta `.jsx`, `.mjs`, `.cjs`, `.ts` y `.tsx` con la gramática de
  JavaScript, y `.jsonc`/`.json5` con la de JSON.
- `show_user_in_prompt = false` oculta el prefijo `user@host` del prompt y de
  los títulos en macOS, Linux y Windows sin tocar la configuración del shell.
- El footer Git por terminal permite abrir un popup de ramas locales y hacer
  checkout, y abrir los diffs completos (`git diff HEAD`) en una vista dividida
  formateada como Code Review.
- La terminal ocupa el panel de borde a borde (sin marco) y usa el fondo real
  del TUI, incluidos los colores SGR de opencode, para que no aparezca una
  franja del color de la app alrededor del footer ni del grid. El footer Git es
  compacto y aprovecha el espacio sobrante del grid. Los splits ya no dibujan un
  borde de foco alrededor del pane; el foco sigue marcado en la sidebar.
- CI de formato, Clippy y tests en Linux y macOS.
- Plantillas de issues y pull requests, guía de contribución, código de
  conducta, política de seguridad y Dependabot.

### Changed

- Los tests unitarios viven ahora en `src/tests/`, un archivo por módulo, en
  lugar de estar mezclados con el código de producción. Cada módulo los declara
  con `#[path]`, así que conservan el acceso a los items privados.
- Los splits usan las flechas en las cuatro direcciones:
  `Cmd+Shift+←/→/↑/↓` en macOS y `Ctrl+Shift+←/→/↑/↓` en Linux/Windows. Se
  mantienen `Ctrl+Shift+D` (derecha) y `Ctrl+Shift+S` (abajo) como alias por
  costumbre, también en macOS; se eliminan `Cmd+D` y `Cmd+Shift+D/S`. En
  Windows, AMD Adrenalin puede interceptar los alias de letras.
- El arranque ya no espera a los shells: los panes se construyen en segundo
  plano (con un máximo de cuatro a la vez), la ventana pinta placeholders
  inmediatamente y el PTY empieza a leerse al insertar el pane, sin perder
  salida temprana. Las pulsaciones escritas durante ese intervalo se guardan y
  se envían al shell en cuanto está listo.
- Al restaurar la sesión, los panes de la pestaña activa se prearrancan con el
  grid guardado mientras se inicializan la GPU y las fuentes; si el grid real
  cambia, se redimensionan antes de empezar a leer. Cambiar a una pestaña
  restaurada o crear un split ya no bloquea la UI.
- El índice de fuentes del sistema se guarda en caché (solo metadatos, con
  validación por tamaño/mtime y vuelta al escaneo completo ante cualquier
  problema), lo que reduce el arranque en caliente sin cambiar la tipografía ni
  el fallback.
- La interfaz está ahora íntegramente en inglés: menús, sidebar, ventanas Git,
  Code Review y Agentes, estados, atajos y mensajes de estado.
- Las ventanas Git, Code Review y Agentes ya no dibujan una “×” de cierre
  propia; se cierran con el botón nativo de la ventana.
- El terminal y la UI usan shaping avanzado con fallback para emojis, símbolos
  y otros caracteres que no están en la fuente principal.
- `Ctrl+Shift+F` / `Cmd+Shift+F` abre la búsqueda en el scrollback; la sidebar
  cambia entre Sesiones y Archivos con `Ctrl+Shift+E` / `Cmd+Shift+E`. Los
  splits usan `Cmd+Shift+flechas` / `Ctrl+Shift+flechas`.
- Se eliminó la firma Authenticode del instalador de Windows: las releases se
  publican sin firmar y ya no hace falta configurar ningún certificado ni
  secreto de firma.
- Foundry es ahora el tema por defecto: grafito frío con acento de latón, una
  identidad propia para F-Terminal; la plantilla documenta todas las paletas.
- El gestor Git usa `Cmd+Shift+M` / `Ctrl+Shift+M`; `Ctrl+Shift+G` queda libre
  porque Windows lo intercepta para la grabación de la Xbox Game Bar.
- Las burbujas de rama y de `+N/-N` del footer son más grandes, con borde,
  iconos vectoriales, más separación y margen inferior.
- Los botones de cerrar de la sidebar y del panel lateral se dibujan como icono
  vectorial, no como glifo de fuente, para que se vean igual en Windows.
- Los tests de render GPU se omiten en CI porque requieren un adaptador real.
- El README queda como resumen del proyecto: la documentación completa se
  traslada a `docs/`, con versiones en español e inglés.

### Fixed

- El test de revert con renombrados ya no falla en Windows cuando Git usa
  `core.autocrlf=true`: el repositorio temporal fuerza `core.eol=lf` antes de
  comparar el contenido restaurado.
- El primer frame revalida la escala de la ventana después de mostrarse, para
  que macOS no estire un frame a 1x en pantallas Retina durante el arranque.
- Clippy en Windows: la detección de fuentes ya no declara `HOME` como variable
  no usada fuera de Unix.
- Al restaurar la sesión, el scrollback ya no guarda las filas vacías de debajo
  del cursor ni la línea viva del prompt: el prompt reaparece donde estaba en
  lugar de acumular líneas en blanco y saltar al fondo en cada reinicio.
- `show_user_in_prompt = false` sigue ocultando `user@host` en panes estrechos:
  cuando el prompt se parte en varias filas, el prefijo se recorta en todas
  ellas en vez de reaparecer al abrir más terminales.
- El cursor del editor se coloca ahora al hacer clic y el frame cacheado se
  invalida, por lo que el cursor se mueve de inmediato.
- La respuesta del editor al teclear ya no se bloquea con el resaltado de
  sintaxis: se agrupa un único trabajo en vuelo, hay más debounce, solo se
  reescala la fila editada y el resaltado se omite en archivos grandes.
- Al abrir una terminal nueva se muestra **Iniciando …** mientras el shell
  arranca, en lugar de un panel en blanco.
- Al abrir un perfil WSL desde el selector en el home de Windows, el `mise` de
  Linux ya no intenta cargar el config global de Windows y la terminal arranca
  sin el error de configuración no trusted.
- El instalador de Windows vuelve a generarse en los tags de release; el job ya
  no aborta cuando no hay un certificado de firma configurado.
- Los títulos de ventana que solo contienen una ruta (ConPTY/cmd.exe en
  Windows) se ignoran; la sesión vuelve a mostrar **Nueva sesión** en vez del
  directorio actual.
- El watcher de procesos de Agent Mode se reinicia si no responde en 8 segundos
  o si su hilo terminó, en lugar de quedarse sin actualizar la lista.
- En Windows, los prompts de PowerShell, cmd y Git Bash/MSYS2/Cygwin informan
  la ruta por `OSC 9;9`. PowerShell no actualiza el cwd del proceso con
  `Set-Location`, así que sin ese informe los splits, las pestañas nuevas, el
  explorador y el footer Git se quedaban en la ruta inicial.
- El footer Git usa una ruta de búsqueda de `git` compatible con instalaciones
  de Git for Windows, Scoop y Chocolatey que no están en el `PATH` de la GUI.
- Las ventanas de Code Review, Git y Agent Mode se pintan una vez ocultas antes
  de mostrarse, evitando el destello blanco inicial en Windows.

## 0.0.0 - 2026-11-22

Base inicial del proyecto, publicada antes de los tags `v0.0.x`.

### Added

- Terminal nativa con PTY/ConPTY, parser VT, scrollback y render GPU.
- Sidebar de sesiones y panes, splits y explorador de archivos.
- Editor integrado con resaltado TextMate.
- Ventana de Code Review para cambios locales, commits y PRs/MRs de GitHub y
  GitLab.
- Gestor Git con stage, commit, ramas, remoto, stash e historial.
- Footer Git por terminal y perfiles de shell para macOS, Linux y Windows.
- Configuración TOML, perfiles de shell, instaladores DMG/EXE/DEB/RPM y menú
  nativo de macOS.
