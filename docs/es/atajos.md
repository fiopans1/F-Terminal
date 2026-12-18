# Atajos

> [Documentación](../README.md) · [English](../en/shortcuts.md)

## Globales — macOS

| Acción | Atajo |
|---|---|
| Nueva terminal (perfil por defecto) | `Cmd+T` |
| Elegir perfil de shell | `Cmd+Shift+N` |
| Cerrar pane (la sesión si es el último) | `Cmd+W` |
| Cerrar la sesión entera (todos los panes) | `Cmd+Shift+X` (o `Cmd+Shift+W`) |
| Split (izquierda/derecha/arriba/abajo) | `Cmd+Shift+←/→/↑/↓` (o `Cmd+Shift+D` derecha / `Cmd+Shift+S` abajo) |
| Maximizar / restaurar el pane enfocado | `Cmd+Shift+Enter` |
| Cambiar de terminal | `Cmd+Shift+[` / `]`, `Cmd+1..9`, `Ctrl+Tab` |
| Renombrar sesión activa | `F2` |
| Mover foco entre panes | `Cmd+Alt+flechas`, <kbd>Cmd+&#96;</kbd> |
| Mostrar/ocultar sidebar | `Cmd+B` |
| Cambiar Sesiones / Archivos | `Cmd+Shift+E` (o `Cmd+Shift+H`) |
| Buscar en el scrollback (con `Aa`, `ab`, `.*`) | `Cmd+Shift+F` (toggles: `Cmd+Alt+C` / `W` / `R`) |
| Saltar al prompt anterior / siguiente (`OSC 133`) | `Cmd+↑` / `Cmd+↓` |
| Copiar salida del último comando (`OSC 133`) | `Cmd+Shift+L` |
| Abrir enlace URL o `archivo:línea:col` bajo el cursor | `Cmd+Click` |
| Abrir Code Review | `Cmd+Shift+R` |
| Abrir gestor Git | `Cmd+Shift+M` |
| Abrir Agentes | `Cmd+Shift+A` |
| Abrir ventana Agent IDE | `Cmd+Shift+I` |
| Abrir Paleta de Comandos y selector de temas | `Cmd+Shift+P` |
| Abrir ajustes (`config.toml`) | `Cmd+,` |
| Abrir explorador del sistema | `Cmd+Shift+O` |
| Guardar en el editor | `Cmd+S` |
| Cerrar editor | `Esc` o `Cmd+W` |
| Elegir una acción en el aviso de cambios sin guardar | `Tab`, `←` o `→`. `Enter` confirma y `Esc` cancela. |
| Copiar / pegar | `Cmd+C` / `Cmd+V` |
| Limpiar terminal | `Cmd+K` |
| Aumentar / reducir / restablecer letra | `Cmd+=` / `Cmd+-` / `Cmd+0` |

## Globales — Linux / Windows

| Acción | Atajo |
|---|---|
| Nueva terminal (perfil por defecto) | `Ctrl+Shift+T` |
| Elegir perfil de shell | `Ctrl+Shift+N` |
| Cerrar pane (la sesión si es el último) | `Ctrl+Shift+W` |
| Cerrar la sesión entera (todos los panes) | `Ctrl+Shift+X` |
| Split (izquierda/derecha/arriba/abajo) | `Ctrl+Shift+←/→/↑/↓` (o `Ctrl+Shift+D` derecha / `Ctrl+Shift+S` abajo) |
| Maximizar / restaurar el pane enfocado | `Ctrl+Shift+Enter` |
| Cambiar de terminal | `Ctrl+Tab`, `Ctrl+Shift+Tab`, `Ctrl+Shift+[ / ]` |
| Renombrar sesión activa | `F2` |
| Mover foco entre panes | `Ctrl+Alt+flechas`, <kbd>Ctrl+Shift+&#96;</kbd> |
| Mostrar/ocultar sidebar | `Ctrl+Shift+B` |
| Cambiar Sesiones / Archivos | `Ctrl+Shift+H` (o `Ctrl+Shift+E`) |
| Buscar en el scrollback (con `Aa`, `ab`, `.*`) | `Ctrl+Shift+F` (toggles: `Alt+C` / `W` / `R`) |
| Saltar al prompt anterior / siguiente (`OSC 133`) | `Ctrl+Shift+PgUp` / `Ctrl+Shift+PgDn` |
| Copiar salida del último comando (`OSC 133`) | `Ctrl+Shift+L` |
| Abrir enlace URL o `archivo:línea:col` bajo el cursor | `Ctrl+Click` |
| Abrir Code Review | `Ctrl+Shift+R` |
| Abrir gestor Git | `Ctrl+Shift+M` |
| Abrir Agentes | `Ctrl+Shift+A` |
| Abrir ventana Agent IDE | `Ctrl+Shift+I` |
| Abrir Paleta de Comandos y selector de temas | `Ctrl+Shift+P` |
| Abrir ajustes (`config.toml`) | `Ctrl+,` |
| Abrir explorador del sistema | `Ctrl+Shift+O` |
| Guardar en el editor | `Ctrl+S` |
| Cerrar editor | `Esc` o `Ctrl+W` |
| Elegir una acción en el aviso de cambios sin guardar | `Tab`, `←` o `→`. `Enter` confirma y `Esc` cancela. |
| Copiar / pegar | `Ctrl+Shift+C` / `Ctrl+Shift+V`, `Ctrl+Insert` / `Shift+Insert` |
| Limpiar terminal | `Ctrl+Shift+K` |
| Aumentar / reducir / restablecer letra | `Ctrl+=` / `Ctrl+-` / `Ctrl+0` |

En Windows, AMD Software: Adrenalin captura `Ctrl+Shift+E` para iniciar o
detener la grabación. Por eso `Ctrl+Shift+H` es el atajo recomendado en
Linux/Windows; en macOS el equivalente es `Cmd+Shift+H`. `Ctrl+Shift+E` y
`Cmd+Shift+E` siguen funcionando como alias si el driver no los intercepta o
si se desactiva ese atajo en Adrenalin.

Los alias `Ctrl+Shift+D` (split a la derecha) y `Ctrl+Shift+S` (split abajo)
se mantienen en Linux/Windows; en macOS son `Cmd+Shift+D` y `Cmd+Shift+S`. En
Windows, AMD Adrenalin puede interceptar los de Ctrl; las flechas siguen siendo
la opción segura.

El tamaño de letra del terminal se puede cambiar en caliente con esos atajos.
El valor se guarda automáticamente en `font_size` de `config.toml`; `0`
restablece el valor por defecto (14 pt).

`Shift+Enter` por sí solo envía un linefeed (`LF`) en el terminal, que es lo que
usan OpenCode, Claude Code y Codex para insertar un salto de línea en el prompt.
`Ctrl+J` y `Alt+Enter` también funcionan como alternativas. El atajo para
maximizar el pane necesita el modificador de la aplicación:
`Cmd+Shift+Enter` en macOS y `Ctrl+Shift+Enter` en Linux/Windows.

## Editor integrado

| Acción | macOS | Linux / Windows |
|---|---|---|
| Seleccionar texto | Arrastre, doble clic (palabra), triple clic (línea), `Shift+flechas`/`Home`/`End`/`PgUp`/`PgDn`, `Shift+Click` | Igual |
| Seleccionar todo | `Cmd+A` | `Ctrl+A` |
| Cortar / copiar / pegar | `Cmd+X` / `Cmd+C` / `Cmd+V` | `Ctrl+X` / `Ctrl+C` / `Ctrl+V` |
| Deshacer / rehacer | `Cmd+Z` / `Cmd+Shift+Z` | `Ctrl+Z` / `Ctrl+Shift+Z` (o `Ctrl+Y`) |
| Navegar por palabras (con `Shift` para seleccionar) | `Alt+←` / `Alt+→` | `Ctrl+←` / `Ctrl+→`, `Alt+←` / `Alt+→` |
| Borrar palabra atrás / adelante | `Alt+Backspace` / `Alt+Supr` | `Ctrl+Backspace` / `Ctrl+Supr` |
| Inicio / fin de línea | `Cmd+←` / `Cmd+→`, `Home` / `End` | `Home` / `End` |
| Inicio / fin de archivo | `Cmd+↑` / `Cmd+↓` | `Ctrl+Home` / `Ctrl+End` |
| Borrar hasta inicio de línea | `Cmd+Backspace` | — |
| Buscar en archivo | `Cmd+F` | `Ctrl+F` |
| Buscar y reemplazar en archivo | `Cmd+Alt+F` | `Ctrl+H` |
| Indentar / desindentar selección o línea | `Tab` / `Shift+Tab` | `Tab` / `Shift+Tab` |
| Guardar | `Cmd+S` | `Ctrl+S` |
| Limpiar selección / cerrar editor | `Esc` (o `Cmd+W`) | `Esc` (o `Ctrl+W`) |

## Selector de shell

| Acción | Tecla |
|---|---|
| Mover selección | `↑` / `↓` |
| Ir al primero / último | `Home` / `End` |
| Crear terminal con el perfil | `Enter` |
| Cerrar selector | `Esc` |

## Code Review

| Acción | Tecla |
|---|---|
| Mover por reviews/PRs/archivos | `↑` / `↓`, `PgUp` / `PgDn` |
| Abrir review o PR | `Enter` |
| Buscar PRs | `/` o `Cmd/Ctrl+F` |
| Marcar archivo revisado | `Espacio` o `M` |
| Alternar vista de diff Unificado / Lado a lado | `Cmd+Shift+V` (macOS) / `Ctrl+Shift+V` (Linux/Windows) |
| Revertir archivo (solo Cambios locales) | `Supr`/`Backspace` o botón **Revert** |
| Cambiar de panel | `Tab` |
| Refrescar | `R` |
| Salir del buscador | `Esc` |
| Cerrar ventana | `Esc` o `×` |

## Gestor Git

| Acción | Tecla |
|---|---|
| Cambiar de panel | `Tab` |
| Navegar listas | `↑` / `↓`, `PgUp` / `PgDn`, `Home` / `End` |
| Stage / unstage | `Enter` o `Espacio` (o botones por hunk en el diff) |
| Alternar vista de diff Unificado / Lado a lado | `Cmd+Shift+V` (macOS) / `Ctrl+Shift+V` (Linux/Windows) |
| Descartar cambios | `Supr` o `Backspace` |
| Checkout / abrir stash | `Enter` |
| Nueva rama | `N` |
| Merge | `M` |
| Borrar rama | `D` |
| Refrescar | `R` |
| Commit | `Enter` en el campo de mensaje |
| Pegar en el campo de mensaje | `Cmd/Ctrl+V`, `Shift+Insert` |
| Cerrar ventana | `Esc` o `Cmd/Ctrl+W` |

## Agent Mode

| Acción | Tecla |
|---|---|
| Mover selección | `↑` / `↓`, `J` / `K`, `PgUp` / `PgDn`, `Home` / `End` |
| Enfocar pane del agente | `Enter` o doble clic |
| Mensaje rápido / aprobar | `I` / `Y` |
| Buscar | `/` o `Cmd/Ctrl+F` |
| Cambiar filtro / origen / orden | `Tab`, `F`, `1`–`4` / `E` / `S` |
| Pestañas del inspector | `[` / `]` |
| Lanzador de agentes | `N`; `1`–`4` |
| Alternar vista Agentes / Suscripciones | `U` |
| Refrescar procesos o consumo de harnesses | `R` o `F5` |
| Matar proceso (doble pulsación) | `X`, `Supr` o `Backspace` |
| Cerrar ventana | `Esc`, `Cmd/Ctrl+W` o `×` |

## Agent IDE

| Acción | macOS | Linux / Windows |
|---|---|---|
| Quick Open (abrir archivo por búsqueda difusa o `:línea`) | `Cmd+P` | `Ctrl+P` |
| Outline / Ir a símbolo en el archivo actual | `Cmd+Shift+O` | `Ctrl+Shift+O` |
| Ir a definición (LSP + 10 lenguajes integrados) | `Cmd+Click` o `F12` | `Ctrl+Click` o `F12` |
| Buscar referencias (LSP) | `Shift+F12` | `Shift+F12` |
| Hover de documentación/tipos (LSP) | `Alt+H` | `Alt+H` |
| Autocompletado de código (LSP) | `Ctrl+Espacio` | `Ctrl+Espacio` |
| Renombrar símbolo en el proyecto (LSP) | `F2` | `F2` |
| Volver / avanzar en el historial de navegación | `Cmd+[` / `Cmd+]` (o botones del ratón) | `Ctrl+[` / `Ctrl+]` (o botones del ratón) |
| Ir a línea (editor y visor de archivos grandes) | `Ctrl+G` | `Ctrl+G` |
| Buscar en el archivo activo (`Aa`, `ab`, `.*`) | `Cmd+F` | `Ctrl+F` |
| Buscar y reemplazar en el archivo activo | `Cmd+Alt+F` | `Ctrl+H` |
| Buscar y reemplazar en proyecto (Regex, `ab`, globs) | `Cmd+Shift+F` | `Ctrl+Shift+F` |
| Seleccionar siguiente ocurrencia (multicursor) | `Cmd+D` | `Ctrl+D` |
| Añadir cursor adicional con el ratón | `Alt+Click` | `Alt+Click` |
| Alternar ajuste de línea suave (*Word Wrap*) | `Alt+Z` | `Alt+Z` |
| Plegar / desplegar bloque en cursor (o todos con `Shift`) | `Alt+[` / `Alt+]` | `Alt+[` / `Alt+]` |
| Formatear archivo actual | `Shift+Alt+F` | `Shift+Alt+F` |
| Revertir hunk Git en línea actual (o `Alt+Click` en gutter) | `Alt+Shift+R` | `Alt+Shift+R` |
| Dividir editor lado a lado | `Cmd+\` | `Ctrl+\` |
| Enviar selección o contexto al agente activo | `Cmd+Shift+L` | `Ctrl+Shift+L` |
| Alternar vista de diff Unificado / Lado a lado | `Cmd+Shift+V` | `Ctrl+Shift+V` |
| Nueva sesión de agente | `Cmd+Shift+N` | `Ctrl+Shift+N` |
| Mostrar / enfocar terminal dividida del agente | `Cmd+Shift+J` | `Ctrl+Shift+J` |
| Cambiar a pestaña 1–9 (o arrastrar para reordenar) | `Cmd+1..9` | `Ctrl+1..9` |
| Pestaña anterior / siguiente | `Cmd+Shift+[` / `]` | `Ctrl+Shift+[` / `]` |
| Mostrar/ocultar panel derecho | `Cmd+B` | `Ctrl+Shift+B` |
| Comentar / descomentar línea o bloque (`//`, `#`, `<!-- -->`, `/* */`) | `Cmd+/` | `Ctrl+/` |
| Duplicar línea o selección | `Cmd+Shift+D` | `Ctrl+Shift+D` |
| Mover línea(s) arriba / abajo | `Alt+↑` / `Alt+↓` | `Alt+↑` / `Alt+↓` |
| Zoom en visor de imágenes | `+` / `-` / `0` (o rueda) | `+` / `-` / `0` (o rueda) |
| Guardar archivo en el editor | `Cmd+S` | `Ctrl+S` |
| Cerrar pestaña activa (o ventana si no hay pestañas) | `Cmd+W` | `Ctrl+Shift+W` (`Ctrl+W` en el editor) |

---

[← Volver al índice](../README.md)
