# Terminal

> [Documentación](../README.md) · [English](../en/terminal.md)

Cada pane tiene:

- Su propio PTY y proceso hijo.
- Su propio `Term` de `alacritty_terminal` y su `Frame` renderizable.
- Scrollback independiente.
- Su cwd, que se sigue mediante `sysinfo` cada 750 ms.
- Su estado de selección, cursor y modos VT.
- Un aviso **Iniciando \<perfil\>…** hasta que el shell produce su primera
  salida.

Soporte VT incluido:

- ANSI de 16/256 colores y truecolor.
- Atributos inverse, hidden, bold, underline, etc.
- Alternate screen y scrollback.
- Respuestas DA/DSR y consultas de color.
- Título de ventana por OSC.
- Informes de foco, composición con IME y bracketed paste.
- Ratón SGR y clásico, con arrastre, movimiento y rueda.
- Redimensionado real del PTY (`TIOCSWINSZ`/ConPTY).

El renderer no conoce `alacritty_terminal`: consume un `Frame` ya resuelto con
texto, colores, fondos y cursor. Eso mantiene aislado el motor VT de la capa
gráfica.

## Búsqueda en scrollback, enlaces, Drag & Drop y `OSC 133`

`Cmd+Shift+F` en macOS y `Ctrl+Shift+F` en Linux/Windows abren el buscador del
pane enfocado. La búsqueda recorre el scrollback y la pantalla visible e
incorpora controles independientes de **mayúsculas (`Aa`)**, **palabra completa
(`ab`)** y **expresión regular (`.*`)** (con indicador visual `invalid` si el
patrón tiene un error de sintaxis). Los resultados se resaltan y se limitan a
2000 coincidencias para mantener la interfaz fluida; las pulsaciones se agrupan
durante unos 100 ms antes de recorrer el historial.

| Acción | Tecla |
|---|---|
| Abrir/cerrar el buscador | `Cmd+Shift+F` / `Ctrl+Shift+F` |
| Buscar mientras escribes / pegar | cualquier texto / `Cmd+V` o `Ctrl+V` |
| Siguiente / anterior | `Enter` / `Shift+Enter` o `↓` / `↑` |
| Alternar `Aa` / `ab` / `.*` | `Cmd+Alt+C` / `W` / `R` (macOS) · `Alt+C` / `W` / `R` (Linux/Windows) |
| Borrar un carácter | `Backspace` |
| Cerrar | `Esc` |

El contador del cuadro muestra `posición/total` (o `invalid` con regex
inválida). Al abrir otro pane, cambiar de sesión o cerrar el pane buscado, el
buscador se cierra.

### Enlaces URL y `archivo:línea:columna`

- Los enlaces `OSC 8` y las URLs planas (`http://`, `https://`, `www.`,
  `mailto:`) se detectan al pasar el ratón, se subrayan con el color de acento
  y se abren con `Cmd+Click` (macOS) o `Ctrl+Click` (Linux/Windows) en el
  navegador predeterminado.
- Al mantener pulsado `Cmd` (macOS) o `Ctrl` (Linux/Windows) sobre referencias
  de archivo locales —`path:line:col`, `path(line,col)`, `#LlineCcol`,
  tracebacks de Python, rutas Windows/UNC, `file://`, rutas WSL y prefijos
  `a/`/`b/` de `git diff`, incluso en líneas envueltas— F-Terminal resuelve el
  archivo respecto al `cwd` del pane y lo subraya; hacer clic lo abre centrado
  en la línea y columna exactas en el editor integrado (o en **Agent IDE**).

### Drag & Drop de archivos

Arrastrar archivos o carpetas desde el explorador del sistema:

- Sobre un pane de terminal: inserta las rutas escapadas automáticamente para
  el shell activo (POSIX, Fish, PowerShell, CMD, Git Bash/MSYS2, Cygwin o
  traducción a ruta `/mnt/...` en WSL).
- Sobre el panel del editor (ventana principal o **Agent IDE**): abre el
  archivo directamente en el editor.

### Integración de shell (`OSC 133`)

Con `[shell] integration = true` (activo por defecto), F-Terminal inyecta hooks
ligeros `OSC 133;A/B/C/D` en PowerShell, CMD, Git Bash/MSYS2/Cygwin, Bash y Zsh
(y consume directamente las marcas nativas de Fish 3.4+/4+):

- **Saltar al prompt anterior / siguiente**: `Cmd+↑` / `Cmd+↓` (macOS) o
  `Ctrl+Shift+PgUp` / `Ctrl+Shift+PgDn` (Linux/Windows).
- **Copiar salida del último comando**: `Cmd+Shift+L` (macOS) o `Ctrl+Shift+L`
  (Linux/Windows).
- Ambas acciones también están disponibles en la Paleta de Comandos.

## Autocompletado

El autocompletado inline y el popup se documentan en
[Autocompletado](autocompletado.md).

---

[← Volver al índice](../README.md)
