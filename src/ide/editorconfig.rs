//! Lightweight `.editorconfig` parser and resolver (zero dependencies).
//!
//! Walks ancestor directories up to `root = true` (or 32 levels) and applies
//! matching section globs from outermost to innermost per the EditorConfig
//! specification.

use std::fs;
use std::path::{Path, PathBuf};

use crate::editor::{IndentStyle, LineEnding};

const MAX_ANCESTORS: usize = 32;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditorConfigProps {
    pub indent_style: Option<IndentStyle>,
    pub indent_size: Option<usize>,
    pub tab_width: Option<usize>,
    pub end_of_line: Option<LineEnding>,
    pub insert_final_newline: Option<bool>,
    pub trim_trailing_whitespace: Option<bool>,
}

/// Resolve `.editorconfig` settings applicable to `file_path`.
pub fn resolve_for(file_path: &Path) -> EditorConfigProps {
    let mut configs: Vec<(PathBuf, String)> = Vec::new();
    let mut dir = file_path.parent();
    let mut depth = 0usize;

    while let Some(current) = dir {
        if depth >= MAX_ANCESTORS {
            break;
        }
        depth += 1;
        let candidate = current.join(".editorconfig");
        if let Ok(text) = fs::read_to_string(&candidate) {
            let is_root = is_root_editorconfig(&text);
            configs.push((current.to_path_buf(), text));
            if is_root {
                break;
            }
        }
        dir = current.parent();
    }

    // Apply from outermost directory to innermost so closer files override parents.
    configs.reverse();
    let mut props = EditorConfigProps::default();
    for (base_dir, text) in configs {
        let rel = file_path
            .strip_prefix(&base_dir)
            .unwrap_or(file_path)
            .to_string_lossy()
            .replace('\\', "/");
        apply_editorconfig_text(&text, &rel, &mut props);
    }

    // Normalize indent_style + indent_size coherence per EditorConfig spec.
    if let Some(IndentStyle::Spaces(_)) = props.indent_style
        && let Some(size) = props.indent_size
    {
        props.indent_style = Some(IndentStyle::Spaces(size));
    }

    props
}

fn is_root_editorconfig(text: &str) -> bool {
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            break;
        }
        if let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("root")
            && v.trim().eq_ignore_ascii_case("true")
        {
            return true;
        }
    }
    false
}

pub fn apply_editorconfig_text(text: &str, rel_path: &str, props: &mut EditorConfigProps) {
    let mut active_match = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let pattern = &line[1..line.len() - 1];
            active_match = section_matches(pattern, rel_path);
            continue;
        }
        if !active_match {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val.trim().to_ascii_lowercase();
        if val == "unset" {
            match key.as_str() {
                "indent_style" => props.indent_style = None,
                "indent_size" => props.indent_size = None,
                "tab_width" => props.tab_width = None,
                "end_of_line" => props.end_of_line = None,
                "insert_final_newline" => props.insert_final_newline = None,
                "trim_trailing_whitespace" => props.trim_trailing_whitespace = None,
                _ => {}
            }
            continue;
        }
        match key.as_str() {
            "indent_style" => match val.as_str() {
                "tab" => props.indent_style = Some(IndentStyle::Tabs),
                "space" => {
                    let size = props.indent_size.unwrap_or(4);
                    props.indent_style = Some(IndentStyle::Spaces(size));
                }
                _ => {}
            },
            "indent_size" => {
                if val == "tab" {
                    if let Some(tw) = props.tab_width {
                        props.indent_size = Some(tw);
                    }
                } else if let Ok(n) = val.parse::<usize>()
                    && (1..=16).contains(&n)
                {
                    props.indent_size = Some(n);
                    if matches!(props.indent_style, Some(IndentStyle::Spaces(_))) {
                        props.indent_style = Some(IndentStyle::Spaces(n));
                    }
                }
            }
            "tab_width" => {
                if let Ok(n) = val.parse::<usize>()
                    && (1..=16).contains(&n)
                {
                    props.tab_width = Some(n);
                }
            }
            "end_of_line" => match val.as_str() {
                "lf" => props.end_of_line = Some(LineEnding::Lf),
                "crlf" => props.end_of_line = Some(LineEnding::Crlf),
                _ => {}
            },
            "insert_final_newline" => match val.as_str() {
                "true" => props.insert_final_newline = Some(true),
                "false" => props.insert_final_newline = Some(false),
                _ => {}
            },
            "trim_trailing_whitespace" => match val.as_str() {
                "true" => props.trim_trailing_whitespace = Some(true),
                "false" => props.trim_trailing_whitespace = Some(false),
                _ => {}
            },
            _ => {}
        }
    }
}

/// Match an EditorConfig section glob against a forward-slash relative path.
pub fn section_matches(pattern: &str, rel_path: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    let rel = rel_path.trim_start_matches('/');
    let expanded = expand_braces(pattern);
    for pat in expanded {
        let normalized = pat.trim_start_matches('/');
        if normalized.contains('/') {
            if glob_match(normalized, rel) {
                return true;
            }
        } else {
            let filename = rel.rsplit('/').next().unwrap_or(rel);
            if glob_match(normalized, filename) || glob_match(normalized, rel) {
                return true;
            }
        }
    }
    false
}

fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_owned()];
    };
    let Some(rel_close) = pattern[open + 1..].find('}') else {
        return vec![pattern.to_owned()];
    };
    let close = open + 1 + rel_close;
    let prefix = &pattern[..open];
    let inner = &pattern[open + 1..close];
    let suffix = &pattern[close + 1..];

    if !inner.contains(',') {
        return vec![pattern.to_owned()];
    }

    let mut out = Vec::new();
    for alt in inner.split(',') {
        let combined = format!("{prefix}{alt}{suffix}");
        if combined.contains('{') && out.len() < 32 {
            out.extend(expand_braces(&combined));
        } else {
            out.push(combined);
        }
        if out.len() >= 64 {
            break;
        }
    }
    out
}

/// Glob matcher supporting `**` (cross-directory), `*` (within segment),
/// `?` (single non-slash char), and `[...]` / `[!...]` character classes.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_rec(&p, &t, 0, 0)
}

fn glob_match_rec(p: &[char], t: &[char], mut pi: usize, mut ti: usize) -> bool {
    while pi < p.len() {
        if p[pi] == '*' {
            if pi + 1 < p.len() && p[pi + 1] == '*' {
                // `**` matches across `/`
                pi += 2;
                if pi < p.len() && p[pi] == '/' {
                    pi += 1;
                }
                if pi == p.len() {
                    return true;
                }
                for next_ti in ti..=t.len() {
                    if glob_match_rec(p, t, pi, next_ti) {
                        return true;
                    }
                }
                return false;
            }
            // Single `*` matches anything except `/`
            pi += 1;
            let mut next_ti = ti;
            loop {
                if glob_match_rec(p, t, pi, next_ti) {
                    return true;
                }
                if next_ti >= t.len() || t[next_ti] == '/' {
                    return false;
                }
                next_ti += 1;
            }
        } else if p[pi] == '?' {
            if ti >= t.len() || t[ti] == '/' {
                return false;
            }
            pi += 1;
            ti += 1;
        } else if p[pi] == '[' {
            if ti >= t.len() {
                return false;
            }
            let mut end = pi + 1;
            let negate = end < p.len() && (p[end] == '!' || p[end] == '^');
            if negate {
                end += 1;
            }
            while end < p.len() && p[end] != ']' {
                end += 1;
            }
            if end >= p.len() {
                if t[ti] != '[' {
                    return false;
                }
                pi += 1;
                ti += 1;
            } else {
                let slice_start = if negate { pi + 2 } else { pi + 1 };
                let matched = p[slice_start..end].contains(&t[ti]);
                if matched == negate {
                    return false;
                }
                pi = end + 1;
                ti += 1;
            }
        } else {
            if ti >= t.len() || p[pi] != t[ti] {
                return false;
            }
            pi += 1;
            ti += 1;
        }
    }
    ti == t.len()
}
