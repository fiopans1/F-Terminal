# Sidebar, sesiones, explorador y editor

> [Documentación](../README.md) · [English](../en/interface.md)

## Sidebar, sesiones y splits

La sidebar tiene dos modos:

- **Sesiones**: árbol de sesiones/workspaces y sus panes.
- **Archivos**: explorador del cwd del pane enfocado.

### Árbol de sesiones

Cada sesión es un workspace con uno o más panes:

- Una sesión con un solo pane ocupa una fila.
- Cuando la sesión tiene varios panes, aparece una fila padre y los panes como
  hijos, con conectores `├`/`└`.
- El padre muestra un chevron `▾`/`▸` para plegar o desplegar sus hijos y un
  contador de panes.
- El título inicial de una sesión es **Nueva sesión**. Cuando el shell envía su
  título por OSC, el padre se actualiza.
- Los títulos que son solo una ruta (por ejemplo, el directorio actual que
  reporta ConPTY/cmd.exe en Windows) se ignoran para no ensuciar la sidebar.
- Los hijos muestran el título del pane o, si no hay, el shell (`zsh`, `bash`,
  `PowerShell`…).
- Clic en el padre: enfoca el pane activo de esa sesión.
- Clic en un hijo: enfoca ese pane concreto.
- `×` en el padre cierra la sesión completa.
- `×` en un hijo cierra solo ese pane.
- El pane enfocado se resalta con una barra de acento.
- Arrastra una sesión desde su fila para reordenarla; una línea de acento marca
  la posición de destino y el orden se guarda con la sesión.
- Clic derecho en una sesión abre un menú con **Pin tab**/**Unpin tab** y
  **Rename**. Las fijadas se agrupan arriba y no se pueden arrastrar fuera de
  ese grupo; el estado se guarda.
- **Rename** (o `F2` sobre la activa, o doble clic en la fila) edita el título
  en línea: `Enter` confirma, `Esc` cancela y dejarlo vacío recupera el título
  automático. El nombre personalizado se guarda y prevalece sobre el que
  reporta el shell.

Acciones:

- `+` crea una nueva sesión con el shell por defecto.
- `▾` abre el selector de perfiles; solo aparece en Sesiones.
- El botón **E/T** de la cabecera alterna Archivos/Sesiones; globalmente usa
  `Ctrl+Shift+H` (o `Ctrl+Shift+E`) en Linux/Windows y `Cmd+Shift+H` (o
  `Cmd+Shift+E`) en macOS. En Windows, AMD Adrenalin captura `Ctrl+Shift+E`,
  así que `Ctrl+Shift+H` es la alternativa fiable.
- `«` colapsa la sidebar; el rail `»` la recupera.
- Rueda del ratón para hacer scroll si hay muchas sesiones o panes.

Dentro de cada sesión:

- `Cmd+Shift+flechas` / `Ctrl+Shift+flechas`: split a la izquierda, derecha,
  arriba o abajo. También se mantienen `Cmd+Shift+D` / `Cmd+Shift+S` en macOS y
  `Ctrl+Shift+D` / `Ctrl+Shift+S` en Linux/Windows como alias.
- `Ctrl+Shift+W` cierra el pane enfocado (la sesión si es el último);
  `Ctrl+Shift+X` cierra la sesión entera, también con el editor abierto y sin
  confirmación. En macOS: `Cmd+W`, y `Cmd+Shift+X` o `Cmd+Shift+W` para la
  sesión completa.
- Los nuevos panes aparecen como hijos del árbol y expanden la sesión.
- Los divisores se arrastran con el ratón.
- Cada pane tiene una topbar compacta con su título, el botón
  **maximizar/restaurar** y la **X** de cerrar. Clic en la topbar enfoca el
  pane; doble clic o `Cmd+Shift+Enter` / `Ctrl+Shift+Enter` maximiza o
  restaura. El pane maximizado ocupa el área de terminal: la sidebar y el
  editor siguen visibles y el resto de panes siguen ejecutándose ocultos.
- Arrastra la topbar para reorganizar: soltar en el centro de otro pane
  intercambia ambos; soltar en un borde lo mueve a ese lado; soltar sobre una
  sesión de la sidebar lo mueve a esa pestaña. `Esc` cancela el arrastre.
- El pane enfocado se marca con el acento en su topbar.
- `Cmd+Alt+flechas` / `Ctrl+Alt+flechas`: mover el foco.
- <kbd>Cmd+&#96;</kbd> / <kbd>Ctrl+Shift+&#96;</kbd>: ciclar panes.

### Restauración de sesión

Al cerrar F-Terminal se guarda automáticamente el estado de la ventana principal
y se recupera en el siguiente arranque:

- Pestañas abiertas, su orden y las pestañas colapsadas.
- Splits con su dirección y proporción, y el pane enfocado.
- Perfil de shell y directorio de trabajo de cada pane.
- Tamaño, posición y estado maximizado de la ventana.
- Scrollback de cada terminal (texto y colores, sin secuencias OSC).

El pane maximizado es estado de vista: al reiniciar se recupera el layout de
splits sin maximizar.

Los procesos que estaban corriendo no se recuperan: se lanzan shells nuevos en
el directorio guardado. El historial de comandos sigue viviendo en el shell.

El guardado es automático y no bloquea la UI: los metadatos se escriben como
mucho cada 2 segundos y el scrollback se exporta en un barrido repartido entre
frames (un pane por tick) cada 30 segundos, además de un guardado final al
cerrar. La serialización y la escritura se hacen en un hilo aparte.

La restauración tampoco bloquea: los panes de la pestaña activa se prearrancan
con el último grid guardado mientras se inicializan la GPU y las fuentes, y el
resto se crea en segundo plano al abrir su pestaña. La ventana muestra un
placeholder hasta que cada shell está listo; las teclas pulsadas mientras tanto
se conservan. El índice de fuentes se cachea en el directorio de caché del
sistema para que los arranques en caliente no tengan que analizar todas las
fuentes instaladas.

Los datos viven junto a la configuración:

| Plataforma | Ruta |
|---|---|
| macOS / Linux | `~/.config/f-terminal/session.json` |
| Windows | `%APPDATA%\f-terminal\session.json` |

El scrollback se guarda en `session-scrollback/*.ansi`. Cada pane conserva las
filas completas más recientes hasta un límite de 16 MiB. El historial puede
contener información sensible que haya aparecido en la terminal.

Para desactivarlo, en `config.toml`:

```toml
[session]
restore = false
```

Si quieres restaurar pestañas y directorios pero no el contenido anterior,
mantén `restore = true` y pon `restore_scrollback = false`.

## Explorador y editor

### Explorador

- Sigue el cwd real del shell enfocado.
- Carpetas expandibles con `▸`/`▾`.
- Archivos abribles con un clic.
- Menú contextual con clic derecho sobre cualquier archivo o carpeta:
  **New File…**, **New Folder…**, **Rename…**, **Duplicate**, **Copy Path**,
  **Copy Relative Path** y **Delete** (con diálogo de confirmación y borrado
  seguro de enlaces simbólicos sin seguir destinos). Preserva las carpetas
  expandidas y sincroniza los búferes abiertos al renombrar o borrar.
- Botón `←` para subir al directorio padre. La navegación manual se mantiene
  hasta que cambie el cwd del shell o el pane enfocado.
- Botón `↻` para refrescar.
- No usa file watching: se actualiza al hacer `cd`, tras mutaciones o al refrescar.

### Editor

- Panel a la derecha de la terminal.
- Divisor arrastrable para redimensionar.
- **Buscar y Reemplazar** integrado (`Cmd+F` / `Cmd+Alt+F` en macOS; `Ctrl+F` /
  `Ctrl+H` en Linux/Windows) con sensibilidad a mayúsculas (`Aa`), reemplazo
  individual y *Replace All* como un solo paso atómico de deshacer.
- **Deshacer / rehacer** (`Cmd+Z`/`Cmd+Shift+Z` o `Ctrl+Z`/`Ctrl+Shift+Z`/`Ctrl+Y`),
  selección por ratón y teclado, copiar/cortar/pegar e indentado inteligente.
- Conserva tabulaciones literales `\t` (autodetectando `Makefile` y archivos
  indentados con tabs) y las renderiza en paradas visuales de 4 columnas.
- `Cmd+S` / `Ctrl+S` guarda.
- `Esc` o `Cmd+W` cierra. El punto de acento indica cambios sin guardar.
- Si el archivo abierto cambia en disco, volver a abrirlo recarga el búfer
  limpio. Los cambios sin guardar nunca se sobrescriben automáticamente.
- Si quedan cambios sin guardar, abrir otro archivo o la configuración ofrece
  **Guardar**, **Descartar** o **Cancelar**. Usa `Tab` o las flechas izquierda
  y derecha para elegir, `Enter` para confirmar o `Esc` para cancelar.
- Clic con el ratón coloca el cursor en la fila y columna pulsadas.
- Resaltado TextMate con `syntect` en un hilo aparte, adaptado dinámicamente al
  tema activo de F-Terminal, con soporte de 24 gramáticas modernas integradas
  (TypeScript, TSX/JSX, TOML, Dockerfile, Vue, Svelte, Astro, Kotlin, Zig,
  Terraform/HCL, PowerShell, Fish, GraphQL, SCSS, WGSL, Protobuf, Nix, Prisma,
  Dart, Swift, Elixir, INI/Dotenv/EditorConfig, CMake y Justfile) además del
  paquete por defecto, hasta **2 MB** / 40.000 líneas (saltando únicamente
  líneas patológicas individuales > 8 KB).
- Soporte multi-codificación (`UTF-8`, `UTF-8 BOM`, `UTF-16 LE`, `UTF-16 BE`,
  `Latin-1`), detección y preservación de saltos de línea `LF` / `CRLF` con
  cambio en vivo, detección precisa de sangría (2 espacios, 4 espacios o tabs)
  con lectura de `.editorconfig`, y comentarios de línea o bloque
  (`<!-- -->`, `/* */`).
- En **Agent IDE** (`Cmd+Shift+I` / `Ctrl+Shift+I`) se añaden además:
  - **Visores nativos especializados**: visor GPU de imágenes (`PNG`, `BMP`,
    `ICO`, `TGA`, `PPM/PGM`, `QOI`, `GIF`, `JPEG`, `SVG` con conmutador
    *Source*, metadatos `WebP`, zoom/pan/ajedrez), previsualización de
    **Markdown** (Source / Split / Preview), tabla estructurada **CSV/TSV**,
    validador y formateador **JSON**, visor en streaming para archivos de texto
    > 2 MB y visor **Hexadecimal** paginado para binarios con detección de firma
    mágica.
  - **Edición avanzada**: multicursor (`Cmd/Ctrl+D`, `Alt+Click`), ajuste de
    línea suave (`Alt+Z`), plegado de código (`Alt+[`/`]`), editores divididos
    lado a lado (`Cmd/Ctrl+\`), pestañas arrastrables y minimapa/regla de
    resumen en la barra de scroll.
  - **Inteligencia de código, búsqueda y Git**: búsqueda y reemplazo en archivo
    y proyecto con Regex (`.*`), palabra completa (`ab`) y filtros glob,
    *Outline* (`Cmd/Ctrl+Shift+O`), Ir a definición integrado en 10 lenguajes
    (Rust, Go, C/C++, C#, Kotlin, Ruby, PHP, Java, JS/TS, Python), cliente **LSP
    stdio** opcional (`[ide.lsp]`), marcas de diff Git por línea en el gutter
    con reversión de hunk (`Alt+Shift+R`), formateador externo (`Shift+Alt+F` /
    `format_on_save`), vigilancia de archivos en vivo con banner de conflicto,
    persistencia de sesión (`ide-session.json`) y puente **Editor ↔ Agente**
    (`Cmd/Ctrl+Shift+L` y modo *Follow Agent*).
- Los buffers de texto se cachean por pane; al escribir solo se reescala la fila
  editada y los movimientos de cursor no reescalan texto.

Limitaciones actuales del editor rápido de la ventana principal:

- El panel rápido de la ventana principal no activa file watching ni autoguardado
  (disponibles en **Agent IDE**).
- Cerrar el editor de la ventana principal descarta cambios no guardados tras
  confirmación cuando abres otro archivo.

## Footer Git por terminal

Cada pane muestra dos burbujas abajo a la izquierda en una barra compacta de
una sola línea:

1. Rama actual, con un punto de acento.
2. Cambios del working tree: `+N -N`, en una sola píldora con la mitad verde
   para adiciones y la mitad roja para eliminaciones.

Detalles:

- Las burbujas tienen icono vectorial (rama y archivo de diff), borde y un
  pequeño margen inferior.
- Clic en la burbuja de la rama: abre un popup con las ramas locales. Puedes
  usar `↑↓`, `Home`/`End` y `Enter`, o hacer clic en una rama para hacer
  checkout. `Esc` o un clic fuera lo cierran.
- Clic en la burbuja de cambios: abre una vista dividida a la derecha con el
  diff completo del working tree. Cada archivo es un bloque con una cabecera
  propia, una regla separadora y una acción `⟲ revert` (o `⟲ delete` si es
  untracked); el primer clic arma la acción, el segundo la confirma y `Esc` la
  cancela. Los untracked se eliminan y el resto vuelve a `HEAD`. `R` recarga,
  `Esc` o `×` la cierran, la rueda/`↑↓`/`PgUp`/`PgDn` hacen scroll y `Shift`+
  rueda o `←`/`→` desplazan horizontalmente.
- El panel de la terminal se pinta con el fondo real del TUI (incluidos los
  colores SGR de opencode), así que el footer y el espacio sobrante no muestran
  una franja del color de la app.
- El footer tiene una altura compacta y aprovecha el espacio sobrante del grid
  para mantener la tipografía legible.
- Usa `git diff --numstat HEAD`, así que cuenta cambios **tracked** staged y
  unstaged. Los archivos untracked no suman.
- Se actualiza al cambiar el cwd y cada 2 segundos.
- La inspección Git corre en un hilo de background por pane.
- El ancho de las burbujas se mide con `cosmic-text`, no con una estimación por
  caracteres.
- Fuera de un repositorio Git no se dibujan las burbujas.
- Los clics y la rueda dentro de la zona del footer no se envían al PTY.

---

[← Volver al índice](../README.md)
