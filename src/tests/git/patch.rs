use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::*;
use crate::git::command;
use crate::git::ops::{self, Action};
use crate::review::{load_staged_detail, load_unstaged_detail};

static NEXT_REPO_ID: AtomicU64 = AtomicU64::new(0);

fn temp_repo() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = NEXT_REPO_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-patch-test-{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    command::run(&dir, &["init", "-q"]).unwrap();
    command::run(&dir, &["config", "user.name", "Test"]).unwrap();
    command::run(&dir, &["config", "user.email", "test@example.com"]).unwrap();
    command::run(&dir, &["config", "core.autocrlf", "false"]).unwrap();
    dir
}

#[test]
fn stages_unstages_and_discards_individual_hunks() {
    let repo = temp_repo();
    let file = repo.join("sample.rs");
    let original = (1..=20)
        .map(|i| format!("let line_{i} = {i};"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&file, &original).unwrap();
    command::run(&repo, &["add", "sample.rs"]).unwrap();
    command::run(&repo, &["commit", "-q", "-m", "init"]).unwrap();

    // Modify line 2 and line 19 so Git emits two distinct hunks.
    let modified = original
        .replace("let line_2 = 2;", "let line_2 = 200;")
        .replace("let line_19 = 19;", "let line_19 = 1900;");
    fs::write(&file, &modified).unwrap();

    let unstaged = load_unstaged_detail(&repo).unwrap();
    assert_eq!(unstaged.files.len(), 1);
    let hunks = list_hunks(&unstaged.files[0]);
    assert_eq!(hunks.len(), 2);

    // Stage only hunk #0 (line 2).
    let patch0 = build_hunk_patch(&unstaged.files[0], 0).unwrap();
    ops::apply(&repo, &Action::StageHunk { patch: patch0 }).unwrap();

    // Index should have line_2 = 200, while worktree still has line_19 = 1900 unstaged.
    let staged = load_staged_detail(&repo).unwrap();
    assert_eq!(staged.files.len(), 1);
    assert_eq!(list_hunks(&staged.files[0]).len(), 1);
    assert!(staged.files[0].lines.iter().any(|l| l.text.contains("200")));
    assert!(
        !staged.files[0]
            .lines
            .iter()
            .any(|l| l.text.contains("1900"))
    );

    let remaining_unstaged = load_unstaged_detail(&repo).unwrap();
    assert_eq!(remaining_unstaged.files.len(), 1);
    assert_eq!(list_hunks(&remaining_unstaged.files[0]).len(), 1);
    assert!(
        remaining_unstaged.files[0]
            .lines
            .iter()
            .any(|l| l.text.contains("1900"))
    );

    // Discard the remaining unstaged hunk (line 19).
    let discard_patch = build_hunk_patch(&remaining_unstaged.files[0], 0).unwrap();
    ops::apply(
        &repo,
        &Action::DiscardHunk {
            patch: discard_patch,
        },
    )
    .unwrap();
    let after_discard = load_unstaged_detail(&repo).unwrap();
    assert!(after_discard.files.is_empty());

    // Unstage hunk #0 so working tree has line_2 = 200 unstaged and index is clean.
    let unstage_patch = build_hunk_patch(&staged.files[0], 0).unwrap();
    ops::apply(
        &repo,
        &Action::UnstageHunk {
            patch: unstage_patch,
        },
    )
    .unwrap();
    assert!(load_staged_detail(&repo).unwrap().files.is_empty());
    let final_unstaged = load_unstaged_detail(&repo).unwrap();
    assert_eq!(final_unstaged.files.len(), 1);
    assert!(
        final_unstaged.files[0]
            .lines
            .iter()
            .any(|l| l.text.contains("200"))
    );

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn preserves_crlf_and_missing_trailing_newline_in_hunk_patches() {
    let repo = temp_repo();
    let file = repo.join("win.txt");
    fs::write(&file, "one\r\ntwo\r\nthree").unwrap();
    command::run(&repo, &["add", "win.txt"]).unwrap();
    command::run(&repo, &["commit", "-q", "-m", "init crlf"]).unwrap();

    fs::write(&file, "one\r\nTWO\r\nthree").unwrap();
    let unstaged = load_unstaged_detail(&repo).unwrap();
    let patch = build_hunk_patch(&unstaged.files[0], 0).unwrap();
    assert!(patch.contains("TWO\r\n"));
    assert!(patch.contains("\\ No newline at end of file"));

    ops::apply(&repo, &Action::StageHunk { patch }).unwrap();
    assert!(load_unstaged_detail(&repo).unwrap().files.is_empty());
    assert_eq!(load_staged_detail(&repo).unwrap().files.len(), 1);

    let _ = fs::remove_dir_all(&repo);
}
