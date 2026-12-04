//! Persistent task model for Agent IDE Mode.
//!
//! Each `AgentTask` represents an isolated unit of work backed by a Git
//! worktree (or a repository directory directly) and linked at runtime to a
//! live terminal pane running a coding agent CLI.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::agents::{AgentKind, AgentRow, AgentSnapshot};
use crate::config::config_path;
use crate::git::worktree;
use crate::workspace::PaneId;

pub const TASKS_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Active,
    ReadyForReview,
    Merged,
    Archived,
}

impl TaskStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::ReadyForReview => "Review",
            Self::Merged => "Merged",
            Self::Archived => "Archived",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentTask {
    pub id: String,
    pub title: String,
    pub prompt: Option<String>,
    pub repo_root: PathBuf,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub base_branch: String,
    pub agent_kind: String,
    pub uses_worktree: bool,
    pub status: TaskStatus,
    pub pr_url: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(skip)]
    pub pane_id: Option<PaneId>,
    #[serde(skip)]
    pub aux_pane_id: Option<PaneId>,
}

impl Default for AgentTask {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            prompt: None,
            repo_root: PathBuf::new(),
            worktree_path: PathBuf::new(),
            branch: String::new(),
            base_branch: String::new(),
            agent_kind: "claude".to_owned(),
            uses_worktree: true,
            status: TaskStatus::Active,
            pr_url: None,
            created_at: 0,
            updated_at: 0,
            pane_id: None,
            aux_pane_id: None,
        }
    }
}

impl AgentTask {
    pub fn kind(&self) -> AgentKind {
        AgentKind::from_app(&self.agent_kind)
    }

    pub fn repo_name(&self) -> String {
        self.repo_root
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| self.repo_root.display().to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskStore {
    #[serde(default = "current_version")]
    pub version: u32,
    pub active_task_id: Option<String>,
    pub tasks: Vec<AgentTask>,
}

impl Default for TaskStore {
    fn default() -> Self {
        Self {
            version: TASKS_VERSION,
            active_task_id: None,
            tasks: Vec::new(),
        }
    }
}

fn current_version() -> u32 {
    TASKS_VERSION
}

/// Path to `tasks.json`, stored alongside `config.toml`.
pub fn tasks_path() -> Option<PathBuf> {
    let config = config_path()?;
    Some(config.parent()?.join("tasks.json"))
}

/// Generate a unique task identifier from a title and the current unix timestamp.
pub fn new_task_id(title: &str) -> String {
    let slug = worktree::sanitize_slug(title);
    let now = unix_now_secs();
    format!("{slug}-{:x}", now & 0xffff_ffff)
}

pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl TaskStore {
    pub fn load() -> Self {
        let Some(path) = tasks_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Self>(&text) {
                Ok(mut store) => {
                    store.reconcile_worktrees();
                    store
                }
                Err(error) => {
                    log::warn!("failed to parse {}: {error}", path.display());
                    Self::default()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                log::warn!("failed to read {}: {error}", path.display());
                Self::default()
            }
        }
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = tasks_path() else {
            return Ok(());
        };
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self).context("could not serialize tasks")?;
        let tmp = path.with_extension("json.tmp");
        {
            let mut options = OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options
                .open(&tmp)
                .with_context(|| format!("could not open {}", tmp.display()))?;
            file.write_all(json.as_bytes())
                .with_context(|| format!("could not write {}", tmp.display()))?;
            let _ = file.sync_all();
        }
        fs::rename(&tmp, path).with_context(|| {
            format!(
                "could not replace {} with {}",
                path.display(),
                tmp.display()
            )
        })?;
        Ok(())
    }

    /// Drop archived tasks whose worktrees were deleted externally, and ensure
    /// `active_task_id` still points to an existing task.
    pub fn reconcile_worktrees(&mut self) {
        self.tasks
            .retain(|task| !task.uses_worktree || task.worktree_path.exists());
        if let Some(active) = &self.active_task_id
            && !self.tasks.iter().any(|task| &task.id == active)
        {
            self.active_task_id = self.tasks.first().map(|task| task.id.clone());
        }
    }

    pub fn get(&self, id: &str) -> Option<&AgentTask> {
        self.tasks.iter().find(|task| task.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut AgentTask> {
        self.tasks.iter_mut().find(|task| task.id == id)
    }

    pub fn insert(&mut self, task: AgentTask) {
        let id = task.id.clone();
        self.tasks.insert(0, task);
        self.active_task_id = Some(id);
    }

    pub fn remove(&mut self, id: &str) -> Option<AgentTask> {
        let index = self.tasks.iter().position(|task| task.id == id)?;
        let removed = self.tasks.remove(index);
        if self.active_task_id.as_deref() == Some(id) {
            self.active_task_id = self.tasks.first().map(|task| task.id.clone());
        }
        Some(removed)
    }
}

/// Find the live `AgentRow` corresponding to a persistent `AgentTask`.
///
/// Matches by `pane_id` first, then falls back to matching by `cwd` inside the
/// task's worktree directory.
pub fn match_agent_row<'a>(task: &AgentTask, snapshot: &'a AgentSnapshot) -> Option<&'a AgentRow> {
    if let Some(pane) = task.pane_id
        && let Some(row) = snapshot.rows.iter().find(|row| row.pane == Some(pane))
    {
        return Some(row);
    }
    snapshot.rows.iter().find(|row| {
        row.cwd
            .as_deref()
            .is_some_and(|cwd| cwd == task.worktree_path || cwd.starts_with(&task.worktree_path))
    })
}

#[cfg(test)]
#[path = "tests/tasks.rs"]
mod tests;
