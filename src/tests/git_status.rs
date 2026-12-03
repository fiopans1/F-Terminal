use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn scratch_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "f-terminal-git-status-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(repo: &Path, args: &[&str]) {
    crate::git::command::run(repo, args).unwrap();
}

fn init_repository(repo: &Path) {
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "F-Terminal Test"]);
    git(repo, &["config", "user.email", "test@example.com"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    fs::write(repo.join("tracked.txt"), "first\n").unwrap();
    git(repo, &["add", "tracked.txt"]);
    git(repo, &["commit", "-qm", "Initial commit"]);
}

#[test]
fn sums_numstat_and_ignores_binary_files() {
    let text = "10\t2\tsrc/a.rs\n3\t0\tsrc/b.rs\n-\t-\timage.png\n";
    assert_eq!(sum_numstat(text), (13, 2));
}

#[test]
fn empty_numstat_is_zero() {
    assert_eq!(sum_numstat(""), (0, 0));
}

#[test]
fn finds_repository_root_and_branch_from_disk() {
    let root = scratch_dir();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(
        root.join(".git").join("HEAD"),
        "ref: refs/heads/feature/x\n",
    )
    .unwrap();

    let nested = root.join("src").join("nested");
    fs::create_dir_all(&nested).unwrap();

    assert_eq!(repo_root(&nested), Some(root.clone()));
    assert_eq!(branch_name(&root).as_deref(), Some("feature/x"));

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn reads_linked_worktree_git_directory() {
    let root = scratch_dir();
    let linked_git = root.join("worktree-git-data");
    fs::create_dir_all(&linked_git).unwrap();
    fs::write(linked_git.join("HEAD"), "ref: refs/heads/work\n").unwrap();
    fs::write(
        root.join(".git"),
        format!("gitdir: {}\n", linked_git.display()),
    )
    .unwrap();

    assert_eq!(git_directory(&root), Some(linked_git.clone()));
    assert_eq!(branch_name(&root).as_deref(), Some("work"));

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn detached_head_uses_short_hash() {
    let root = scratch_dir();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(
        root.join(".git").join("HEAD"),
        "0123456789abcdef0123456789abcdef01234567\n",
    )
    .unwrap();

    assert_eq!(branch_name(&root).as_deref(), Some("0123456"));

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn shares_status_across_sibling_directories_for_one_poll() {
    let root = scratch_dir();
    init_repository(&root);
    let first = root.join("first");
    let second = root.join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();

    let poll = Poll::default();
    let initial = poll.inspect(&first).unwrap();
    assert_eq!(initial.additions, 0);

    fs::write(root.join("tracked.txt"), "first\nsecond\n").unwrap();
    assert_eq!(poll.inspect(&second), Some(initial));
    assert_eq!(Poll::default().inspect(&second).unwrap().additions, 1);

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn linked_worktrees_have_distinct_status_in_the_same_poll() {
    let scratch = scratch_dir();
    let root = scratch.join("repo");
    let linked = scratch.join("linked");
    fs::create_dir(&root).unwrap();
    init_repository(&root);
    git(
        &root,
        &["worktree", "add", "-qb", "linked", linked.to_str().unwrap()],
    );
    fs::write(linked.join("tracked.txt"), "first\nsecond\n").unwrap();

    let poll = Poll::default();
    let main = poll.inspect(&root).unwrap();
    let linked_status = poll.inspect(&linked).unwrap();
    assert_eq!((main.branch.as_str(), main.additions), ("main", 0));
    assert_eq!(
        (linked_status.branch.as_str(), linked_status.additions),
        ("linked", 1)
    );

    fs::remove_dir_all(scratch).unwrap();
}

#[test]
fn reports_staged_changes_before_the_first_commit() {
    let root = scratch_dir();
    git(&root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("staged.txt"), "first\nsecond\n").unwrap();
    git(&root, &["add", "staged.txt"]);

    let status = Poll::default().inspect(&root).unwrap();
    assert_eq!(
        (status.branch.as_str(), status.additions, status.deletions),
        ("main", 2, 0)
    );

    fs::remove_dir_all(root).unwrap();
}
