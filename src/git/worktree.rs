use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::git::command;

/// Metadata for one Git worktree returned by `git worktree list --porcelain`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub is_main: bool,
    pub locked: bool,
    pub prunable: bool,
}

/// Strategy used when integrating a task worktree branch back into its base branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeStrategy {
    Merge,
    Squash,
    Rebase,
}

impl MergeStrategy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Merge => "Merge",
            Self::Squash => "Squash",
            Self::Rebase => "Rebase & FF",
        }
    }
}

/// Default root directory where F-Terminal stores managed agent worktrees.
pub fn default_base_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(base) = std::env::var_os("LOCALAPPDATA") {
            return Some(PathBuf::from(base).join("f-terminal").join("worktrees"));
        }
        std::env::var_os("APPDATA")
            .map(|base| PathBuf::from(base).join("f-terminal").join("worktrees"))
    }

    #[cfg(not(windows))]
    {
        if let Some(base) = std::env::var_os("XDG_DATA_HOME")
            && !base.is_empty()
        {
            return Some(PathBuf::from(base).join("f-terminal").join("worktrees"));
        }
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("f-terminal")
                .join("worktrees")
        })
    }
}

/// Turn arbitrary text into a filesystem- and branch-safe ASCII slug.
pub fn sanitize_slug(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(48));
    let mut prev_dash = false;
    for ch in input.chars() {
        if out.len() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "task".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Deterministic short folder name for a repository root (`<name>-<hash8>`).
pub fn repo_dir_name(repo_root: &Path) -> String {
    let name = repo_root
        .file_name()
        .and_then(|value| value.to_str())
        .map(sanitize_slug)
        .unwrap_or_else(|| "repo".to_owned());
    let normalized = repo_root.to_string_lossy();
    let hash = fnv1a_32(normalized.as_bytes());
    format!("{name}-{hash:08x}")
}

/// Compute a unique target directory for a new worktree under `base_dir`.
pub fn worktree_path_for(base_dir: &Path, repo_root: &Path, task_slug: &str) -> PathBuf {
    let repo_dir = base_dir.join(repo_dir_name(repo_root));
    let slug = sanitize_slug(task_slug);
    let candidate = repo_dir.join(&slug);
    if !candidate.exists() {
        return candidate;
    }
    for index in 2..10_000 {
        let numbered = repo_dir.join(format!("{slug}-{index}"));
        if !numbered.exists() {
            return numbered;
        }
    }
    repo_dir.join(format!("{slug}-new"))
}

/// Return the currently checked-out branch name, or `"HEAD"` if detached.
pub fn current_branch(repo: &Path) -> Result<String> {
    if let Ok(output) = command::run(repo, &["symbolic-ref", "--short", "HEAD"]) {
        let name = output.stdout.trim();
        if !name.is_empty() {
            return Ok(name.to_owned());
        }
    }
    let output = command::run(repo, &["rev-parse", "--short", "HEAD"])?;
    let rev = output.stdout.trim();
    if rev.is_empty() {
        bail!("could not determine current branch or HEAD")
    }
    Ok(rev.to_owned())
}

/// List all Git worktrees registered for `repo`.
pub fn list(repo: &Path) -> Result<Vec<WorktreeInfo>> {
    let output = command::run(repo, &["worktree", "list", "--porcelain"])?;
    Ok(parse_porcelain(&output.stdout))
}

/// Parse `git worktree list --porcelain` output into structured entries.
pub fn parse_porcelain(output: &str) -> Vec<WorktreeInfo> {
    let mut entries = Vec::new();
    let mut current: Option<WorktreeInfo> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            current = Some(WorktreeInfo {
                path: PathBuf::from(path),
                head: None,
                branch: None,
                is_main: entries.is_empty(),
                locked: false,
                prunable: false,
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if let Some(head) = line.strip_prefix("HEAD ") {
            entry.head = Some(head.to_owned());
        } else if let Some(branch) = line.strip_prefix("branch ") {
            let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
            entry.branch = Some(short.to_owned());
        } else if line == "locked" || line.starts_with("locked ") {
            entry.locked = true;
        } else if line == "prunable" || line.starts_with("prunable ") {
            entry.prunable = true;
        }
    }

    if let Some(entry) = current {
        entries.push(entry);
    }
    entries
}

/// Create an isolated Git worktree at `target` on `branch` based on `base_ref`.
///
/// If `branch` already exists locally, attaches it directly; otherwise creates
/// a new branch from `base_ref`.
pub fn create(repo: &Path, target: &Path, branch: &str, base_ref: &str) -> Result<WorktreeInfo> {
    let branch = branch.trim();
    if branch.is_empty() {
        bail!("worktree branch name cannot be empty");
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "could not create worktree parent directory {}",
                parent.display()
            )
        })?;
    }

    let target_str = target
        .to_str()
        .context("worktree path is not valid UTF-8")?;

    let branch_exists = command::run(
        repo,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_ok();

    if branch_exists {
        command::run(repo, &["worktree", "add", target_str, branch])?;
    } else {
        let base = base_ref.trim();
        let base = if base.is_empty() { "HEAD" } else { base };
        command::run(repo, &["worktree", "add", "-b", branch, target_str, base])?;
    }

    let target_canon = fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let listed = list(repo)?;
    if let Some(found) = listed.into_iter().find(|entry| {
        fs::canonicalize(&entry.path).unwrap_or_else(|_| entry.path.clone()) == target_canon
    }) {
        return Ok(found);
    }

    Ok(WorktreeInfo {
        path: target.to_path_buf(),
        head: None,
        branch: Some(branch.to_owned()),
        is_main: false,
        locked: false,
        prunable: false,
    })
}

/// Remove a worktree directory, prune stale metadata, and optionally delete its branch.
pub fn remove(
    repo: &Path,
    worktree_path: &Path,
    force: bool,
    delete_branch: Option<&str>,
) -> Result<()> {
    let path_str = worktree_path
        .to_str()
        .context("worktree path is not valid UTF-8")?;

    if worktree_path.exists() {
        let args: Vec<&str> = if force {
            vec!["worktree", "remove", "--force", path_str]
        } else {
            vec!["worktree", "remove", path_str]
        };
        command::run(repo, &args)?;
    }
    let _ = command::run(repo, &["worktree", "prune"]);

    if let Some(branch) = delete_branch
        && !branch.trim().is_empty()
    {
        let flag = if force { "-D" } else { "-d" };
        let _ = command::run(repo, &["branch", flag, branch.trim()]);
    }

    Ok(())
}

/// Merge `task_branch` back into `base_branch` in `repo_root`.
pub fn merge_into_base(
    repo_root: &Path,
    base_branch: &str,
    task_branch: &str,
    worktree_path: Option<&Path>,
    strategy: MergeStrategy,
) -> Result<String> {
    let status = command::run(repo_root, &["status", "--porcelain"])?;
    if !status.stdout.trim().is_empty() {
        bail!("cannot merge into {base_branch}: main repository has uncommitted changes");
    }

    let current = current_branch(repo_root).unwrap_or_default();
    if current != base_branch && command::run(repo_root, &["switch", base_branch]).is_err() {
        command::run(repo_root, &["checkout", base_branch])?;
    }

    match strategy {
        MergeStrategy::Merge => {
            command::run(repo_root, &["merge", "--no-edit", task_branch])?;
            Ok(format!("Merged {task_branch} into {base_branch}"))
        }
        MergeStrategy::Squash => {
            command::run(repo_root, &["merge", "--squash", task_branch])?;
            let msg = format!("Merge branch '{task_branch}' (squashed)");
            command::run_with_stdin(repo_root, &["commit", "-F", "-"], &msg)?;
            Ok(format!("Squash-merged {task_branch} into {base_branch}"))
        }
        MergeStrategy::Rebase => {
            if let Some(wt) = worktree_path
                && wt.exists()
            {
                command::run(wt, &["rebase", base_branch])?;
            }
            command::run(repo_root, &["merge", "--ff-only", task_branch])?;
            Ok(format!(
                "Rebased and fast-forwarded {task_branch} into {base_branch}"
            ))
        }
    }
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

#[cfg(test)]
#[path = "../tests/git/worktree.rs"]
mod tests;
