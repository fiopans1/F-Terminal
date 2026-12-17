use std::collections::HashSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::git::command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Stage {
        paths: Vec<String>,
    },
    StageAll,
    StageHunk {
        patch: String,
    },
    Unstage {
        paths: Vec<String>,
    },
    UnstageAll,
    UnstageHunk {
        patch: String,
    },
    Discard {
        paths: Vec<String>,
        untracked: bool,
    },
    DiscardHunk {
        patch: String,
    },
    RevertFile {
        paths: Vec<String>,
        untracked: bool,
    },
    Commit {
        message: String,
        amend: bool,
    },
    Checkout {
        branch: String,
        track: bool,
        local: String,
    },
    CreateBranch {
        name: String,
        checkout: bool,
    },
    DeleteBranch {
        name: String,
        force: bool,
    },
    Fetch,
    Pull,
    Push {
        branch: String,
        set_upstream: bool,
    },
    StashSave {
        message: String,
        include_untracked: bool,
    },
    StashPop {
        index: usize,
    },
    StashDrop {
        index: usize,
    },
    Merge {
        branch: String,
    },
    AbortMerge,
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Stage { .. } | Self::StageAll | Self::StageHunk { .. } => "Staging",
            Self::Unstage { .. } | Self::UnstageAll | Self::UnstageHunk { .. } => "Unstaging",
            Self::Discard { .. } | Self::DiscardHunk { .. } => "Discarding",
            Self::RevertFile { .. } => "Reverting",
            Self::Commit { .. } => "Committing",
            Self::Checkout { .. } => "Switching branches",
            Self::CreateBranch { .. } => "Creating branch",
            Self::DeleteBranch { .. } => "Deleting branch",
            Self::Fetch => "Fetching",
            Self::Pull => "Pulling",
            Self::Push { .. } => "Pushing",
            Self::StashSave { .. } => "Saving stash",
            Self::StashPop { .. } => "Applying stash",
            Self::StashDrop { .. } => "Dropping stash",
            Self::Merge { .. } => "Merging",
            Self::AbortMerge => "Aborting merge",
        }
    }
}

pub fn apply(repo: &Path, action: &Action) -> Result<String> {
    match action {
        Action::Stage { paths } => {
            if paths.is_empty() {
                command::run(repo, &["add", "-A"])?;
                return Ok("All changes staged".to_owned());
            }
            command::run_args(repo, &path_args(&["add", "--"], paths))?;
            Ok(format!("Staged: {}", files(paths.len())))
        }
        Action::StageAll => {
            command::run(repo, &["add", "-A"])?;
            Ok("All changes staged".to_owned())
        }
        Action::StageHunk { patch } => {
            command::run_with_stdin(
                repo,
                &["apply", "--cached", "--whitespace=nowarn", "-"],
                patch,
            )?;
            Ok("Hunk staged".to_owned())
        }
        Action::Unstage { paths } => {
            if paths.is_empty() {
                return Action::UnstageAll.apply_result(repo);
            }
            if command::run_args(repo, &path_args(&["restore", "--staged", "--"], paths)).is_err() {
                command::run_args(repo, &path_args(&["reset", "HEAD", "--"], paths))?;
            }
            Ok(format!("Unstaged: {}", files(paths.len())))
        }
        Action::UnstageAll => {
            if command::run(repo, &["restore", "--staged", "."]).is_err()
                && command::run(repo, &["reset", "HEAD", "--", "."]).is_err()
            {
                command::run(repo, &["rm", "-r", "--cached", "--", "."])?;
            }
            Ok("All changes unstaged".to_owned())
        }
        Action::UnstageHunk { patch } => {
            command::run_with_stdin(
                repo,
                &["apply", "--cached", "--reverse", "--whitespace=nowarn", "-"],
                patch,
            )?;
            Ok("Hunk unstaged".to_owned())
        }
        Action::Discard { paths, untracked } => {
            if paths.is_empty() {
                bail!("no files selected to discard");
            }
            if *untracked {
                command::run_args(repo, &path_args(&["clean", "-fd", "--"], paths))?;
            } else {
                discard_worktree_changes(repo, paths)?;
            }
            Ok(format!("Discarded: {}", files(paths.len())))
        }
        Action::DiscardHunk { patch } => {
            command::run_with_stdin(
                repo,
                &["apply", "--reverse", "--whitespace=nowarn", "-"],
                patch,
            )?;
            Ok("Hunk discarded".to_owned())
        }
        Action::RevertFile { paths, untracked } => {
            if paths.is_empty() {
                bail!("no files selected to revert");
            }
            if *untracked {
                command::run_args(repo, &path_args(&["clean", "-fd", "--"], paths))?;
                Ok(format!("Deleted: {}", files(paths.len())))
            } else {
                revert_paths(repo, paths)?;
                Ok(format!("Reverted: {}", files(paths.len())))
            }
        }
        Action::Commit { message, amend } => {
            if message.trim().is_empty() {
                bail!("the commit message is empty");
            }
            let mut args = vec!["commit", "-F", "-"];
            if *amend {
                args.push("--amend");
            }
            let output = command::run_with_stdin(repo, &args, message)?;
            Ok(first_line(
                &output,
                if *amend {
                    "Commit amended"
                } else {
                    "Commit created"
                },
            ))
        }
        Action::Checkout {
            branch,
            track,
            local,
        } => {
            if *track {
                if command::run(repo, &["switch", "-c", local, "--track", branch]).is_err() {
                    command::run(repo, &["checkout", "-b", local, "--track", branch])?;
                }
            } else if command::run(repo, &["switch", branch]).is_err() {
                command::run(repo, &["checkout", branch])?;
            }
            Ok(format!("On branch {branch}"))
        }
        Action::CreateBranch { name, checkout } => {
            validate_branch(repo, name)?;
            if *checkout {
                if command::run(repo, &["switch", "-c", name]).is_err() {
                    command::run(repo, &["checkout", "-b", name])?;
                }
                Ok(format!("Branch {name} created and checked out"))
            } else {
                command::run(repo, &["branch", name])?;
                Ok(format!("Branch {name} created"))
            }
        }
        Action::DeleteBranch { name, force } => {
            let flag = if *force { "-D" } else { "-d" };
            command::run(repo, &["branch", flag, name])?;
            Ok(format!("Branch {name} deleted"))
        }
        Action::Fetch => {
            command::run(repo, &["fetch", "--all", "--prune"])?;
            Ok("Fetch complete".to_owned())
        }
        Action::Pull => {
            command::run(repo, &["pull", "--ff-only"])?;
            Ok("Pull complete".to_owned())
        }
        Action::Push {
            branch,
            set_upstream,
        } => {
            if *set_upstream {
                command::run(repo, &["push", "-u", "origin", branch])?;
                Ok(format!("Push complete · upstream origin/{branch}"))
            } else {
                command::run(repo, &["push"])?;
                Ok("Push complete".to_owned())
            }
        }
        Action::StashSave {
            message,
            include_untracked,
        } => {
            let mut args = vec!["stash".to_owned(), "push".to_owned()];
            if *include_untracked {
                args.push("-u".to_owned());
            }
            if !message.trim().is_empty() {
                args.push("-m".to_owned());
                args.push(message.trim().to_owned());
            }
            command::run_args(repo, &args)?;
            Ok("Stash saved".to_owned())
        }
        Action::StashPop { index } => {
            command::run(repo, &["stash", "pop", &format!("stash@{{{index}}}")])?;
            Ok("Stash applied".to_owned())
        }
        Action::StashDrop { index } => {
            command::run(repo, &["stash", "drop", &format!("stash@{{{index}}}")])?;
            Ok("Stash dropped".to_owned())
        }
        Action::Merge { branch } => {
            command::run(repo, &["merge", branch])?;
            Ok("Merge complete".to_owned())
        }
        Action::AbortMerge => {
            command::run(repo, &["merge", "--abort"])?;
            Ok("Merge aborted".to_owned())
        }
    }
}

impl Action {
    fn apply_result(self, repo: &Path) -> Result<String> {
        apply(repo, &self)
    }
}

fn path_args(prefix: &[&str], paths: &[String]) -> Vec<String> {
    let mut args = Vec::with_capacity(1 + prefix.len() + paths.len());
    args.push("--literal-pathspecs".to_owned());
    args.extend(prefix.iter().map(|value| (*value).to_owned()));
    args.extend(paths.iter().cloned());
    args
}

/// Intent-to-add entries have an empty blob in the index. Restoring one to
/// the worktree would truncate the user's file, so they need to be deleted
/// instead of restored.
fn intent_to_add_paths(repo: &Path, paths: &[String]) -> Result<HashSet<String>> {
    let args = path_args(
        &[
            "diff",
            "--cached",
            "--ita-visible-in-index",
            "--name-only",
            "-z",
            "--",
        ],
        paths,
    );
    let listed = command::run_args(repo, &args)?;
    let args = path_args(&["diff", "--cached", "--name-only", "-z", "--"], paths);
    let staged = command::run_args(repo, &args)?;

    let staged: HashSet<&str> = staged
        .stdout
        .split('\0')
        .filter(|path| !path.is_empty())
        .collect();
    Ok(listed
        .stdout
        .split('\0')
        .filter(|path| !path.is_empty() && !staged.contains(path))
        .map(str::to_owned)
        .collect())
}

fn remove_index_entries(repo: &Path, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    command::run_args(repo, &path_args(&["rm", "-f", "--cached", "--"], paths))?;
    Ok(())
}

fn remove_worktree_paths(repo: &Path, paths: &[String]) -> Result<()> {
    for path in paths {
        let full = repo.join(path);
        match fs::symlink_metadata(&full) {
            Ok(metadata) if metadata.is_dir() => {
                fs::remove_dir_all(&full)
                    .with_context(|| format!("failed to remove {}", full.display()))?;
            }
            Ok(_) => {
                fs::remove_file(&full)
                    .with_context(|| format!("failed to remove {}", full.display()))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("failed to inspect {}", full.display()));
            }
        }
    }
    Ok(())
}

fn discard_worktree_changes(repo: &Path, paths: &[String]) -> Result<()> {
    let intent_to_add = intent_to_add_paths(repo, paths)?;
    if !intent_to_add.is_empty() {
        let new_paths: Vec<String> = intent_to_add.iter().cloned().collect();
        remove_index_entries(repo, &new_paths)?;
        remove_worktree_paths(repo, &new_paths)?;
    }

    let restore: Vec<String> = paths
        .iter()
        .filter(|path| !intent_to_add.contains(*path))
        .cloned()
        .collect();
    if !restore.is_empty() {
        command::run_args(repo, &path_args(&["restore", "--worktree", "--"], &restore))?;
    }
    Ok(())
}

fn revert_paths(repo: &Path, paths: &[String]) -> Result<()> {
    let intent_to_add = intent_to_add_paths(repo, paths)?;
    if !intent_to_add.is_empty() {
        let new_paths: Vec<String> = intent_to_add.iter().cloned().collect();
        remove_index_entries(repo, &new_paths)?;
        remove_worktree_paths(repo, &new_paths)?;
    }

    let restore: Vec<String> = paths
        .iter()
        .filter(|path| !intent_to_add.contains(*path))
        .cloned()
        .collect();
    if restore.is_empty() {
        return Ok(());
    }

    if crate::git::head_exists(repo) {
        command::run_args(
            repo,
            &path_args(
                &["restore", "--source=HEAD", "--staged", "--worktree", "--"],
                &restore,
            ),
        )?;
    } else {
        // There is no commit to restore from. The selected paths were added
        // to the index, so remove them from both the index and the worktree.
        remove_index_entries(repo, &restore)?;
        remove_worktree_paths(repo, &restore)?;
    }
    Ok(())
}

fn validate_branch(repo: &Path, name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        bail!("the branch name is empty");
    }
    command::run(repo, &["check-ref-format", "--branch", name])?;
    Ok(())
}

fn files(count: usize) -> String {
    if count == 1 {
        "1 file".to_owned()
    } else {
        format!("{count} files")
    }
}

fn first_line(output: &command::Output, fallback: &str) -> String {
    output
        .stdout
        .lines()
        .chain(output.stderr.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(fallback)
        .to_owned()
}

#[cfg(test)]
#[path = "../tests/git/ops.rs"]
mod tests;
