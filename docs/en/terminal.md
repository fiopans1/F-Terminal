# Terminal

> [Documentation](README.md) · [Español](../es/terminal.md)

Each pane has:

- Its own PTY and child process.
- Its own `alacritty_terminal` `Term` and renderable `Frame`.
- Independent scrollback.
- Its cwd, tracked with `sysinfo` every 750 ms.
- Its selection state, cursor and VT modes.
- A **Starting \<profile\>…** notice until the shell produces its first output.

VT support includes:

- 16/256-color ANSI and truecolor.
- Inverse, hidden, bold, underline and other attributes.
- Alternate screen and scrollback.
- DA/DSR responses and color queries.
- Window title via OSC.
- Focus reporting, IME composition and bracketed paste.
- SGR and legacy mouse reporting, including drag, motion and wheel.
- Real PTY resizing (`TIOCSWINSZ`/ConPTY).

The renderer does not know about `alacritty_terminal`: it consumes a `Frame`
already resolved into text, colors, backgrounds and cursor. This keeps the VT
engine isolated from the graphics layer.

## Scrollback search, links, Drag & Drop, and `OSC 133`

`Cmd+Shift+F` on macOS and `Ctrl+Shift+F` on Linux/Windows opens the search box
for the focused pane. Search scans the scrollback and visible screen with
explicit toggles for **Match Case (`Aa`)**, **Whole Word (`ab`)**, and **Regex
(`.*`)** (showing an `invalid` badge when a regex fails to compile). Results
are highlighted and capped at 2000 matches; keystrokes are batched for about
100 ms so typing stays smooth on large histories.

| Action | Key |
|---|---|
| Open/close the search box | `Cmd+Shift+F` / `Ctrl+Shift+F` |
| Search as you type / paste | any text / `Cmd+V` or `Ctrl+V` |
| Next / previous | `Enter` / `Shift+Enter` or `↓` / `↑` |
| Toggle `Aa` / `ab` / `.*` | `Cmd+Alt+C` / `W` / `R` (macOS) · `Alt+C` / `W` / `R` (Linux/Windows) |
| Delete a character | `Backspace` |
| Close | `Esc` |

The counter pill shows `position/total` (or `invalid` for broken regex syntax).
Opening another pane, switching sessions or closing the searched pane closes
the search box.

### URL and `file:line:col` links

- `OSC 8` hyperlinks and plain URLs (`http://`, `https://`, `www.`, `mailto:`)
  are detected on hover, underlined with the accent color, and opened in the
  default browser on `Cmd+Click` (macOS) / `Ctrl+Click` (Linux/Windows).
- Holding `Cmd` (macOS) or `Ctrl` (Linux/Windows) over local file references —
  `path:line:col`, `path(line,col)`, `#LlineCcol`, Python tracebacks,
  Windows/UNC paths, `file://` URIs, WSL paths, and `git diff` `a/`/`b/`
  prefixes, including wrapped lines — resolves the file against the pane's
  `cwd` and underlines it; clicking jumps straight to that line and column in
  the built-in editor (or **Agent IDE**).

### File Drag & Drop

Dragging files or folders from the OS file manager:

- Onto a terminal pane: inserts properly shell-quoted paths for the active
  shell (POSIX, Fish, PowerShell, CMD, Git Bash/MSYS2, Cygwin, or `/mnt/...`
  translation in WSL).
- Onto the editor panel (main window or **Agent IDE**): opens the dropped file
  directly in the editor.

### Shell integration (`OSC 133`)

With `[shell] integration = true` (enabled by default), F-Terminal injects
lightweight `OSC 133;A/B/C/D` hooks for PowerShell, CMD, Git Bash/MSYS2/Cygwin,
Bash, and Zsh (and natively tracks Fish 3.4+/4+ marks):

- **Jump to previous / next prompt**: `Cmd+↑` / `Cmd+↓` (macOS) or
  `Ctrl+Shift+PgUp` / `Ctrl+Shift+PgDn` (Linux/Windows).
- **Copy last command output**: `Cmd+Shift+L` (macOS) or `Ctrl+Shift+L`
  (Linux/Windows).
- Both actions are also available from the Command Palette.

## Autocomplete

Inline autocomplete and the popup are documented in
[Autocomplete](autocomplete.md).

---

[← Back to the index](README.md)
