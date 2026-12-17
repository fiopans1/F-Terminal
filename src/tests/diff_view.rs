use super::*;
use crate::highlight::shared_highlighter;
use crate::review::{DiffLine, DiffLineKind, FileDiff, FileStatus};

fn sample_file() -> FileDiff {
    let mut file = FileDiff {
        path: "src/lib.rs".to_owned(),
        old_path: None,
        status: FileStatus::Modified,
        additions: 2,
        deletions: 1,
        binary: false,
        untracked: false,
        headers: vec![
            "diff --git a/src/lib.rs b/src/lib.rs".to_owned(),
            "--- a/src/lib.rs".to_owned(),
            "+++ b/src/lib.rs".to_owned(),
        ],
        truncated: false,
        lines: vec![
            DiffLine {
                kind: DiffLineKind::Hunk,
                text: "@@ -1,3 +1,4 @@".to_owned(),
                old: None,
                new: None,
                crlf: false,
            },
            DiffLine {
                kind: DiffLineKind::Context,
                text: "fn main() {".to_owned(),
                old: Some(1),
                new: Some(1),
                crlf: false,
            },
            DiffLine {
                kind: DiffLineKind::Remove,
                text: "    /* open comment in old".to_owned(),
                old: Some(2),
                new: None,
                crlf: false,
            },
            DiffLine {
                kind: DiffLineKind::Add,
                text: "    let x = 42;".to_owned(),
                old: None,
                new: Some(2),
                crlf: false,
            },
            DiffLine {
                kind: DiffLineKind::Add,
                text: "    println!(\"{x}\");".to_owned(),
                old: None,
                new: Some(3),
                crlf: false,
            },
            DiffLine {
                kind: DiffLineKind::Context,
                text: "}".to_owned(),
                old: Some(3),
                new: Some(4),
                crlf: false,
            },
        ],
        highlight: None,
    };
    file.highlight = Some(shared_highlighter().highlight_file_diff(&file));
    file
}

#[test]
fn split_rows_pair_removes_with_adds_and_pad_extra_additions() {
    let file = sample_file();
    let rows = build_split_rows(&file);
    assert_eq!(rows.len(), 5);
    assert_eq!(
        rows[0],
        SplitRow::Hunk {
            hunk_index: 0,
            line_index: 0
        }
    );
    assert_eq!(
        rows[1],
        SplitRow::Pair {
            old: Some(1),
            new: Some(1)
        }
    );
    assert_eq!(
        rows[2],
        SplitRow::Pair {
            old: Some(2),
            new: Some(3)
        }
    );
    assert_eq!(
        rows[3],
        SplitRow::Pair {
            old: None,
            new: Some(4)
        }
    );
    assert_eq!(
        rows[4],
        SplitRow::Pair {
            old: Some(5),
            new: Some(5)
        }
    );
}

#[test]
fn diff_highlighting_isolates_old_and_new_streams() {
    let file = sample_file();
    let hl = file.highlight.as_ref().unwrap();
    // Line 3 (`let x = 42;`) is in the new stream and must NOT be colored as a
    // single comment span leaked from removed line 2 (`/* open comment in old`).
    assert!(
        hl.new_spans[3].len() >= 2,
        "added Rust line should have multiple syntax spans, got {:?}",
        hl.new_spans[3]
    );
}

#[test]
fn side_by_side_builds_two_panes_and_resolves_left_right_hits() {
    let file = sample_file();
    let area = Rect::new(0.0, 0.0, 800.0, 200.0);
    let metrics = CellMetrics {
        width: 8.0,
        height: 18.0,
    };
    let theme = Theme::foundry();
    let mut quads = Vec::new();

    let output = build_file_diff(
        &file,
        DiffViewMode::SideBySide,
        area,
        metrics,
        &theme,
        0,
        0,
        false,
        &mut quads,
        1.0,
    );
    assert_eq!(output.panes.len(), 2);
    assert_eq!(output.total_rows, 5);
    assert_eq!(output.hunk_overlays.len(), 1);

    // Row 2 pairs old line 2 (left) with new line 2 (right); row 3 has new line 3.
    let row2_y = 2.5 * metrics.height;
    let row3_y = 3.5 * metrics.height;
    assert_eq!(
        hit_test_line(
            &file,
            DiffViewMode::SideBySide,
            area,
            0,
            metrics,
            100.0,
            row2_y
        ),
        Some(2)
    );
    assert_eq!(
        hit_test_line(
            &file,
            DiffViewMode::SideBySide,
            area,
            0,
            metrics,
            600.0,
            row3_y
        ),
        Some(3)
    );
}
