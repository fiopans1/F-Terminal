//! Safe file-explorer mutations (create, rename, duplicate, symlink-safe
//! delete, relative path formatting) shared by the main sidebar and Agent IDE.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

const MAX_COPY_ENTRIES: usize = 5_000;
const MAX_COPY_DEPTH: usize = 32;

/// Validate a single file or folder name (rejecting empty names, `.`, `..`,
/// and path separators).
pub fn validate_entry_name(name: &str) -> Result<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        bail!("name cannot be empty");
    }
    if trimmed == "." || trimmed == ".." {
        bail!("invalid name: {trimmed}");
    }
    if trimmed.contains(['/', '\\', '\0']) {
        bail!("name cannot contain path separators");
    }
    Ok(trimmed)
}

/// Create a new empty file or directory inside `parent`.
pub fn create_entry(parent: &Path, name: &str, is_dir: bool) -> Result<PathBuf> {
    let name = validate_entry_name(name)?;
    let target = parent.join(name);
    if fs::symlink_metadata(&target).is_ok() {
        bail!("{} already exists", target.display());
    }
    if is_dir {
        fs::create_dir(&target)
            .with_context(|| format!("failed to create folder {}", target.display()))?;
    } else {
        fs::write(&target, "")
            .with_context(|| format!("failed to create file {}", target.display()))?;
    }
    Ok(target)
}

/// Rename a file or directory to `new_name` within its parent directory.
/// Supports case-only renames on case-insensitive filesystems (Windows/macOS)
/// while still rejecting collisions with distinct existing entries.
pub fn rename_entry(path: &Path, new_name: &str) -> Result<PathBuf> {
    let new_name = validate_entry_name(new_name)?;
    let Some(parent) = path.parent() else {
        bail!("cannot rename root path");
    };
    let old_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if old_name == new_name {
        return Ok(path.to_path_buf());
    }

    let target = parent.join(new_name);
    let case_only = old_name.eq_ignore_ascii_case(new_name);

    if !case_only && fs::symlink_metadata(&target).is_ok() {
        bail!("'{new_name}' already exists");
    }

    if case_only && fs::symlink_metadata(&target).is_ok() {
        // On Windows/macOS case-insensitive filesystems, hop through a unique
        // temporary sibling so the rename updates exact directory entry casing.
        let temp = unique_temp_sibling(parent, new_name);
        fs::rename(path, &temp).with_context(|| format!("failed to rename {}", path.display()))?;
        if let Err(error) = fs::rename(&temp, &target) {
            let _ = fs::rename(&temp, path);
            return Err(error).with_context(|| format!("failed to rename to {}", target.display()));
        }
        return Ok(target);
    }

    fs::rename(path, &target).with_context(|| {
        format!(
            "failed to rename {} to {}",
            path.display(),
            target.display()
        )
    })?;
    Ok(target)
}

fn unique_temp_sibling(parent: &Path, base: &str) -> PathBuf {
    let pid = std::process::id();
    for attempt in 0..1000u32 {
        let candidate = parent.join(format!(".f-terminal-rename-{pid}-{attempt}-{base}"));
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    parent.join(format!(".f-terminal-rename-{pid}-tmp"))
}

/// Duplicate a file or directory into a non-colliding sibling (`name copy.ext`,
/// `name copy 2.ext`, ...). Symlinks inside copied directories are skipped to
/// avoid cycles or copying outside targets.
pub fn duplicate_entry(path: &Path) -> Result<PathBuf> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("could not inspect {}", path.display()))?;
    let Some(parent) = path.parent() else {
        bail!("cannot duplicate root path");
    };
    let target = next_duplicate_path(parent, path)?;

    if meta.file_type().is_symlink() {
        bail!("duplicating symlinks is not supported");
    }
    if meta.is_dir() {
        let mut copied = 0usize;
        copy_dir_recursive(path, &target, 0, &mut copied)?;
    } else {
        fs::copy(path, &target).with_context(|| {
            format!("failed to copy {} to {}", path.display(), target.display())
        })?;
    }
    Ok(target)
}

fn next_duplicate_path(parent: &Path, path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("entry has non-UTF-8 name")?;
    let is_dir = fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
    let (stem, ext) = if is_dir {
        (name, "")
    } else if let Some(dot) = name.rfind('.')
        && dot > 0
    {
        (&name[..dot], &name[dot..])
    } else {
        (name, "")
    };

    for index in 1..10_000u32 {
        let candidate_name = if index == 1 {
            format!("{stem} copy{ext}")
        } else {
            format!("{stem} copy {index}{ext}")
        };
        let candidate = parent.join(&candidate_name);
        if fs::symlink_metadata(&candidate).is_err() {
            return Ok(candidate);
        }
    }
    bail!("could not choose a free duplicate name for {name}");
}

fn copy_dir_recursive(src: &Path, dst: &Path, depth: usize, count: &mut usize) -> Result<()> {
    if depth > MAX_COPY_DEPTH {
        bail!("directory nesting exceeds copy limit");
    }
    fs::create_dir(dst).with_context(|| format!("failed to create {}", dst.display()))?;
    for entry in fs::read_dir(src).with_context(|| format!("failed to read {}", src.display()))? {
        let entry = entry?;
        *count += 1;
        if *count > MAX_COPY_ENTRIES {
            bail!("directory has too many entries to duplicate (>{MAX_COPY_ENTRIES})");
        }
        let child_src = entry.path();
        let child_dst = dst.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            copy_dir_recursive(&child_src, &child_dst, depth + 1, count)?;
        } else {
            fs::copy(&child_src, &child_dst).with_context(|| {
                format!(
                    "failed to copy {} to {}",
                    child_src.display(),
                    child_dst.display()
                )
            })?;
        }
    }
    Ok(())
}

/// Delete a file, symlink, or directory safely. Refuses to delete `root`, and
/// inspects `symlink_metadata` so symlinks pointing to directories are removed
/// as links without deleting the target directory contents.
pub fn delete_entry(path: &Path, root: &Path) -> Result<()> {
    if path == root {
        bail!("refusing to delete explorer root");
    }
    if let (Ok(canon_path), Ok(canon_root)) = (fs::canonicalize(path), fs::canonicalize(root))
        && canon_path == canon_root
    {
        bail!("refusing to delete explorer root");
    }

    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("could not inspect {}", path.display()))?;
    if meta.file_type().is_symlink() {
        #[cfg(windows)]
        {
            // On Windows, directory symlinks/junctions require `remove_dir`
            // (which removes only the reparse point, never its contents).
            if meta.is_dir() {
                fs::remove_dir(path)
                    .with_context(|| format!("failed to remove symlink {}", path.display()))?;
                return Ok(());
            }
        }
        fs::remove_file(path)
            .with_context(|| format!("failed to remove symlink {}", path.display()))?;
        return Ok(());
    }

    if meta.is_dir() {
        fs::remove_dir_all(path)
            .with_context(|| format!("failed to delete folder {}", path.display()))?;
    } else {
        fs::remove_file(path)
            .with_context(|| format!("failed to delete file {}", path.display()))?;
    }
    Ok(())
}

/// Return a forward-slash relative path from `root` to `path`, falling back to
/// the full path when `path` is outside `root`.
pub fn display_relative_path(path: &Path, root: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().replace('\\', "/"),
        _ => path.display().to_string(),
    }
}

/// Remap an open file path when `old_path` (a file or directory) is renamed to `new_path`.
pub fn remap_path_after_rename(
    current: &Path,
    old_path: &Path,
    new_path: &Path,
) -> Option<PathBuf> {
    if current == old_path {
        return Some(new_path.to_path_buf());
    }
    let rest = current.strip_prefix(old_path).ok()?;
    Some(new_path.join(rest))
}

#[cfg(test)]
#[path = "tests/explorer_ops.rs"]
mod tests;
