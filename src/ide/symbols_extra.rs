//! Symbol scanners for additional languages (Rust, Go, C/C++, C#, Kotlin,
//! Ruby, PHP) plus universal document Outline extraction (including Markdown
//! headings and TOML sections) used by `Cmd/Ctrl+Shift+O` and Go-to-Definition.

use std::path::Path;

use crate::ide_symbols::{DefinitionKind, Language, ScannedDef};

/// An item displayed in the Go-to-Symbol-in-File (`Cmd/Ctrl+Shift+O`) outline modal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentSymbol {
    pub name: String,
    pub kind: DefinitionKind,
    pub row: usize,
    pub col: usize,
    pub container: Option<String>,
    pub preview: String,
}

/// Extract navigable symbols for the current file (works for all 10 built-in
/// programming languages plus Markdown headings and TOML/INI sections).
pub fn extract_document_symbols(path: &Path, lines: &[String]) -> Vec<DocumentSymbol> {
    if let Some(lang) = Language::from_path(path) {
        let cleaned = crate::ide_symbols::sanitize_lines(lang, lines);
        let defs = crate::ide_symbols::scan_definitions_for_outline(lang, lines, &cleaned);
        return defs
            .into_iter()
            .map(|d| DocumentSymbol {
                name: d.name,
                kind: d.kind,
                row: d.row,
                col: d.col,
                container: d.container,
                preview: d.preview,
            })
            .collect();
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    let mut symbols = Vec::new();
    match ext.as_str() {
        "md" | "markdown" | "mdx" => {
            let mut in_fence = false;
            for (row, line) in lines.iter().enumerate() {
                let t = line.trim();
                if t.starts_with("```") || t.starts_with("~~~") {
                    in_fence = !in_fence;
                    continue;
                }
                if in_fence {
                    continue;
                }
                if t.starts_with('#') {
                    let level = t.bytes().take_while(|&b| b == b'#').count();
                    if level <= 6 && t[level..].starts_with(' ') {
                        let title = t[level..].trim().trim_end_matches('#').trim();
                        if !title.is_empty() {
                            symbols.push(DocumentSymbol {
                                name: format!("{} {title}", "#".repeat(level)),
                                kind: DefinitionKind::Module,
                                row,
                                col: 0,
                                container: None,
                                preview: t.chars().take(100).collect(),
                            });
                        }
                    }
                }
            }
        }
        "toml" | "ini" | "cfg" | "conf" | "editorconfig" => {
            for (row, line) in lines.iter().enumerate() {
                let t = line.trim();
                if t.starts_with('[') && t.ends_with(']') && t.len() > 2 {
                    let name = t.trim_matches(|c| c == '[' || c == ']').trim();
                    if !name.is_empty() {
                        symbols.push(DocumentSymbol {
                            name: name.to_owned(),
                            kind: DefinitionKind::Module,
                            row,
                            col: 0,
                            container: None,
                            preview: t.chars().take(100).collect(),
                        });
                    }
                }
            }
        }
        _ => {}
    }
    symbols
}

pub(crate) fn scan_rust_definitions(raw_lines: &[String], cleaned: &[String]) -> Vec<ScannedDef> {
    let mut defs = Vec::new();
    let mut brace_depth = 0usize;
    let mut impl_stack: Vec<(usize, String)> = Vec::new();
    let mut pending_container: Option<String> = None;

    for (row, (raw, clean)) in raw_lines.iter().zip(cleaned.iter()).enumerate() {
        let trimmed = clean.trim();
        let container = impl_stack.last().map(|(_, name)| name.clone());

        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            // Detect `impl ... TypeName` or `trait TraitName` container blocks
            if let Some(target) = parse_rust_impl_target(trimmed) {
                pending_container = Some(target);
            }

            let stripped = strip_rust_prefixes(trimmed);
            let is_pub = trimmed.starts_with("pub");

            if let Some(rest) = stripped.strip_prefix("fn ") {
                if let Some(name) = leading_ident(rest) {
                    let kind = if container.is_some() {
                        DefinitionKind::Method
                    } else {
                        DefinitionKind::Function
                    };
                    defs.push(make_def(name, row, raw, kind, container.clone(), is_pub));
                }
            } else if let Some(rest) = stripped.strip_prefix("struct ") {
                if let Some(name) = leading_ident(rest) {
                    defs.push(make_def(
                        name,
                        row,
                        raw,
                        DefinitionKind::Class,
                        None,
                        is_pub,
                    ));
                }
            } else if let Some(rest) = stripped.strip_prefix("enum ") {
                if let Some(name) = leading_ident(rest) {
                    defs.push(make_def(name, row, raw, DefinitionKind::Enum, None, is_pub));
                }
            } else if let Some(rest) = stripped.strip_prefix("trait ") {
                if let Some(name) = leading_ident(rest) {
                    pending_container = Some(name.to_owned());
                    defs.push(make_def(
                        name,
                        row,
                        raw,
                        DefinitionKind::Interface,
                        None,
                        is_pub,
                    ));
                }
            } else if let Some(rest) = stripped.strip_prefix("type ") {
                if let Some(name) = leading_ident(rest) {
                    defs.push(make_def(
                        name,
                        row,
                        raw,
                        DefinitionKind::TypeAlias,
                        container.clone(),
                        is_pub,
                    ));
                }
            } else if let Some(rest) = stripped
                .strip_prefix("const ")
                .or_else(|| stripped.strip_prefix("static "))
            {
                let rest = rest.strip_prefix("mut ").unwrap_or(rest);
                if let Some(name) = leading_ident(rest) {
                    defs.push(make_def(
                        name,
                        row,
                        raw,
                        DefinitionKind::Variable,
                        container.clone(),
                        is_pub,
                    ));
                }
            } else if let Some(rest) = stripped.strip_prefix("mod ") {
                if let Some(name) = leading_ident(rest) {
                    defs.push(make_def(
                        name,
                        row,
                        raw,
                        DefinitionKind::Module,
                        None,
                        is_pub,
                    ));
                }
            } else if let Some(rest) = trimmed.strip_prefix("macro_rules!")
                && let Some(name) = leading_ident(rest.trim_start())
            {
                defs.push(make_def(
                    name,
                    row,
                    raw,
                    DefinitionKind::Function,
                    None,
                    true,
                ));
            }
        }

        for b in clean.bytes() {
            match b {
                b'{' => {
                    brace_depth += 1;
                    if let Some(name) = pending_container.take() {
                        impl_stack.push((brace_depth, name));
                    }
                }
                b'}' => {
                    while impl_stack.last().is_some_and(|(d, _)| *d >= brace_depth) {
                        impl_stack.pop();
                    }
                    brace_depth = brace_depth.saturating_sub(1);
                }
                _ => {}
            }
        }
    }
    defs
}

fn strip_rust_prefixes(mut s: &str) -> &str {
    loop {
        let before = s;
        if let Some(rest) = s.strip_prefix("pub(")
            && let Some(close) = rest.find(')')
        {
            s = rest[close + 1..].trim_start();
            continue;
        }
        for kw in ["pub ", "async ", "unsafe ", "const ", "default ", "extern "] {
            if let Some(rest) = s.strip_prefix(kw) {
                // Keep `const ` if not followed by `fn` so `const FOO` is still recognized.
                if kw == "const "
                    && !rest.trim_start().starts_with("fn ")
                    && !rest.trim_start().starts_with("unsafe ")
                {
                    continue;
                }
                s = rest.trim_start();
                if kw == "extern "
                    && s.starts_with('"')
                    && let Some(end_q) = s[1..].find('"')
                {
                    s = s[end_q + 2..].trim_start();
                }
                break;
            }
        }
        if s == before {
            break;
        }
    }
    s
}

fn parse_rust_impl_target(trimmed: &str) -> Option<String> {
    let rest = trimmed
        .strip_prefix("unsafe ")
        .unwrap_or(trimmed)
        .strip_prefix("impl")?;
    if !rest.starts_with([' ', '<']) {
        return None;
    }
    let header = rest.split('{').next().unwrap_or(rest);
    let header = header.split(" where ").next().unwrap_or(header);
    let target_part = if let Some((_, after_for)) = header.rsplit_once(" for ") {
        after_for
    } else {
        // Skip generic params `impl<T> TypeName`
        skip_angle_generics(header.trim_start())
    };
    let clean = target_part.trim().split('<').next().unwrap_or("").trim();
    let name = clean.rsplit("::").next().unwrap_or(clean);
    leading_ident(name).map(ToOwned::to_owned)
}

fn skip_angle_generics(s: &str) -> &str {
    if !s.starts_with('<') {
        return s;
    }
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return s[idx + 1..].trim_start();
                }
            }
            _ => {}
        }
    }
    s
}

pub(crate) fn scan_go_definitions(raw_lines: &[String], cleaned: &[String]) -> Vec<ScannedDef> {
    let mut defs = Vec::new();
    for (row, (raw, clean)) in raw_lines.iter().zip(cleaned.iter()).enumerate() {
        let trimmed = clean.trim();
        if let Some(rest) = trimmed.strip_prefix("func ") {
            let rest = rest.trim_start();
            if let Some(after_paren) = rest.strip_prefix('(') {
                if let Some(close) = after_paren.find(')') {
                    let recv = after_paren[..close].split_whitespace().last().map(|t| {
                        t.trim_start_matches('*')
                            .split('[')
                            .next()
                            .unwrap_or(t)
                            .to_owned()
                    });
                    let after_recv = after_paren[close + 1..].trim_start();
                    if let Some(name) = leading_ident(after_recv) {
                        let exported = name.chars().next().is_some_and(char::is_uppercase);
                        defs.push(make_def(
                            name,
                            row,
                            raw,
                            DefinitionKind::Method,
                            recv,
                            exported,
                        ));
                    }
                }
            } else if let Some(name) = leading_ident(rest) {
                let exported = name.chars().next().is_some_and(char::is_uppercase);
                defs.push(make_def(
                    name,
                    row,
                    raw,
                    DefinitionKind::Function,
                    None,
                    exported,
                ));
            }
        } else if let Some(rest) = trimmed.strip_prefix("type ") {
            if let Some(name) = leading_ident(rest.trim_start()) {
                let after = rest.trim_start()[name.len()..].trim_start();
                let kind = if after.starts_with("interface") {
                    DefinitionKind::Interface
                } else if after.starts_with("struct") {
                    DefinitionKind::Class
                } else {
                    DefinitionKind::TypeAlias
                };
                let exported = name.chars().next().is_some_and(char::is_uppercase);
                defs.push(make_def(name, row, raw, kind, None, exported));
            }
        } else if let Some(rest) = trimmed
            .strip_prefix("const ")
            .or_else(|| trimmed.strip_prefix("var "))
            && !rest.trim_start().starts_with('(')
            && let Some(name) = leading_ident(rest.trim_start())
        {
            let exported = name.chars().next().is_some_and(char::is_uppercase);
            defs.push(make_def(
                name,
                row,
                raw,
                DefinitionKind::Variable,
                None,
                exported,
            ));
        }
    }
    defs
}

pub(crate) fn scan_ccpp_definitions(raw_lines: &[String], cleaned: &[String]) -> Vec<ScannedDef> {
    let mut defs = Vec::new();
    let mut brace_depth = 0usize;
    let mut scope_stack: Vec<(usize, String)> = Vec::new();
    let mut pending_scope: Option<String> = None;

    for (row, (raw, clean)) in raw_lines.iter().zip(cleaned.iter()).enumerate() {
        let trimmed = clean.trim();
        let container = scope_stack.last().map(|(_, s)| s.clone());

        if let Some(rest) = trimmed.strip_prefix("#define ") {
            if let Some(name) = leading_ident(rest.trim_start()) {
                defs.push(make_def(
                    name,
                    row,
                    raw,
                    DefinitionKind::Variable,
                    None,
                    true,
                ));
            }
        } else if let Some(rest) = trimmed.strip_prefix("namespace ") {
            if let Some(name) = leading_ident(rest.trim_start()) {
                pending_scope = Some(name.to_owned());
                defs.push(make_def(name, row, raw, DefinitionKind::Module, None, true));
            }
        } else if let Some(rest) = trimmed
            .strip_prefix("class ")
            .or_else(|| trimmed.strip_prefix("struct "))
            .or_else(|| trimmed.strip_prefix("enum class "))
            .or_else(|| trimmed.strip_prefix("enum "))
        {
            let kind = if trimmed.starts_with("enum") {
                DefinitionKind::Enum
            } else {
                DefinitionKind::Class
            };
            if let Some(name) = leading_ident(rest.trim_start())
                && !trimmed.ends_with(';')
            {
                pending_scope = Some(name.to_owned());
                defs.push(make_def(name, row, raw, kind, container.clone(), true));
            }
        } else if let Some(rest) = trimmed.strip_prefix("using ")
            && rest.contains('=')
            && let Some(name) = leading_ident(rest.trim_start())
        {
            defs.push(make_def(
                name,
                row,
                raw,
                DefinitionKind::TypeAlias,
                container.clone(),
                true,
            ));
        } else if let Some((func_container, func_name)) = parse_ccpp_func(trimmed) {
            let eff_container = func_container.or(container.clone());
            let kind = if eff_container.is_some() {
                DefinitionKind::Method
            } else {
                DefinitionKind::Function
            };
            defs.push(make_def(&func_name, row, raw, kind, eff_container, true));
        }

        for b in clean.bytes() {
            match b {
                b'{' => {
                    brace_depth += 1;
                    if let Some(name) = pending_scope.take() {
                        scope_stack.push((brace_depth, name));
                    }
                }
                b'}' => {
                    while scope_stack.last().is_some_and(|(d, _)| *d >= brace_depth) {
                        scope_stack.pop();
                    }
                    brace_depth = brace_depth.saturating_sub(1);
                }
                _ => {}
            }
        }
    }
    defs
}

fn parse_ccpp_func(trimmed: &str) -> Option<(Option<String>, String)> {
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with("return ")
        || trimmed.starts_with("if")
        || trimmed.starts_with("for")
        || trimmed.starts_with("while")
        || trimmed.starts_with("switch")
        || trimmed.starts_with("catch")
        || trimmed.ends_with(';')
    {
        return None;
    }
    let paren = trimmed.find('(')?;
    let before = trimmed[..paren].trim_end();
    if before.is_empty() || before.contains('=') {
        return None;
    }
    let last_token = before
        .split_whitespace()
        .last()?
        .trim_start_matches(['*', '&']);
    if let Some((owner, method)) = last_token.rsplit_once("::") {
        let m = leading_ident(method)?;
        if matches!(m, "if" | "for" | "while" | "switch" | "catch" | "return") {
            return None;
        }
        return Some((Some(owner.to_owned()), m.to_owned()));
    }
    let name = leading_ident(last_token)?;
    if matches!(
        name,
        "if" | "for" | "while" | "switch" | "catch" | "return" | "sizeof"
    ) {
        return None;
    }
    if before.split_whitespace().count() >= 2 && (trimmed.contains('{') || trimmed.ends_with(')')) {
        return Some((None, name.to_owned()));
    }
    None
}

pub(crate) fn scan_csharp_definitions(raw_lines: &[String], cleaned: &[String]) -> Vec<ScannedDef> {
    let mut defs = Vec::new();
    let mut brace_depth = 0usize;
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut pending: Option<String> = None;

    for (row, (raw, clean)) in raw_lines.iter().zip(cleaned.iter()).enumerate() {
        let trimmed = clean.trim();
        let container = stack.last().map(|(_, s)| s.clone());
        let is_pub = trimmed.contains("public ");

        if let Some((kind, name)) = parse_csharp_type(trimmed) {
            pending = Some(name.clone());
            defs.push(make_def(&name, row, raw, kind, container.clone(), is_pub));
        } else if container.is_some()
            && !trimmed.starts_with("if")
            && !trimmed.starts_with("for")
            && !trimmed.starts_with("while")
            && !trimmed.starts_with("switch")
            && !trimmed.starts_with("return")
            && !trimmed.starts_with("new ")
            && let Some(paren) = trimmed.find('(')
            && !trimmed[..paren].contains('=')
            && let Some(name) = trimmed[..paren]
                .split_whitespace()
                .last()
                .and_then(|t| leading_ident(t.split('<').next().unwrap_or(t)))
            && trimmed[..paren].split_whitespace().count() >= 2
        {
            defs.push(make_def(
                name,
                row,
                raw,
                DefinitionKind::Method,
                container.clone(),
                is_pub,
            ));
        }

        for b in clean.bytes() {
            match b {
                b'{' => {
                    brace_depth += 1;
                    if let Some(name) = pending.take() {
                        stack.push((brace_depth, name));
                    }
                }
                b'}' => {
                    while stack.last().is_some_and(|(d, _)| *d >= brace_depth) {
                        stack.pop();
                    }
                    brace_depth = brace_depth.saturating_sub(1);
                }
                _ => {}
            }
        }
    }
    defs
}

fn parse_csharp_type(trimmed: &str) -> Option<(DefinitionKind, String)> {
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    for (idx, &w) in words.iter().enumerate() {
        let kind = match w {
            "class" | "struct" => DefinitionKind::Class,
            "interface" => DefinitionKind::Interface,
            "enum" => DefinitionKind::Enum,
            "record" => DefinitionKind::Record,
            _ => continue,
        };
        let next = words.get(idx + 1)?;
        let clean = next.split(['<', ':', '{', '(']).next().unwrap_or(next);
        if let Some(name) = leading_ident(clean) {
            return Some((kind, name.to_owned()));
        }
    }
    None
}

pub(crate) fn scan_kotlin_definitions(raw_lines: &[String], cleaned: &[String]) -> Vec<ScannedDef> {
    let mut defs = Vec::new();
    let mut brace_depth = 0usize;
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut pending: Option<String> = None;

    for (row, (raw, clean)) in raw_lines.iter().zip(cleaned.iter()).enumerate() {
        let trimmed = clean.trim();
        let container = stack.last().map(|(_, s)| s.clone());
        let is_pub = !trimmed.contains("private ");
        let words: Vec<&str> = trimmed.split_whitespace().collect();

        if let Some(pos) = words.iter().position(|&w| w == "fun") {
            if let Some(raw_sig) = words.get(pos + 1) {
                let target = if raw_sig.starts_with('<') {
                    words.get(pos + 2).copied().unwrap_or(raw_sig)
                } else {
                    raw_sig
                };
                let after_dot = target.rsplit('.').next().unwrap_or(target);
                let name = after_dot.split(['(', '<']).next().unwrap_or(after_dot);
                if let Some(ident) = leading_ident(name) {
                    let kind = if container.is_some() {
                        DefinitionKind::Method
                    } else {
                        DefinitionKind::Function
                    };
                    defs.push(make_def(ident, row, raw, kind, container.clone(), is_pub));
                }
            }
        } else if let Some((kind, name)) = parse_kotlin_type(&words) {
            pending = Some(name.clone());
            defs.push(make_def(&name, row, raw, kind, container.clone(), is_pub));
        } else if let Some(pos) = words.iter().position(|&w| w == "typealias")
            && let Some(raw_name) = words.get(pos + 1)
            && let Some(ident) =
                leading_ident(raw_name.split(['<', '=']).next().unwrap_or(raw_name))
        {
            defs.push(make_def(
                ident,
                row,
                raw,
                DefinitionKind::TypeAlias,
                container.clone(),
                is_pub,
            ));
        }

        for b in clean.bytes() {
            match b {
                b'{' => {
                    brace_depth += 1;
                    if let Some(name) = pending.take() {
                        stack.push((brace_depth, name));
                    }
                }
                b'}' => {
                    while stack.last().is_some_and(|(d, _)| *d >= brace_depth) {
                        stack.pop();
                    }
                    brace_depth = brace_depth.saturating_sub(1);
                }
                _ => {}
            }
        }
    }
    defs
}

fn parse_kotlin_type(words: &[&str]) -> Option<(DefinitionKind, String)> {
    for (idx, &w) in words.iter().enumerate() {
        let kind = match w {
            "class" => {
                if idx > 0 && words[idx - 1] == "enum" {
                    DefinitionKind::Enum
                } else {
                    DefinitionKind::Class
                }
            }
            "interface" => DefinitionKind::Interface,
            "object" => DefinitionKind::Class,
            _ => continue,
        };
        let next = words.get(idx + 1)?;
        let clean = next.split(['<', '(', ':', '{']).next().unwrap_or(next);
        if let Some(name) = leading_ident(clean) {
            return Some((kind, name.to_owned()));
        }
    }
    None
}

pub(crate) fn scan_ruby_definitions(raw_lines: &[String], cleaned: &[String]) -> Vec<ScannedDef> {
    let mut defs = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();

    for (row, (raw, clean)) in raw_lines.iter().zip(cleaned.iter()).enumerate() {
        let trimmed = clean.trim();
        let indent = raw.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
        if trimmed == "end" {
            while stack.last().is_some_and(|(ind, _)| *ind >= indent) {
                stack.pop();
            }
            continue;
        }
        let container = stack.last().map(|(_, s)| s.clone());
        if let Some(rest) = trimmed.strip_prefix("class ") {
            if let Some(name) = leading_ident(rest.trim_start()) {
                defs.push(make_def(
                    name,
                    row,
                    raw,
                    DefinitionKind::Class,
                    container,
                    true,
                ));
                stack.push((indent, name.to_owned()));
            }
        } else if let Some(rest) = trimmed.strip_prefix("module ") {
            if let Some(name) = leading_ident(rest.trim_start()) {
                defs.push(make_def(
                    name,
                    row,
                    raw,
                    DefinitionKind::Module,
                    container,
                    true,
                ));
                stack.push((indent, name.to_owned()));
            }
        } else if let Some(rest) = trimmed.strip_prefix("def ") {
            let after_self = rest
                .trim_start()
                .strip_prefix("self.")
                .unwrap_or(rest.trim_start());
            if let Some(name) = leading_ident(after_self) {
                let kind = if container.is_some() {
                    DefinitionKind::Method
                } else {
                    DefinitionKind::Function
                };
                defs.push(make_def(name, row, raw, kind, container, true));
            }
        }
    }
    defs
}

pub(crate) fn scan_php_definitions(raw_lines: &[String], cleaned: &[String]) -> Vec<ScannedDef> {
    let mut defs = Vec::new();
    let mut brace_depth = 0usize;
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut pending: Option<String> = None;

    for (row, (raw, clean)) in raw_lines.iter().zip(cleaned.iter()).enumerate() {
        let trimmed = clean.trim();
        let container = stack.last().map(|(_, s)| s.clone());
        let words: Vec<&str> = trimmed.split_whitespace().collect();

        if let Some(pos) = words.iter().position(|&w| w == "function") {
            if let Some(sig) = words.get(pos + 1) {
                let clean_name = sig.trim_start_matches('&').split('(').next().unwrap_or(sig);
                if let Some(name) = leading_ident(clean_name) {
                    let kind = if container.is_some() {
                        DefinitionKind::Method
                    } else {
                        DefinitionKind::Function
                    };
                    defs.push(make_def(name, row, raw, kind, container.clone(), true));
                }
            }
        } else {
            for (idx, &w) in words.iter().enumerate() {
                let kind = match w {
                    "class" => DefinitionKind::Class,
                    "interface" | "trait" => DefinitionKind::Interface,
                    "enum" => DefinitionKind::Enum,
                    _ => continue,
                };
                if let Some(next) = words.get(idx + 1)
                    && let Some(name) = leading_ident(next.split([':', '{']).next().unwrap_or(next))
                {
                    pending = Some(name.to_owned());
                    defs.push(make_def(name, row, raw, kind, container.clone(), true));
                }
                break;
            }
        }

        for b in clean.bytes() {
            match b {
                b'{' => {
                    brace_depth += 1;
                    if let Some(name) = pending.take() {
                        stack.push((brace_depth, name));
                    }
                }
                b'}' => {
                    while stack.last().is_some_and(|(d, _)| *d >= brace_depth) {
                        stack.pop();
                    }
                    brace_depth = brace_depth.saturating_sub(1);
                }
                _ => {}
            }
        }
    }
    defs
}

fn make_def(
    name: &str,
    row: usize,
    raw: &str,
    kind: DefinitionKind,
    container: Option<String>,
    is_exported: bool,
) -> ScannedDef {
    let col = raw
        .find(name)
        .map(|b| raw[..b].chars().count())
        .unwrap_or(0);
    ScannedDef {
        name: name.to_owned(),
        row,
        col,
        kind,
        container,
        preview: raw.trim().chars().take(110).collect(),
        is_exported,
        is_default_export: false,
    }
}

fn leading_ident(s: &str) -> Option<&str> {
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        if idx == 0 {
            if !(ch.is_alphabetic() || ch == '_') {
                return None;
            }
        } else if !(ch.is_alphanumeric() || ch == '_') {
            break;
        }
        end = idx + ch.len_utf8();
    }
    (end > 0).then(|| &s[..end])
}
