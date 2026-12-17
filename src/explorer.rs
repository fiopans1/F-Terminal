use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_ROWS: usize = 20_000;
const MAX_DEPTH: usize = 64;

#[derive(Clone, Debug)]
pub struct FileRow {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
}

/// Directory tree shown in the sidebar. It follows the focused terminal's
/// working directory and lets the user expand folders and open files.
pub struct FileExplorer {
    pub root: PathBuf,
    expanded: HashSet<PathBuf>,
    pub rows: Vec<FileRow>,
    pub error: Option<String>,
}

impl FileExplorer {
    #[cfg(test)]
    pub fn new(root: PathBuf) -> Self {
        let mut explorer = Self::empty(root);
        explorer.rebuild();
        explorer
    }

    /// Create an explorer without walking the directory. The initial scan can
    /// be done on a worker thread so it never delays the first frame.
    pub fn empty(root: PathBuf) -> Self {
        Self {
            root,
            expanded: HashSet::new(),
            rows: Vec::new(),
            error: None,
        }
    }

    /// Scan a directory tree for a deferred initial load.
    pub fn scan(root: &Path, expanded: &HashSet<PathBuf>) -> (Vec<FileRow>, Option<String>) {
        if !root.is_dir() {
            return (
                Vec::new(),
                Some(format!("not a directory: {}", root.display())),
            );
        }

        let mut rows = Vec::new();
        let mut ancestors = Vec::new();
        walk_directory(root, 0, expanded, &mut ancestors, &mut rows);
        (rows, None)
    }

    pub fn apply_scan(&mut self, rows: Vec<FileRow>, error: Option<String>) {
        self.rows = rows;
        self.error = error;
    }

    /// Change root without walking the directory. Returns whether the root
    /// changed; callers can then request an asynchronous scan.
    pub fn prepare_root(&mut self, root: PathBuf) -> bool {
        if self.root == root {
            return false;
        }
        self.root = root;
        self.expanded.clear();
        self.rows.clear();
        self.error = None;
        true
    }

    pub fn rebuild(&mut self) {
        let (rows, error) = Self::scan(&self.root, &self.expanded);
        self.rows = rows;
        self.error = error;
    }

    /// Toggle a folder without scanning; callers can request a worker scan.
    pub fn toggle_expanded(&mut self, path: &Path) {
        if self.expanded.contains(path) {
            self.expanded.remove(path);
        } else {
            self.expanded.insert(path.to_path_buf());
        }
    }

    /// Ensure `path` is marked expanded so newly created children stay visible.
    pub fn expand(&mut self, path: &Path) {
        self.expanded.insert(path.to_path_buf());
    }

    /// Remap expanded directory entries when `old` is renamed to `new`.
    pub fn remap_expanded_prefix(&mut self, old: &Path, new: &Path) {
        let updated: HashSet<PathBuf> = self
            .expanded
            .drain()
            .map(|entry| {
                crate::explorer_ops::remap_path_after_rename(&entry, old, new).unwrap_or(entry)
            })
            .collect();
        self.expanded = updated;
    }

    /// Remove `path` and any descendants from the expanded set after deletion.
    pub fn remove_expanded_prefix(&mut self, path: &Path) {
        self.expanded
            .retain(|entry| entry != path && !entry.starts_with(path));
    }

    #[cfg(test)]
    pub fn toggle(&mut self, path: &Path) {
        self.toggle_expanded(path);
        self.rebuild();
    }

    pub fn expanded(&self) -> &HashSet<PathBuf> {
        &self.expanded
    }

    pub fn display_root(&self) -> String {
        let root = self.root.display().to_string();
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let home = PathBuf::from(home);
            if let Ok(stripped) = self.root.strip_prefix(&home) {
                return format!("~/{}", stripped.display());
            }
        }
        root
    }
}

fn walk_directory(
    directory: &Path,
    depth: usize,
    expanded: &HashSet<PathBuf>,
    ancestors: &mut Vec<PathBuf>,
    rows: &mut Vec<FileRow>,
) {
    if depth > MAX_DEPTH || rows.len() >= MAX_ROWS {
        return;
    }

    let canonical = fs::canonicalize(directory).ok();
    if let Some(ref canon) = canonical {
        if ancestors.contains(canon) {
            return;
        }
        ancestors.push(canon.clone());
    }

    let Ok(read_dir) = fs::read_dir(directory) else {
        if canonical.is_some() {
            ancestors.pop();
        }
        return;
    };

    let mut entries: Vec<(PathBuf, String, bool)> = read_dir
        .filter_map(Result::ok)
        .map(|entry| {
            let path = entry.path();
            let is_dir = match entry.file_type() {
                Ok(ft) if ft.is_symlink() => path.is_dir(),
                Ok(ft) => ft.is_dir(),
                Err(_) => path.is_dir(),
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            (path, name, is_dir)
        })
        .collect();
    entries.sort_by_cached_key(|(_, name, is_dir)| (!*is_dir, name.to_lowercase()));

    for (path, name, is_dir) in entries {
        if rows.len() >= MAX_ROWS {
            break;
        }

        let is_expanded = is_dir && expanded.contains(&path);

        rows.push(FileRow {
            path: path.clone(),
            name,
            depth,
            is_dir,
            expanded: is_expanded,
        });

        if is_expanded {
            walk_directory(&path, depth + 1, expanded, ancestors, rows);
        }
    }

    if canonical.is_some() {
        ancestors.pop();
    }
}

#[cfg(test)]
#[path = "tests/explorer.rs"]
mod tests;
