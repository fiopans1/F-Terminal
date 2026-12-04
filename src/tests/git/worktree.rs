use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn init_temp_repo(prefix: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-wt-{prefix}-{}-{unique}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    command::run(&dir, &["init", "-q", "-b", "main"]).unwrap();
    command::run(&dir, &["config", "user.name", "Test"]).unwrap();
    command::run(&dir, &["config", "user.email", "test@example.com"]).unwrap();
    command::run(&dir, &["config", "core.autocrlf", "false"]).unwrap();
    fs::write(dir.join("README.md"), "hello\n").unwrap();
    command::run(&dir, &["add", "."]).unwrap();
    command::run(&dir, &["commit", "-qm", "initial"]).unwrap();
    dir
}

#[test]
fn sanitize_slug_normalizes_and_falls_back() {
    assert_eq!(sanitize_slug("Fix Auth Bug #42!"), "fix-auth-bug-42");
    assert_eq!(sanitize_slug("   ---   "), "task");
    assert_eq!(sanitize_slug("feat/worktrees"), "feat-worktrees");
}

#[test]
fn parse_porcelain_handles_multiple_worktrees() {
    let raw = "\
worktree /tmp/repo
HEAD 1111111111111111111111111111111111111111
branch refs/heads/main

worktree /tmp/wt/fix-bug
HEAD 2222222222222222222222222222222222222222
branch refs/heads/agent/fix-bug
locked
";
    let entries = parse_porcelain(raw);
    assert_eq!(entries.len(), 2);
    assert!(entries[0].is_main);
    assert_eq!(entries[0].branch.as_deref(), Some("main"));
    assert!(!entries[1].is_main);
    assert_eq!(entries[1].branch.as_deref(), Some("agent/fix-bug"));
    assert!(entries[1].locked);
}

#[test]
fn create_list_merge_and_remove_worktree_lifecycle() {
    let repo = init_temp_repo("lifecycle");
    let wt_base = repo.parent().unwrap().join(format!(
        "{}-wt-base",
        repo.file_name().unwrap().to_string_lossy()
    ));

    let target = worktree_path_for(&wt_base, &repo, "Add Feature");
    let info = create(&repo, &target, "agent/add-feature", "main").unwrap();
    assert_eq!(info.branch.as_deref(), Some("agent/add-feature"));
    assert!(target.join("README.md").exists());

    // Calling worktree_path_for again should avoid collision.
    let second_target = worktree_path_for(&wt_base, &repo, "Add Feature");
    assert_ne!(second_target, target);
    assert!(
        second_target
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-2")
    );

    // Commit a change in the worktree and merge it back via squash.
    fs::write(target.join("feature.txt"), "new feature\n").unwrap();
    command::run(&target, &["add", "feature.txt"]).unwrap();
    command::run(&target, &["commit", "-qm", "add feature"]).unwrap();

    let listed = list(&repo).unwrap();
    assert_eq!(listed.len(), 2);

    let msg = merge_into_base(
        &repo,
        "main",
        "agent/add-feature",
        Some(&target),
        MergeStrategy::Squash,
    )
    .unwrap();
    assert!(msg.contains("Squash-merged"));
    assert_eq!(
        fs::read_to_string(repo.join("feature.txt")).unwrap(),
        "new feature\n"
    );

    remove(&repo, &target, true, Some("agent/add-feature")).unwrap();
    assert!(!target.exists());
    assert_eq!(list(&repo).unwrap().len(), 1);

    let _ = fs::remove_dir_all(&wt_base);
    let _ = fs::remove_dir_all(&repo);
}
