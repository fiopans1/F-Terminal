use std::path::PathBuf;
use std::sync::Arc;

use alacritty_terminal::event::Event;
use winit::window::WindowId;

use crate::complete::history::History;
use crate::diff_view::DiffRow;
use crate::explorer::FileRow;
use crate::forge::RemoteChange;
use crate::git::refs::BranchInfo;
use crate::git::worktree::MergeStrategy;
use crate::git::{Snapshot, StatusSnapshot};
use crate::git_status::GitStatus;
use crate::highlight::StyledSpan;
use crate::ide_search::ProjectMatch;
use crate::menu::Action;
use crate::review::{ReviewDetail, ReviewList};
use crate::shell::TerminalProfile;
use crate::tasks::AgentTask;
use crate::workspace::PaneId;

#[derive(Debug)]
pub struct WorkingDiffPayload {
    pub repo: PathBuf,
    pub detail: ReviewDetail,
    pub rows: Vec<DiffRow>,
    pub max_cols: usize,
}

/// Events sent from background threads (PTY readers, terminal event proxy)
/// into the winit event loop. Every event is tagged with the pane that
/// produced it so multiple shells can coexist.
#[derive(Debug)]
pub enum UserEvent {
    /// Buffered output or EOF is ready to be read from the pane's PTY.
    PtyReady { pane: PaneId },
    /// A background pane spawn finished (success or failure). Results are
    /// carried by a channel in `WindowState`; this event only wakes the UI.
    PaneSpawnReady,
    /// Event emitted by the VT state machine (title, DA responses, clipboard...).
    Term { pane: PaneId, event: Event },
    /// Executable names discovered in `PATH` for completion.
    CompletionCommands(Vec<String>),
    /// Shell history loaded by a background worker.
    CompletionHistory(History),
    /// Extra shell profiles discovered after startup (WSL distributions).
    #[cfg_attr(not(windows), allow(dead_code))]
    ShellProfiles(Vec<TerminalProfile>),
    /// Initial directory scan for the file explorer sidebar.
    ExplorerLoaded {
        root: PathBuf,
        scan_id: u64,
        rows: Vec<FileRow>,
        error: Option<String>,
    },
    /// Action selected from the native macOS menu.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Menu(Action),
    /// Open the Agent Mode window.
    OpenAgentMode,
    /// Open the Agent Mode window directly on the Harness Subscriptions view.
    OpenAgentSubscriptions,
    /// Scan local coding-agent harness logs and rate-limit snapshots in the background.
    RefreshHarnessUsage,
    /// Background harness usage & subscription report completed.
    HarnessUsageLoaded {
        generation: u64,
        report: Arc<crate::harness_usage::HarnessUsageReport>,
    },
    /// Open the dedicated Agent IDE window (Orca-style).
    OpenAgentIde { cwd: PathBuf },
    /// A background PTY spawn for the Agent IDE window finished.
    IdePtySpawnReady,
    /// Directory scan completed for the Agent IDE file explorer.
    IdeExplorerLoaded {
        root: PathBuf,
        scan_id: u64,
        rows: Vec<FileRow>,
        error: Option<String>,
    },
    /// Working diff loaded for the Agent IDE window.
    IdeDiffLoaded {
        cwd: PathBuf,
        generation: u64,
        result: Result<ReviewDetail, String>,
    },
    /// Syntax highlighting result for an editor tab in the Agent IDE window.
    IdeHighlight {
        path: PathBuf,
        revision: u64,
        spans: Vec<Vec<StyledSpan>>,
    },
    /// Workspace file list indexed for Quick Open (`Cmd/Ctrl+P`) in Agent IDE.
    IdeWorkspaceIndexed {
        root: PathBuf,
        generation: u64,
        files: Vec<String>,
    },
    /// Project-wide grep results for Find in Project (`Cmd/Ctrl+Shift+F`) in Agent IDE.
    IdeProjectSearchLoaded {
        root: PathBuf,
        generation: u64,
        query: String,
        result: Result<Vec<ProjectMatch>, String>,
    },
    /// Lightweight Git file statuses for decorating the Agent IDE file tree.
    IdeGitStatusLoaded {
        root: PathBuf,
        generation: u64,
        statuses: Vec<(PathBuf, crate::git::status::ChangeKind)>,
    },
    /// Go-to-definition lookup result for the Agent IDE editor.
    IdeDefinitionResolved {
        request_id: u64,
        symbol: String,
        origin_path: PathBuf,
        origin_row: usize,
        origin_col: usize,
        result: crate::ide_symbols::DefinitionLookup,
    },
    /// Line-level Git gutter diff markers computed in the background for an IDE file.
    IdeGitGutterLoaded {
        path: PathBuf,
        revision: u64,
        diff: crate::ide::git_gutter::FileGutterDiff,
    },
    /// Background external formatter completed for an Agent IDE editor tab.
    IdeFormatFinished {
        path: PathBuf,
        revision: u64,
        save_after: bool,
        result: Result<String, String>,
    },
    /// Background file watcher detected external modifications or tree changes.
    IdeFilesChanged {
        root: PathBuf,
        modified_files: Vec<PathBuf>,
        tree_changed: bool,
    },
    /// Project-wide Replace All completed in the background.
    IdeProjectReplaceFinished {
        root: PathBuf,
        result: Result<crate::ide_search::ProjectReplaceReport, String>,
    },
    /// Asynchronous event from an active stdio LSP language server.
    IdeLsp(crate::ide::lsp::LspEvent),
    /// Result of creating an isolated worktree task in the background.
    AgentTaskCreated { result: Result<AgentTask, String> },
    /// Result of deleting a task worktree in the background.
    AgentTaskDeleted {
        task_id: String,
        result: Result<String, String>,
    },
    /// Result of merging a task branch into its base branch.
    AgentTaskMerged {
        task_id: String,
        strategy: MergeStrategy,
        result: Result<String, String>,
    },
    /// Result of staging and committing changes in a task worktree.
    AgentTaskCommitted {
        task_id: String,
        result: Result<String, String>,
    },
    /// Result of pushing and creating a PR/MR for a task.
    TaskPullRequestCreated {
        task_id: String,
        result: Result<RemoteChange, String>,
    },
    /// Focus a pane selected from the Agent Mode window.
    FocusAgentPane { pane: PaneId },
    /// Agent processes discovered by the background watcher.
    AgentsDetected {
        generation: u64,
        panes: Vec<crate::agents::DetectedAgent>,
        external: Vec<crate::agents::DetectedAgent>,
    },
    /// Force an immediate agent process scan (Agent Mode refresh button).
    RefreshAgents,
    /// Terminate an agent process selected in Agent Mode.
    KillAgent { pid: u32 },
    /// Result of a kill request handled by a background worker.
    AgentKilled {
        pid: u32,
        result: Result<String, String>,
    },
    /// Send raw bytes (quick prompt, approval, or Ctrl+C) to an agent pane.
    SendAgentInput {
        pane: PaneId,
        bytes: Vec<u8>,
        label: String,
    },
    /// Launch a new terminal tab running an agent CLI in `cwd` (or focused cwd).
    LaunchAgent {
        kind: crate::agents::AgentKind,
        cwd: Option<PathBuf>,
    },
    /// Mark a finished/error agent as seen from Agent Mode.
    MarkAgentSeen { id: crate::agents::AgentId },
    /// Mark every finished/error agent as seen from Agent Mode.
    MarkAllAgentsSeen,
    /// Change the terminal font size at runtime.
    SetFontSize(f32),
    /// Switch the color theme at runtime (optionally persisting to `config.toml`).
    SetTheme { name: String, persist: bool },
    /// Syntax highlighting result from the background worker.
    Highlight {
        generation: u64,
        revision: u64,
        spans: Vec<Vec<StyledSpan>>,
    },
    /// Request to open the Code Review window for a directory.
    OpenCodeReview { cwd: PathBuf },
    /// Request to open the Git manager window for a directory.
    OpenGitManager { cwd: PathBuf },
    /// Local review list loaded in the background.
    ReviewListLoaded {
        window_id: WindowId,
        request_id: u64,
        result: Result<ReviewList, String>,
    },
    /// Code review diff loaded in the background.
    ReviewLoaded {
        window_id: WindowId,
        request_id: u64,
        result: Result<ReviewDetail, String>,
    },
    /// A per-file revert from the Code Review window finished.
    ReviewFileReverted {
        window_id: WindowId,
        request_id: u64,
        path: String,
        result: Result<String, String>,
    },
    /// Open pull requests / merge requests loaded from the forge.
    PullRequestsLoaded {
        window_id: WindowId,
        request_id: u64,
        result: Result<Vec<RemoteChange>, String>,
    },
    /// Git branch and diff stats for one or more terminal panes sharing a cwd.
    GitStatus {
        panes: Vec<PaneId>,
        cwd: PathBuf,
        status: Option<GitStatus>,
    },
    /// Local branches loaded for the footer branch popup.
    BranchesLoaded {
        pane: PaneId,
        cwd: PathBuf,
        result: Result<Vec<BranchInfo>, String>,
    },
    /// A footer branch checkout finished.
    BranchCheckedOut {
        pane: PaneId,
        cwd: PathBuf,
        branch: String,
        result: Result<String, String>,
    },
    /// Working-tree diff loaded for the embedded split diff view.
    WorkingDiffLoaded {
        pane: PaneId,
        cwd: PathBuf,
        generation: u64,
        result: Result<WorkingDiffPayload, String>,
    },
    /// A per-file revert from the embedded working diff finished.
    WorkingDiffReverted {
        pane: PaneId,
        cwd: PathBuf,
        path: String,
        result: Result<String, String>,
    },
    /// Full repository snapshot for the Git manager window.
    GitSnapshotLoaded {
        window_id: WindowId,
        request_id: u64,
        result: Result<Snapshot, String>,
    },
    /// Lightweight working-tree status refresh for the Git manager.
    GitStatusLoaded {
        window_id: WindowId,
        request_id: u64,
        result: Result<StatusSnapshot, String>,
    },
    /// Diff for the selected commit or working tree.
    GitDetailLoaded {
        window_id: WindowId,
        request_id: u64,
        result: Result<ReviewDetail, String>,
    },
    /// A mutating Git operation finished.
    GitOperationFinished {
        window_id: WindowId,
        request_id: u64,
        result: Result<String, String>,
    },
    /// Query GitHub Releases for a newer F-Terminal version in the background.
    CheckForUpdates,
    /// Background GitHub release check completed.
    UpdateCheckFinished {
        generation: u64,
        result: Result<crate::updater::UpdateCheckOutcome, String>,
    },
    /// Download, verify, and apply a discovered GitHub release in the background.
    InstallUpdate {
        release: Box<crate::updater::ReleaseInfo>,
    },
    /// Progress update while downloading/verifying/installing a release.
    UpdateInstallProgress {
        generation: u64,
        stage: crate::updater::UpdateStage,
    },
    /// Background update installation finished (or failed).
    UpdateInstallFinished {
        generation: u64,
        result: Result<crate::updater::UpdateInstallOutcome, String>,
    },
}
