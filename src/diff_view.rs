//! Shared diff rendering (Unified and Side-by-Side) with optional per-line
//! syntax highlighting and hunk overlay layout.

use crate::highlight::StyledSpan;
use crate::layout::Rect;
use crate::render::CellMetrics;
use crate::render::quads::Quad;
use crate::review::{DiffLine, DiffLineKind, FileDiff, FileStatus, ReviewDetail};
use crate::term::color::{Rgb, Theme, to_linear};
use crate::term::frame::{Frame, Row, Run};

/// Display layout for file diffs in Git Manager, Code Review, and Agent IDE.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DiffViewMode {
    #[default]
    Unified,
    SideBySide,
}

impl DiffViewMode {
    pub fn from_config(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "unified" => Some(Self::Unified),
            "side-by-side" | "sidebyside" | "split" => Some(Self::SideBySide),
            _ => None,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Unified => Self::SideBySide,
            Self::SideBySide => Self::Unified,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Unified => "Unified",
            Self::SideBySide => "Split",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffRowKind {
    File,
    Add,
    Remove,
    Context,
    Hunk,
    Meta,
    Separator,
}

#[derive(Clone, Debug)]
pub(crate) struct DiffRow {
    pub kind: DiffRowKind,
    pub text: String,
    /// Byte offset where the code text starts after the line-number prefix.
    pub code_offset: usize,
    /// Optional syntax highlighting spans with byte offsets relative to `text`.
    pub spans: Vec<StyledSpan>,
    /// Index into `ReviewDetail::files` for rows that belong to a file.
    pub file: Option<usize>,
}

/// One visual row in Side-by-Side mode, referencing line indices in `FileDiff::lines`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitRow {
    Hunk {
        hunk_index: usize,
        line_index: usize,
    },
    Meta {
        line_index: usize,
    },
    Pair {
        old: Option<usize>,
        new: Option<usize>,
    },
}

/// Screen geometry for one visible hunk header row, used to paint full-width
/// hunk headers and interactive hunk action buttons (`Stage` / `Unstage` / `Discard`).
#[derive(Clone, Debug)]
pub struct HunkOverlay {
    pub hunk_index: usize,
    pub rect: Rect,
    pub header: String,
}

/// Rendered diff frame(s), logical row count for scrollbars, and visible hunk headers.
pub struct DiffFrameOutput {
    pub panes: Vec<(Rect, Frame)>,
    pub total_rows: usize,
    pub hunk_overlays: Vec<HunkOverlay>,
}

/// Pair contiguous `Remove` and `Add` blocks onto shared visual rows for
/// Side-by-Side rendering.
pub fn build_split_rows(file: &FileDiff) -> Vec<SplitRow> {
    let mut rows = Vec::with_capacity(file.lines.len());
    let mut idx = 0usize;
    let mut hunk_index = 0usize;

    while idx < file.lines.len() {
        match file.lines[idx].kind {
            DiffLineKind::Hunk => {
                rows.push(SplitRow::Hunk {
                    hunk_index,
                    line_index: idx,
                });
                hunk_index += 1;
                idx += 1;
            }
            DiffLineKind::Meta => {
                rows.push(SplitRow::Meta { line_index: idx });
                idx += 1;
            }
            DiffLineKind::Context => {
                rows.push(SplitRow::Pair {
                    old: Some(idx),
                    new: Some(idx),
                });
                idx += 1;
            }
            DiffLineKind::Remove | DiffLineKind::Add => {
                let mut removes = Vec::new();
                let mut adds = Vec::new();
                while idx < file.lines.len()
                    && matches!(
                        file.lines[idx].kind,
                        DiffLineKind::Remove | DiffLineKind::Add
                    )
                {
                    if file.lines[idx].kind == DiffLineKind::Remove {
                        removes.push(idx);
                    } else {
                        adds.push(idx);
                    }
                    idx += 1;
                }
                let paired = removes.len().max(adds.len());
                for i in 0..paired {
                    rows.push(SplitRow::Pair {
                        old: removes.get(i).copied(),
                        new: adds.get(i).copied(),
                    });
                }
            }
        }
    }

    rows
}

/// Total visual row count for `file` under `mode` (used to clamp scroll offsets
/// and size scrollbars accurately).
pub fn total_rows(file: &FileDiff, mode: DiffViewMode) -> usize {
    match mode {
        DiffViewMode::Unified => file.lines.len(),
        DiffViewMode::SideBySide => build_split_rows(file).len(),
    }
}

/// Resolve the 1-based line number under `(x, y)` inside `area` (used for
/// inline review comments in both Unified and Side-by-Side views).
pub fn hit_test_line(
    file: &FileDiff,
    mode: DiffViewMode,
    area: Rect,
    scroll_row: usize,
    metrics: CellMetrics,
    x: f32,
    y: f32,
) -> Option<u32> {
    if !area.contains(x, y) || metrics.height <= 0.0 {
        return None;
    }
    let rel_row = ((y - area.y).max(0.0) / metrics.height).floor() as usize;
    let visible_rows = (area.height / metrics.height).floor().max(1.0) as usize;
    match mode {
        DiffViewMode::Unified => {
            let start = scroll_row.min(file.lines.len().saturating_sub(visible_rows));
            let line = file.lines.get(start + rel_row)?;
            line.new.or(line.old)
        }
        DiffViewMode::SideBySide => {
            let split_rows = build_split_rows(file);
            let start = scroll_row.min(split_rows.len().saturating_sub(visible_rows));
            let row = split_rows.get(start + rel_row)?;
            let mid_x = area.x + area.width * 0.5;
            match *row {
                SplitRow::Pair { old, new } => {
                    if x < mid_x {
                        old.and_then(|i| file.lines.get(i))
                            .and_then(|l| l.old.or(l.new))
                            .or_else(|| {
                                new.and_then(|i| file.lines.get(i))
                                    .and_then(|l| l.new.or(l.old))
                            })
                    } else {
                        new.and_then(|i| file.lines.get(i))
                            .and_then(|l| l.new.or(l.old))
                            .or_else(|| {
                                old.and_then(|i| file.lines.get(i))
                                    .and_then(|l| l.old.or(l.new))
                            })
                    }
                }
                SplitRow::Hunk { .. } | SplitRow::Meta { .. } => None,
            }
        }
    }
}

/// Flatten a review detail into display rows for the embedded working-diff
/// split panel. Pure and run on a background worker thread.
pub(crate) fn build_diff_rows(detail: &ReviewDetail) -> Vec<DiffRow> {
    let mut rows = Vec::new();

    for (index, file) in detail.files.iter().enumerate() {
        if index > 0 {
            rows.push(DiffRow {
                kind: DiffRowKind::Separator,
                text: String::new(),
                code_offset: 0,
                spans: Vec::new(),
                file: None,
            });
        }

        let status = match file.status {
            FileStatus::Modified => "M",
            FileStatus::Added => "A",
            FileStatus::Deleted => "D",
            FileStatus::Renamed => "R",
            FileStatus::Binary => "B",
        };
        let path = match &file.old_path {
            Some(old) if old != &file.path => format!("{old} → {}", file.path),
            _ => file.path.clone(),
        };
        let stats = if file.binary {
            "binary".to_owned()
        } else {
            format!("+{} −{}", file.additions, file.deletions)
        };
        let untracked = if file.untracked { "   untracked" } else { "" };
        let action = if file.untracked {
            "⟲ delete"
        } else {
            "⟲ revert"
        };
        rows.push(DiffRow {
            kind: DiffRowKind::File,
            text: format!(" ▾ {status}  {path}   {stats}{untracked}   {action}"),
            code_offset: 0,
            spans: Vec::new(),
            file: Some(index),
        });

        if file.binary {
            rows.push(DiffRow {
                kind: DiffRowKind::Meta,
                text: "Binary file".to_owned(),
                code_offset: 0,
                spans: Vec::new(),
                file: Some(index),
            });
            continue;
        }

        for (line_idx, line) in file.lines.iter().enumerate() {
            let (prefix, code) = match line.kind {
                DiffLineKind::Add => (
                    format!("{:>5} {:>5} + ", "", line.new.unwrap_or_default()),
                    line.text.as_str(),
                ),
                DiffLineKind::Remove => (
                    format!("{:>5} {:>5} - ", line.old.unwrap_or_default(), ""),
                    line.text.as_str(),
                ),
                DiffLineKind::Context => (
                    format!(
                        "{:>5} {:>5}   ",
                        line.old.unwrap_or_default(),
                        line.new.unwrap_or_default()
                    ),
                    line.text.as_str(),
                ),
                DiffLineKind::Hunk | DiffLineKind::Meta => (String::new(), line.text.as_str()),
            };
            let code_offset = prefix.len();
            let text = format!("{prefix}{code}");
            let raw_spans = file.highlight.as_ref().and_then(|hl| match line.kind {
                DiffLineKind::Remove => hl.old_spans.get(line_idx),
                DiffLineKind::Add | DiffLineKind::Context => hl.new_spans.get(line_idx),
                DiffLineKind::Hunk | DiffLineKind::Meta => None,
            });
            let spans = raw_spans
                .map(|spans| {
                    spans
                        .iter()
                        .map(|span| StyledSpan {
                            range: (span.range.start + code_offset)..(span.range.end + code_offset),
                            color: span.color,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let kind = match line.kind {
                DiffLineKind::Add => DiffRowKind::Add,
                DiffLineKind::Remove => DiffRowKind::Remove,
                DiffLineKind::Context => DiffRowKind::Context,
                DiffLineKind::Hunk => DiffRowKind::Hunk,
                DiffLineKind::Meta => DiffRowKind::Meta,
            };
            rows.push(DiffRow {
                kind,
                text,
                code_offset,
                spans,
                file: Some(index),
            });
        }
    }

    if !detail.files.is_empty() {
        rows.push(DiffRow {
            kind: DiffRowKind::Separator,
            text: String::new(),
            code_offset: 0,
            spans: Vec::new(),
            file: None,
        });
    }

    rows
}

/// Build renderable frame(s) for one file diff in either `Unified` or
/// `SideBySide` mode, with syntax highlighting and hunk overlay coordinates.
#[allow(clippy::too_many_arguments)]
pub fn build_file_diff(
    file: &FileDiff,
    mode: DiffViewMode,
    area: Rect,
    metrics: CellMetrics,
    theme: &Theme,
    scroll_row: usize,
    scroll_col: usize,
    reserve_hunk_overlay: bool,
    quads: &mut Vec<Quad>,
    scale: f32,
) -> DiffFrameOutput {
    match mode {
        DiffViewMode::Unified => build_unified(
            file,
            area,
            metrics,
            theme,
            scroll_row,
            scroll_col,
            reserve_hunk_overlay,
            quads,
        ),
        DiffViewMode::SideBySide => build_side_by_side(
            file, area, metrics, theme, scroll_row, scroll_col, quads, scale,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_unified(
    file: &FileDiff,
    area: Rect,
    metrics: CellMetrics,
    theme: &Theme,
    scroll_row: usize,
    scroll_col: usize,
    reserve_hunk_overlay: bool,
    quads: &mut Vec<Quad>,
) -> DiffFrameOutput {
    let cols = (area.width / metrics.width).floor().max(1.0) as usize;
    let rows = (area.height / metrics.height).floor().max(1.0) as usize;
    let total = file.lines.len();
    let start = scroll_row.min(total.saturating_sub(rows));

    // Precompute hunk index for lines before `start` so overlays carry exact hunk indices.
    let mut next_hunk_index = file.lines[..start]
        .iter()
        .filter(|line| line.kind == DiffLineKind::Hunk)
        .count();

    let mut frame_rows = Vec::with_capacity(rows);
    let mut hunk_overlays = Vec::new();

    for index in 0..rows {
        let mut row = Row::default();
        let line_index = start + index;
        if let Some(line) = file.lines.get(line_index) {
            let row_y = area.y + index as f32 * metrics.height;
            if matches!(
                line.kind,
                DiffLineKind::Add | DiffLineKind::Remove | DiffLineKind::Hunk
            ) {
                let color = match line.kind {
                    DiffLineKind::Add => theme.diff_add_background,
                    DiffLineKind::Remove => theme.diff_remove_background,
                    DiffLineKind::Hunk => theme.sidebar_hover,
                    _ => theme.background,
                };
                quads.push(Quad::new(
                    area.x,
                    row_y,
                    area.width,
                    metrics.height,
                    to_linear(color, 1.0),
                ));
            }

            if line.kind == DiffLineKind::Hunk {
                let hunk_index = next_hunk_index;
                next_hunk_index += 1;
                hunk_overlays.push(HunkOverlay {
                    hunk_index,
                    rect: Rect::new(area.x, row_y, area.width, metrics.height),
                    header: line.text.clone(),
                });
                if !reserve_hunk_overlay {
                    row = build_plain_row(&line.text, scroll_col, cols, theme.diff_hunk_text);
                }
            } else if line.kind == DiffLineKind::Meta {
                row = build_plain_row(&line.text, scroll_col, cols, theme.diff_meta_text);
            } else {
                let (prefix, gutter_color, fallback_color, spans) = match line.kind {
                    DiffLineKind::Add => (
                        format!("{:>5} {:>5} + ", "", line.new.unwrap_or_default()),
                        theme.diff_add_text,
                        theme.diff_add_text,
                        file.highlight
                            .as_ref()
                            .and_then(|hl| hl.new_spans.get(line_index))
                            .map(Vec::as_slice),
                    ),
                    DiffLineKind::Remove => (
                        format!("{:>5} {:>5} - ", line.old.unwrap_or_default(), ""),
                        theme.diff_remove_text,
                        theme.diff_remove_text,
                        file.highlight
                            .as_ref()
                            .and_then(|hl| hl.old_spans.get(line_index))
                            .map(Vec::as_slice),
                    ),
                    DiffLineKind::Context => (
                        format!(
                            "{:>5} {:>5}   ",
                            line.old.unwrap_or_default(),
                            line.new.unwrap_or_default()
                        ),
                        theme.sidebar_text_dim,
                        theme.foreground,
                        file.highlight
                            .as_ref()
                            .and_then(|hl| hl.new_spans.get(line_index))
                            .map(Vec::as_slice),
                    ),
                    DiffLineKind::Hunk | DiffLineKind::Meta => unreachable!(),
                };
                row = build_highlighted_diff_row(
                    &prefix,
                    &line.text,
                    spans,
                    gutter_color,
                    fallback_color,
                    scroll_col,
                    cols,
                );
            }
        }
        frame_rows.push(row);
    }

    let frame = Frame {
        rows: frame_rows,
        cols,
        cursor: None,
        background: theme.background,
    };

    DiffFrameOutput {
        panes: vec![(area, frame)],
        total_rows: total,
        hunk_overlays,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_side_by_side(
    file: &FileDiff,
    area: Rect,
    metrics: CellMetrics,
    theme: &Theme,
    scroll_row: usize,
    scroll_col: usize,
    quads: &mut Vec<Quad>,
    scale: f32,
) -> DiffFrameOutput {
    let split_rows = build_split_rows(file);
    let total = split_rows.len();
    let rows = (area.height / metrics.height).floor().max(1.0) as usize;
    let start = scroll_row.min(total.saturating_sub(rows));

    let divider_w = scale.max(1.0).round();
    let half_w = ((area.width - divider_w) * 0.5).floor().max(1.0);
    let left_area = Rect::new(area.x, area.y, half_w, area.height);
    let right_x = left_area.right() + divider_w;
    let right_area = Rect::new(
        right_x,
        area.y,
        (area.right() - right_x).max(1.0),
        area.height,
    );

    let left_cols = (left_area.width / metrics.width).floor().max(1.0) as usize;
    let right_cols = (right_area.width / metrics.width).floor().max(1.0) as usize;

    let mut left_rows = Vec::with_capacity(rows);
    let mut right_rows = Vec::with_capacity(rows);
    let mut hunk_overlays = Vec::new();

    for index in 0..rows {
        let mut left_row = Row::default();
        let mut right_row = Row::default();
        let row_y = area.y + index as f32 * metrics.height;

        if let Some(split_row) = split_rows.get(start + index) {
            match *split_row {
                SplitRow::Hunk {
                    hunk_index,
                    line_index,
                } => {
                    quads.push(Quad::new(
                        area.x,
                        row_y,
                        area.width,
                        metrics.height,
                        to_linear(theme.sidebar_hover, 1.0),
                    ));
                    hunk_overlays.push(HunkOverlay {
                        hunk_index,
                        rect: Rect::new(area.x, row_y, area.width, metrics.height),
                        header: file.lines[line_index].text.clone(),
                    });
                }
                SplitRow::Meta { line_index } => {
                    left_row = build_plain_row(
                        &file.lines[line_index].text,
                        scroll_col,
                        left_cols,
                        theme.diff_meta_text,
                    );
                }
                SplitRow::Pair { old, new } => {
                    if let Some(old_idx) = old {
                        let line = &file.lines[old_idx];
                        if line.kind == DiffLineKind::Remove {
                            quads.push(Quad::new(
                                left_area.x,
                                row_y,
                                left_area.width,
                                metrics.height,
                                to_linear(theme.diff_remove_background, 1.0),
                            ));
                        }
                        left_row = build_split_half_row(
                            line,
                            false,
                            file.highlight
                                .as_ref()
                                .and_then(|hl| hl.old_spans.get(old_idx))
                                .map(Vec::as_slice),
                            theme,
                            scroll_col,
                            left_cols,
                        );
                    } else {
                        quads.push(Quad::new(
                            left_area.x,
                            row_y,
                            left_area.width,
                            metrics.height,
                            to_linear(theme.sidebar_background, 0.55),
                        ));
                    }

                    if let Some(new_idx) = new {
                        let line = &file.lines[new_idx];
                        if line.kind == DiffLineKind::Add {
                            quads.push(Quad::new(
                                right_area.x,
                                row_y,
                                right_area.width,
                                metrics.height,
                                to_linear(theme.diff_add_background, 1.0),
                            ));
                        }
                        right_row = build_split_half_row(
                            line,
                            true,
                            file.highlight
                                .as_ref()
                                .and_then(|hl| hl.new_spans.get(new_idx))
                                .map(Vec::as_slice),
                            theme,
                            scroll_col,
                            right_cols,
                        );
                    } else {
                        quads.push(Quad::new(
                            right_area.x,
                            row_y,
                            right_area.width,
                            metrics.height,
                            to_linear(theme.sidebar_background, 0.55),
                        ));
                    }
                }
            }
        }

        left_rows.push(left_row);
        right_rows.push(right_row);
    }

    // Center divider between old and new panes.
    quads.push(Quad::new(
        left_area.right(),
        area.y,
        divider_w,
        area.height,
        to_linear(theme.border, 1.0),
    ));

    let left_frame = Frame {
        rows: left_rows,
        cols: left_cols,
        cursor: None,
        background: theme.background,
    };
    let right_frame = Frame {
        rows: right_rows,
        cols: right_cols,
        cursor: None,
        background: theme.background,
    };

    DiffFrameOutput {
        panes: vec![(left_area, left_frame), (right_area, right_frame)],
        total_rows: total,
        hunk_overlays,
    }
}

fn build_split_half_row(
    line: &DiffLine,
    is_new_side: bool,
    spans: Option<&[StyledSpan]>,
    theme: &Theme,
    scroll_col: usize,
    cols: usize,
) -> Row {
    let (prefix, gutter_color, fallback_color) = match line.kind {
        DiffLineKind::Remove => (
            format!("{:>4} - ", line.old.unwrap_or_default()),
            theme.diff_remove_text,
            theme.diff_remove_text,
        ),
        DiffLineKind::Add => (
            format!("{:>4} + ", line.new.unwrap_or_default()),
            theme.diff_add_text,
            theme.diff_add_text,
        ),
        _ => {
            let num = if is_new_side {
                line.new.or(line.old)
            } else {
                line.old.or(line.new)
            };
            (
                format!("{:>4}   ", num.unwrap_or_default()),
                theme.sidebar_text_dim,
                theme.foreground,
            )
        }
    };
    build_highlighted_diff_row(
        &prefix,
        &line.text,
        spans,
        gutter_color,
        fallback_color,
        scroll_col,
        cols,
    )
}

fn build_plain_row(text: &str, scroll_col: usize, cols: usize, color: Rgb) -> Row {
    let mut row = Row::default();
    let visible: String = expand_tabs(text)
        .chars()
        .skip(scroll_col)
        .take(cols)
        .collect();
    if !visible.is_empty() {
        row.runs.push(Run::plain(0..visible.len(), color));
        row.text = visible;
    }
    row
}

/// Build a single diff row where the gutter (`prefix`) stays fixed on the left
/// and only the code body scrolls horizontally by `scroll_col`, preserving
/// syntect `StyledSpan` colors.
fn build_highlighted_diff_row(
    prefix: &str,
    code: &str,
    spans: Option<&[StyledSpan]>,
    gutter_color: Rgb,
    fallback_color: Rgb,
    scroll_col: usize,
    cols: usize,
) -> Row {
    let mut row = Row::default();
    if cols == 0 {
        return row;
    }

    let prefix_chars = prefix.chars().count();
    let prefix_visible: String = prefix.chars().take(cols).collect();
    if !prefix_visible.is_empty() {
        row.runs
            .push(Run::plain(0..prefix_visible.len(), gutter_color));
        row.text.push_str(&prefix_visible);
    }

    let remaining_cols = cols.saturating_sub(prefix_chars);
    if remaining_cols == 0 || code.is_empty() {
        return row;
    }

    let spans = spans.unwrap_or(&[]);
    let mut span_idx = 0usize;
    let mut vcol = 0usize;
    let mut emitted_cols = 0usize;

    for (byte_pos, ch) in code.char_indices() {
        while span_idx < spans.len() && spans[span_idx].range.end <= byte_pos {
            span_idx += 1;
        }
        let color = if span_idx < spans.len()
            && spans[span_idx].range.start <= byte_pos
            && byte_pos < spans[span_idx].range.end
        {
            spans[span_idx].color
        } else {
            fallback_color
        };

        if ch == '\t' {
            let tab_w = 4 - (vcol % 4);
            for _ in 0..tab_w {
                if vcol >= scroll_col && emitted_cols < remaining_cols {
                    push_colored_char(&mut row, ' ', color);
                    emitted_cols += 1;
                }
                vcol += 1;
            }
        } else {
            if vcol >= scroll_col && emitted_cols < remaining_cols {
                push_colored_char(&mut row, ch, color);
                emitted_cols += 1;
            }
            vcol += 1;
        }
        if emitted_cols >= remaining_cols {
            break;
        }
    }

    row
}

fn push_colored_char(row: &mut Row, ch: char, color: Rgb) {
    let start = row.text.len();
    row.text.push(ch);
    let end = row.text.len();
    if let Some(last) = row.runs.last_mut()
        && last.color == color
        && last.range.end == start
    {
        last.range.end = end;
    } else {
        row.runs.push(Run::plain(start..end, color));
    }
}

fn expand_tabs(text: &str) -> String {
    if !text.contains('\t') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut vcol = 0usize;
    for ch in text.chars() {
        if ch == '\t' {
            let w = 4 - (vcol % 4);
            for _ in 0..w {
                out.push(' ');
            }
            vcol += w;
        } else {
            out.push(ch);
            vcol += 1;
        }
    }
    out
}

#[cfg(test)]
#[path = "tests/diff_view.rs"]
mod tests;
