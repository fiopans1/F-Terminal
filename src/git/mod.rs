pub mod command;
pub mod history;
pub mod ops;
pub mod patch;
pub mod refs;
pub mod status;
pub mod worktree;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

pub use history::{CommitInfo, HistorySnapshot};
pub use refs::RefsSnapshot;
pub use status::{ChangeKind, StatusEntry, StatusSnapshot};

/// Everything the Git window needs for an initial render.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub repo: PathBuf,
    pub status: StatusSnapshot,
    pub refs: RefsSnapshot,
    pub history: HistorySnapshot,
}

pub fn load_snapshot(start: &Path) -> Result<Snapshot> {
    let repo = repository_root(start)?;
    let status = status::load(&repo)?;
    let refs = refs::load(&repo)?;
    let history = history::load(&repo, 300).unwrap_or_else(|error| {
        log::warn!("failed to load git history: {error:#}");
        HistorySnapshot::default()
    });

    Ok(Snapshot {
        repo,
        status,
        refs,
        history,
    })
}

/// Whether the repository has a commit at `HEAD`. An unborn branch (a fresh
/// `git init`) has no HEAD commit even though `git rev-parse` still knows the
/// symbolic branch name.
pub fn head_exists(repo: &Path) -> bool {
    command::run(repo, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).is_ok()
}

/// Ask Git for the empty tree ID in the repository's object format. Works for
/// both SHA-1 and SHA-256 repositories.
pub fn empty_tree(repo: &Path) -> Result<String> {
    let output = command::run_with_stdin(repo, &["hash-object", "-t", "tree", "--stdin"], "")?;
    let tree = output.stdout.trim();
    if tree.is_empty() {
        bail!("Git did not return an empty tree ID");
    }
    Ok(tree.to_owned())
}

/// Base commit used for a working-tree diff. An unborn branch is compared
/// against the empty tree so staged and unstaged files are both visible.
pub fn working_diff_base(repo: &Path) -> Result<String> {
    if head_exists(repo) {
        Ok("HEAD".to_owned())
    } else {
        empty_tree(repo)
    }
}

pub fn repository_root(start: &Path) -> Result<PathBuf> {
    let start = if start.is_file() {
        start.parent().unwrap_or(start)
    } else {
        start
    };

    let output = command::run(start, &["rev-parse", "--show-toplevel"])
        .with_context(|| format!("could not inspect {}", start.display()))?;
    let root = output.stdout.trim();
    if root.is_empty() {
        bail!("not a Git repository: {}", start.display());
    }
    Ok(PathBuf::from(root))
}
