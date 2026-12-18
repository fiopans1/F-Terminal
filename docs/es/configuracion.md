# Configuración

> [Documentación](../README.md) · [English](../en/configuration.md)

F-Terminal usa un único fichero `config.toml`. Se crea automáticamente en el
primer arranque con una plantilla comentada y permisos `600` en Unix.

| Plataforma | Ruta |
|---|---|
| macOS / Linux | `~/.config/f-terminal/config.toml` |
| Linux con `XDG_CONFIG_HOME` | `$XDG_CONFIG_HOME/f-terminal/config.toml` |
| Windows | `%APPDATA%\f-terminal\config.toml` |

La variable `F_TERMINAL_CONFIG` permite usar otra ruta. El índice de fuentes se
guarda en el directorio de caché del sistema (`~/Library/Caches/f-terminal` en
macOS, `$XDG_CACHE_HOME/f-terminal` o `~/.cache/f-terminal` en Linux,
`%LOCALAPPDATA%\f-terminal\cache` en Windows); `F_TERMINAL_CACHE_DIR` permite
cambiarlo.

`Cmd+,` / `Ctrl+,` abre el `config.toml` en el editor integrado (también accesible
desde la Paleta de Comandos con `Cmd+Shift+P` / `Ctrl+Shift+P`, que además incluye
selector de temas con vista previa en vivo). Los cambios se aplican en caliente en
cuanto se guarda el fichero: tema, tamaños de letra, márgenes, scrollback, perfil
de shell por defecto, agentes y el resto de opciones de comportamiento. Los cambios
estructurales —`font_family` y `render.mode`— siguen necesitando reiniciar la app;
el resto se aplica sin perder las sesiones abiertas.

Si el TOML no se puede leer o parsear durante una recarga, se conserva la
configuración anterior (no se restablecen los valores por defecto) y se escribe
un aviso en el log. Al arrancar, un fichero inválido sí cae a los valores por
defecto. Los números fuera de rango se recortan; un `render.mode` desconocido
cae a `isolated` y un tema desconocido a Foundry.

## Ejemplo completo

```toml
[appearance]
# font_family = "SF Mono"
font_size = 14.0
line_height = 1.3
# Sin marco: la terminal llega hasta los bordes del panel.
padding = 0.0
# Margen izquierdo extra para el texto del terminal.
padding_left = 8.0
# false oculta el prefijo user@host del prompt (en cualquier SO).
show_user_in_prompt = true
sidebar_width = 210.0
ui_font_size = 12.5
# El valor por defecto depende de la plataforma:
# false en macOS, true en Linux/Windows.
option_as_meta = false
theme = "foundry"
# Vista de diff por defecto: "unified" o "side-by-side".
diff_view = "unified"

[terminal]
# Historial por pane en la sesión activa.
scrollback_lines = 6000
# Historial por pane en sesiones ocultas.
hidden_scrollback_lines = 3000
# Presupuesto global de scrollback en MB. 0 lo desactiva.
scrollback_budget_mb = 0
# Autocompletado. Desactiva las fuentes que no quieras.
completions = true
completion_history = true
completion_commands = true
completion_paths = true
completion_git = true
# Caracteres mínimos para mostrar texto fantasma.
completion_min_chars = 2

[render]
# "shared" comparte GPU y atlas de texto entre ventanas.
# "isolated" crea recursos propios en cada ventana.
mode = "shared"

[session]
# Restaura pestañas, splits, directorios y geometría al abrir.
restore = true
# Restaura también el scrollback de cada pane.
restore_scrollback = true

[agents]
# Descubre agentes y responde a OSC 7501.
enabled = true
# Incluye agentes de otras terminales/IDEs (solo lectura).
show_external = true
# Intervalo del escaneo de procesos, en milisegundos.
poll_interval_ms = 2000
# Directorio base donde se crean los Git worktrees aislados del modo Agent IDE.
# worktree_dir = "~/.local/share/f-terminal/worktrees"
# Agente por defecto al crear una nueva tarea ("claude", "codex", "opencode", "junie").
default_agent = "claude"
# Prefijo de rama al crear worktrees.
branch_prefix = "agent/"
# Comando de preparación opcional ejecutado tras crear un worktree.
# worktree_setup_command = "pnpm install"
# Overrides opcionales de comando y argumentos por agente:
# [agents.presets.claude]
# command = "claude"
# args = ["--dangerously-skip-permissions"]

[notifications]
# Notificaciones nativas del SO (Windows Toast, macOS osascript, Linux notify-send).
enabled = true
# Solo notificar cuando ninguna ventana de F-Terminal tiene foco.
only_when_unfocused = true
on_agent_attention = true
on_agent_done = true
on_agent_error = true
on_osc = true
# La campana BEL (\x07) está desactivada por defecto para evitar ruido del shell.
on_bell = false
sound = true
# Parpadeo de barra de tareas / rebote en el Dock cuando no tiene foco.
request_attention = true
# Milisegundos mínimos entre notificaciones del mismo pane (0-60000).
cooldown_ms = 3000

[shell]
# default = "zsh"
# Inyecta hooks de integración de shell OSC 133 (salto de prompts y copia de última salida).
integration = true

[ide]
# Ajuste de línea suave por defecto (Alt+Z lo alterna en vivo).
word_wrap = false
# Formatear automáticamente al guardar (Shift+Alt+F formatea bajo demanda).
format_on_save = false
# Seguir automáticamente los archivos editados por el agente activo.
follow_agent = false
# Recargar automáticamente búferes limpios si cambian en disco.
auto_reload_clean = true
# Vigilancia en segundo plano del workspace y archivos abiertos.
watch_files = true
# Restaurar pestañas, cursores, splits y anchos de panel entre sesiones.
restore_session = true
# Ancho visual de tabulación por defecto (si .editorconfig no define otro).
tab_width = 4
# Formateadores personalizados por lenguaje:
# [ide.formatters]
# rust = ["rustfmt", "--edition", "2024"]

[ide.lsp]
# Cliente LSP stdio opcional (usa servidores instalados en PATH).
enabled = false
# Overrides opcionales por lenguaje:
# [ide.lsp.servers.rust]
# command = "rust-analyzer"
# args = []

[forge.github]
# token = "github_pat_..."

[forge.gitlab]
# token = "glpat-..."
```

## Margen izquierdo

`padding_left` añade espacio solo a la izquierda del grid del terminal (8 px por
defecto), para que el texto no quede pegado a la sidebar. El resto de lados
sigue sin marco; `padding` sigue controlando un inset en los cuatro lados si se
quiere.

## Identidad visual

**Foundry** es la identidad propia de F-Terminal: superficies de grafito con un
punto de verde petróleo y un acento cálido de latón. El latón marca la acción
principal, el foco y la rama actual; el verde petróleo queda para el trabajo en
curso y los estados informativos. No es una variante de GitHub Dark: el
contraste cálido/frío busca que la app se reconozca de un vistazo.

La carcasa de las ventanas Git, Code Review y Agentes comparte alturas
(cabecera de 56 px, footer de 28 px), una escala tipográfica mínima de 11 px,
botones de 30 px, foco visible y copy en español. Los estados vacíos explican
qué hacer a continuación y las listas largas muestran scrollbar.

## Temas

`theme` selecciona la paleta completa (terminal, sidebar, diffs y Code Review):

| Valor | Tema |
|---|---|
| `foundry` (por defecto) | Foundry |
| `github-dark` | GitHub Dark |
| `tokyo-night` | Tokyo Night |
| `catppuccin-mocha` | Catppuccin Mocha |
| `dracula` | Dracula |
| `nord` | Nord |
| `gruvbox-dark` | Gruvbox Dark |
| `one-dark` | One Dark |
| `solarized-dark` | Solarized Dark |
| `kanagawa` | Kanagawa |

Se aceptan guiones o guiones bajos y algunos alias (`gruvbox`, `onedark`,
`solarized`, `github`). Un nombre desconocido cae en Foundry y se escribe un
aviso en el log.

## Prefijo `user@host`

Con `show_user_in_prompt = false`, F-Terminal oculta el prefijo `user@host`
del prompt visible, incluidas las líneas ya impresas en pantalla, y de los
títulos de pane/ventana (por ejemplo `fiopans1@MacBook-Pro ~/repo %` pasa a
`~/repo %`). Funciona en macOS, Linux y Windows, también cuando el pane es
estrecho y el prompt se parte en varias filas, conserva los colores del resto
del prompt y no modifica tu `PS1`/`PROMPT` ni el historial del shell.

## Scrollback

- `scrollback_lines` es el límite por pane de la sesión activa. Por defecto
  **6000** líneas. Se recorta al rango `500..100000`.
- `hidden_scrollback_lines` es el límite por pane de las sesiones que no están
  activas. Por defecto **3000** líneas. Se recorta a `100..scrollback_lines`.
- «Oculta» significa que su pestaña/sesión no es la activa; plegar una sesión
  en la sidebar no reduce su historial.
- Al cambiar de sesión, sus panes suben al límite activo; al ocultarse bajan al
  límite oculto y se descarta el historial más antiguo que exceda el nuevo
  límite.
- `scrollback_budget_mb = 0` desactiva el presupuesto global, que es el valor
  por defecto. Se recorta al rango `0..4096`. Si se activa, se estima
  `columnas × líneas × 32 bytes` por pane y se recorta primero el historial de
  sesiones ocultas, después el de panes visibles no enfocados y por último el
  del pane enfocado. Ningún pane baja de **1000** líneas. Si el presupuesto es
  imposible de cumplir, se mantiene el mínimo y se registra un aviso.

Como referencia, un pane de 120 columnas con 6000 líneas se estima en unos
23 MB de historial.

## Guardado de sesiones

Solo una instancia de F-Terminal puede guardar en cada directorio de sesión.
Las instancias adicionales restauran el espacio de trabajo guardado en modo de
solo lectura y muestran **Session not saved** en la barra de título, así que
nunca sobrescriben a la primera. Usa un `F_TERMINAL_SESSION_DIR` distinto para
guardar otra instancia por separado.

## Render compartido o aislado

- `mode = "shared"` (por defecto): la ventana principal crea un único
  `Instance`/`Adapter`/`Device`/`Queue` y una única caché de fuentes y atlas de
  glifos. Code Review y el gestor Git reutilizan esos recursos, manteniendo su
  propia superficie, viewport, factor de escala y métricas de celda. Los atlas
  se separan por formato de textura si las superficies no coinciden.
- `mode = "isolated"`: cada ventana crea su propio renderer, dispositivo y
  recursos de texto. Es el comportamiento anterior y la opción conservadora si
  aparecen problemas de glifos o DPI.
- Si el render compartido falla al abrir una ventana secundaria, se registra un
  warning y esa ventana cae automáticamente a renderer aislado; la app sigue
  funcionando.
- El modo se aplica al arrancar. Cambiarlo requiere reiniciar la app.

## Volver al comportamiento anterior

Para restaurar el scrollback y el renderer previos, usa:

```toml
[terminal]
scrollback_lines = 10000
hidden_scrollback_lines = 10000
scrollback_budget_mb = 0

[render]
mode = "isolated"
```

y reinicia F-Terminal.

## Suscripciones y cuotas de harnesses (`[agents.subscriptions.*]`)

En **Agent Center** (`Cmd+Shift+A` / `Ctrl+Shift+A`, tecla `U`), la vista
**Subscriptions** detecta automáticamente los agentes instalados y consulta sus
cuotas en vivo y registros locales sin necesidad de configuración previa
(Antigravity, OpenCode Go, Claude Code, Codex CLI, Gemini CLI, GitHub Copilot y
Junie / JetBrains Central).
Opcionalmente puedes sobreescribir el nombre del plan, indicar el coste mensual
o definir presupuestos personalizados para cualquier harness:

```toml
[agents.subscriptions.claude]
plan = "Max 5x"
monthly_cost_usd = 100.0
window_5h_tokens = 45000000
weekly_tokens = 400000000
monthly_budget_usd = 500.0

[agents.subscriptions.codex]
plan = "ChatGPT Plus"
monthly_cost_usd = 20.0
```

- `plan`: etiqueta del plan mostrada en la tarjeta y el inspector.
- `monthly_cost_usd`: precio mensual de la suscripción en USD (permite comparar
  el valor equivalente en API de los últimos 30 días frente a la cuota mensual).
- `window_5h_tokens` / `weekly_tokens`: objetivos opcionales de tokens para
  calcular barras de progreso cuando el harness no publica porcentajes de cuota
  en vivo localmente.
- `monthly_budget_usd`: presupuesto opcional de gasto equivalente en 30 días.

## Notificaciones nativas (`[notifications]`)

F-Terminal envía notificaciones nativas del sistema operativo sin dependencias
adicionales (Toast WinRT en Windows, `osascript` en macOS y `notify-send` en
Linux) y puede solicitar atención en el Dock o la barra de tareas
(`request_attention = true`) cuando ninguna ventana de F-Terminal tiene el foco:

- `enabled`: activa o desactiva el envío de notificaciones del SO.
- `only_when_unfocused`: por defecto `true`, evita avisos redundantes mientras
  estás mirando la aplicación.
- `on_agent_attention`, `on_agent_done`, `on_agent_error`: notifican cambios de
  estado de agentes tanto en la ventana principal como en **Agent IDE**.
- `on_osc`: notifica mensajes recibidos mediante `OSC 9` y `OSC 777`.
- `on_bell`: notifica la campana `BEL` (`\x07`), desactivado por defecto.
- `sound`: reproduce el sonido nativo de notificación cuando la plataforma lo
  soporta.
- `cooldown_ms`: límite de frecuencia por pane en milisegundos (`0..60000`, por
  defecto `3000`).

## Vista de diff e integración de shell

- `[appearance] diff_view`: elige el diseño por defecto de los visores de diff
  (`"unified"` o `"side-by-side"`, también se acepta `"split"`). En cualquier
  ventana puedes alternarlo en vivo con el botón de la cabecera o con
  `Cmd+Shift+V` / `Ctrl+Shift+V`.
- `[shell] integration`: por defecto `true`. Inyecta hooks ligeros de
  integración `OSC 133` al lanzar PowerShell, CMD, Git Bash/MSYS2/Cygwin, Bash y
  Zsh (en Fish 3.4+/4+ el soporte ya es nativo) para saltar entre prompts y
  copiar la salida del último comando. Ponlo en `false` si prefieres gestionar
  tus propios hooks `OSC 133`.

## Agent IDE (`[ide]` y `[ide.lsp]`)

La ventana **Agent IDE** (`Cmd+Shift+I` / `Ctrl+Shift+I`) admite ajustes en
caliente en `[ide]` y `[ide.lsp]`:

- `word_wrap`: activa el ajuste de línea suave por defecto (`Alt+Z` lo alterna
  en vivo).
- `format_on_save`: ejecuta el formateador del lenguaje antes de guardar
  (`Shift+Alt+F` formatea manualmente con `rustfmt`, `prettier`, `ruff`/`black`,
  `gofmt`, `clang-format`, `shfmt`, `taplo`, `zig fmt` o JSON integrado).
- `follow_agent`: abre automáticamente los archivos que edita el agente activo.
- `auto_reload_clean` / `watch_files`: vigila el workspace y los archivos
  abiertos en segundo plano; recarga búferes limpios sin perder posición y
  muestra un banner de conflicto (**Reload** / **Keep Mine**) si hay cambios sin
  guardar.
- `restore_session`: guarda y restaura pestañas abiertas, posición de cursor,
  vista dividida, modos de previsualización y anchos de panel en
  `ide-session.json`.
- `tab_width`: ancho visual de tabulación cuando no hay `.editorconfig`.
- `[ide.formatters.<lenguaje>]`: lista de comando y argumentos para sobreescribir
  el formateador por lenguaje.
- `[ide.lsp] enabled = true`: activa el cliente LSP stdio integrado (diagnósticos
  en línea, definición, referencias, hover, autocompletado, renombrado y outline)
  detectando servidores instalados en `PATH`, con overrides opcionales en
  `[ide.lsp.servers.<lenguaje>]`.

## Perfiles de shell

La detección de shells, el selector de perfiles y el campo `[shell] default` se
documentan en [Perfiles de shell](perfiles-de-shell.md).

---

[← Volver al índice](../README.md)
