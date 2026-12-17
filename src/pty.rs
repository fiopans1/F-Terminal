use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use winit::event_loop::EventLoopProxy;

use crate::event::UserEvent;
use crate::shell::{CwdMode, TerminalProfile, wsl_directory};
use crate::term::GridSize;
use crate::workspace::PaneId;

const READ_BYTES: usize = 64 * 1024;
const OUTPUT_LIMIT: usize = 2 * READ_BYTES;
const INPUT_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Default)]
struct PendingInput {
    chunks: VecDeque<Vec<u8>>,
    bytes: usize,
    stopped: bool,
}

#[derive(Default)]
struct PtyInput {
    pending: Mutex<PendingInput>,
    ready: Condvar,
}

impl PtyInput {
    fn push(&self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return true;
        }
        let Ok(mut pending) = self.pending.lock() else {
            return false;
        };
        if pending.stopped {
            return false;
        }
        if pending.bytes.saturating_add(bytes.len()) > INPUT_LIMIT {
            log::warn!(
                "dropping {} bytes of PTY input: the write queue is full",
                bytes.len()
            );
            return false;
        }
        pending.bytes += bytes.len();
        pending.chunks.push_back(bytes.to_vec());
        self.ready.notify_one();
        true
    }

    fn pop(&self) -> Option<Vec<u8>> {
        let mut pending = self.pending.lock().ok()?;
        loop {
            if pending.stopped {
                return None;
            }
            if let Some(chunk) = pending.chunks.pop_front() {
                pending.bytes = pending.bytes.saturating_sub(chunk.len());
                return Some(chunk);
            }
            pending = self.ready.wait(pending).ok()?;
        }
    }

    fn stop(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.stopped = true;
            pending.chunks.clear();
            pending.bytes = 0;
            self.ready.notify_one();
        }
    }
}

#[derive(Default)]
struct PendingOutput {
    bytes: Vec<u8>,
    scheduled: bool,
    finished: bool,
    cancelled: bool,
}

impl PendingOutput {
    fn schedule(&mut self) -> bool {
        !std::mem::replace(&mut self.scheduled, true)
    }
}

#[derive(Default)]
struct PtyOutput {
    pending: Mutex<PendingOutput>,
    space_available: Condvar,
}

impl PtyOutput {
    fn push(&self, bytes: &[u8]) -> Option<bool> {
        debug_assert!(
            bytes.len() <= OUTPUT_LIMIT,
            "PTY read chunk is larger than the output buffer"
        );
        let pending = self.pending.lock().ok()?;
        let mut pending = self
            .space_available
            .wait_while(pending, |pending| {
                !pending.cancelled
                    && !pending.bytes.is_empty()
                    && pending.bytes.len() + bytes.len() > OUTPUT_LIMIT
            })
            .ok()?;
        if pending.cancelled {
            return None;
        }
        pending.bytes.extend_from_slice(bytes);
        Some(pending.schedule())
    }

    fn finish(&self) -> bool {
        let Ok(mut pending) = self.pending.lock() else {
            return false;
        };
        pending.finished = true;
        !pending.cancelled && pending.schedule()
    }

    fn take(&self, bytes: &mut Vec<u8>) -> Option<bool> {
        let mut pending = self.pending.lock().ok()?;
        pending.scheduled = false;
        bytes.clear();
        std::mem::swap(&mut pending.bytes, bytes);
        // Prevent a one-time burst capacity (up to OUTPUT_LIMIT) from sticking
        // permanently on every idle pane swapped afterward.
        if pending.bytes.capacity() > READ_BYTES {
            pending.bytes.shrink_to(READ_BYTES);
        }
        self.space_available.notify_one();
        Some(pending.finished)
    }

    fn stop(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.cancelled = true;
            self.space_available.notify_one();
        }
    }

    fn is_cancelled(&self) -> bool {
        self.pending
            .lock()
            .map_or(true, |pending| pending.cancelled)
    }
}

fn forward_output(mut reader: impl Read, output: &PtyOutput, mut wake: impl FnMut() -> bool) {
    let mut buffer = vec![0u8; READ_BYTES];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                let Some(should_wake) = output.push(&buffer[..read]) else {
                    return;
                };
                if should_wake && !wake() {
                    return;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                // EIO is the normal way a PTY reports child exit.
                log::debug!("PTY read ended: {error}");
                break;
            }
        }
    }
    if output.finish() {
        wake();
    }
}

/// PowerShell does not keep its process current directory in sync with
/// `Set-Location`, so `sysinfo` cannot follow `cd`. Wrap the prompt so every
/// prompt reports `$PWD` through the ConEmu/Windows Terminal `OSC 9;9`.
#[cfg(windows)]
fn profile_is(profile: &TerminalProfile, id: &str, programs: &[&str]) -> bool {
    profile.id == id
        || profile
            .program
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                programs
                    .iter()
                    .any(|candidate| name.eq_ignore_ascii_case(candidate))
            })
}

#[cfg(windows)]
fn configure_powershell_cwd(
    command: &mut CommandBuilder,
    profile: &TerminalProfile,
    shell_integration: bool,
) {
    let powershell = ["windows:pwsh", "windows:powershell"].iter().any(|id| {
        profile_is(
            profile,
            id,
            &["pwsh.exe", "powershell.exe", "pwsh", "powershell"],
        )
    });
    if !powershell
        || profile.args.iter().any(|arg| {
            matches!(
                arg.to_ascii_lowercase().as_str(),
                "-command" | "-c" | "-file" | "-f"
            )
        })
    {
        return;
    }

    command.arg("-NoExit");
    command.arg("-Command");
    if shell_integration {
        command.arg(
            r#"$global:__ft_prompt = $function:prompt; $global:__ft_ran = $false; if (Get-Command PSConsoleHostReadLine -ErrorAction SilentlyContinue) { $global:__ft_rl = $function:PSConsoleHostReadLine; function global:PSConsoleHostReadLine { $line = & $global:__ft_rl; $global:__ft_ran = $true; [Console]::Write(([char]27) + ']133;C' + ([char]27) + '\'); $line } }; function global:prompt { $__ft_ok = $?; $__ft_ec = if ($__ft_ok) { 0 } elseif ($LASTEXITCODE) { $LASTEXITCODE } else { 1 }; $__ft_esc = [char]27; if ($global:__ft_ran) { [Console]::Write($__ft_esc + ']133;D;' + $__ft_ec + $__ft_esc + '\') }; $__ft_loc = Get-Location; if ($__ft_loc.Provider.Name -eq 'FileSystem') { [Console]::Write($__ft_esc + ']9;9;' + $__ft_loc.Path + $__ft_esc + '\') }; [Console]::Write($__ft_esc + ']133;A' + $__ft_esc + '\'); $__ft_out = if ($global:__ft_prompt) { & $global:__ft_prompt } else { "PS $($__ft_loc.Path)> " }; "$__ft_out$__ft_esc]133;B$__ft_esc\" }"#,
        );
    } else {
        command.arg(
            r#"$global:__ft_prompt = $function:prompt; function global:prompt { $__ft_loc = Get-Location; if ($__ft_loc.Provider.Name -eq 'FileSystem') { $__ft_esc = [char]27; [Console]::Write($__ft_esc + ']9;9;' + $__ft_loc.Path + $__ft_esc + '\') }; if ($global:__ft_prompt) { & $global:__ft_prompt } else { "PS $($__ft_loc.Path)> " } }"#,
        );
    }
}

#[cfg(windows)]
fn configure_cmd_cwd(
    command: &mut CommandBuilder,
    profile: &TerminalProfile,
    shell_integration: bool,
) {
    if !profile_is(profile, "windows:cmd", &["cmd.exe"]) {
        return;
    }
    let existing = std::env::var("PROMPT").unwrap_or_else(|_| "$P$G".to_owned());
    if shell_integration {
        command.env(
            "PROMPT",
            format!("$E]133;D$E\\$E]9;9;$P$E\\$E]133;A$E\\{existing}$E]133;B$E\\"),
        );
    } else {
        command.env("PROMPT", format!("$E]9;9;$P$E\\{existing}"));
    }
}

#[cfg(windows)]
fn configure_bash_cwd(
    command: &mut CommandBuilder,
    profile: &TerminalProfile,
    shell_integration: bool,
) {
    let known = ["windows:git-bash", "windows:msys2", "windows:cygwin"]
        .iter()
        .any(|id| profile_is(profile, id, &["bash.exe"]));
    if !known {
        return;
    }
    let hook = if shell_integration {
        r#"__ft_ec=$?; if [ -n "$__ft_ran" ]; then printf '\033]133;D;%s\033\\' "$__ft_ec"; fi; __ft_ran=1; printf '\033]9;9;%s\033\\\033]133;A\033\\' "$PWD"; if [ -z "$__ft_ps1" ]; then __ft_ps1=1; PS1="${PS1}\[\033]133;B\033\\\]"; fi"#
    } else {
        r#"printf '\033]9;9;%s\033\\' "$PWD""#
    };
    let existing = std::env::var("PROMPT_COMMAND").unwrap_or_default();
    let value = if existing.trim().is_empty() {
        hook.to_owned()
    } else {
        format!("{hook};{existing}")
    };
    command.env("PROMPT_COMMAND", value);
    if shell_integration {
        command.env("PS0", "\x1b]133;C\x1b\\");
    }
}

#[cfg(not(windows))]
fn configure_unix_shell_integration(command: &mut CommandBuilder, profile: &TerminalProfile) {
    let Some(name) = profile.program.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let lower = name.to_ascii_lowercase();
    if lower == "bash" {
        let hook = r#"__ft_ec=$?; if [ -n "$__ft_ran" ]; then printf '\033]133;D;%s\033\\' "$__ft_ec"; fi; __ft_ran=1; printf '\033]133;A\033\\'; if [ -z "$__ft_ps1" ]; then __ft_ps1=1; PS1="${PS1}\[\033]133;B\033\\\]"; fi"#;
        let existing = std::env::var("PROMPT_COMMAND").unwrap_or_default();
        let value = if existing.trim().is_empty() {
            hook.to_owned()
        } else {
            format!("{hook};{existing}")
        };
        command.env("PROMPT_COMMAND", value);
        command.env("PS0", "\x1b]133;C\x1b\\");
    } else if lower == "zsh"
        && let Some(shim_dir) = ensure_zsh_integration_shim()
    {
        if let Ok(orig) = std::env::var("ZDOTDIR") {
            command.env("F_TERMINAL_ORIG_ZDOTDIR", orig);
        }
        command.env("ZDOTDIR", shim_dir);
    }
}

#[cfg(not(windows))]
fn ensure_zsh_integration_shim() -> Option<std::path::PathBuf> {
    let dir = crate::config::cache_dir()?
        .join("shell-integration")
        .join("zsh");
    std::fs::create_dir_all(&dir).ok()?;
    let zshenv = dir.join(".zshenv");
    const CONTENT: &str = r#"# F-Terminal OSC 133 shell integration shim
if [[ -n "${F_TERMINAL_ORIG_ZDOTDIR:-}" ]]; then
  export ZDOTDIR="$F_TERMINAL_ORIG_ZDOTDIR"
  unset F_TERMINAL_ORIG_ZDOTDIR
else
  unset ZDOTDIR
fi
if [[ -f "${ZDOTDIR:-$HOME}/.zshenv" ]]; then
  source "${ZDOTDIR:-$HOME}/.zshenv"
fi
if [[ -o interactive ]]; then
  autoload -Uz add-zsh-hook
  __ft_precmd() {
    local ec=$?
    if [[ -n "${__ft_ran:-}" ]]; then
      printf '\033]133;D;%s\033\\' "$ec"
    fi
    __ft_ran=1
    printf '\033]133;A\033\\'
    if [[ "$PROMPT" != *$'\033]133;B'* ]]; then
      PROMPT="${PROMPT}%{\033]133;B\033\\%}"
    fi
  }
  __ft_preexec() {
    printf '\033]133;C\033\\'
  }
  add-zsh-hook precmd __ft_precmd
  add-zsh-hook preexec __ft_preexec
fi
"#;
    let needs_write = std::fs::read_to_string(&zshenv).ok().as_deref() != Some(CONTENT);
    if needs_write {
        std::fs::write(&zshenv, CONTENT).ok()?;
    }
    Some(dir)
}

/// A PTY and the child process attached to it.
pub struct Session {
    master: Box<dyn MasterPty + Send>,
    input: Arc<PtyInput>,
    output: Arc<PtyOutput>,
    child: Box<dyn Child + Send + Sync>,
    /// Kept unread until the pane is inserted into the workspace. This lets a
    /// pane be built on a worker thread without losing early shell output.
    reader: Option<Box<dyn Read + Send>>,
    proxy: EventLoopProxy<UserEvent>,
    pane: PaneId,
    size: PtySize,
}

impl Session {
    pub fn spawn(
        pane: PaneId,
        rows: usize,
        cols: usize,
        proxy: EventLoopProxy<UserEvent>,
        profile: &TerminalProfile,
        cwd: &Path,
        shell_integration: bool,
    ) -> Result<Self> {
        let pty_system = native_pty_system();
        let size = PtySize {
            rows: rows.clamp(1, GridSize::MAX_LINES) as u16,
            cols: cols.clamp(2, GridSize::MAX_COLS) as u16,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = pty_system.openpty(size).context("failed to open a PTY")?;

        let mut command = CommandBuilder::new(&profile.program);
        for arg in &profile.args {
            command.arg(arg);
        }
        #[cfg(windows)]
        {
            configure_powershell_cwd(&mut command, profile, shell_integration);
            configure_cmd_cwd(&mut command, profile, shell_integration);
            configure_bash_cwd(&mut command, profile, shell_integration);
        }
        #[cfg(not(windows))]
        if shell_integration {
            configure_unix_shell_integration(&mut command, profile);
        }
        command.env("F_TERMINAL_PANE", pane.0.to_string());

        match profile.cwd_mode {
            CwdMode::Native => {
                command.cwd(cwd);
            }
            CwdMode::Wsl { .. } => {
                if let Some(directory) = wsl_directory(cwd) {
                    command.arg("--cd");
                    command.arg(directory);
                }
                if cwd.is_dir() {
                    command.cwd(cwd);
                }
            }
        }

        // Make sure the child does not inherit a TERM value from whatever
        // terminal launched us, and advertise 24-bit color.
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "f-terminal");

        for (key, value) in &profile.env {
            command.env(key, value);
        }

        let spawn_started = Instant::now();
        let mut child = pair
            .slave
            .spawn_command(command)
            .context("failed to spawn the shell")?;
        log::debug!(
            "spawned {} for pane {} in {:?}",
            profile.name,
            pane.0,
            spawn_started.elapsed()
        );

        // The slave side must be closed in the parent or reads would never see
        // EOF when the child exits.
        drop(pair.slave);

        let reader = pair
            .master
            .try_clone_reader()
            .context("failed to clone the PTY reader")?;
        let mut writer = pair
            .master
            .take_writer()
            .context("failed to take the PTY writer")?;

        let output = Arc::new(PtyOutput::default());
        let writer_output = Arc::clone(&output);
        let input = Arc::new(PtyInput::default());
        let writer_input = Arc::clone(&input);
        let writer_thread = std::thread::Builder::new()
            .name(format!("pty-writer-{}", pane.0))
            .spawn(move || {
                while let Some(bytes) = writer_input.pop() {
                    if writer_output.is_cancelled() {
                        break;
                    }
                    if let Err(error) = writer.write_all(&bytes) {
                        log::debug!("PTY write failed: {error}");
                        break;
                    }
                }
            });
        if let Err(error) = writer_thread {
            let _ = child.kill();
            return Err(error).context("failed to start the PTY writer");
        }

        Ok(Self {
            master: pair.master,
            input,
            output,
            child,
            reader: Some(reader),
            proxy,
            pane,
            size,
        })
    }

    /// Start forwarding PTY output to the UI. Panes built on a worker thread
    /// call this only after they have been inserted into the workspace, so no
    /// output is dropped or attributed to an unknown pane.
    pub fn start_reader(&mut self) -> bool {
        let Some(reader) = self.reader.take() else {
            return true;
        };
        let proxy = self.proxy.clone();
        let pane = self.pane;
        let output = Arc::clone(&self.output);
        let spawned = std::thread::Builder::new()
            .name(format!("pty-reader-{}", pane.0))
            .spawn(move || {
                forward_output(reader, &output, || {
                    proxy.send_event(UserEvent::PtyReady { pane }).is_ok()
                });
            });
        match spawned {
            Ok(_) => true,
            Err(error) => {
                log::warn!(
                    "failed to spawn the PTY reader for pane {}: {error}",
                    pane.0
                );
                false
            }
        }
    }

    pub fn process_id(&self) -> Option<u32> {
        self.child.process_id()
    }

    pub fn write(&self, bytes: &[u8]) {
        if !self.try_write(bytes) {
            log::debug!("PTY input was rejected for pane {}", self.pane.0);
        }
    }

    pub fn try_write(&self, bytes: &[u8]) -> bool {
        self.input.push(bytes)
    }

    pub fn take_output(&self, bytes: &mut Vec<u8>) -> Option<bool> {
        self.output.take(bytes)
    }

    pub fn resize(&mut self, rows: usize, cols: usize) {
        let size = PtySize {
            rows: rows.clamp(1, GridSize::MAX_LINES) as u16,
            cols: cols.clamp(2, GridSize::MAX_COLS) as u16,
            pixel_width: 0,
            pixel_height: 0,
        };
        if size.rows == self.size.rows && size.cols == self.size.cols {
            return;
        }
        self.size = size;
        if let Err(error) = self.master.resize(size) {
            log::warn!("PTY resize failed: {error}");
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.output.stop();
        // Wake the writer so it can exit once the pending write completes.
        self.input.stop();
        // Best effort: make sure the shell does not survive the window.
        let _ = self.child.kill();
    }
}

#[cfg(test)]
#[path = "tests/pty.rs"]
mod tests;
