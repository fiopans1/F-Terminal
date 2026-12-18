//! On-demand and format-on-save external formatter runner for Agent IDE.
//!
//! Invokes project formatters (`rustfmt`, `prettier`, `ruff`, `black`, `gofmt`,
//! `clang-format`, `shfmt`, `taplo`, or user overrides from `[ide.formatters]`)
//! over stdin/stdout via `crate::process::command` (`CREATE_NO_WINDOW` on Windows).

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use crate::process;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatterSpec {
    pub program: String,
    pub args: Vec<String>,
}

/// Resolve the formatter command for `path` (checking user `[ide.formatters]`
/// overrides first, then sensible defaults by file extension).
pub fn resolve_formatter(
    path: &Path,
    overrides: &HashMap<String, Vec<String>>,
) -> Option<FormatterSpec> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())?;

    if let Some(cmd) = overrides.get(&ext)
        && let Some((program, rest)) = cmd.split_first()
    {
        let mut args: Vec<String> = rest
            .iter()
            .map(|a| a.replace("{path}", &path.to_string_lossy()))
            .collect();
        // Convenience: if user configured `["prettier", "--stdin-filepath"]` without `{path}`, append path.
        if args
            .last()
            .is_some_and(|a| a == "--stdin-filepath" || a == "--stdin-filename")
        {
            args.push(path.to_string_lossy().into_owned());
        }
        return Some(FormatterSpec {
            program: program.clone(),
            args,
        });
    }

    let path_str = path.to_string_lossy().into_owned();
    let candidates: Vec<FormatterSpec> = match ext.as_str() {
        "rs" => vec![FormatterSpec {
            program: "rustfmt".to_owned(),
            args: vec!["--edition".to_owned(), "2024".to_owned()],
        }],
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "json" | "jsonc" | "css" | "scss"
        | "less" | "html" | "md" | "markdown" | "yaml" | "yml" | "vue" | "svelte" | "graphql" => {
            vec![FormatterSpec {
                program: "prettier".to_owned(),
                args: vec!["--stdin-filepath".to_owned(), path_str],
            }]
        }
        "py" | "pyi" => vec![
            FormatterSpec {
                program: "ruff".to_owned(),
                args: vec!["format".to_owned(), "--stdin-filename".to_owned(), path_str],
            },
            FormatterSpec {
                program: "black".to_owned(),
                args: vec!["-q".to_owned(), "-".to_owned()],
            },
        ],
        "go" => vec![FormatterSpec {
            program: "gofmt".to_owned(),
            args: Vec::new(),
        }],
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hxx" | "java" | "cs" | "proto" => {
            vec![FormatterSpec {
                program: "clang-format".to_owned(),
                args: vec![format!("--assume-filename={path_str}")],
            }]
        }
        "sh" | "bash" | "zsh" => vec![FormatterSpec {
            program: "shfmt".to_owned(),
            args: Vec::new(),
        }],
        "toml" => vec![FormatterSpec {
            program: "taplo".to_owned(),
            args: vec!["fmt".to_owned(), "-".to_owned()],
        }],
        "zig" => vec![FormatterSpec {
            program: "zig".to_owned(),
            args: vec!["fmt".to_owned(), "--stdin".to_owned()],
        }],
        _ => Vec::new(),
    };

    candidates
        .into_iter()
        .find(|spec| crate::agents::resolve_executable(&spec.program).is_some())
}

/// Run the resolved formatter on `text` (stdin -> stdout) inside `cwd`.
pub fn format_text(
    cwd: &Path,
    path: &Path,
    text: &str,
    overrides: &HashMap<String, Vec<String>>,
) -> Result<String, String> {
    // Built-in zero-external-tool fallback for JSON when prettier is absent.
    let Some(spec) = resolve_formatter(path, overrides) else {
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            let val: serde_json::Value =
                serde_json::from_str(text).map_err(|e| format!("Invalid JSON: {e}"))?;
            return serde_json::to_string_pretty(&val)
                .map(|mut s| {
                    s.push('\n');
                    s
                })
                .map_err(|e| e.to_string());
        }
        return Err("No formatter installed for this file type".to_owned());
    };

    let mut cmd = process::command(&spec.program);
    cmd.current_dir(cwd)
        .args(&spec.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start {}: {e}", spec.program))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("Formatter {} failed: {e}", spec.program))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr
            .lines()
            .next()
            .unwrap_or("formatter exited with error");
        return Err(format!("{}: {}", spec.program, msg.trim()));
    }

    String::from_utf8(output.stdout).map_err(|e| format!("Invalid UTF-8 from formatter: {e}"))
}
