//! Shell-aware path translation and quoting for dropped files and paths.

use std::path::Path;

use super::{ShellKind, TerminalProfile, windows_path_to_wsl};

/// Format a dropped host path so it can be pasted safely into a terminal pane
/// running `profile`, with a trailing space so multi-file drops separate cleanly.
pub fn format_dropped_path(path: &Path, profile: &TerminalProfile) -> String {
    let raw = translate_path_for_shell(path, profile.shell_kind());
    let sanitized = sanitize_for_pty(&raw);
    let quoted = quote_for_shell(&sanitized, profile.shell_kind());
    format!("{quoted} ")
}

fn translate_path_for_shell(path: &Path, kind: ShellKind) -> String {
    match kind {
        ShellKind::Wsl => windows_path_to_wsl(path),
        ShellKind::GitBash | ShellKind::Msys => windows_to_msys_path(path, ""),
        ShellKind::Cygwin => windows_to_msys_path(path, "/cygdrive"),
        ShellKind::Posix | ShellKind::Fish | ShellKind::PowerShell | ShellKind::Cmd => {
            strip_windows_verbatim(path)
        }
    }
}

fn strip_windows_verbatim(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text.into_owned()
    }
}

fn windows_to_msys_path(path: &Path, prefix: &str) -> String {
    let cleaned = strip_windows_verbatim(path);
    let bytes = cleaned.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = cleaned[2..].replace('\\', "/");
        if rest.is_empty() || rest == "/" {
            return format!("{prefix}/{drive}/");
        }
        let rest = rest.trim_start_matches('/');
        return format!("{prefix}/{drive}/{rest}");
    }
    cleaned.replace('\\', "/")
}

fn sanitize_for_pty(text: &str) -> String {
    text.replace(['\x1b', '\0', '\r', '\n'], "")
}

pub fn quote_for_shell(value: &str, kind: ShellKind) -> String {
    match kind {
        ShellKind::Posix
        | ShellKind::Wsl
        | ShellKind::GitBash
        | ShellKind::Msys
        | ShellKind::Cygwin => quote_posix(value),
        ShellKind::Fish => quote_fish(value),
        ShellKind::PowerShell => quote_powershell(value),
        ShellKind::Cmd => quote_cmd(value),
    }
}

fn is_safe_posix_bare(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'/' | b'.' | b'_' | b'-' | b'@' | b':' | b'+' | b'=')
        })
}

fn quote_posix(value: &str) -> String {
    if is_safe_posix_bare(value) {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn quote_fish(value: &str) -> String {
    if is_safe_posix_bare(value) {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '\'' => out.push_str(r"\'"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

fn quote_powershell(value: &str) -> String {
    let safe = !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'\\' | b'/' | b'.' | b'_' | b'-' | b':' | b'+' | b'=')
        });
    if safe {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "''"))
}

fn quote_cmd(value: &str) -> String {
    let needs_quotes = value.is_empty()
        || value.bytes().any(|b| {
            b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'&' | b'|'
                        | b'<'
                        | b'>'
                        | b'^'
                        | b'('
                        | b')'
                        | b'%'
                        | b'!'
                        | b';'
                        | b','
                        | b'='
                        | b'"'
                )
        });
    if !needs_quotes {
        return value.to_owned();
    }
    // Strip trailing backslash on non-root directory paths so it cannot escape
    // the closing quote for C-runtime argv parsers.
    let trimmed = if value.len() > 3 && value.ends_with('\\') {
        value.trim_end_matches('\\')
    } else {
        value
    };
    format!("\"{}\"", trimmed.replace('"', "\"\""))
}

#[cfg(test)]
#[path = "../tests/shell/quote.rs"]
mod tests;
