//! Line-level Git gutter diff markers (`Added`, `Modified`, `DeletedAbove`)
//! and inline hunk revert for open Agent IDE editor tabs.

use std::collections::HashMap;
use std::path::Path;

use crate::editor::{Editor, Pos};
use crate::git;

const MAX_GUTTER_LINES: usize = 12_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GutterMark {
    Added,
    Modified,
    DeletedAbove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GutterHunk {
    /// 0-based start line in the new (current) buffer.
    pub new_start: usize,
    /// Number of lines in the new buffer covered by this hunk (`0` for pure deletion).
    pub new_count: usize,
    /// Original lines from `HEAD` to restore on inline revert.
    pub old_lines: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct FileGutterDiff {
    pub marks: HashMap<usize, GutterMark>,
    pub hunks: Vec<GutterHunk>,
}

/// Compute Git gutter marks for `path` (whose current buffer is `new_lines`)
/// compared against `HEAD` in repository `repo_root`.
pub fn compute_git_gutter(repo_root: &Path, path: &Path, new_lines: &[String]) -> FileGutterDiff {
    if new_lines.len() > MAX_GUTTER_LINES {
        return FileGutterDiff::default();
    }
    let Ok(rel) = path.strip_prefix(repo_root) else {
        return FileGutterDiff::default();
    };
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let spec = format!("HEAD:{rel_str}");
    let Ok(output) = git::command::run(repo_root, &["show", &spec]) else {
        // Untracked file or outside git repo: do not mark every single line noisy unless git repo.
        return FileGutterDiff::default();
    };
    let normalized = output.stdout.replace("\r\n", "\n").replace('\r', "\n");
    let old_lines: Vec<String> = normalized.split('\n').map(ToOwned::to_owned).collect();
    if old_lines.len() > MAX_GUTTER_LINES {
        return FileGutterDiff::default();
    }
    diff_lines_for_gutter(&old_lines, new_lines)
}

/// Pure-Rust line diff producing exact gutter marks and revertible hunks.
pub fn diff_lines_for_gutter(old: &[String], new: &[String]) -> FileGutterDiff {
    if old == new {
        return FileGutterDiff::default();
    }

    // Trim identical prefix & suffix so typical edits diff only the changed middle!
    let mut prefix = 0usize;
    let min_len = old.len().min(new.len());
    while prefix < min_len && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut old_end = old.len();
    let mut new_end = new.len();
    while old_end > prefix && new_end > prefix && old[old_end - 1] == new[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }

    let old_mid = &old[prefix..old_end];
    let new_mid = &new[prefix..new_end];

    let ops = if old_mid.len().saturating_mul(new_mid.len()) <= 400_000 {
        lcs_diff_ops(old_mid, new_mid, prefix)
    } else {
        // Bounded fallback for massive diffs across thousands of lines.
        vec![DiffBlock {
            old_start: prefix,
            old_count: old_mid.len(),
            new_start: prefix,
            new_count: new_mid.len(),
        }]
    };

    let mut marks = HashMap::new();
    let mut hunks = Vec::new();
    for block in ops {
        let old_slice = old[block.old_start..block.old_start + block.old_count].to_vec();
        if block.old_count == 0 && block.new_count > 0 {
            for r in block.new_start..block.new_start + block.new_count {
                marks.insert(r, GutterMark::Added);
            }
        } else if block.new_count == 0 && block.old_count > 0 {
            let anchor = block.new_start.min(new.len().saturating_sub(1));
            marks.entry(anchor).or_insert(GutterMark::DeletedAbove);
        } else {
            for r in block.new_start..block.new_start + block.new_count {
                marks.insert(r, GutterMark::Modified);
            }
        }
        hunks.push(GutterHunk {
            new_start: block.new_start,
            new_count: block.new_count,
            old_lines: old_slice,
        });
    }

    FileGutterDiff { marks, hunks }
}

struct DiffBlock {
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
}

fn lcs_diff_ops(old: &[String], new: &[String], offset: usize) -> Vec<DiffBlock> {
    let m = old.len();
    let n = new.len();
    let stride = n + 1;
    let mut dp = vec![0u32; (m + 1) * stride];

    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * stride + j] = if old[i] == new[j] {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }

    let mut blocks = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    while i < m || j < n {
        if i < m && j < n && old[i] == new[j] {
            i += 1;
            j += 1;
            continue;
        }
        let start_i = i;
        let start_j = j;
        while i < m || j < n {
            if i < m && j < n && old[i] == new[j] {
                break;
            }
            if i < m && (j == n || dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)]) {
                i += 1;
            } else {
                j += 1;
            }
        }
        blocks.push(DiffBlock {
            old_start: offset + start_i,
            old_count: i - start_i,
            new_start: offset + start_j,
            new_count: j - start_j,
        });
    }
    blocks
}

/// Revert the hunk covering `row` directly inside `editor` as a single atomic
/// undo step. Returns `true` if a hunk was reverted.
pub fn revert_hunk_at_row(editor: &mut Editor, diff: &FileGutterDiff, row: usize) -> bool {
    let Some(hunk) = diff.hunks.iter().find(|h| {
        if h.new_count == 0 {
            h.new_start == row || h.new_start.saturating_sub(1) == row
        } else {
            row >= h.new_start && row < h.new_start + h.new_count
        }
    }) else {
        return false;
    };

    let line_count = editor.lines.len();
    if hunk.new_count == 0 {
        // Re-insert deleted lines at `hunk.new_start`.
        let insert_row = hunk.new_start.min(line_count);
        let mut inserted = hunk.old_lines.join("\n");
        if insert_row < line_count {
            inserted.push('\n');
            editor.replace_range(Pos::new(insert_row, 0), Pos::new(insert_row, 0), &inserted);
        } else {
            let last_row = line_count.saturating_sub(1);
            let last_col = editor.lines[last_row].chars().count();
            let prefixed = format!("\n{inserted}");
            editor.replace_range(
                Pos::new(last_row, last_col),
                Pos::new(last_row, last_col),
                &prefixed,
            );
        }
        return true;
    }

    let first_row = hunk.new_start.min(line_count.saturating_sub(1));
    let last_row = (hunk.new_start + hunk.new_count - 1).min(line_count.saturating_sub(1));

    if hunk.old_lines.is_empty() {
        // Pure addition: delete lines `first_row..=last_row`.
        if last_row + 1 < line_count {
            editor.replace_range(Pos::new(first_row, 0), Pos::new(last_row + 1, 0), "");
        } else if first_row > 0 {
            let prev_col = editor.lines[first_row - 1].chars().count();
            let last_col = editor.lines[last_row].chars().count();
            editor.replace_range(
                Pos::new(first_row - 1, prev_col),
                Pos::new(last_row, last_col),
                "",
            );
        } else {
            let last_col = editor.lines[last_row].chars().count();
            editor.replace_range(Pos::new(0, 0), Pos::new(last_row, last_col), "");
        }
        return true;
    }

    // Modified block: replace `first_row..=last_row` with `old_lines`.
    let last_col = editor.lines[last_row].chars().count();
    let replacement = hunk.old_lines.join("\n");
    editor.replace_range(
        Pos::new(first_row, 0),
        Pos::new(last_row, last_col),
        &replacement,
    );
    true
}

#[cfg(test)]
#[path = "../tests/ide_git_gutter.rs"]
mod tests;
