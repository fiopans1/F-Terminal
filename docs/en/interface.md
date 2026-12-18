# Sidebar, sessions, explorer and editor

> [Documentation](README.md) · [Español](../es/interfaz.md)

## Sidebar, sessions and splits

The sidebar has two modes:

- **Sessions**: tree of sessions/workspaces and their panes.
- **Files**: explorer for the focused pane's cwd.

### Session tree

Each session is a workspace with one or more panes:

- A session with a single pane occupies one row.
- When the session has multiple panes, a parent row appears with the panes as
  children, using `├`/`└` connectors.
- The parent shows a `▾`/`▸` chevron to collapse or expand its children and a
  pane counter.
- A session's initial title is **New session**. When the shell sends its title
  via OSC, the parent is updated.
- Titles that are only a path (for example, the current directory reported by
  ConPTY/cmd.exe on Windows) are ignored so the sidebar stays clean.
- Children show the pane title or, if there is none, the shell (`zsh`, `bash`,
  `PowerShell`…).
- Clicking the parent: focuses that session's active pane.
- Clicking a child: focuses that specific pane.
- `×` on the parent closes the entire session.
- `×` on a child closes only that pane.
- The focused pane is highlighted with an accent bar.
- Drag a session from its row to reorder it; an accent line marks the target
  position and the order is saved with the session.
- Right-clicking a session opens a menu with **Pin tab**/**Unpin tab** and
  **Rename**. Pinned sessions are grouped at the top and cannot be dragged out
  of that group; the state is saved.
- **Rename** (or `F2` on the active session, or double-clicking the row) edits
  the title inline: `Enter` confirms, `Esc` cancels and leaving it empty
  restores the automatic title. The custom name is saved and takes precedence
  over the shell-reported title.

Actions:

- `+` creates a new session with the default shell.
- `▾` opens the profile selector; it only appears in Sessions.
- The **E/T** button in the header toggles Files/Sessions; globally it uses
  `Ctrl+Shift+H` (or `Ctrl+Shift+E`) on Linux/Windows and `Cmd+Shift+H` (or
  `Cmd+Shift+E`) on macOS. On Windows, AMD Adrenalin captures `Ctrl+Shift+E`,
  so `Ctrl+Shift+H` is the reliable alternative.
- `«` collapses the sidebar; the `»` rail restores it.
- Mouse wheel to scroll if there are many sessions or panes.

Inside each session:

- `Cmd+Shift+arrows` / `Ctrl+Shift+arrows`: split left, right, up or down.
  `Cmd+Shift+D` / `Cmd+Shift+S` on macOS and `Ctrl+Shift+D` / `Ctrl+Shift+S` on
  Linux/Windows remain as aliases.
- `Ctrl+Shift+W` closes the focused pane (the session if it is the last one);
  `Ctrl+Shift+X` closes the whole session, even with the editor open and with
  no confirmation. On macOS: `Cmd+W`, and `Cmd+Shift+X` or `Cmd+Shift+W` for
  the whole session.
- New panes appear as children in the tree and expand the session.
- Dividers are dragged with the mouse.
- Each pane has a compact topbar with its title, a **maximize/restore** button
  and a **close** `×`. Clicking the topbar focuses the pane; double-clicking it
  or pressing `Cmd+Shift+Enter` / `Ctrl+Shift+Enter` maximizes or restores it.
  A maximized pane fills the terminal area: the sidebar and editor stay visible
  and the other panes keep running hidden.
- Drag the topbar to rearrange panes: dropping on another pane's centre swaps
  both; dropping on an edge moves it to that side; dropping on a sidebar
  session moves it to that tab. `Esc` cancels the drag.
- The focused pane is marked with the accent colour on its topbar.
- `Cmd+Alt+arrows` / `Ctrl+Alt+arrows`: move focus.
- <kbd>Cmd+&#96;</kbd> / <kbd>Ctrl+Shift+&#96;</kbd>: cycle panes.

### Session restore

When F-Terminal closes, the main window state is saved automatically and
restored on the next launch:

- Open tabs, their order and collapsed tabs.
- Splits with their direction and ratio, and the focused pane.
- Each pane's shell profile and working directory.
- Window size, position and maximized state.
- Each terminal's scrollback (text and colors, without OSC sequences).

A maximized pane is view state: restarting restores the split layout
unmaximized.

Processes that were running are not restored: new shells are launched in the
saved directory. Command history still lives in the shell.

Saving is automatic and does not block the UI: metadata is written at most
every 2 seconds, and scrollback is exported in a sweep spread across frames
(one pane per tick) every 30 seconds, plus a final save on close. Serialization
and writing happen on a separate thread.

Restoration does not block either: the active tab's panes are pre-started with
the last saved grid while the GPU and fonts initialize, and the rest are
created in the background when their tab is opened. The window shows a
placeholder until each shell is ready; keystrokes made meanwhile are preserved.
The font index is cached in the system cache directory so warm starts do not
have to scan every installed font.

The data lives alongside the configuration:

| Platform | Path |
|---|---|
| macOS / Linux | `~/.config/f-terminal/session.json` |
| Windows | `%APPDATA%\f-terminal\session.json` |

Scrollback is saved in `session-scrollback/*.ansi`. Each pane keeps the most
recent complete rows within a 16 MiB limit. Scrollback may contain sensitive
information that appeared in the terminal.

To disable it, in `config.toml`:

```toml
[session]
restore = false
```

If you want to restore tabs and directories but not the previous content, keep
`restore = true` and set `restore_scrollback = false`.

## Explorer and editor

### Explorer

- Follows the focused shell's real cwd.
- Folders expandable with `▸`/`▾`.
- Files open with a single click.
- Right-click context menu on any file or folder: **New File…**,
  **New Folder…**, **Rename…**, **Duplicate**, **Copy Path**,
  **Copy Relative Path**, and **Delete** (with confirmation dialog and
  symlink-safe removal). Preserves expanded folders and syncs open editor
  buffers on rename/delete.
- `←` button to go up to the parent directory. Manual navigation is kept until
  the shell's cwd or the focused pane changes.
- `↻` button to refresh.
- It does not use file watching: it updates on `cd`, after file actions, or on refresh.

### Editor

- Panel to the right of the terminal.
- Draggable divider for resizing.
- Built-in **Find & Replace** (`Cmd+F` / `Cmd+Alt+F` on macOS; `Ctrl+F` /
  `Ctrl+H` on Linux/Windows) with case toggle (`Aa`), single replace, and
  atomic single-undo *Replace All*.
- **Undo / redo** (`Cmd+Z`/`Cmd+Shift+Z` or `Ctrl+Z`/`Ctrl+Shift+Z`/`Ctrl+Y`),
  mouse and keyboard selection, cut/copy/paste, and smart indentation.
- Preserves literal `\t` tabs (auto-detecting `Makefile` and tab-indented
  files) and renders them at 4-column visual tab stops.
- `Cmd+S` / `Ctrl+S` saves.
- `Esc` or `Cmd+W` closes. The accent dot indicates unsaved changes.
- If the open file changes on disk, opening it again reloads the clean buffer.
  Unsaved edits are never overwritten automatically.
- Opening another file or Settings with unsaved edits offers **Save**,
  **Discard**, and **Cancel**. Use `Tab` or the left and right arrow keys
  to choose an action, `Enter` to confirm, or `Esc` to cancel.
- Clicking with the mouse places the cursor at the clicked row and column.
- TextMate highlighting with `syntect` on a background thread, dynamically
  adapted to F-Terminal's active theme, bundling 24 modern grammars
  (TypeScript, TSX/JSX, TOML, Dockerfile, Vue, Svelte, Astro, Kotlin, Zig,
  Terraform/HCL, PowerShell, Fish, GraphQL, SCSS, WGSL, Protobuf, Nix, Prisma,
  Dart, Swift, Elixir, INI/Dotenv/EditorConfig, CMake, and Justfile) on top of
  the default pack, up to **2 MB** / 40,000 lines (skipping only individual
  pathological lines > 8 KB).
- Multi-encoding open/save (`UTF-8`, `UTF-8 BOM`, `UTF-16 LE`, `UTF-16 BE`,
  `Latin-1`), `LF` / `CRLF` detection, preservation and live toggle, accurate
  indentation detection (2 spaces, 4 spaces, or tabs) with `.editorconfig`
  resolution, and line or block comments (`<!-- -->`, `/* */`).
- **Agent IDE** (`Cmd+Shift+I` / `Ctrl+Shift+I`) additionally provides:
  - **Native specialized file viewers**: GPU-textured **Image Viewer** (`PNG`,
    `BMP`, `ICO`, `TGA`, `PPM/PGM`, `QOI`, `GIF`, `JPEG`, `SVG` with *Source*
    toggle, `WebP` metadata, zoom/pan/checkerboard), **Markdown Preview**
    (Source / Split / Preview), structured **CSV/TSV** table viewer, **JSON**
    validator & formatter, streaming **Large File Viewer** for > 2 MB text
    files, and paginated **Hex Viewer** with magic file-type detection for
    binaries.
  - **Modern editing**: multicursor (`Cmd/Ctrl+D`, `Alt+Click`), soft word wrap
    (`Alt+Z`), code folding (`Alt+[`/`]`), side-by-side split editors
    (`Cmd/Ctrl+\`), drag-to-reorder tabs, and overview ruler ticks on the
    scrollbar.
  - **Code intelligence, search & Git**: Regex (`.*`), Whole Word (`ab`), file
    glob filters and **Replace in Project**, **Outline** (`Cmd/Ctrl+Shift+O`),
    built-in Go-to-Definition across 10 languages (Rust, Go, C/C++, C#, Kotlin,
    Ruby, PHP, Java, JS/TS, Python), optional **stdio LSP client**
    (`[ide.lsp]`), line-level **Git gutter** markers with hunk revert
    (`Alt+Shift+R`), external **Formatter** (`Shift+Alt+F` / `format_on_save`),
    live workspace **File Watcher** with conflict banner, **Session Restore**
    (`ide-session.json`), and **Editor ↔ Agent bridge** (`Cmd/Ctrl+Shift+L` and
    *Follow Agent*).
- Text buffers are cached per pane; on edit only the edited row is reshaped,
  and cursor movement does not reshape text.

Current limitations of the quick main-window editor panel:

- File watching and autosave are not enabled in the main-window quick editor
  (available in **Agent IDE**).
- Closing the main-window quick editor discards unsaved changes unless saved
  first.

## Per-terminal Git footer

Each pane shows two bubbles at the bottom left in a compact single-line bar:

1. Current branch, with an accent dot.
2. Working tree changes: `+N -N`, in a single pill with the green half for
   additions and the red half for deletions.

Details:

- The bubbles have a vector icon (branch and diff file), a border and a small
  bottom margin.
- Clicking the branch bubble: opens a popup with local branches. You can use
  `↑↓`, `Home`/`End` and `Enter`, or click a branch to check it out. `Esc` or a
  click outside closes it.
- Clicking the changes bubble: opens a split view on the right with the full
  working tree diff. Each file is a block with its own header, a separator rule
  and a `⟲ revert` action (`⟲ delete` for untracked files); the first click
  arms it, the second confirms, and `Esc` cancels. Untracked files are deleted
  and tracked files return to `HEAD`. `R` reloads, `Esc` or `×` closes it, the
  wheel/`↑↓`/`PgUp`/`PgDn` scroll and `Shift`+wheel or `←`/`→` scroll
  horizontally.
- The terminal panel is painted with the TUI's actual background (including
  opencode's SGR colors), so the footer and leftover space do not show a strip
  of the app color.
- The footer has a compact height and uses the grid's leftover space to keep
  the typography legible.
- It uses `git diff --numstat HEAD`, so it counts **tracked** staged and
  unstaged changes. Untracked files do not count.
- It updates when the cwd changes and every 2 seconds.
- Git inspection runs on a background thread per pane.
- Bubble width is measured with `cosmic-text`, not estimated per character.
- Outside a Git repository, the bubbles are not drawn.
- Clicks and wheel events inside the footer area are not sent to the PTY.

---

[← Back to the index](README.md)
