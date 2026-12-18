//! Fast, low-memory workspace indexing, fuzzy Quick Open matching, in-file
//! search, and project-wide grep for the Agent IDE window.

use std::fs;
use std::path::{Path, PathBuf};

use regex::RegexBuilder;

use crate::git;
use crate::ide::editorconfig::glob_match;
use crate::process;

/// Search options shared by in-file Find/Replace and Project Search/Replace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    /// Optional comma-separated include/exclude globs (e.g. `"*.rs, !tests/*"`).
    pub file_filter: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectReplaceReport {
    pub files_changed: usize,
    pub replacements: usize,
    pub modified_paths: Vec<PathBuf>,
}

const MAX_INDEXED_FILES: usize = 20_000;
const MAX_WALK_DEPTH: usize = 32;
const MAX_GREP_FILE_BYTES: u64 = 512 * 1024;

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".next",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    "venv",
    ".idea",
    ".cache",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileMatch {
    pub row: usize,
    /// Inclusive start character column.
    pub col_start: usize,
    /// Exclusive end character column.
    pub col_end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectMatch {
    pub path: PathBuf,
    pub rel_path: String,
    /// 1-based line number.
    pub line: usize,
    /// 1-based column number.
    pub col: usize,
    pub preview: String,
}

/// Collect relative file paths under `root` for fuzzy Quick Open (`Cmd/Ctrl+P`).
/// Prefers `git ls-files` (respecting `.gitignore`), falling back to a bounded
/// recursive directory walk outside Git repos.
pub fn index_workspace_files(root: &Path) -> Vec<String> {
    if let Some(files) = git_list_files(root) {
        return files;
    }
    let mut out = Vec::new();
    walk_files(root, root, 0, &mut out);
    out.sort();
    out
}

fn git_list_files(root: &Path) -> Option<Vec<String>> {
    let output = git::command::run(
        root,
        &["ls-files", "--cached", "--others", "--exclude-standard"],
    )
    .ok()?;
    let mut files: Vec<String> = output
        .stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(MAX_INDEXED_FILES)
        .map(ToOwned::to_owned)
        .collect();
    files.sort();
    files.dedup();
    Some(files)
}

fn walk_files(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > MAX_WALK_DEPTH || out.len() >= MAX_INDEXED_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if out.len() >= MAX_INDEXED_FILES {
            return;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        let is_dir = match entry.file_type() {
            Ok(ft) if ft.is_symlink() => false,
            Ok(ft) => ft.is_dir(),
            Err(_) => false,
        };
        if is_dir {
            if IGNORED_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            walk_files(root, &path, depth + 1, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// Fuzzy subsequence scorer tuned for file paths (higher is better).
/// Rewards filename hits, consecutive matches, word boundaries, and concise paths.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i32> {
    let q = query.trim();
    if q.is_empty() {
        return Some(0);
    }
    let q_chars: Vec<char> = q.chars().flat_map(char::to_lowercase).collect();
    let c_chars: Vec<char> = candidate.chars().collect();
    let c_lower: Vec<char> = c_chars
        .iter()
        .map(|ch| ch.to_lowercase().next().unwrap_or(*ch))
        .collect();

    let filename_start = candidate
        .rfind('/')
        .map(|idx| candidate[..=idx].chars().count())
        .unwrap_or(0);

    let mut qi = 0usize;
    let mut score = 0i32;
    let mut consecutive = 0i32;
    let mut last_match: Option<usize> = None;

    for (ci, &ch) in c_lower.iter().enumerate() {
        if qi < q_chars.len() && ch == q_chars[qi] {
            let mut bonus = 10;
            if last_match.is_some_and(|prev| prev + 1 == ci) {
                consecutive += 1;
                bonus += 12 + consecutive * 4;
            } else {
                consecutive = 0;
            }
            if ci == 0 || ci == filename_start {
                bonus += 24;
            } else if ci > 0 {
                let prev = c_chars[ci - 1];
                if matches!(prev, '/' | '_' | '-' | '.' | ' ')
                    || (prev.is_lowercase() && c_chars[ci].is_uppercase())
                {
                    bonus += 16;
                }
            }
            if ci >= filename_start {
                bonus += 8;
            }
            score += bonus;
            last_match = Some(ci);
            qi += 1;
        }
    }

    if qi < q_chars.len() {
        return None;
    }

    // Prefer shorter paths when match quality ties.
    score -= (c_chars.len() as i32) / 3;
    Some(score)
}

/// Return up to `limit` best-matching relative paths for `query`.
pub fn rank_files<'a>(files: &'a [String], query: &str, limit: usize) -> Vec<&'a str> {
    if query.trim().is_empty() {
        return files.iter().take(limit).map(String::as_str).collect();
    }
    let mut scored: Vec<(i32, &'a str)> = files
        .iter()
        .filter_map(|path| fuzzy_score(query, path).map(|score| (score, path.as_str())))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.len().cmp(&b.1.len())));
    scored.into_iter().take(limit).map(|(_, p)| p).collect()
}

/// Find all non-overlapping occurrences of `query` in a single line, returning
/// `(col_start, col_end)` in 0-based character indices of `line`.
pub fn find_in_line(line: &str, query: &str, case_sensitive: bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if query.is_empty() || line.is_empty() {
        return out;
    }

    if case_sensitive {
        let needle_chars = query.chars().count();
        let mut offset = 0usize;
        while let Some(pos) = line[offset..].find(query) {
            let byte_start = offset + pos;
            let col_start = line[..byte_start].chars().count();
            out.push((col_start, col_start + needle_chars));
            offset = byte_start + query.len().max(1);
        }
        return out;
    }

    if line.is_ascii() && query.is_ascii() {
        let lower_line = line.to_ascii_lowercase();
        let lower_query = query.to_ascii_lowercase();
        let mut offset = 0usize;
        while let Some(pos) = lower_line[offset..].find(&lower_query) {
            let start = offset + pos;
            out.push((start, start + lower_query.len()));
            offset = start + lower_query.len().max(1);
        }
        return out;
    }

    // Unicode-safe case-insensitive scan preserving exact original char indices.
    let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return out;
    }
    let mut folded_chars = Vec::new();
    let mut orig_indices = Vec::new();
    for (orig_idx, ch) in line.chars().enumerate() {
        for lower in ch.to_lowercase() {
            folded_chars.push(lower);
            orig_indices.push(orig_idx);
        }
    }
    let nlen = needle.len();
    let mut i = 0usize;
    while i + nlen <= folded_chars.len() {
        if folded_chars[i..i + nlen] == needle[..] {
            let col_start = orig_indices[i];
            let col_end = orig_indices[i + nlen - 1] + 1;
            out.push((col_start, col_end));
            i += nlen;
        } else {
            i += 1;
        }
    }
    out
}

/// Find all non-overlapping occurrences of `query` across `lines` (returned in
/// character columns so overlay quads align with Unicode text), capped at 2000.
pub fn find_in_lines(lines: &[String], query: &str, case_sensitive: bool) -> Vec<FileMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for (row, line) in lines.iter().enumerate() {
        for (col_start, col_end) in find_in_line(line, query, case_sensitive) {
            matches.push(FileMatch {
                row,
                col_start,
                col_end,
            });
            if matches.len() >= 2_000 {
                return matches;
            }
        }
    }
    matches
}

/// Find all non-overlapping occurrences of `query` in `lines` with full
/// [`SearchOptions`] (case sensitivity, whole-word boundaries, regex).
/// Returns `Err(message)` when `opts.regex` is enabled and `query` is invalid.
pub fn find_in_lines_opts(
    lines: &[String],
    query: &str,
    opts: &SearchOptions,
) -> Result<Vec<FileMatch>, String> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    if !opts.regex && !opts.whole_word {
        return Ok(find_in_lines(lines, query, opts.case_sensitive));
    }
    let re = build_search_regex(query, opts)?;
    let mut matches = Vec::new();
    for (row, line) in lines.iter().enumerate() {
        for m in re.find_iter(line) {
            if m.start() == m.end() {
                continue;
            }
            let col_start = line[..m.start()].chars().count();
            let col_end = col_start + line[m.start()..m.end()].chars().count();
            matches.push(FileMatch {
                row,
                col_start,
                col_end,
            });
            if matches.len() >= 2_000 {
                return Ok(matches);
            }
        }
    }
    Ok(matches)
}

/// Find occurrences in a single line using full [`SearchOptions`].
#[cfg(test)]
pub fn find_in_line_opts(
    line: &str,
    query: &str,
    opts: &SearchOptions,
) -> Result<Vec<(usize, usize)>, String> {
    if query.is_empty() || line.is_empty() {
        return Ok(Vec::new());
    }
    if !opts.regex && !opts.whole_word {
        return Ok(find_in_line(line, query, opts.case_sensitive));
    }
    let re = build_search_regex(query, opts)?;
    let mut out = Vec::new();
    for m in re.find_iter(line) {
        if m.start() == m.end() {
            continue;
        }
        let col_start = line[..m.start()].chars().count();
        let col_end = col_start + line[m.start()..m.end()].chars().count();
        out.push((col_start, col_end));
    }
    Ok(out)
}

pub fn build_search_regex(query: &str, opts: &SearchOptions) -> Result<regex::Regex, String> {
    let body = if opts.regex {
        query.to_owned()
    } else {
        regex::escape(query)
    };
    let pattern = if opts.whole_word {
        format!(r"\b(?:{body})\b")
    } else {
        body
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!opts.case_sensitive)
        .build()
        .map_err(|err| format!("Invalid regex: {err}"))
}

/// Split comma-separated file filter into `(includes, excludes)`.
pub fn parse_file_globs(filter: &str) -> (Vec<String>, Vec<String>) {
    let mut includes = Vec::new();
    let mut excludes = Vec::new();
    for raw in filter.split([',', ';']) {
        let pat = raw.trim();
        if pat.is_empty() {
            continue;
        }
        if let Some(neg) = pat.strip_prefix('!') {
            let neg = neg.trim();
            if !neg.is_empty() {
                excludes.push(neg.to_owned());
            }
        } else {
            includes.push(pat.to_owned());
        }
    }
    (includes, excludes)
}

pub fn path_matches_globs(rel_path: &str, includes: &[String], excludes: &[String]) -> bool {
    let norm = rel_path.replace('\\', "/");
    let filename = norm.rsplit('/').next().unwrap_or(&norm);
    for ex in excludes {
        if glob_match(ex, &norm) || glob_match(ex, filename) {
            return false;
        }
    }
    if includes.is_empty() {
        return true;
    }
    includes
        .iter()
        .any(|inc| glob_match(inc, &norm) || glob_match(inc, filename))
}

/// Search across workspace files for `query` (fixed-string search).
/// Uses `rg`, falling back to `git grep`, falling back to a bounded pure-Rust scan.
#[cfg(test)]
pub fn search_project(
    root: &Path,
    query: &str,
    case_sensitive: bool,
    limit: usize,
) -> Result<Vec<ProjectMatch>, String> {
    let opts = SearchOptions {
        case_sensitive,
        ..SearchOptions::default()
    };
    search_project_opts(root, query, &opts, limit)
}

/// Search across workspace files with full [`SearchOptions`] (case sensitivity,
/// whole word, regex, and include/exclude file globs).
pub fn search_project_opts(
    root: &Path,
    query: &str,
    opts: &SearchOptions,
    limit: usize,
) -> Result<Vec<ProjectMatch>, String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    // Validate regex upfront so UI gets an immediate clear error message.
    if opts.regex {
        let _ = build_search_regex(query, opts)?;
    }
    if let Some(matches) = search_with_rg_opts(root, query, opts, limit) {
        return Ok(matches);
    }
    if let Some(matches) = search_with_git_grep_opts(root, query, opts, limit) {
        return Ok(matches);
    }
    search_fallback_opts(root, query, opts, limit)
}

fn search_with_rg_opts(
    root: &Path,
    query: &str,
    opts: &SearchOptions,
    limit: usize,
) -> Option<Vec<ProjectMatch>> {
    let mut cmd = process::command("rg");
    cmd.current_dir(root).args([
        "--vimgrep",
        "--no-heading",
        "--max-count",
        "30",
        "--max-filesize",
        "512K",
    ]);
    if !opts.regex {
        cmd.arg("--fixed-strings");
    }
    if opts.whole_word {
        cmd.arg("--word-regexp");
    }
    if !opts.case_sensitive {
        cmd.arg("--ignore-case");
    }
    let (includes, excludes) = parse_file_globs(&opts.file_filter);
    for inc in &includes {
        cmd.arg("--glob").arg(inc);
    }
    for ex in &excludes {
        cmd.arg("--glob").arg(format!("!{ex}"));
    }
    cmd.arg("--").arg(query).arg(".");
    let output = cmd.output().ok()?;
    if !output.status.success() && output.status.code() != Some(1) {
        return None;
    }
    Some(parse_vimgrep_output(
        root,
        &String::from_utf8_lossy(&output.stdout),
        limit,
    ))
}

fn search_with_git_grep_opts(
    root: &Path,
    query: &str,
    opts: &SearchOptions,
    limit: usize,
) -> Option<Vec<ProjectMatch>> {
    let mut cmd = process::git_command();
    cmd.arg("-C")
        .arg(root)
        .args(["grep", "-n", "--column", "-I"]);
    if opts.regex {
        cmd.arg("-E");
    } else {
        cmd.arg("-F");
    }
    if opts.whole_word {
        cmd.arg("-w");
    }
    if !opts.case_sensitive {
        cmd.arg("-i");
    }
    cmd.arg("-e").arg(query);
    let output = cmd.output().ok()?;
    if !output.status.success() && output.status.code() != Some(1) {
        return None;
    }
    let (includes, excludes) = parse_file_globs(&opts.file_filter);
    let raw = parse_vimgrep_output(root, &String::from_utf8_lossy(&output.stdout), limit * 4);
    if includes.is_empty() && excludes.is_empty() {
        return Some(raw.into_iter().take(limit).collect());
    }
    Some(
        raw.into_iter()
            .filter(|m| path_matches_globs(&m.rel_path, &includes, &excludes))
            .take(limit)
            .collect(),
    )
}

fn search_fallback_opts(
    root: &Path,
    query: &str,
    opts: &SearchOptions,
    limit: usize,
) -> Result<Vec<ProjectMatch>, String> {
    let files = index_workspace_files(root);
    let (includes, excludes) = parse_file_globs(&opts.file_filter);
    let re = if opts.regex || opts.whole_word {
        Some(build_search_regex(query, opts)?)
    } else {
        None
    };
    let needle = if opts.case_sensitive {
        query.to_owned()
    } else {
        query.to_lowercase()
    };
    let mut results = Vec::new();
    for rel in files {
        if results.len() >= limit {
            break;
        }
        if !path_matches_globs(&rel, &includes, &excludes) {
            continue;
        }
        let full = root.join(&rel);
        let Ok(meta) = fs::metadata(&full) else {
            continue;
        };
        if meta.len() > MAX_GREP_FILE_BYTES {
            continue;
        }
        let Ok(text) = fs::read_to_string(&full) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            let found_byte = if let Some(ref regex) = re {
                regex.find(line).map(|m| m.start())
            } else if opts.case_sensitive {
                line.find(&needle)
            } else {
                line.to_lowercase().find(&needle)
            };
            if let Some(byte_pos) = found_byte {
                let col = line
                    .get(..byte_pos)
                    .map(|prefix| prefix.chars().count() + 1)
                    .unwrap_or(1);
                let preview: String = line.trim().chars().take(120).collect();
                results.push(ProjectMatch {
                    path: full.clone(),
                    rel_path: rel.clone(),
                    line: idx + 1,
                    col,
                    preview,
                });
                if results.len() >= limit {
                    break;
                }
            }
        }
    }
    Ok(results)
}

/// Replace all occurrences matching `(query, opts)` with `replacement` across
/// workspace files (respecting file globs, skipping binary & oversized files,
/// and preserving CRLF/LF line endings).
pub fn replace_in_project(
    root: &Path,
    query: &str,
    replacement: &str,
    opts: &SearchOptions,
) -> Result<ProjectReplaceReport, String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(ProjectReplaceReport {
            files_changed: 0,
            replacements: 0,
            modified_paths: Vec::new(),
        });
    }
    let re = build_search_regex(query, opts)?;
    let matches = search_project_opts(root, query, opts, 5_000)?;
    let mut unique_paths: Vec<PathBuf> = Vec::new();
    for m in matches {
        if !unique_paths.contains(&m.path) {
            unique_paths.push(m.path);
        }
    }

    let mut files_changed = 0usize;
    let mut replacements = 0usize;
    let mut modified_paths = Vec::new();

    for path in unique_paths {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.len() > MAX_GREP_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let count = re.find_iter(&text).count();
        if count == 0 {
            continue;
        }
        let replaced = if opts.regex {
            re.replace_all(&text, replacement).into_owned()
        } else {
            re.replace_all(&text, regex::NoExpand(replacement))
                .into_owned()
        };
        if replaced != text && fs::write(&path, replaced).is_ok() {
            files_changed += 1;
            replacements += count;
            modified_paths.push(path);
        }
    }

    Ok(ProjectReplaceReport {
        files_changed,
        replacements,
        modified_paths,
    })
}

pub fn parse_vimgrep_output(root: &Path, stdout: &str, limit: usize) -> Vec<ProjectMatch> {
    let mut results = Vec::new();
    for raw in stdout.lines() {
        if results.len() >= limit {
            break;
        }
        let mut parts = raw.splitn(4, ':');
        let Some(path_str) = parts.next() else {
            continue;
        };
        let Some(line_str) = parts.next() else {
            continue;
        };
        let Some(col_str) = parts.next() else {
            continue;
        };
        let Some(preview) = parts.next() else {
            continue;
        };
        let Ok(line) = line_str.parse::<usize>() else {
            continue;
        };
        let col = col_str.parse::<usize>().unwrap_or(1).max(1);
        let rel = path_str
            .trim_start_matches("./")
            .trim_start_matches(".\\")
            .replace('\\', "/");
        let full = root.join(&rel);
        let trimmed: String = preview.trim().chars().take(120).collect();
        results.push(ProjectMatch {
            path: full,
            rel_path: rel,
            line,
            col,
            preview: trimmed,
        });
    }
    results
}

/// Line or block comment syntax for comment toggling (`Cmd/Ctrl+/`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentStyle {
    Line(&'static str),
    Block(&'static str, &'static str),
}

/// Comment style for `path` (supports line prefixes and block wrappers like
/// HTML `<!-- -->` and CSS `/* */`).
pub fn comment_style(path: &Path) -> CommentStyle {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let lower = name.to_ascii_lowercase();
        if lower == "dockerfile"
            || lower == "containerfile"
            || lower == "makefile"
            || lower == "gnumakefile"
            || lower == "cmakelists.txt"
            || lower == "justfile"
            || lower == ".justfile"
            || lower == ".editorconfig"
            || lower == ".env"
            || lower.starts_with(".env.")
        {
            return CommentStyle::Line("#");
        }
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("html" | "htm" | "xml" | "svg" | "md" | "markdown" | "vue" | "svelte" | "astro") => {
            CommentStyle::Block("<!--", "-->")
        }
        Some("css") => CommentStyle::Block("/*", "*/"),
        Some(
            "py" | "pyi" | "pyw" | "sh" | "bash" | "zsh" | "fish" | "toml" | "yaml" | "yml" | "rb"
            | "pl" | "r" | "dockerfile" | "makefile" | "mk" | "conf" | "ini" | "env" | "ps1"
            | "psm1" | "psd1" | "graphql" | "gql" | "nix" | "ex" | "exs" | "cmake" | "just" | "tf"
            | "tfvars" | "hcl" | "editorconfig" | "properties",
        ) => CommentStyle::Line("#"),
        Some("sql" | "lua" | "hs" | "elm") => CommentStyle::Line("--"),
        Some("lisp" | "clj" | "scm" | "asm") => CommentStyle::Line(";"),
        _ => CommentStyle::Line("//"),
    }
}

/// Comment prefix for line-comment toggling (`Cmd/Ctrl+/`) by file extension.
#[cfg(test)]
pub fn line_comment_prefix(path: &Path) -> &'static str {
    match comment_style(path) {
        CommentStyle::Line(prefix) => prefix,
        CommentStyle::Block(open, _) => open,
    }
}

#[cfg(test)]
#[path = "tests/ide_search.rs"]
mod tests;
