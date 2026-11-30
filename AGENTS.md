# AGENTS.md

F-Terminal is a native Rust terminal for macOS/Linux/Windows (winit + wgpu +
glyphon + alacritty_terminal + portable-pty). Single binary crate `f-terminal`,
no workspace and no web runtime.

## Commands

- `cargo run` — run the app; needs a working GPU backend. Use
  `RUST_LOG=debug cargo run` for logs (default level is `warn`).
- CI-equivalent checks:

  ```bash
  cargo fmt --all -- --check
  cargo clippy --locked --all-targets -- -D warnings
  cargo test --locked --all-targets -- --skip render::text::tests
  ```

- Full local suite (runs the GPU tests): `cargo test`.
- CI uses `--locked`; commit `Cargo.lock` when dependencies change.
- Installers: `./scripts/package.sh macos|linux` or
  `powershell -ExecutionPolicy Bypass -File scripts/package-windows.ps1`.
  Releases are tag-only; the tag base `vX.Y.Z` must equal `Cargo.toml`'s
  `version`.

## Shortcuts: mandatory platform split

- **macOS: Cmd (`super_key`). Windows/Linux: Ctrl.** Existing app letter
  shortcuts generally add `Shift` on Windows/Linux; follow the surrounding
  convention. Never document or add a `Ctrl+Shift` binding as the macOS app
  shortcut.
- Main dispatcher: `WindowState::handle_shortcut` in `src/app.rs`, where
  `app_mod = if macos { super_key && !ctrl } else { ctrl && shift }`. Do not
  reintroduce the removed macOS `Ctrl+Shift` aliases (see commit `19c1b8c`).
  `Ctrl+Tab` (switch terminal) is an intentional cross-platform exception.
- If a shortcut must work while the built-in editor is focused, also allow its
  key in `handle_editor_key`; otherwise the editor consumes it.
- Secondary windows have separate handlers (`agent_window.rs`,
  `review_window.rs`, `git_window.rs`). Native macOS menu accelerators live in
  `menu.rs` (`muda::CMD_OR_CTRL`).
- The `super_key() || control_key()` fallbacks in `review_window.rs`,
  `git_window.rs` and `handle_diff_key` are existing exceptions; do not extend
  that pattern to new bindings.
- Update both `docs/es/atajos.md` and `docs/en/shortcuts.md` (plus feature pages
  that repeat a shortcut) and `CHANGELOG.md` for user-visible changes.

## Architecture

- `src/main.rs` starts the event loop; `App`/`WindowState` in `src/app.rs` own
  window routing, shortcuts and most UI state. Background work returns via
  `UserEvent` (`src/event.rs`) and usually carries `pane`/`window_id`, plus
  `request_id` where stale results must be dropped.
- Main window plus optional Code Review (`review_window.rs`), Git
  (`git_window.rs`) and Agent Mode (`agent_window.rs`). `render.mode = "shared"`
  reuses the main GPU device/text atlas; `"isolated"` gives each window its own
  renderer.
- `workspace.rs` = tabs/splits/PTYs; `term/` = VT grid/search/links; `render/` =
  wgpu/glyphon drawing; `complete/`, `git/`, `forge/`, `shell/` = feature
  modules. The UI is custom-drawn, not HTML/egui.
- Spawn helper processes with `process::command()` and run Git through
  `git::command`; on Windows this sets `CREATE_NO_WINDOW`, avoiding console
  flashes from the GUI-subsystem binary.
- Keep forge HTTP in `forge/http.rs`: tokens are passed to `curl` on stdin
  (`-H @-`), never in the argument list.
- Adding a config option touches the `File*` deserializer structs, `merge()` and
  `default_template()` in `src/config.rs`, `apply_config` in each affected
  window, tests, and both `docs/es/configuracion.md` /
  `docs/en/configuration.md`. Config lives at
  `~/.config/f-terminal/config.toml` (Windows: `%APPDATA%\f-terminal\config.toml`)
  and can be overridden with `F_TERMINAL_CONFIG`. It is polled for hot reload
  (~1 s); `font_family` and `render.mode` still need a restart.

## Tests

- Unit tests live in `src/tests/`, mirroring the module tree, and are attached
  with `#[cfg(test)] #[path = "..."] mod tests;` so they can use private items.
  Put new tests there; root `tests/` is reserved for future external
  integration tests.
- `render::text::tests` need a real GPU adapter; headless runs must add
  `--skip render::text::tests`.
- Git tests create temporary real repositories and invoke `git`, so Git must be
  installed.
- CI: fmt; Clippy with `-D warnings` on Linux + Windows; tests on Linux, macOS
  and Windows. Only macOS is manually validated; Linux/Windows still need
  real-hardware checks.

## Conventions

- Rust 2024, MSRV 1.95. Code, comments and identifiers are English; user docs
  are Spanish + English (`README.md`/`README.en.md`, `docs/es/`/`docs/en/`).
- Conventional Commits (`feat:`, `fix:`, `docs:`, ...), one concern per commit;
  add tests for fixes and new logic.
- Update `CHANGELOG.md` for user-visible changes. Keep UI rendering cheap (free
  per-frame data, bound caches) and avoid new dependencies when std suffices.
