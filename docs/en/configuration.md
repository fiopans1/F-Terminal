# Configuration

> [Documentation](README.md) · [Español](../es/configuracion.md)

F-Terminal uses a single `config.toml` file. It is created automatically on
first launch from a commented template, with `600` permissions on Unix.

| Platform | Path |
|---|---|
| macOS / Linux | `~/.config/f-terminal/config.toml` |
| Linux with `XDG_CONFIG_HOME` | `$XDG_CONFIG_HOME/f-terminal/config.toml` |
| Windows | `%APPDATA%\f-terminal\config.toml` |

The `F_TERMINAL_CONFIG` environment variable lets you use another path. The
font index is stored in the system cache directory
(`~/Library/Caches/f-terminal` on macOS, `$XDG_CACHE_HOME/f-terminal` or
`~/.cache/f-terminal` on Linux, `%LOCALAPPDATA%\f-terminal\cache` on Windows);
`F_TERMINAL_CACHE_DIR` lets you change it.

`Cmd+,` / `Ctrl+,` opens `config.toml` in the built-in editor (also accessible
from the Command Palette with `Cmd+Shift+P` / `Ctrl+Shift+P`, which includes a
live-preview theme switcher). Changes are applied live as soon as the file is
saved: theme, font sizes, margins, scrollback, default shell profile, agents and
the rest of the behavior options. Structural changes —`font_family` and
`render.mode`— still require restarting the app; everything else is applied
without losing open sessions.

If the TOML cannot be read or parsed during a reload, the previous
configuration is kept (it does not reset to defaults) and a warning is written
to the log. On startup, an invalid file does fall back to defaults. Out-of-range
numbers are clamped; an unknown `render.mode` falls back to `isolated` and an
unknown theme falls back to Foundry.

## Full example

```toml
[appearance]
# font_family = "SF Mono"
font_size = 14.0
line_height = 1.3
# No frame: the terminal reaches the panel edges.
padding = 0.0
# Extra left margin for terminal text.
padding_left = 8.0
# false hides the user@host prefix from the prompt (on any OS).
show_user_in_prompt = true
sidebar_width = 210.0
ui_font_size = 12.5
# The default depends on the platform:
# false on macOS, true on Linux/Windows.
option_as_meta = false
theme = "foundry"
# Default diff view layout: "unified" or "side-by-side".
diff_view = "unified"

[terminal]
# History per pane in the active session.
scrollback_lines = 6000
# History per pane in hidden sessions.
hidden_scrollback_lines = 3000
# Global scrollback budget in MB. 0 disables it.
scrollback_budget_mb = 0
# Autocomplete. Disable the sources you do not want.
completions = true
completion_history = true
completion_commands = true
completion_paths = true
completion_git = true
# Minimum characters to show ghost text.
completion_min_chars = 2

[render]
# "shared" shares the GPU and text atlas between windows.
# "isolated" creates separate resources for each window.
mode = "shared"

[session]
# Restores tabs, splits, directories and geometry on open.
restore = true
# Also restores each pane's scrollback.
restore_scrollback = true

[agents]
# Discovers agents and responds to OSC 7501.
enabled = true
# Includes agents from other terminals/IDEs (read-only).
show_external = true
# Process scan interval, in milliseconds.
poll_interval_ms = 2000
# Base directory for isolated Git worktrees created by Agent IDE mode.
# worktree_dir = "~/.local/share/f-terminal/worktrees"
# Default agent preset for new tasks ("claude", "codex", "opencode", "junie").
default_agent = "claude"
# Branch prefix used when creating worktree tasks.
branch_prefix = "agent/"
# Optional setup command run inside newly created worktrees.
# worktree_setup_command = "pnpm install"
# Optional per-agent command and flag overrides:
# [agents.presets.claude]
# command = "claude"
# args = ["--dangerously-skip-permissions"]

[notifications]
# Native OS notifications (Windows Toast, macOS osascript, Linux notify-send).
enabled = true
# Only notify when no F-Terminal window is focused.
only_when_unfocused = true
on_agent_attention = true
on_agent_done = true
on_agent_error = true
on_osc = true
# Terminal BEL (\x07) notifications are off by default to avoid shell bell noise.
on_bell = false
sound = true
# Flash taskbar / bounce Dock icon when unfocused.
request_attention = true
# Minimum milliseconds between notifications from the same pane (0-60000).
cooldown_ms = 3000

[shell]
# default = "zsh"
# Inject OSC 133 shell integration hooks (jump between prompts, copy last command output).
integration = true

[ide]
# Default soft word wrap (toggle live with Alt+Z).
word_wrap = false
# Automatically format active file on save (Shift+Alt+F formats on demand).
format_on_save = false
# Automatically follow files edited by the active agent.
follow_agent = false
# Auto-reload unmodified buffers when changed on disk.
auto_reload_clean = true
# Background file watching for the workspace and open files.
watch_files = true
# Persist and restore open tabs, cursors, splits, and panel widths.
restore_session = true
# Default visual tab width when no .editorconfig applies.
tab_width = 4
# Optional per-language formatter command overrides:
# [ide.formatters]
# rust = ["rustfmt", "--edition", "2024"]

[ide.lsp]
# Optional stdio LSP client (auto-discovers servers installed in PATH).
enabled = false
# Optional per-language server overrides:
# [ide.lsp.servers.rust]
# command = "rust-analyzer"
# args = []

[forge.github]
# token = "github_pat_..."

[forge.gitlab]
# token = "glpat-..."
```

## Left margin

`padding_left` adds space only to the left of the terminal grid (8 px by
default), so text is not glued to the sidebar. The other sides remain
borderless; `padding` still controls an inset on all four sides if desired.

## Visual identity

**Foundry** is F-Terminal's own identity: graphite surfaces with a touch of
petrol green and a warm brass accent. Brass marks the primary action, focus and
the current branch; petrol green is reserved for work in progress and
informational states. It is not a GitHub Dark variant: the warm/cool contrast
is meant to make the app recognizable at a glance.

The shell of the Git, Code Review and Agents windows shares heights (56 px
header, 28 px footer), a minimum type scale of 11 px, 30 px buttons, visible
focus and Spanish copy. Empty states explain what to do next, and long lists
show a scrollbar.

## Themes

`theme` selects the complete palette (terminal, sidebar, diffs and Code
Review):

| Value | Theme |
|---|---|
| `foundry` (default) | Foundry |
| `github-dark` | GitHub Dark |
| `tokyo-night` | Tokyo Night |
| `catppuccin-mocha` | Catppuccin Mocha |
| `dracula` | Dracula |
| `nord` | Nord |
| `gruvbox-dark` | Gruvbox Dark |
| `one-dark` | One Dark |
| `solarized-dark` | Solarized Dark |
| `kanagawa` | Kanagawa |

Hyphens or underscores are accepted, along with some aliases (`gruvbox`,
`onedark`, `solarized`, `github`). An unknown name falls back to Foundry and a
warning is written to the log.

## `user@host` prefix

With `show_user_in_prompt = false`, F-Terminal hides the `user@host` prefix
from the visible prompt, including lines already printed on screen, and from
pane/window titles (for example `fiopans1@MacBook-Pro ~/repo %` becomes
`~/repo %`). It works on macOS, Linux and Windows, including when the pane is
narrow and the prompt wraps across rows; it preserves the colors of the rest of
the prompt and does not modify your `PS1`/`PROMPT` or shell history.

## Scrollback

- `scrollback_lines` is the per-pane limit for the active session. Default is
  **6000** lines. It is clamped to `500..100000`.
- `hidden_scrollback_lines` is the per-pane limit for sessions that are not
  active. Default is **3000** lines. It is clamped to
  `100..scrollback_lines`.
- "Hidden" means its tab/session is not the active one; collapsing a session in
  the sidebar does not reduce its history.
- When switching sessions, their panes rise to the active limit; when hidden
  they drop to the hidden limit and the oldest history beyond the new limit is
  discarded.
- `scrollback_budget_mb = 0` disables the global budget, which is the default.
  It is clamped to `0..4096`. When enabled, `columns × lines × 32 bytes` is
  estimated per pane, and history is trimmed first from hidden sessions, then
  from visible but unfocused panes, and finally from the focused pane. No pane
  drops below **1000** lines. If the budget is impossible to meet, the minimum
  is kept and a warning is logged.

For reference, a 120-column pane with 6000 lines is estimated at about 23 MB
of history.

## Session persistence

Only one F-Terminal instance can save to a session directory at a time.
Additional instances restore the saved workspace read-only and show **Session
not saved** in the title bar, so they never overwrite the first instance. Use a
separate `F_TERMINAL_SESSION_DIR` if you want to save another instance
independently.

## Shared or isolated rendering

- `mode = "shared"` (default): the main window creates a single
  `Instance`/`Adapter`/`Device`/`Queue` and a single font cache and glyph
  atlas. Code Review and the Git manager reuse those resources while keeping
  their own surface, viewport, scale factor and cell metrics. Atlases are
  split by texture format if the surfaces do not match.
- `mode = "isolated"`: each window creates its own renderer, device and text
  resources. This is the previous behavior and the conservative option if glyph
  or DPI issues appear.
- If shared rendering fails when opening a secondary window, a warning is
  logged and that window automatically falls back to an isolated renderer; the
  app keeps working.
- The mode is applied at startup. Changing it requires restarting the app.

## Restoring the previous behavior

To restore the previous scrollback and renderer, use:

```toml
[terminal]
scrollback_lines = 10000
hidden_scrollback_lines = 10000
scrollback_budget_mb = 0

[render]
mode = "isolated"
```

and restart F-Terminal.

## Harness subscriptions & quota budgets (`[agents.subscriptions.*]`)

In **Agent Center** (`Cmd+Shift+A` / `Ctrl+Shift+A`, press `U`), the
**Subscriptions** view automatically detects installed agents and queries live
subscription quotas and local logs with zero configuration (Antigravity,
OpenCode Go, Claude Code, Codex CLI, Gemini CLI, GitHub Copilot, and Junie /
JetBrains Central). You can
optionally override the plan label, record a monthly price, or define custom
quota targets for any harness:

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

- `plan`: subscription tier label shown in the harness card and inspector.
- `monthly_cost_usd`: fixed monthly subscription price in USD (used to compute
  30-day API-equivalent value vs. subscription cost).
- `window_5h_tokens` / `weekly_tokens`: optional rolling token budgets used to
  render quota bars when the harness does not emit live quota percentages locally.
- `monthly_budget_usd`: optional 30-day API-equivalent spend budget in USD.

## Native notifications (`[notifications]`)

F-Terminal sends native OS notifications with zero extra crates (WinRT Toast on
Windows, `osascript` on macOS, `notify-send` on Linux) and can flash the
taskbar / bounce the Dock (`request_attention = true`) while no F-Terminal
window has focus:

- `enabled`: master switch for OS notifications.
- `only_when_unfocused`: defaults to `true` to avoid redundant banners while
  you are actively viewing the app.
- `on_agent_attention`, `on_agent_done`, `on_agent_error`: notify on agent
  state transitions in both the main window and **Agent IDE**.
- `on_osc`: notify on terminal `OSC 9` and `OSC 777` notifications.
- `on_bell`: notify on terminal `BEL` (`\x07`); off by default.
- `sound`: play the platform notification sound when supported.
- `cooldown_ms`: per-pane rate limit in milliseconds (`0..60000`, default
  `3000`).

## Diff layout and shell integration

- `[appearance] diff_view`: default layout for diff views (`"unified"` or
  `"side-by-side"`, `"split"` is also accepted). Toggle it live in any diff
  window with the header button or `Cmd+Shift+V` / `Ctrl+Shift+V`.
- `[shell] integration`: defaults to `true`. Automatically injects lightweight
  `OSC 133` hooks for PowerShell, CMD, Git Bash/MSYS2/Cygwin, Bash, and Zsh
  (Fish 3.4+/4+ emits `OSC 133` natively) to power prompt jumping and copying
  the last command's output. Set to `false` if you manage `OSC 133` hooks
  yourself.

## Agent IDE (`[ide]` & `[ide.lsp]`)

The **Agent IDE** window (`Cmd+Shift+I` / `Ctrl+Shift+I`) supports live-reloaded
settings under `[ide]` and `[ide.lsp]`:

- `word_wrap`: enables soft word wrap by default (`Alt+Z` toggles live).
- `format_on_save`: runs the language formatter before saving (`Shift+Alt+F`
  formats on demand using `rustfmt`, `prettier`, `ruff`/`black`, `gofmt`,
  `clang-format`, `shfmt`, `taplo`, `zig fmt`, or built-in JSON formatting).
- `follow_agent`: automatically opens files edited by the active agent.
- `auto_reload_clean` / `watch_files`: watches the workspace and open buffers in
  the background; cleanly reloads unmodified buffers and displays an actionable
  **Reload** / **Keep Mine** conflict banner when a dirty buffer changes on disk.
- `restore_session`: saves and restores open tabs, cursor positions, split
  editor state, preview modes, and panel widths in `ide-session.json`.
- `tab_width`: default visual tab stop width when `.editorconfig` does not
  specify one.
- `[ide.formatters.<language>]`: custom command + args array overriding the
  built-in formatter table.
- `[ide.lsp] enabled = true`: enables the built-in stdio JSON-RPC LSP client
  (inline diagnostics, go-to-definition, references, hover, completion, rename,
  and document symbols), auto-detecting language servers on `PATH` with optional
  overrides under `[ide.lsp.servers.<language>]`.

## Shell profiles

Shell detection, the profile selector and the `[shell] default` field are
documented in [Shell profiles](shell-profiles.md).

---

[← Back to the index](README.md)
