use super::*;
use crate::editor::Editor;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static GIT_GUTTER_TMP: AtomicUsize = AtomicUsize::new(0);

fn s(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|l| (*l).to_owned()).collect()
}

fn temp_dir(tag: &str) -> PathBuf {
    let id = GIT_GUTTER_TMP.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-git-gutter-{tag}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&dir);
    dir
}

#[test]
fn diff_lines_marks_added_modified_and_deleted() {
    let old = s(&["a", "b", "c", "d", "e"]);
    let new = s(&["a", "B_MOD", "d", "e", "f_NEW"]);
    let diff = diff_lines_for_gutter(&old, &new);

    assert_eq!(diff.marks.get(&0), None);
    assert_eq!(diff.marks.get(&1), Some(&GutterMark::Modified));
    assert_eq!(diff.marks.get(&4), Some(&GutterMark::Added));
    assert!(!diff.hunks.is_empty());

    // Pure deletion between "a" and "c"
    let old2 = s(&["a", "gone1", "gone2", "c"]);
    let new2 = s(&["a", "c"]);
    let diff2 = diff_lines_for_gutter(&old2, &new2);
    assert_eq!(diff2.marks.get(&1), Some(&GutterMark::DeletedAbove));
}

#[test]
fn revert_hunk_restores_original_lines_with_atomic_undo() {
    let dir = temp_dir("revert");
    let file = dir.join("sample.txt");
    fs::write(&file, "one\nTWO_EDITED\nthree\nfour_added\n").expect("write");

    let old = s(&["one", "two", "three"]);
    let mut editor = Editor::open(&file).expect("open editor");
    let diff = diff_lines_for_gutter(&old, &editor.lines);

    assert!(revert_hunk_at_row(&mut editor, &diff, 1));
    assert_eq!(editor.lines[1], "two");
    assert!(editor.can_undo());

    // Single undo reverts the whole hunk restoration
    assert!(editor.undo());
    assert_eq!(editor.lines[1], "TWO_EDITED");
}

#[test]
fn compute_git_gutter_reads_head_from_real_repo() {
    let dir = temp_dir("repo");
    let run_git = |args: &[&str]| {
        crate::git::command::run(&dir, args).expect("git exec");
    };

    run_git(&["init"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test User"]);

    let file = dir.join("main.rs");
    fs::write(&file, "fn main() {\n    println!(\"hi\");\n}\n").expect("write");
    run_git(&["add", "main.rs"]);
    run_git(&["commit", "-m", "initial"]);

    let edited = s(&[
        "fn main() {",
        "    println!(\"hello\");",
        "}",
        "fn helper() {}",
        "",
    ]);
    let diff = compute_git_gutter(&dir, &file, &edited);
    assert_eq!(diff.marks.get(&1), Some(&GutterMark::Modified));
    assert_eq!(diff.marks.get(&3), Some(&GutterMark::Added));
}
