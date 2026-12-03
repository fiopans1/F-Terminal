use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::process::git_command;

/// Branch and working-tree stats for a terminal pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitStatus {
    pub branch: String,
    pub additions: usize,
    pub deletions: usize,
}

/// Share one status calculation per worktree during a polling round.
/// Separate worktrees can still be inspected concurrently.
#[derive(Default)]
pub struct Poll {
    worktrees: Mutex<HashMap<PathBuf, Arc<OnceLock<GitStatus>>>>,
}

impl Poll {
    pub fn inspect(&self, start: &Path) -> Option<GitStatus> {
        let start = if start.is_file() {
            start.parent().unwrap_or(start)
        } else {
            start
        };
        let root = repo_root(start)?;
        let status = match self.worktrees.lock() {
            Ok(mut worktrees) => Arc::clone(worktrees.entry(root.clone()).or_default()),
            // A poisoned cache must not make an otherwise valid repository
            // look like a non-repository to the footer.
            Err(_) => return Some(inspect_root(&root)),
        };
        Some(status.get_or_init(|| inspect_root(&root)).clone())
    }
}

fn inspect_root(root: &Path) -> GitStatus {
    let branch = branch_name(root).unwrap_or_else(|| "HEAD".to_owned());

    let numstat = run_git(root, &["diff", "--numstat", "HEAD", "--"])
        .or_else(|| {
            // An unborn branch needs an empty tree in the repository's hash
            // format. Resolve it only if the usual diff cannot use HEAD.
            if crate::git::head_exists(root) {
                return None;
            }
            let base = crate::git::empty_tree(root).ok()?;
            run_git(root, &["diff", "--numstat", &base, "--"])
        })
        .unwrap_or_default();
    let (additions, deletions) = sum_numstat(&numstat);

    GitStatus {
        branch,
        additions,
        deletions,
    }
}

fn repo_root(start: &Path) -> Option<PathBuf> {
    let mut directory = start;
    loop {
        if directory.join(".git").exists() || is_bare_repository(directory) {
            return Some(directory.to_path_buf());
        }
        directory = directory.parent()?;
    }
}

fn is_bare_repository(directory: &Path) -> bool {
    directory.join("HEAD").is_file()
        && directory.join("config").is_file()
        && directory.join("objects").is_dir()
        && directory.join("refs").is_dir()
}

fn branch_name(root: &Path) -> Option<String> {
    let git_directory = git_directory(root)?;
    let head = fs::read_to_string(git_directory.join("HEAD")).ok()?;
    let head = head.trim();

    if let Some(reference) = head.strip_prefix("ref: ") {
        let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
        return (!branch.is_empty()).then(|| branch.to_owned());
    }

    let short: String = head.chars().take(7).collect();
    (!short.is_empty()).then_some(short)
}

fn git_directory(root: &Path) -> Option<PathBuf> {
    let dotgit = root.join(".git");

    if dotgit.is_dir() {
        return Some(dotgit);
    }

    if dotgit.is_file() {
        let text = fs::read_to_string(&dotgit).ok()?;
        let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
        let path = PathBuf::from(target);
        return Some(if path.is_absolute() {
            path
        } else {
            root.join(path)
        });
    }

    is_bare_repository(root).then(|| root.to_path_buf())
}

fn sum_numstat(text: &str) -> (usize, usize) {
    let mut additions = 0usize;
    let mut deletions = 0usize;

    for line in text.lines() {
        let mut fields = line.split('\t');
        let Some(add) = fields.next() else {
            continue;
        };
        let Some(del) = fields.next() else {
            continue;
        };
        additions += add.parse::<usize>().unwrap_or(0);
        deletions += del.parse::<usize>().unwrap_or(0);
    }

    (additions, deletions)
}

fn run_git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = git_command()
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_PAGER", "cat")
        .env("LC_ALL", "C")
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
#[path = "tests/git_status.rs"]
mod tests;
