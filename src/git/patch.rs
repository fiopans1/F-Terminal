//! Single-hunk patch reconstruction for `git apply` (`StageHunk`,
//! `UnstageHunk`, `DiscardHunk`).

use anyhow::{Result, bail};

use crate::review::{DiffLineKind, FileDiff};

/// Slice indices of one hunk inside `FileDiff::lines`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HunkRange {
    pub index: usize,
    /// Index of the `@@ ... @@` header line in `FileDiff::lines`.
    pub header_line: usize,
    /// Exclusive end index in `FileDiff::lines`.
    pub end_line: usize,
}

/// Enumerate all hunks in `file`.
pub fn list_hunks(file: &FileDiff) -> Vec<HunkRange> {
    let mut starts = Vec::new();
    for (idx, line) in file.lines.iter().enumerate() {
        if line.kind == DiffLineKind::Hunk {
            starts.push(idx);
        }
    }

    let mut ranges = Vec::with_capacity(starts.len());
    for (index, &header_line) in starts.iter().enumerate() {
        let end_line = starts.get(index + 1).copied().unwrap_or(file.lines.len());
        ranges.push(HunkRange {
            index,
            header_line,
            end_line,
        });
    }
    ranges
}

/// Reconstruct a valid unified diff patch containing only `hunk_index` of
/// `file`, preserving raw file headers, CRLF line endings, and
/// `\ No newline at end of file` markers.
pub fn build_hunk_patch(file: &FileDiff, hunk_index: usize) -> Result<String> {
    if file.binary {
        bail!("cannot patch a binary file");
    }
    if file.truncated {
        bail!("cannot patch a truncated diff");
    }
    let has_from = file.headers.iter().any(|line| line.starts_with("--- "));
    let has_to = file.headers.iter().any(|line| line.starts_with("+++ "));
    if !has_from || !has_to {
        bail!("missing diff file headers for {}", file.path);
    }

    let hunks = list_hunks(file);
    let Some(hunk) = hunks.get(hunk_index) else {
        bail!("hunk #{hunk_index} not found in {}", file.path);
    };

    let mut patch = String::new();
    for header in &file.headers {
        patch.push_str(header);
        patch.push('\n');
    }

    let header_text = &file.lines[hunk.header_line].text;
    patch.push_str(header_text);
    patch.push('\n');

    let mut has_body = false;
    for line in &file.lines[hunk.header_line + 1..hunk.end_line] {
        match line.kind {
            DiffLineKind::Context => {
                patch.push(' ');
                patch.push_str(&line.text);
                patch.push_str(if line.crlf { "\r\n" } else { "\n" });
                has_body = true;
            }
            DiffLineKind::Add => {
                patch.push('+');
                patch.push_str(&line.text);
                patch.push_str(if line.crlf { "\r\n" } else { "\n" });
                has_body = true;
            }
            DiffLineKind::Remove => {
                patch.push('-');
                patch.push_str(&line.text);
                patch.push_str(if line.crlf { "\r\n" } else { "\n" });
                has_body = true;
            }
            DiffLineKind::Meta if line.text.starts_with('\\') => {
                patch.push_str(&line.text);
                patch.push('\n');
            }
            DiffLineKind::Hunk | DiffLineKind::Meta => {}
        }
    }

    if !has_body {
        bail!("hunk #{hunk_index} has no patchable lines");
    }

    Ok(patch)
}

#[cfg(test)]
#[path = "../tests/git/patch.rs"]
mod tests;
