# Shortcuts

> [Documentation](README.md) · [Español](../es/atajos.md)

## Global — macOS

| Action | Shortcut |
|---|---|
| New terminal (default profile) | `Cmd+T` |
| Choose shell profile | `Cmd+Shift+N` |
| Close pane (session if it is the last one) | `Cmd+W` |
| Close the whole session (all panes) | `Cmd+Shift+X` (or `Cmd+Shift+W`) |
| Split (left/right/up/down) | `Cmd+Shift+←/→/↑/↓` (or `Cmd+Shift+D` right / `Cmd+Shift+S` down) |
| Maximize / restore focused pane | `Cmd+Shift+Enter` |
| Switch terminal | `Cmd+Shift+[` / `]`, `Cmd+1..9`, `Ctrl+Tab` |
| Rename active session | `F2` |
| Move focus between panes | `Cmd+Alt+arrows`, <kbd>Cmd+&#96;</kbd> |
| Show/hide sidebar | `Cmd+B` |
| Switch Sessions / Files | `Cmd+Shift+E` (or `Cmd+Shift+H`) |
| Search scrollback (`Aa`, `ab`, `.*`) | `Cmd+Shift+F` (toggles: `Cmd+Alt+C` / `W` / `R`) |
| Jump to previous / next prompt (`OSC 133`) | `Cmd+↑` / `Cmd+↓` |
| Copy last command output (`OSC 133`) | `Cmd+Shift+L` |
| Open URL or `file:line:col` link under cursor | `Cmd+Click` |
| Open Code Review | `Cmd+Shift+R` |
| Open Git manager | `Cmd+Shift+M` |
| Open Agents | `Cmd+Shift+A` |
| Open Agent IDE window | `Cmd+Shift+I` |
| Open Command Palette & live theme switcher | `Cmd+Shift+P` |
| Open settings (`config.toml`) | `Cmd+,` |
| Open system file explorer | `Cmd+Shift+O` |
| Save in the editor | `Cmd+S` |
| Close editor | `Esc` or `Cmd+W` |
| Choose an action in the unsaved-changes prompt | `Tab`, `←`, or `→`. `Enter` confirms and `Esc` cancels. |
| Copy / paste | `Cmd+C` / `Cmd+V` |
| Clear terminal | `Cmd+K` |
| Increase / decrease / reset font size | `Cmd+=` / `Cmd+-` / `Cmd+0` |

## Global — Linux / Windows

| Action | Shortcut |
|---|---|
| New terminal (default profile) | `Ctrl+Shift+T` |
| Choose shell profile | `Ctrl+Shift+N` |
| Close focused pane (session if it is the last one) | `Ctrl+Shift+W` |
| Close the whole session (all panes) | `Ctrl+Shift+X` |
| Split (left/right/up/down) | `Ctrl+Shift+←/→/↑/↓` (or `Ctrl+Shift+D` right / `Ctrl+Shift+S` down) |
| Maximize / restore focused pane | `Ctrl+Shift+Enter` |
| Switch terminal | `Ctrl+Tab`, `Ctrl+Shift+Tab`, `Ctrl+Shift+[ / ]` |
| Rename active session | `F2` |
| Move focus between panes | `Ctrl+Alt+arrows`, <kbd>Ctrl+Shift+&#96;</kbd> |
| Show/hide sidebar | `Ctrl+Shift+B` |
| Switch Sessions / Files | `Ctrl+Shift+H` (or `Ctrl+Shift+E`) |
| Search scrollback (`Aa`, `ab`, `.*`) | `Ctrl+Shift+F` (toggles: `Alt+C` / `W` / `R`) |
| Jump to previous / next prompt (`OSC 133`) | `Ctrl+Shift+PgUp` / `Ctrl+Shift+PgDn` |
| Copy last command output (`OSC 133`) | `Ctrl+Shift+L` |
| Open URL or `file:line:col` link under cursor | `Ctrl+Click` |
| Open Code Review | `Ctrl+Shift+R` |
| Open Git manager | `Ctrl+Shift+M` |
| Open Agents | `Ctrl+Shift+A` |
| Open Agent IDE window | `Ctrl+Shift+I` |
| Open Command Palette & live theme switcher | `Ctrl+Shift+P` |
| Open settings (`config.toml`) | `Ctrl+,` |
| Open system file explorer | `Ctrl+Shift+O` |
| Save in the editor | `Ctrl+S` |
| Close editor | `Esc` or `Ctrl+W` |
| Choose an action in the unsaved-changes prompt | `Tab`, `←`, or `→`. `Enter` confirms and `Esc` cancels. |
| Copy / paste | `Ctrl+Shift+C` / `Ctrl+Shift+V`, `Ctrl+Insert` / `Shift+Insert` |
| Clear terminal | `Ctrl+Shift+K` |
| Increase / decrease / reset font size | `Ctrl+=` / `Ctrl+-` / `Ctrl+0` |

On Windows, AMD Software: Adrenalin captures `Ctrl+Shift+E` to start or stop
recording. That is why `Ctrl+Shift+H` is the recommended shortcut on
Linux/Windows; on macOS the equivalent is `Cmd+Shift+H`. `Ctrl+Shift+E` and
`Cmd+Shift+E` still work as aliases when the driver does not intercept them or
when that hotkey is disabled in Adrenalin.

The `Ctrl+Shift+D` (split right) and `Ctrl+Shift+S` (split down) aliases are
kept on Linux/Windows; on macOS they are `Cmd+Shift+D` and `Cmd+Shift+S`. On
Windows, AMD Adrenalin may intercept the Ctrl variants; the arrows remain the
safe option.

The terminal font size can be changed live with those shortcuts. The value is
saved automatically to `font_size` in `config.toml`; `0` restores the default
(14 pt).

`Shift+Enter` on its own sends a linefeed (`LF`) to the terminal, which is what
OpenCode, Claude Code and Codex use to insert a line break in the prompt.
`Ctrl+J` and `Alt+Enter` also work as alternatives. The maximize-pane shortcut
needs the app modifier: `Cmd+Shift+Enter` on macOS and `Ctrl+Shift+Enter` on
Linux/Windows.

## Built-in editor

| Action | macOS | Linux / Windows |
|---|---|---|
| Select text | Drag, double-click (word), triple-click (line), `Shift+arrows`/`Home`/`End`/`PgUp`/`PgDn`, `Shift+Click` | Same |
| Select all | `Cmd+A` | `Ctrl+A` |
| Cut / copy / paste | `Cmd+X` / `Cmd+C` / `Cmd+V` | `Ctrl+X` / `Ctrl+C` / `Ctrl+V` |
| Undo / redo | `Cmd+Z` / `Cmd+Shift+Z` | `Ctrl+Z` / `Ctrl+Shift+Z` (or `Ctrl+Y`) |
| Move by word (add `Shift` to select) | `Alt+←` / `Alt+→` | `Ctrl+←` / `Ctrl+→`, `Alt+←` / `Alt+→` |
| Delete word backward / forward | `Alt+Backspace` / `Alt+Del` | `Ctrl+Backspace` / `Ctrl+Del` |
| Start / end of line | `Cmd+←` / `Cmd+→`, `Home` / `End` | `Home` / `End` |
| Start / end of file | `Cmd+↑` / `Cmd+↓` | `Ctrl+Home` / `Ctrl+End` |
| Delete to start of line | `Cmd+Backspace` | — |
| Find in file | `Cmd+F` | `Ctrl+F` |
| Find and replace in file | `Cmd+Alt+F` | `Ctrl+H` |
| Indent / unindent selection or line | `Tab` / `Shift+Tab` | `Tab` / `Shift+Tab` |
| Save | `Cmd+S` | `Ctrl+S` |
| Clear selection / close editor | `Esc` (or `Cmd+W`) | `Esc` (or `Ctrl+W`) |

## Shell selector

| Action | Key |
|---|---|
| Move selection | `↑` / `↓` |
| Go to first / last | `Home` / `End` |
| Create terminal with the profile | `Enter` |
| Close selector | `Esc` |

## Code Review

| Action | Key |
|---|---|
| Move through reviews/PRs/files | `↑` / `↓`, `PgUp` / `PgDn` |
| Open review or PR | `Enter` |
| Search PRs | `/` or `Cmd/Ctrl+F` |
| Mark file as reviewed | `Space` or `M` |
| Toggle Unified / Side-by-Side diff view | `Cmd+Shift+V` (macOS) / `Ctrl+Shift+V` (Linux/Windows) |
| Revert file (Local changes only) | `Del`/`Backspace` or the **Revert** button |
| Switch panel | `Tab` |
| Refresh | `R` |
| Leave the search box | `Esc` |
| Close window | `Esc` or `×` |

## Git manager

| Action | Key |
|---|---|
| Switch panel | `Tab` |
| Navigate lists | `↑` / `↓`, `PgUp` / `PgDn`, `Home` / `End` |
| Stage / unstage | `Enter` or `Space` (or per-hunk buttons in diff) |
| Toggle Unified / Side-by-Side diff view | `Cmd+Shift+V` (macOS) / `Ctrl+Shift+V` (Linux/Windows) |
| Discard changes | `Del` or `Backspace` |
| Checkout / open stash | `Enter` |
| New branch | `N` |
| Merge | `M` |
| Delete branch | `D` |
| Refresh | `R` |
| Commit | `Enter` in the message field |
| Paste in the message field | `Cmd/Ctrl+V`, `Shift+Insert` |
| Close window | `Esc` or `Cmd/Ctrl+W` |

## Agent Mode

| Action | Key |
|---|---|
| Move selection | `↑` / `↓`, `J` / `K`, `PgUp` / `PgDn`, `Home` / `End` |
| Focus the agent's pane | `Enter` or double-click |
| Quick reply / approve | `I` / `Y` |
| Search | `/` or `Cmd/Ctrl+F` |
| Change filter / origin / order | `Tab`, `F`, `1`–`4` / `E` / `S` |
| Inspector tabs | `[` / `]` |
| Agent launcher | `N`; `1`–`4` |
| Toggle Agents / Subscriptions view | `U` |
| Refresh processes or harness usage | `R` or `F5` |
| Kill process (double press) | `X`, `Del` or `Backspace` |
| Close window | `Esc`, `Cmd/Ctrl+W` or `×` |

## Agent IDE

| Action | macOS | Linux / Windows |
|---|---|---|
| Quick Open (fuzzy file finder or `:line`) | `Cmd+P` | `Ctrl+P` |
| Outline / Go to Symbol in current file | `Cmd+Shift+O` | `Ctrl+Shift+O` |
| Go to definition (LSP + 10 built-in languages) | `Cmd+Click` or `F12` | `Ctrl+Click` or `F12` |
| Find references (LSP) | `Shift+F12` | `Shift+F12` |
| Documentation / type hover (LSP) | `Alt+H` | `Alt+H` |
| Code completion (LSP) | `Ctrl+Space` | `Ctrl+Space` |
| Rename symbol across workspace (LSP) | `F2` | `F2` |
| Navigate back / forward in jump history | `Cmd+[` / `Cmd+]` (or mouse buttons) | `Ctrl+[` / `Ctrl+]` (or mouse buttons) |
| Go to line (editor and large file viewer) | `Ctrl+G` | `Ctrl+G` |
| Find in current file (`Aa`, `ab`, `.*`) | `Cmd+F` | `Ctrl+F` |
| Find and replace in current file | `Cmd+Alt+F` | `Ctrl+H` |
| Find and replace in project (Regex, `ab`, globs) | `Cmd+Shift+F` | `Ctrl+Shift+F` |
| Select next occurrence (multicursor) | `Cmd+D` | `Ctrl+D` |
| Add extra cursor with mouse | `Alt+Click` | `Alt+Click` |
| Toggle soft word wrap | `Alt+Z` | `Alt+Z` |
| Fold / unfold block at cursor (add `Shift` for all) | `Alt+[` / `Alt+]` | `Alt+[` / `Alt+]` |
| Format active file | `Shift+Alt+F` | `Shift+Alt+F` |
| Revert Git hunk at cursor (or `Alt+Click` in gutter) | `Alt+Shift+R` | `Alt+Shift+R` |
| Split editor side-by-side | `Cmd+\` | `Ctrl+\` |
| Send selection or context to active agent | `Cmd+Shift+L` | `Ctrl+Shift+L` |
| Toggle Unified / Side-by-Side diff view | `Cmd+Shift+V` | `Ctrl+Shift+V` |
| New agent session | `Cmd+Shift+N` | `Ctrl+Shift+N` |
| Toggle / focus split agent terminal | `Cmd+Shift+J` | `Ctrl+Shift+J` |
| Switch to tab 1–9 (or drag to reorder) | `Cmd+1..9` | `Ctrl+1..9` |
| Previous / next tab | `Cmd+Shift+[` / `]` | `Ctrl+Shift+[` / `]` |
| Toggle right inspector panel | `Cmd+B` | `Ctrl+Shift+B` |
| Toggle line / block comment (`//`, `#`, `<!-- -->`, `/* */`) | `Cmd+/` | `Ctrl+/` |
| Duplicate line or selection | `Cmd+Shift+D` | `Ctrl+Shift+D` |
| Move line(s) up / down | `Alt+↑` / `Alt+↓` | `Alt+↑` / `Alt+↓` |
| Image viewer zoom | `+` / `-` / `0` (or wheel) | `+` / `-` / `0` (or wheel) |
| Save file in editor | `Cmd+S` | `Ctrl+S` |
| Close active tab (or window if none left) | `Cmd+W` | `Ctrl+Shift+W` (`Ctrl+W` in editor) |

---

[← Back to the index](README.md)
