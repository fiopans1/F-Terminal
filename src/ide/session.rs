//! Persistence for Agent IDE tabs, split editor state, panel widths, and view
//! preferences across launches (`~/.config/f-terminal/ide-session.json` or
//! `%APPDATA%\f-terminal\ide-session.json`).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config;
use crate::ide_mode::IdeRightTab;

const IDE_SESSION_VERSION: u32 = 1;
const MAX_SAVED_TABS: usize = 48;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedIdeTab {
    pub path: PathBuf,
    #[serde(default)]
    pub cursor_row: usize,
    #[serde(default)]
    pub cursor_col: usize,
    #[serde(default)]
    pub scroll_row: usize,
    #[serde(default)]
    pub scroll_col: usize,
    #[serde(default)]
    pub view_mode: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SavedWorkspaceSession {
    #[serde(default)]
    pub tabs: Vec<SavedIdeTab>,
    #[serde(default)]
    pub active_path: Option<PathBuf>,
    #[serde(default)]
    pub split_path: Option<PathBuf>,
    #[serde(default)]
    pub split_agent: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct IdeSessionState {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub left_width_logical: Option<f32>,
    #[serde(default)]
    pub right_width_logical: Option<f32>,
    #[serde(default)]
    pub right_panel_open: Option<bool>,
    #[serde(default)]
    pub right_tab: Option<String>,
    #[serde(default)]
    pub word_wrap: Option<bool>,
    #[serde(default)]
    pub follow_agent: Option<bool>,
    /// Keyed by canonicalized or normalized workspace root string.
    #[serde(default)]
    pub workspaces: HashMap<String, SavedWorkspaceSession>,
}

fn default_version() -> u32 {
    IDE_SESSION_VERSION
}

impl Default for IdeSessionState {
    fn default() -> Self {
        Self {
            version: IDE_SESSION_VERSION,
            left_width_logical: None,
            right_width_logical: None,
            right_panel_open: None,
            right_tab: None,
            word_wrap: None,
            follow_agent: None,
            workspaces: HashMap::new(),
        }
    }
}

impl IdeSessionState {
    pub fn load() -> Self {
        let Some(path) = session_path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = session_path() else {
            return Ok(());
        };
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut trimmed = self.clone();
        trimmed.version = IDE_SESSION_VERSION;
        for ws in trimmed.workspaces.values_mut() {
            ws.tabs.truncate(MAX_SAVED_TABS);
        }
        let json = serde_json::to_string_pretty(&trimmed)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }

    pub fn workspace_key(root: &Path) -> String {
        root.to_string_lossy().replace('\\', "/")
    }

    pub fn workspace(&self, root: &Path) -> Option<&SavedWorkspaceSession> {
        let key = Self::workspace_key(root);
        self.workspaces.get(&key)
    }

    pub fn set_workspace(&mut self, root: &Path, mut session: SavedWorkspaceSession) {
        session.tabs.truncate(MAX_SAVED_TABS);
        let key = Self::workspace_key(root);
        self.workspaces.insert(key.clone(), session);
        // Cap stored workspaces so the file stays tiny over years of usage.
        if self.workspaces.len() > 32
            && let Some(oldest_key) = self
                .workspaces
                .keys()
                .find(|k| k.as_str() != key.as_str())
                .cloned()
        {
            self.workspaces.remove(&oldest_key);
        }
    }

    pub fn right_tab_enum(&self) -> Option<IdeRightTab> {
        match self.right_tab.as_deref()? {
            "files" => Some(IdeRightTab::Files),
            "search" => Some(IdeRightTab::Search),
            "changes" | "diff" => Some(IdeRightTab::Changes),
            "git" => Some(IdeRightTab::Git),
            _ => None,
        }
    }

    pub fn set_right_tab(&mut self, tab: IdeRightTab) {
        self.right_tab = Some(
            match tab {
                IdeRightTab::Files => "files",
                IdeRightTab::Search => "search",
                IdeRightTab::Changes => "changes",
                IdeRightTab::Git => "git",
            }
            .to_owned(),
        );
    }
}

pub fn session_path() -> Option<PathBuf> {
    let config_file = config::config_path()?;
    let dir = config_file.parent()?;
    Some(dir.join("ide-session.json"))
}

#[cfg(test)]
#[path = "../tests/ide_session.rs"]
mod tests;
