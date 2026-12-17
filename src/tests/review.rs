use super::*;

#[test]
fn parses_a_unified_diff() {
    let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
index 123..456 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@ fn main() {
 fn main() {
-    old();
+    new();
+    extra();
 }
";
    let detail = parse_diff(
        diff,
        ReviewSummary {
            title: "test".into(),
            subtitle: String::new(),
            kind: ReviewKind::Working,
        },
    );

    assert_eq!(detail.additions, 2);
    assert_eq!(detail.deletions, 1);
    assert_eq!(detail.files.len(), 1);
    assert_eq!(detail.files[0].path, "src/lib.rs");
    assert_eq!(detail.files[0].status, FileStatus::Modified);
    assert!(
        detail.files[0]
            .lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Hunk)
    );

    let add = detail.files[0]
        .lines
        .iter()
        .find(|line| line.kind == DiffLineKind::Add)
        .unwrap();
    assert_eq!(add.new, Some(2));

    let remove = detail.files[0]
        .lines
        .iter()
        .find(|line| line.kind == DiffLineKind::Remove)
        .unwrap();
    assert_eq!(remove.old, Some(2));
}

#[test]
fn parses_quoted_paths_with_spaces_without_metadata() {
    let diff = "\
diff --git \"a/foo bar.txt\" \"b/foo bar.txt\"
--- \"a/foo bar.txt\"
+++ \"b/foo bar.txt\"
@@ -1 +1 @@
-old
+new
";
    let detail = parse_diff(
        diff,
        ReviewSummary {
            title: "test".into(),
            subtitle: String::new(),
            kind: ReviewKind::Working,
        },
    );

    assert_eq!(detail.files.len(), 1);
    assert_eq!(detail.files[0].path, "foo bar.txt");
    assert_eq!(detail.files[0].old_path, None);
    assert_eq!(detail.files[0].status, FileStatus::Modified);
}

#[test]
fn rename_revert_paths_include_both_names() {
    let file = FileDiff {
        path: "new.rs".to_owned(),
        old_path: Some("old.rs".to_owned()),
        status: FileStatus::Renamed,
        additions: 0,
        deletions: 0,
        binary: false,
        untracked: false,
        headers: Vec::new(),
        truncated: false,
        lines: Vec::new(),
        highlight: None,
    };
    assert_eq!(file.revert_paths(), vec!["new.rs", "old.rs"]);
}

#[test]
fn marks_untracked_files_in_working_diffs() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("f-terminal-review-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q"]).unwrap();
    git(&dir, &["config", "user.name", "Test"]).unwrap();
    git(&dir, &["config", "user.email", "test@example.com"]).unwrap();
    std::fs::write(dir.join("tracked.txt"), "base\n").unwrap();
    git(&dir, &["add", "."]).unwrap();
    git(&dir, &["commit", "-qm", "base"]).unwrap();
    std::fs::write(dir.join("untracked.txt"), "new\n").unwrap();

    let summary = ReviewSummary {
        title: "Local changes".to_owned(),
        subtitle: String::new(),
        kind: ReviewKind::Working,
    };
    let detail = load_detail(&dir, &summary, &Default::default()).unwrap();
    let untracked = detail
        .files
        .iter()
        .find(|file| file.path == "untracked.txt")
        .expect("untracked file in diff");
    assert!(untracked.untracked);
    assert_eq!(untracked.status, FileStatus::Added);
    assert!(
        detail
            .files
            .iter()
            .filter(|file| file.path != "untracked.txt")
            .all(|file| !file.untracked)
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn working_diff_includes_staged_files_before_the_first_commit() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-review-unborn-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q"]).unwrap();
    git(&dir, &["config", "diff.mnemonicPrefix", "true"]).unwrap();
    std::fs::write(dir.join("staged.txt"), "staged\n").unwrap();
    git(&dir, &["add", "staged.txt"]).unwrap();
    std::fs::write(dir.join("staged.txt"), "edited after staging\n").unwrap();
    let summary = ReviewSummary {
        title: "Local changes".to_owned(),
        subtitle: String::new(),
        kind: ReviewKind::Working,
    };

    let detail = load_detail(&dir, &summary, &Default::default()).unwrap();

    assert_eq!(detail.files.len(), 1);
    let file = &detail.files[0];
    assert_eq!(file.path, "staged.txt");
    assert_eq!(file.status, FileStatus::Added);
    assert!(!file.untracked);
    assert!(
        file.lines
            .iter()
            .any(|line| line.text == "edited after staging")
    );
    std::fs::remove_dir_all(dir).unwrap();
}

fn scratch_repo(name: &str) -> std::path::PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-review-{name}-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q"]).unwrap();
    git(&dir, &["config", "user.name", "Test"]).unwrap();
    git(&dir, &["config", "user.email", "test@example.com"]).unwrap();
    dir
}

#[test]
fn working_diff_keeps_exact_paths_with_spaces_and_b_prefixes() {
    let dir = scratch_repo("paths");
    std::fs::create_dir_all(dir.join("b")).unwrap();
    std::fs::write(dir.join("b/note.txt"), "base\n").unwrap();
    std::fs::write(dir.join("a b.txt"), "base\n").unwrap();
    git(&dir, &["add", "."]).unwrap();
    git(&dir, &["commit", "-qm", "base"]).unwrap();
    std::fs::write(dir.join("b/note.txt"), "changed\n").unwrap();
    std::fs::write(dir.join("a b.txt"), "changed\n").unwrap();
    std::fs::write(dir.join("new file.txt"), "new\n").unwrap();

    let summary = ReviewSummary {
        title: "Local changes".to_owned(),
        subtitle: String::new(),
        kind: ReviewKind::Working,
    };
    let detail = load_detail(&dir, &summary, &Default::default()).unwrap();
    let paths: Vec<&str> = detail.files.iter().map(|file| file.path.as_str()).collect();

    assert!(paths.contains(&"b/note.txt"), "{paths:?}");
    assert!(paths.contains(&"a b.txt"), "{paths:?}");
    assert!(paths.contains(&"new file.txt"), "{paths:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn commit_diff_keeps_renamed_paths_with_spaces() {
    let dir = scratch_repo("rename");
    std::fs::write(dir.join("old name.txt"), "base\n").unwrap();
    git(&dir, &["add", "."]).unwrap();
    git(&dir, &["commit", "-qm", "base"]).unwrap();
    git(&dir, &["mv", "old name.txt", "new name.txt"]).unwrap();
    git(&dir, &["commit", "-qm", "rename"]).unwrap();
    let hash = git(&dir, &["rev-parse", "HEAD"]).unwrap();
    let summary = ReviewSummary {
        title: "Rename".to_owned(),
        subtitle: String::new(),
        kind: ReviewKind::Commit {
            hash: hash.trim().to_owned(),
        },
    };

    let detail = load_detail(&dir, &summary, &Default::default()).unwrap();

    assert_eq!(detail.files.len(), 1);
    assert_eq!(detail.files[0].path, "new name.txt");
    assert_eq!(detail.files[0].old_path.as_deref(), Some("old name.txt"));
    assert_eq!(detail.files[0].status, FileStatus::Renamed);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unborn_review_stats_compare_against_the_empty_tree() {
    let dir = scratch_repo("stats");
    std::fs::write(dir.join("staged.txt"), "staged\n").unwrap();
    git(&dir, &["add", "staged.txt"]).unwrap();

    let reviews = load_reviews(&dir).unwrap();

    let working = reviews
        .iter()
        .find(|review| review.kind == ReviewKind::Working)
        .expect("working review");
    assert!(
        working.subtitle.contains("file changed"),
        "{}",
        working.subtitle
    );
    assert!(!working.subtitle.contains("uncommitted changes"));
    std::fs::remove_dir_all(dir).unwrap();
}
