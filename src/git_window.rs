use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::config::Config;
use crate::diff_view::{self, DiffViewMode, build_file_diff};
use crate::event::UserEvent;
use crate::git::ops::{self, Action as GitAction};
use crate::git::patch;
use crate::git::{self, CommitInfo, Snapshot, StatusEntry, StatusSnapshot, status};
use crate::layout::Rect;
use crate::render::Renderer;
use crate::render::quads::Quad;
use crate::render::scene::{Label, PaneLayer, Scene};
use crate::review::{FileStatus, ReviewDetail, ReviewKind, ReviewSummary};
use crate::term::color::{Theme, to_linear};
use crate::term::frame::Frame;
use crate::ui::{self, ButtonKind, ButtonSpec, Tokens};

const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeftTab {
    Changes,
    Refs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Changes,
    Refs,
    History,
    Detail,
    Message,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListKind {
    Staged,
    Unstaged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefTarget {
    Local(usize),
    Remote(usize),
    Tag(usize),
    Stash(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderAction {
    Fetch,
    Pull,
    Push,
    Refresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeftAction {
    StageAll,
    UnstageAll,
    AbortMerge,
    NewBranch,
    Checkout,
    Merge,
    Delete,
    StashPop,
    StashDrop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelAction {
    Commit,
    Amend,
    Stash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChangeRowKind {
    Section(&'static str),
    Entry(ListKind, usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefRowKind {
    Section(&'static str),
    Target(RefTarget),
}

/// How much of the window a completed Git operation invalidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefreshScope {
    Status,
    WorkingDetail,
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
enum DetailTarget {
    #[default]
    Working,
    WorkingStaged,
    WorkingUnstaged,
    Commit(String),
}

impl DetailTarget {
    fn is_working(&self) -> bool {
        matches!(
            self,
            Self::Working | Self::WorkingStaged | Self::WorkingUnstaged
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HunkButtonKind {
    Stage,
    Unstage,
    Discard,
}

#[derive(Clone, Debug)]
enum PendingAction {
    Discard { paths: Vec<String>, untracked: bool },
    DiscardHunk { patch: String },
    DeleteBranch { name: String },
    DropStash { index: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputAction {
    NewBranch,
}

#[derive(Clone, Debug)]
enum Dialog {
    Confirm {
        title: String,
        message: String,
        action: PendingAction,
    },
    Input {
        title: String,
        prompt: String,
        value: String,
        action: InputAction,
    },
}

#[derive(Clone, Debug)]
enum RefKey {
    Local(String),
    Remote(String),
    Tag(String),
    Stash(usize),
}

#[derive(Clone, Copy)]
struct DrawContext<'a> {
    theme: &'a Theme,
    scale: f32,
    metrics: crate::render::CellMetrics,
    tokens: Tokens,
    cursor: (f32, f32),
}

struct Layout {
    header: Rect,
    footer: Rect,
    left: Rect,
    center: Rect,
    right: Rect,
    tabs: [Rect; 2],
    list_area: Rect,
    header_buttons: Vec<(HeaderAction, Rect, bool)>,
    left_actions: Vec<(LeftAction, Rect, bool)>,
    change_rows: Vec<(ChangeRowKind, Rect)>,
    ref_rows: Vec<(RefRowKind, Rect)>,
    history_rows: Vec<(usize, Rect)>,
    history_area: Rect,
    detail_header: Rect,
    file_list: Option<Rect>,
    file_rows: Vec<(usize, Rect)>,
    diff_area: Option<Rect>,
    diff_title: Option<Rect>,
    commit_panel: Rect,
    message: Rect,
    panel_buttons: Vec<(PanelAction, Rect, bool)>,
    dialog_buttons: Vec<(bool, Rect)>, // confirm, cancel
    dialog_panel: Option<Rect>,
    dialog_input: Option<Rect>,
    padding: f32,
    left_visible: usize,
    history_visible: usize,
    files_visible: usize,
    diff_visible: usize,
}

pub struct GitWindow {
    window: Arc<Window>,
    renderer: Renderer,
    proxy: EventLoopProxy<UserEvent>,
    directory: PathBuf,
    snapshot: Option<Snapshot>,
    loading: bool,
    error: Option<String>,
    focus: Focus,
    left_tab: LeftTab,
    selected_change: Option<(ListKind, usize)>,
    selected_ref: Option<RefTarget>,
    selected_history: usize,
    selected_file: usize,
    changes_offset: usize,
    refs_offset: usize,
    history_offset: usize,
    file_offset: usize,
    scroll_row: usize,
    scroll_col: usize,
    message: String,
    clipboard: Option<arboard::Clipboard>,
    amend: bool,
    detail: Option<ReviewDetail>,
    detail_loading: bool,
    detail_error: Option<String>,
    detail_target: DetailTarget,
    pending_focus_path: Option<String>,
    diff_mode: DiffViewMode,
    hunk_buttons: Vec<(HunkButtonKind, usize, Rect)>,
    diff_mode_button: Option<Rect>,
    snapshot_request: u64,
    status_request: u64,
    detail_request: u64,
    operation_request: u64,
    busy: Option<String>,
    operation_scope: RefreshScope,
    status_in_flight: bool,
    focused: bool,
    change_row_kinds: Vec<ChangeRowKind>,
    ref_row_kinds: Vec<RefRowKind>,
    detail_due: Option<Instant>,
    toast: Option<(String, bool, Instant)>,
    last_status_poll: Instant,
    dialog: Option<Dialog>,
    last_ref_click: Option<(Instant, RefTarget)>,
    modifiers: ModifiersState,
    cursor: PhysicalPosition<f64>,
    close_requested: bool,
}

impl GitWindow {
    pub fn new(
        window: Arc<Window>,
        renderer: Renderer,
        directory: PathBuf,
        proxy: EventLoopProxy<UserEvent>,
        diff_mode: DiffViewMode,
    ) -> Self {
        Self {
            window,
            renderer,
            proxy,
            directory,
            snapshot: None,
            loading: true,
            error: None,
            focus: Focus::Changes,
            left_tab: LeftTab::Changes,
            selected_change: None,
            selected_ref: None,
            selected_history: 0,
            selected_file: 0,
            changes_offset: 0,
            refs_offset: 0,
            history_offset: 0,
            file_offset: 0,
            scroll_row: 0,
            scroll_col: 0,
            message: String::new(),
            clipboard: None,
            amend: false,
            detail: None,
            detail_loading: false,
            detail_error: None,
            detail_target: DetailTarget::Working,
            pending_focus_path: None,
            diff_mode,
            hunk_buttons: Vec::new(),
            diff_mode_button: None,
            snapshot_request: 0,
            status_request: 0,
            detail_request: 0,
            operation_request: 0,
            busy: None,
            operation_scope: RefreshScope::Status,
            status_in_flight: false,
            focused: true,
            change_row_kinds: Vec::new(),
            ref_row_kinds: Vec::new(),
            detail_due: None,
            toast: None,
            last_status_poll: Instant::now(),
            dialog: None,
            last_ref_click: None,
            modifiers: ModifiersState::empty(),
            cursor: PhysicalPosition::new(0.0, 0.0),
            close_requested: false,
        }
    }

    pub fn window_id(&self) -> WindowId {
        self.window.id()
    }

    pub fn close_requested(&self) -> bool {
        self.close_requested
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    pub fn focus(&self) {
        self.window.focus_window();
    }

    pub fn apply_config(&mut self, config: &Config) {
        self.diff_mode = config.diff_view;
        self.renderer.refresh_font_metrics(config);
        self.window.request_redraw();
    }

    pub fn reveal(&mut self, config: &Config) {
        if self.snapshot.is_none() && self.error.is_none() {
            self.start_snapshot();
        }
        self.draw(config);
        self.window.set_visible(true);
        self.draw(config);
        self.focus();
        self.window.request_redraw();
    }

    pub fn on_window_event(&mut self, event: WindowEvent, config: &Config) {
        match event {
            WindowEvent::Resized(size) => {
                self.renderer.resize(size);
                self.window.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.renderer.set_scale_factor(scale_factor, config);
                self.window.request_redraw();
            }
            WindowEvent::Occluded(true) => self.renderer.release_idle_caches(),
            WindowEvent::Occluded(false) => self.window.request_redraw(),
            WindowEvent::RedrawRequested => self.draw(config),
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::KeyboardInput { event, .. } => self.on_key(event),
            WindowEvent::Ime(Ime::Commit(text)) => self.on_ime(&text),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = position;
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.on_mouse(state, button, config);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.on_wheel(delta, config);
            }
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                if focused {
                    self.window.request_user_attention(None);
                    self.last_status_poll = Instant::now()
                        .checked_sub(STATUS_POLL_INTERVAL)
                        .unwrap_or_else(Instant::now);
                    self.poll();
                }
            }
            _ => {}
        }
    }

    pub fn poll(&mut self) {
        let now = Instant::now();

        if let Some((_, _, shown)) = &self.toast
            && now.duration_since(*shown) >= Duration::from_secs(7)
        {
            self.toast = None;
            self.window.request_redraw();
        }

        if let Some(due) = self.detail_due
            && now >= due
        {
            self.detail_due = None;
            self.start_detail();
        }

        if !self.focused || self.window.is_minimized().unwrap_or(false) {
            return;
        }

        if now.duration_since(self.last_status_poll) >= STATUS_POLL_INTERVAL {
            self.last_status_poll = now;
            self.start_status_poll();
        }
    }

    pub fn next_wake(&self) -> Duration {
        if !self.focused || self.window.is_minimized().unwrap_or(false) {
            return Duration::from_secs(5);
        }
        let now = Instant::now();
        let status = STATUS_POLL_INTERVAL
            .saturating_sub(now.duration_since(self.last_status_poll))
            .max(Duration::from_millis(250));
        self.detail_due
            .map(|due| {
                due.saturating_duration_since(now)
                    .max(Duration::from_millis(16))
            })
            .map_or(status, |detail| status.min(detail))
    }

    pub fn apply_snapshot(
        &mut self,
        request_id: u64,
        result: std::result::Result<Snapshot, String>,
    ) {
        if request_id != self.snapshot_request {
            return;
        }

        self.loading = false;
        match result {
            Ok(snapshot) => {
                log::info!(
                    "git window loaded: {} commits, {} local branches, {} changes",
                    snapshot.history.commits.len(),
                    snapshot.refs.local_branches.len(),
                    snapshot.status.entries.len()
                );
                let previous_change = self
                    .selected_change
                    .and_then(|(_, index)| self.entry(index))
                    .map(|entry| entry.path.clone());
                let previous_ref = self.selected_ref.and_then(|target| self.ref_key(target));
                let previous_hash = self.selected_commit().map(|commit| commit.hash.clone());
                let was_working = self.selected_history == 0;

                self.snapshot = Some(snapshot);
                self.error = None;
                self.rebuild_row_kinds();
                self.restore_selection(previous_change, previous_ref, previous_hash, was_working);
                self.last_status_poll = Instant::now();

                self.start_detail();
                self.window.request_redraw();
            }
            Err(error) => {
                if self.snapshot.is_none() {
                    self.error = Some(error.clone());
                    self.loading = false;
                }
                self.toast = Some((error, true, Instant::now()));
                self.window.request_redraw();
            }
        }
    }

    pub fn apply_status(
        &mut self,
        request_id: u64,
        result: std::result::Result<StatusSnapshot, String>,
    ) {
        if request_id != self.status_request {
            return;
        }
        self.status_in_flight = false;
        let Ok(status) = result else {
            return;
        };

        let previous_change = self
            .selected_change
            .and_then(|(_, index)| self.entry(index))
            .map(|entry| entry.path.clone());
        let previous_ref = self.selected_ref.and_then(|target| self.ref_key(target));
        let previous_hash = self.selected_commit().map(|commit| commit.hash.clone());
        let was_working = self.selected_history == 0;

        let branch_changed = {
            let Some(snapshot) = &mut self.snapshot else {
                return;
            };
            if snapshot.status == status {
                return;
            }
            let changed =
                snapshot.status.branch != status.branch || snapshot.status.head != status.head;
            snapshot.status = status;
            changed
        };
        self.rebuild_row_kinds();

        self.restore_selection(previous_change, previous_ref, previous_hash, was_working);

        if branch_changed {
            self.start_snapshot();
        } else {
            self.window.request_redraw();
        }
    }

    pub fn apply_detail(
        &mut self,
        request_id: u64,
        result: std::result::Result<ReviewDetail, String>,
    ) {
        if request_id != self.detail_request {
            return;
        }
        self.detail_loading = false;
        match result {
            Ok(detail) => {
                let wanted_path = self.pending_focus_path.take().or_else(|| {
                    self.detail
                        .as_ref()
                        .and_then(|current| current.files.get(self.selected_file))
                        .map(|file| file.path.clone())
                });
                self.selected_file = wanted_path
                    .and_then(|path| detail.files.iter().position(|file| file.path == path))
                    .unwrap_or(0);
                self.detail = Some(detail);
                self.detail_error = None;
                self.file_offset = self.selected_file.saturating_sub(2);
                self.scroll_row = 0;
                self.scroll_col = 0;
            }
            Err(error) => {
                self.detail = None;
                self.detail_error = Some(error);
            }
        }
        self.window.request_redraw();
    }

    pub fn apply_operation(
        &mut self,
        request_id: u64,
        result: std::result::Result<String, String>,
    ) {
        if request_id != self.operation_request {
            return;
        }

        let was_commit = self.busy.as_deref() == Some("Committing");
        let scope = std::mem::replace(&mut self.operation_scope, RefreshScope::Status);
        self.busy = None;

        let succeeded = match result {
            Ok(message) => {
                log::info!("git operation finished: {message}");
                if was_commit {
                    self.message.clear();
                    self.amend = false;
                }
                self.toast = Some((message, false, Instant::now()));
                true
            }
            Err(error) => {
                log::warn!("git operation failed: {error}");
                self.toast = Some((error, true, Instant::now()));
                false
            }
        };

        // Abandon a poll that may have started before the mutation.
        self.status_in_flight = false;

        if !succeeded {
            // Re-sync only the cheap status after a failure. A failed commit
            // can still have changed hooks or the index, so a full snapshot is
            // not needed unless the branch actually moved.
            self.start_status_poll();
        } else {
            match scope {
                RefreshScope::Status => self.start_status_poll(),
                RefreshScope::WorkingDetail => {
                    self.start_status_poll();
                    if self.detail_target.is_working() {
                        self.start_detail();
                    }
                }
                RefreshScope::Full => self.start_snapshot(),
            }
        }
        self.window.request_redraw();
    }

    fn start_snapshot(&mut self) {
        self.snapshot_request = self.snapshot_request.wrapping_add(1);
        let request_id = self.snapshot_request;
        self.loading = self.snapshot.is_none();
        let directory = self.directory.clone();
        let proxy = self.proxy.clone();
        let window_id = self.window.id();

        let spawned = std::thread::Builder::new()
            .name("git-snapshot".into())
            .spawn(move || {
                let result = git::load_snapshot(&directory).map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::GitSnapshotLoaded {
                    window_id,
                    request_id,
                    result,
                });
            });

        if spawned.is_err() {
            self.loading = false;
            self.error = Some("Could not start reading the Git repository".to_owned());
        }
        self.window.request_redraw();
    }

    fn start_status_poll(&mut self) {
        if self.busy.is_some() || self.status_in_flight {
            return;
        }
        let Some(repo) = self.snapshot.as_ref().map(|snapshot| snapshot.repo.clone()) else {
            return;
        };

        self.status_request = self.status_request.wrapping_add(1);
        let request_id = self.status_request;
        self.status_in_flight = true;
        let proxy = self.proxy.clone();
        let window_id = self.window.id();

        let spawned = std::thread::Builder::new()
            .name("git-status".into())
            .spawn(move || {
                let result = status::load(&repo).map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::GitStatusLoaded {
                    window_id,
                    request_id,
                    result,
                });
            });

        if spawned.is_err() {
            self.status_in_flight = false;
            log::warn!("failed to start the git status poller");
        }
    }

    fn start_detail(&mut self) {
        self.detail_due = None;
        let Some(repo) = self.snapshot.as_ref().map(|snapshot| snapshot.repo.clone()) else {
            return;
        };

        let target = self.detail_target_for_selection();
        let target_changed = self.detail_target != target;
        self.detail_target = target.clone();
        self.detail_request = self.detail_request.wrapping_add(1);
        let request_id = self.detail_request;
        self.detail_loading = true;
        self.detail_error = None;
        if target_changed {
            self.detail = None;
            self.selected_file = 0;
            self.file_offset = 0;
            self.scroll_row = 0;
            self.scroll_col = 0;
        }

        let commit_summary = if let DetailTarget::Commit(hash) = &target {
            let Some(commit) = self.selected_commit().cloned() else {
                self.detail_loading = false;
                return;
            };
            Some(ReviewSummary {
                title: commit.subject.clone(),
                subtitle: commit.short.clone(),
                kind: ReviewKind::Commit { hash: hash.clone() },
            })
        } else {
            None
        };

        let proxy = self.proxy.clone();
        let window_id = self.window.id();
        let spawned = std::thread::Builder::new()
            .name("git-detail".into())
            .spawn(move || {
                let result = match target {
                    DetailTarget::Working => {
                        let summary = ReviewSummary {
                            title: "Working tree".to_owned(),
                            subtitle: String::new(),
                            kind: ReviewKind::Working,
                        };
                        let tokens = crate::forge::ForgeTokens::default();
                        crate::review::load_detail(&repo, &summary, &tokens)
                    }
                    DetailTarget::WorkingStaged => crate::review::load_staged_detail(&repo),
                    DetailTarget::WorkingUnstaged => crate::review::load_unstaged_detail(&repo),
                    DetailTarget::Commit(_) => {
                        let summary = commit_summary.expect("commit summary present");
                        let tokens = crate::forge::ForgeTokens::default();
                        crate::review::load_detail(&repo, &summary, &tokens)
                    }
                }
                .map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::GitDetailLoaded {
                    window_id,
                    request_id,
                    result,
                });
            });

        if spawned.is_err() {
            self.detail_loading = false;
            self.detail_error = Some("Could not start reading the diff".to_owned());
        }
        self.window.request_redraw();
    }

    fn run_operation(&mut self, action: GitAction) {
        if self.busy.is_some() {
            return;
        }
        let Some(repo) = self.snapshot.as_ref().map(|snapshot| snapshot.repo.clone()) else {
            return;
        };

        self.operation_request = self.operation_request.wrapping_add(1);
        let request_id = self.operation_request;
        self.operation_scope = refresh_scope(&action);
        let label = action.label().to_owned();
        self.busy = Some(label.clone());
        self.toast = None;

        let proxy = self.proxy.clone();
        let window_id = self.window.id();
        let spawned = std::thread::Builder::new()
            .name("git-operation".into())
            .spawn(move || {
                let result = ops::apply(&repo, &action).map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::GitOperationFinished {
                    window_id,
                    request_id,
                    result,
                });
            });

        if spawned.is_err() {
            self.busy = None;
            self.toast = Some((
                "Could not start the Git operation".to_owned(),
                true,
                Instant::now(),
            ));
        }
        self.window.request_redraw();
    }

    fn restore_selection(
        &mut self,
        change_path: Option<String>,
        ref_key: Option<RefKey>,
        commit_hash: Option<String>,
        was_working: bool,
    ) {
        let entries = self.change_order();
        self.selected_change = change_path
            .and_then(|path| {
                entries
                    .iter()
                    .copied()
                    .find(|(_, index)| self.entry(*index).is_some_and(|entry| entry.path == path))
            })
            .or_else(|| entries.first().copied());

        if was_working {
            self.selected_history = 0;
        } else if let Some(hash) = commit_hash {
            self.selected_history = self
                .snapshot
                .as_ref()
                .and_then(|snapshot| {
                    snapshot
                        .history
                        .commits
                        .iter()
                        .position(|commit| commit.hash == hash)
                        .map(|index| index + 1)
                })
                .unwrap_or(0);
        } else {
            self.selected_history = self.selected_history.min(self.commit_count());
        }

        self.selected_ref = ref_key
            .and_then(|key| self.find_ref(&key))
            .or_else(|| self.ref_targets().first().copied());
        self.selected_file = self.selected_file.min(
            self.detail
                .as_ref()
                .map_or(0, |detail| detail.files.len().saturating_sub(1)),
        );
    }

    fn ref_key(&self, target: RefTarget) -> Option<RefKey> {
        let snapshot = self.snapshot.as_ref()?;
        match target {
            RefTarget::Local(index) => snapshot
                .refs
                .local_branches
                .get(index)
                .map(|branch| RefKey::Local(branch.name.clone())),
            RefTarget::Remote(index) => snapshot
                .refs
                .remote_branches
                .get(index)
                .map(|branch| RefKey::Remote(branch.name.clone())),
            RefTarget::Tag(index) => snapshot
                .refs
                .tags
                .get(index)
                .map(|tag| RefKey::Tag(tag.name.clone())),
            RefTarget::Stash(index) => snapshot
                .refs
                .stashes
                .get(index)
                .map(|stash| RefKey::Stash(stash.index)),
        }
    }

    fn find_ref(&self, key: &RefKey) -> Option<RefTarget> {
        let snapshot = self.snapshot.as_ref()?;
        match key {
            RefKey::Local(name) => snapshot
                .refs
                .local_branches
                .iter()
                .position(|branch| &branch.name == name)
                .map(RefTarget::Local),
            RefKey::Remote(name) => snapshot
                .refs
                .remote_branches
                .iter()
                .position(|branch| &branch.name == name)
                .map(RefTarget::Remote),
            RefKey::Tag(name) => snapshot
                .refs
                .tags
                .iter()
                .position(|tag| &tag.name == name)
                .map(RefTarget::Tag),
            RefKey::Stash(index) => snapshot
                .refs
                .stashes
                .iter()
                .position(|stash| stash.index == *index)
                .map(RefTarget::Stash),
        }
    }

    fn entry(&self, index: usize) -> Option<&StatusEntry> {
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.status.entries.get(index))
    }

    fn change_order(&self) -> Vec<(ListKind, usize)> {
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        let mut order = Vec::new();
        order.extend(
            snapshot
                .status
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.staged)
                .map(|(index, _)| (ListKind::Staged, index)),
        );
        order.extend(
            snapshot
                .status
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.unstaged)
                .map(|(index, _)| (ListKind::Unstaged, index)),
        );
        order
    }

    fn ref_targets(&self) -> Vec<RefTarget> {
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        let mut targets = Vec::new();
        targets.extend((0..snapshot.refs.local_branches.len()).map(RefTarget::Local));
        targets.extend((0..snapshot.refs.remote_branches.len()).map(RefTarget::Remote));
        targets.extend((0..snapshot.refs.tags.len()).map(RefTarget::Tag));
        targets.extend((0..snapshot.refs.stashes.len()).map(RefTarget::Stash));
        targets
    }

    fn commit_count(&self) -> usize {
        self.snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.history.commits.len())
    }

    fn selected_commit(&self) -> Option<&CommitInfo> {
        if self.selected_history == 0 {
            return None;
        }
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.history.commits.get(self.selected_history - 1))
    }

    fn detail_target_for_selection(&self) -> DetailTarget {
        if let Some(commit) = self.selected_commit() {
            return DetailTarget::Commit(commit.hash.clone());
        }
        match self.selected_change {
            Some((ListKind::Staged, _)) => DetailTarget::WorkingStaged,
            Some((ListKind::Unstaged, _)) => DetailTarget::WorkingUnstaged,
            None => DetailTarget::Working,
        }
    }

    fn select_change(&mut self, list: ListKind, index: usize) {
        self.selected_change = Some((list, index));
        self.selected_history = 0;
        self.focus = if self.left_tab == LeftTab::Changes {
            Focus::Changes
        } else {
            Focus::Refs
        };
        let path = self.entry(index).map(|entry| entry.path.clone());
        let wanted_target = match list {
            ListKind::Staged => DetailTarget::WorkingStaged,
            ListKind::Unstaged => DetailTarget::WorkingUnstaged,
        };
        if self.detail_target == wanted_target
            && let Some(path) = path.as_deref()
            && let Some(idx) = self
                .detail
                .as_ref()
                .and_then(|d| d.files.iter().position(|f| f.path == path))
        {
            self.selected_file = idx;
            self.file_offset = idx.saturating_sub(2);
            self.scroll_row = 0;
            self.scroll_col = 0;
        } else {
            self.pending_focus_path = path;
            self.detail_due = Some(Instant::now() + Duration::from_millis(60));
        }
        self.window.request_redraw();
    }

    fn select_ref(&mut self, target: RefTarget) {
        self.selected_ref = Some(target);
        self.focus = Focus::Refs;
        self.window.request_redraw();
    }

    fn toggle_diff_mode(&mut self) {
        self.diff_mode = self.diff_mode.toggle();
        self.scroll_row = 0;
        self.scroll_col = 0;
        self.window.request_redraw();
    }

    fn trigger_hunk_action(&mut self, kind: HunkButtonKind, hunk_index: usize) {
        if self.busy.is_some() {
            return;
        }
        let Some(file) = self
            .detail
            .as_ref()
            .and_then(|d| d.files.get(self.selected_file))
        else {
            return;
        };
        let patch_text = match patch::build_hunk_patch(file, hunk_index) {
            Ok(p) => p,
            Err(error) => {
                self.toast = Some((format!("{error:#}"), true, Instant::now()));
                self.window.request_redraw();
                return;
            }
        };
        match kind {
            HunkButtonKind::Stage => {
                self.run_operation(GitAction::StageHunk { patch: patch_text });
            }
            HunkButtonKind::Unstage => {
                self.run_operation(GitAction::UnstageHunk { patch: patch_text });
            }
            HunkButtonKind::Discard => {
                self.dialog = Some(Dialog::Confirm {
                    title: "Discard hunk".to_owned(),
                    message: format!(
                        "Discard hunk #{} in {}? This cannot be undone.",
                        hunk_index + 1,
                        file.path
                    ),
                    action: PendingAction::DiscardHunk { patch: patch_text },
                });
                self.window.request_redraw();
            }
        }
    }

    fn select_history(&mut self, index: usize) {
        let index = index.min(self.commit_count());
        let switched_to_working = index == 0 && self.detail_target != DetailTarget::Working;
        if index == 0 {
            self.selected_change = None;
        }
        if self.selected_history != index || switched_to_working {
            self.selected_history = index;
            // Rapid arrow presses should only load the commit the user lands
            // on, not every intermediate selection.
            self.detail_due = Some(Instant::now() + Duration::from_millis(120));
        }
        self.focus = Focus::History;
        self.window.request_redraw();
    }

    fn toggle_staged(&mut self, list: ListKind, index: usize) {
        let Some(entry) = self.entry(index).cloned() else {
            return;
        };
        let paths = entry_paths(&entry);
        match list {
            ListKind::Staged => self.run_operation(GitAction::Unstage { paths }),
            ListKind::Unstaged => self.run_operation(GitAction::Stage { paths }),
        }
    }

    fn request_discard(&mut self, index: usize) {
        let Some(entry) = self.entry(index).cloned() else {
            return;
        };
        self.dialog = Some(Dialog::Confirm {
            title: "Discard changes".to_owned(),
            message: format!("Discard changes in {}?", entry.display_path()),
            action: PendingAction::Discard {
                paths: entry_paths(&entry),
                untracked: entry.untracked,
            },
        });
        self.window.request_redraw();
    }

    fn checkout_ref(&mut self, target: RefTarget) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        match target {
            RefTarget::Local(index) => {
                let Some(branch) = snapshot.refs.local_branches.get(index) else {
                    return;
                };
                if branch.current {
                    return;
                }
                self.run_operation(GitAction::Checkout {
                    branch: branch.name.clone(),
                    track: false,
                    local: branch.name.clone(),
                });
            }
            RefTarget::Remote(index) => {
                let Some(branch) = snapshot.refs.remote_branches.get(index) else {
                    return;
                };
                let local_name = branch
                    .name
                    .rsplit_once('/')
                    .map(|(_, name)| name)
                    .unwrap_or(&branch.name)
                    .to_owned();
                let exists = snapshot
                    .refs
                    .local_branches
                    .iter()
                    .any(|local| local.name == local_name);
                if exists {
                    self.run_operation(GitAction::Checkout {
                        branch: local_name.clone(),
                        track: false,
                        local: local_name,
                    });
                } else {
                    self.run_operation(GitAction::Checkout {
                        branch: branch.name.clone(),
                        track: true,
                        local: local_name,
                    });
                }
            }
            RefTarget::Stash(index) => {
                if let Some(stash) = snapshot.refs.stashes.get(index) {
                    self.run_operation(GitAction::StashPop { index: stash.index });
                }
            }
            RefTarget::Tag(_) => {}
        }
    }

    fn merge_ref(&mut self, target: RefTarget) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let name = match target {
            RefTarget::Local(index) => snapshot.refs.local_branches.get(index).map(|b| &b.name),
            RefTarget::Remote(index) => snapshot.refs.remote_branches.get(index).map(|b| &b.name),
            _ => None,
        };
        let Some(name) = name else {
            return;
        };
        if snapshot.status.branch.as_deref() == Some(name) {
            return;
        }
        self.run_operation(GitAction::Merge {
            branch: name.clone(),
        });
    }

    fn delete_ref(&mut self, target: RefTarget) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let RefTarget::Local(index) = target else {
            return;
        };
        let Some(branch) = snapshot.refs.local_branches.get(index) else {
            return;
        };
        if branch.current {
            return;
        }
        self.dialog = Some(Dialog::Confirm {
            title: "Delete branch".to_owned(),
            message: format!("Delete branch {}?", branch.name),
            action: PendingAction::DeleteBranch {
                name: branch.name.clone(),
            },
        });
        self.window.request_redraw();
    }

    fn stash_pop(&mut self, target: RefTarget) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let RefTarget::Stash(index) = target else {
            return;
        };
        if let Some(stash) = snapshot.refs.stashes.get(index) {
            self.run_operation(GitAction::StashPop { index: stash.index });
        }
    }

    fn stash_drop(&mut self, target: RefTarget) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let RefTarget::Stash(index) = target else {
            return;
        };
        let Some(stash) = snapshot.refs.stashes.get(index) else {
            return;
        };
        self.dialog = Some(Dialog::Confirm {
            title: "Delete stash".to_owned(),
            message: format!("Delete {}?", stash.name),
            action: PendingAction::DropStash { index: stash.index },
        });
        self.window.request_redraw();
    }

    fn request_new_branch(&mut self) {
        self.dialog = Some(Dialog::Input {
            title: "New branch".to_owned(),
            prompt: "Branch name".to_owned(),
            value: String::new(),
            action: InputAction::NewBranch,
        });
        self.window.request_redraw();
    }

    fn commit(&mut self) {
        if self.message.trim().is_empty() {
            return;
        }
        let staged = self
            .snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.status.staged_count());
        if staged == 0 {
            return;
        }
        self.run_operation(GitAction::Commit {
            message: self.message.clone(),
            amend: self.amend,
        });
    }

    fn push(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let Some(branch) = snapshot.status.branch.clone() else {
            return;
        };
        self.run_operation(GitAction::Push {
            branch,
            set_upstream: snapshot.status.upstream.is_none(),
        });
    }

    fn stash_save(&mut self) {
        let has_changes = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.status.entries.is_empty());
        if !has_changes {
            return;
        }
        self.run_operation(GitAction::StashSave {
            message: self.message.trim().to_owned(),
            include_untracked: true,
        });
    }

    fn confirm_dialog(&mut self) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        match dialog {
            Dialog::Confirm { action, .. } => match action {
                PendingAction::Discard { paths, untracked } => {
                    self.run_operation(GitAction::Discard { paths, untracked });
                }
                PendingAction::DiscardHunk { patch } => {
                    self.run_operation(GitAction::DiscardHunk { patch });
                }
                PendingAction::DeleteBranch { name } => {
                    self.run_operation(GitAction::DeleteBranch { name, force: false });
                }
                PendingAction::DropStash { index } => {
                    self.run_operation(GitAction::StashDrop { index });
                }
            },
            Dialog::Input { value, action, .. } => {
                if value.trim().is_empty() {
                    return;
                }
                match action {
                    InputAction::NewBranch => {
                        self.run_operation(GitAction::CreateBranch {
                            name: value.trim().to_owned(),
                            checkout: true,
                        });
                    }
                }
            }
        }
        self.window.request_redraw();
    }

    fn cancel_dialog(&mut self) {
        self.dialog = None;
        self.window.request_redraw();
    }

    fn on_ime(&mut self, text: &str) {
        if text.chars().any(char::is_control) {
            return;
        }
        match &mut self.dialog {
            Some(Dialog::Input { value, .. }) => {
                value.push_str(text);
                self.window.request_redraw();
            }
            Some(Dialog::Confirm { .. }) => {}
            None if self.focus == Focus::Message => {
                self.message.push_str(text);
                self.window.request_redraw();
            }
            None => {}
        }
    }

    fn on_key(&mut self, event: KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }

        let command = self.modifiers.super_key() || self.modifiers.control_key();

        if self.dialog.is_some() {
            self.on_dialog_key(event);
            return;
        }

        if command && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyW)) {
            self.close_requested = true;
            return;
        }

        if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
            if self.focus == Focus::Message {
                self.focus = if self.left_tab == LeftTab::Changes {
                    Focus::Changes
                } else {
                    Focus::Refs
                };
                self.window.request_redraw();
            } else {
                self.close_requested = true;
            }
            return;
        }

        if command
            && self.modifiers.shift_key()
            && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV))
        {
            self.toggle_diff_mode();
            return;
        }

        if matches!(event.logical_key, Key::Named(NamedKey::Tab)) {
            self.focus = match self.focus {
                Focus::Changes | Focus::Refs => Focus::History,
                Focus::History => Focus::Detail,
                Focus::Detail => Focus::Message,
                Focus::Message => {
                    if self.left_tab == LeftTab::Changes {
                        Focus::Changes
                    } else {
                        Focus::Refs
                    }
                }
            };
            self.window.request_redraw();
            return;
        }

        if self.focus == Focus::Message {
            self.on_message_key(event, command);
            return;
        }

        let layout = self.layout();
        match self.focus {
            Focus::Changes => match &event.logical_key {
                Key::Named(NamedKey::ArrowUp) => self.move_change(&layout, -1),
                Key::Named(NamedKey::ArrowDown) => self.move_change(&layout, 1),
                Key::Named(NamedKey::PageUp) => {
                    self.move_change(&layout, -(layout.left_visible as isize));
                }
                Key::Named(NamedKey::PageDown) => {
                    self.move_change(&layout, layout.left_visible as isize);
                }
                Key::Named(NamedKey::Home) => {
                    if let Some((list, index)) = self.change_order().first().copied() {
                        self.select_change(list, index);
                    }
                }
                Key::Named(NamedKey::End) => {
                    if let Some((list, index)) = self.change_order().last().copied() {
                        self.select_change(list, index);
                    }
                }
                Key::Named(NamedKey::Enter) | Key::Named(NamedKey::Space) => {
                    if let Some((list, index)) = self.selected_change {
                        self.toggle_staged(list, index);
                    }
                }
                Key::Named(NamedKey::Delete) | Key::Named(NamedKey::Backspace) => {
                    if let Some((list, index)) = self.selected_change
                        && list == ListKind::Unstaged
                    {
                        self.request_discard(index);
                    }
                }
                Key::Character(character) if character.as_str() == "r" && !command => {
                    self.start_snapshot();
                }
                _ => {}
            },
            Focus::Refs => match &event.logical_key {
                Key::Named(NamedKey::ArrowUp) => self.move_ref(&layout, -1),
                Key::Named(NamedKey::ArrowDown) => self.move_ref(&layout, 1),
                Key::Named(NamedKey::PageUp) => {
                    self.move_ref(&layout, -(layout.left_visible as isize));
                }
                Key::Named(NamedKey::PageDown) => {
                    self.move_ref(&layout, layout.left_visible as isize);
                }
                Key::Named(NamedKey::Home) => {
                    if let Some(target) = self.ref_targets().first().copied() {
                        self.select_ref(target);
                    }
                }
                Key::Named(NamedKey::End) => {
                    if let Some(target) = self.ref_targets().last().copied() {
                        self.select_ref(target);
                    }
                }
                Key::Named(NamedKey::Enter) => {
                    if let Some(target) = self.selected_ref {
                        self.checkout_ref(target);
                    }
                }
                Key::Character(character) if !command => match character.as_str() {
                    "n" => self.request_new_branch(),
                    "m" => {
                        if let Some(target) = self.selected_ref {
                            self.merge_ref(target);
                        }
                    }
                    "d" => {
                        if let Some(target) = self.selected_ref {
                            self.delete_ref(target);
                        }
                    }
                    "r" => self.start_snapshot(),
                    _ => {}
                },
                _ => {}
            },
            Focus::History => match &event.logical_key {
                Key::Named(NamedKey::ArrowUp) => {
                    self.select_history(self.selected_history.saturating_sub(1));
                }
                Key::Named(NamedKey::ArrowDown) => {
                    self.select_history(self.selected_history + 1);
                }
                Key::Named(NamedKey::PageUp) => {
                    self.select_history(
                        self.selected_history.saturating_sub(layout.history_visible),
                    );
                }
                Key::Named(NamedKey::PageDown) => {
                    self.select_history(self.selected_history + layout.history_visible);
                }
                Key::Named(NamedKey::Home) => self.select_history(0),
                Key::Named(NamedKey::End) => self.select_history(self.commit_count()),
                Key::Character(character) if character.as_str() == "r" && !command => {
                    self.start_snapshot();
                }
                _ => {}
            },
            Focus::Detail => {
                let file_count = self.detail.as_ref().map_or(0, |detail| detail.files.len());
                let diff_rows = self
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.files.get(self.selected_file))
                    .map_or(0, |file| diff_view::total_rows(file, self.diff_mode));
                let max_row = diff_rows.saturating_sub(layout.diff_visible);

                match &event.logical_key {
                    Key::Named(NamedKey::ArrowUp) => {
                        self.selected_file = self.selected_file.saturating_sub(1);
                        self.file_offset = self.file_offset.min(self.selected_file);
                        self.scroll_row = 0;
                        self.window.request_redraw();
                    }
                    Key::Named(NamedKey::ArrowDown) => {
                        if file_count > 0 {
                            self.selected_file = (self.selected_file + 1).min(file_count - 1);
                            self.scroll_row = 0;
                            self.window.request_redraw();
                        }
                    }
                    Key::Named(NamedKey::PageUp) => {
                        self.scroll_row = self.scroll_row.saturating_sub(layout.diff_visible);
                        self.window.request_redraw();
                    }
                    Key::Named(NamedKey::PageDown) => {
                        self.scroll_row = (self.scroll_row + layout.diff_visible).min(max_row);
                        self.window.request_redraw();
                    }
                    Key::Named(NamedKey::Home) => {
                        self.scroll_row = 0;
                        self.window.request_redraw();
                    }
                    Key::Named(NamedKey::End) => {
                        self.scroll_row = max_row;
                        self.window.request_redraw();
                    }
                    Key::Named(NamedKey::ArrowLeft) => {
                        self.scroll_col = self.scroll_col.saturating_sub(4);
                        self.window.request_redraw();
                    }
                    Key::Named(NamedKey::ArrowRight) => {
                        self.scroll_col = (self.scroll_col + 4).min(4000);
                        self.window.request_redraw();
                    }
                    _ => {}
                }
            }
            Focus::Message => {}
        }
    }

    fn on_message_key(&mut self, event: KeyEvent, command: bool) {
        let paste = (command
            && !self.modifiers.alt_key()
            && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)))
            || (self.modifiers.shift_key()
                && matches!(event.physical_key, PhysicalKey::Code(KeyCode::Insert)));
        if paste {
            self.paste_message();
            return;
        }

        match &event.logical_key {
            Key::Named(NamedKey::Space) => {
                self.message.push(' ');
                self.window.request_redraw();
            }
            Key::Named(NamedKey::Backspace) => {
                self.message.pop();
                self.window.request_redraw();
            }
            Key::Named(NamedKey::Enter) => self.commit(),
            Key::Character(character) if !command && !self.modifiers.alt_key() => {
                let text = character.as_str();
                if !text.is_empty() && text.chars().all(|ch| !ch.is_control()) {
                    self.message.push_str(text);
                    self.window.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn paste_message(&mut self) {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        let text = self
            .clipboard
            .as_mut()
            .and_then(|clipboard| clipboard.get_text().ok());
        let Some(text) = text else {
            self.toast = Some((
                "Could not read text from the clipboard".into(),
                true,
                Instant::now(),
            ));
            self.window.request_redraw();
            return;
        };
        append_pasted_message(&mut self.message, &text);
        self.window.request_redraw();
    }

    fn on_dialog_key(&mut self, event: KeyEvent) {
        let mut confirm = false;
        let mut cancel = false;

        if let Some(dialog) = &mut self.dialog {
            match dialog {
                Dialog::Confirm { .. } => match event.logical_key {
                    Key::Named(NamedKey::Enter) => confirm = true,
                    Key::Named(NamedKey::Escape) => cancel = true,
                    _ => {}
                },
                Dialog::Input { value, .. } => match event.logical_key {
                    Key::Named(NamedKey::Enter) => {
                        if !value.trim().is_empty() {
                            confirm = true;
                        }
                    }
                    Key::Named(NamedKey::Escape) => cancel = true,
                    Key::Named(NamedKey::Backspace) => {
                        value.pop();
                    }
                    Key::Named(NamedKey::Space) => value.push(' '),
                    Key::Character(character) => {
                        let text = character.as_str();
                        if !text.is_empty() && text.chars().all(|ch| !ch.is_control()) {
                            value.push_str(text);
                        }
                    }
                    _ => {}
                },
            }
        }

        if cancel {
            self.cancel_dialog();
        } else if confirm {
            self.confirm_dialog();
        } else {
            self.window.request_redraw();
        }
    }

    fn move_change(&mut self, _layout: &Layout, delta: isize) {
        let order = self.change_order();
        if order.is_empty() {
            return;
        }
        let current = self
            .selected_change
            .and_then(|selected| order.iter().position(|item| *item == selected))
            .unwrap_or(0);
        let next = (current as isize + delta).clamp(0, order.len() as isize - 1) as usize;
        let (list, index) = order[next];
        self.select_change(list, index);
    }

    fn move_ref(&mut self, _layout: &Layout, delta: isize) {
        let targets = self.ref_targets();
        if targets.is_empty() {
            return;
        }
        let current = self
            .selected_ref
            .and_then(|selected| targets.iter().position(|target| *target == selected))
            .unwrap_or(0);
        let next = (current as isize + delta).clamp(0, targets.len() as isize - 1) as usize;
        self.select_ref(targets[next]);
    }

    fn on_mouse(&mut self, state: ElementState, button: MouseButton, _config: &Config) {
        if state != ElementState::Pressed || button != MouseButton::Left {
            return;
        }

        let layout = self.layout();
        let x = self.cursor.x as f32;
        let y = self.cursor.y as f32;

        if self.dialog.is_some() {
            if let Some(panel) = layout.dialog_panel
                && !panel.contains(x, y)
            {
                return;
            }
            if let Some((confirm, rect)) = layout.dialog_buttons.first()
                && rect.contains(x, y)
            {
                if *confirm {
                    if let Some(Dialog::Input { value, .. }) = &self.dialog
                        && value.trim().is_empty()
                    {
                        return;
                    }
                    self.confirm_dialog();
                } else {
                    self.cancel_dialog();
                }
            } else if let Some((_, rect)) = layout.dialog_buttons.get(1)
                && rect.contains(x, y)
            {
                self.cancel_dialog();
            }
            return;
        }

        for (action, rect, enabled) in &layout.header_buttons {
            if *enabled && rect.contains(x, y) {
                match action {
                    HeaderAction::Fetch => self.run_operation(GitAction::Fetch),
                    HeaderAction::Pull => {
                        if self
                            .snapshot
                            .as_ref()
                            .is_some_and(|snapshot| snapshot.status.upstream.is_some())
                        {
                            self.run_operation(GitAction::Pull);
                        } else {
                            self.toast = Some((
                                "The branch has no upstream configured".to_owned(),
                                true,
                                Instant::now(),
                            ));
                            self.window.request_redraw();
                        }
                    }
                    HeaderAction::Push => self.push(),
                    HeaderAction::Refresh => self.start_snapshot(),
                }
                return;
            }
        }

        if layout.tabs[0].contains(x, y) {
            self.left_tab = LeftTab::Changes;
            self.focus = Focus::Changes;
            self.window.request_redraw();
            return;
        }
        if layout.tabs[1].contains(x, y) {
            self.left_tab = LeftTab::Refs;
            self.focus = Focus::Refs;
            self.window.request_redraw();
            return;
        }

        if layout.list_area.contains(x, y) {
            if self.left_tab == LeftTab::Changes {
                if let Some((row, rect)) = layout
                    .change_rows
                    .iter()
                    .find(|(_, rect)| rect.contains(x, y))
                {
                    match row {
                        ChangeRowKind::Section(_) => {}
                        ChangeRowKind::Entry(list, index) => {
                            let scale = self.renderer.scale_factor() as f32;
                            if *list == ListKind::Staged {
                                if x >= rect.right() - 24.0 * scale {
                                    self.toggle_staged(*list, *index);
                                } else {
                                    self.select_change(*list, *index);
                                }
                            } else if x >= rect.right() - 24.0 * scale {
                                self.request_discard(*index);
                            } else if x >= rect.right() - 48.0 * scale {
                                self.toggle_staged(*list, *index);
                            } else {
                                self.select_change(*list, *index);
                            }
                        }
                    }
                }
            } else if let Some((row, _)) =
                layout.ref_rows.iter().find(|(_, rect)| rect.contains(x, y))
                && let RefRowKind::Target(target) = row
            {
                let now = Instant::now();
                let double = self.last_ref_click.is_some_and(|(time, last)| {
                    last == *target && now.duration_since(time) < Duration::from_millis(400)
                });
                self.select_ref(*target);
                if double {
                    self.last_ref_click = None;
                    self.activate_ref(*target);
                } else {
                    self.last_ref_click = Some((now, *target));
                }
            }
            return;
        }

        for (action, rect, enabled) in &layout.left_actions {
            if *enabled && rect.contains(x, y) {
                match action {
                    LeftAction::StageAll => self.run_operation(GitAction::StageAll),
                    LeftAction::UnstageAll => self.run_operation(GitAction::UnstageAll),
                    LeftAction::AbortMerge => self.run_operation(GitAction::AbortMerge),
                    LeftAction::NewBranch => self.request_new_branch(),
                    LeftAction::Checkout => {
                        if let Some(target) = self.selected_ref {
                            self.checkout_ref(target);
                        }
                    }
                    LeftAction::Merge => {
                        if let Some(target) = self.selected_ref {
                            self.merge_ref(target);
                        }
                    }
                    LeftAction::Delete => {
                        if let Some(target) = self.selected_ref {
                            self.delete_ref(target);
                        }
                    }
                    LeftAction::StashPop => {
                        if let Some(target) = self.selected_ref {
                            self.stash_pop(target);
                        }
                    }
                    LeftAction::StashDrop => {
                        if let Some(target) = self.selected_ref {
                            self.stash_drop(target);
                        }
                    }
                }
                return;
            }
        }

        if layout.center.contains(x, y) {
            if let Some((index, _)) = layout
                .history_rows
                .iter()
                .find(|(_, rect)| rect.contains(x, y))
            {
                self.select_history(*index);
            } else {
                self.focus = Focus::History;
                self.window.request_redraw();
            }
            return;
        }

        if layout.right.contains(x, y) {
            if self
                .diff_mode_button
                .is_some_and(|rect| rect.contains(x, y))
            {
                self.toggle_diff_mode();
                return;
            }
            if let Some((kind, hunk_index)) = self
                .hunk_buttons
                .iter()
                .find(|(_, _, rect)| rect.contains(x, y))
                .map(|(kind, idx, _)| (*kind, *idx))
            {
                self.trigger_hunk_action(kind, hunk_index);
                return;
            }
            if let Some(files) = layout.file_list
                && files.contains(x, y)
                && let Some((index, _)) = layout
                    .file_rows
                    .iter()
                    .find(|(_, rect)| rect.contains(x, y))
            {
                self.selected_file = *index;
                self.scroll_row = 0;
                self.scroll_col = 0;
                self.focus = Focus::Detail;
                self.window.request_redraw();
                return;
            }
            if layout.diff_area.is_some_and(|area| area.contains(x, y)) {
                self.focus = Focus::Detail;
                self.window.request_redraw();
                return;
            }
            self.focus = Focus::Detail;
            self.window.request_redraw();
            return;
        }

        if layout.message.contains(x, y) {
            self.focus = Focus::Message;
            self.window.request_redraw();
            return;
        }

        for (action, rect, enabled) in &layout.panel_buttons {
            if *enabled && rect.contains(x, y) {
                match action {
                    PanelAction::Commit => self.commit(),
                    PanelAction::Amend => {
                        self.amend = !self.amend;
                        self.window.request_redraw();
                    }
                    PanelAction::Stash => self.stash_save(),
                }
                return;
            }
        }
    }

    fn activate_ref(&mut self, target: RefTarget) {
        match target {
            RefTarget::Stash(_) => self.stash_pop(target),
            _ => self.checkout_ref(target),
        }
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta, _config: &Config) {
        let layout = self.layout();
        let x = self.cursor.x as f32;
        let y = self.cursor.y as f32;
        let steps = match delta {
            MouseScrollDelta::LineDelta(_, y) => (y * 3.0).round() as isize,
            MouseScrollDelta::PixelDelta(position) => {
                (position.y as f32 / self.renderer.cell_metrics().height).round() as isize
            }
        };
        if steps == 0 {
            return;
        }

        if layout.list_area.contains(x, y) {
            if self.left_tab == LeftTab::Changes {
                let max = self.change_row_count().saturating_sub(layout.left_visible);
                self.changes_offset =
                    (self.changes_offset as isize - steps).clamp(0, max as isize) as usize;
            } else {
                let max = self.ref_row_count().saturating_sub(layout.left_visible);
                self.refs_offset =
                    (self.refs_offset as isize - steps).clamp(0, max as isize) as usize;
            }
        } else if layout.center.contains(x, y) {
            let max = (self.commit_count() + 1).saturating_sub(layout.history_visible);
            self.history_offset =
                (self.history_offset as isize - steps).clamp(0, max as isize) as usize;
        } else if let Some(files) = layout.file_list
            && files.contains(x, y)
        {
            let count = self.detail.as_ref().map_or(0, |detail| detail.files.len());
            let max = count.saturating_sub(layout.files_visible);
            self.file_offset = (self.file_offset as isize - steps).clamp(0, max as isize) as usize;
        } else if let Some(diff) = layout.diff_area
            && diff.contains(x, y)
        {
            let total = self
                .detail
                .as_ref()
                .and_then(|detail| detail.files.get(self.selected_file))
                .map_or(0, |file| diff_view::total_rows(file, self.diff_mode));
            let max = total.saturating_sub(layout.diff_visible) as isize;
            self.scroll_row = (self.scroll_row as isize - steps).clamp(0, max) as usize;
        }

        self.window.request_redraw();
    }

    fn change_row_count(&self) -> usize {
        let snapshot = match &self.snapshot {
            Some(snapshot) => snapshot,
            None => return 0,
        };
        let staged = snapshot.status.staged_count();
        let unstaged = snapshot.status.unstaged_count();
        2 + staged + unstaged
    }

    fn ref_row_count(&self) -> usize {
        let Some(snapshot) = &self.snapshot else {
            return 0;
        };
        let sections = if snapshot.refs.stashes.is_empty() {
            3
        } else {
            4
        };
        sections
            + snapshot.refs.local_branches.len()
            + snapshot.refs.remote_branches.len()
            + snapshot.refs.tags.len()
            + snapshot.refs.stashes.len()
    }

    fn layout(&mut self) -> Layout {
        let size = self.window.inner_size();
        let width = size.width.max(1) as f32;
        let height = size.height.max(1) as f32;
        let scale = self.renderer.scale_factor() as f32;
        let metrics = self.renderer.cell_metrics();
        let padding = ui::px(ui::GUTTER, scale);

        let header = Rect::new(0.0, 0.0, width, ui::px(ui::HEADER_HEIGHT, scale));
        let footer_height = ui::px(ui::FOOTER_HEIGHT, scale);
        let commit_height = ui::px(84.0, scale);
        let footer = Rect::new(0.0, (height - footer_height).max(0.0), width, footer_height);
        let commit_panel = Rect::new(
            0.0,
            (footer.y - commit_height).max(header.bottom()),
            width,
            commit_height,
        );
        let body = Rect::new(
            0.0,
            header.bottom(),
            width,
            (commit_panel.y - header.bottom()).max(1.0),
        );

        let left_max = (body.width * 0.32).max(ui::px(220.0, scale));
        let left_min = ui::px(250.0, scale).min(left_max);
        let left_width = ui::px(300.0, scale).clamp(left_min, left_max);
        let left = Rect::new(body.x, body.y, left_width, body.height);
        let min_center = ui::px(220.0, scale).min(body.width * 0.25);
        let max_right = (body.width - left_width - min_center).max(1.0);
        let right_width = (body.width * 0.38).clamp(ui::px(240.0, scale).min(max_right), max_right);
        let center = Rect::new(
            left.right() + 1.0,
            body.y,
            (body.right() - left.right() - 1.0 - right_width - 1.0).max(1.0),
            body.height,
        );
        let right = Rect::new(
            center.right() + 1.0,
            body.y,
            (body.right() - center.right() - 1.0).max(1.0),
            body.height,
        );

        let button_height = ui::px(ui::BUTTON_HEIGHT, scale);
        let button_y = (header.height - button_height) / 2.0;
        let gap = 6.0 * scale;
        let refresh_width = ui::px(92.0, scale);
        let push_width = ui::px(58.0, scale);
        let pull_width = ui::px(58.0, scale);
        let fetch_width = ui::px(66.0, scale);
        let refresh = Rect::new(
            width - padding - refresh_width,
            button_y,
            refresh_width,
            button_height,
        );
        let push = Rect::new(
            refresh.x - gap - push_width,
            button_y,
            push_width,
            button_height,
        );
        let pull = Rect::new(
            push.x - gap - pull_width,
            button_y,
            pull_width,
            button_height,
        );
        let fetch = Rect::new(
            pull.x - gap - fetch_width,
            button_y,
            fetch_width,
            button_height,
        );

        let busy = self.busy.is_some();
        let has_snapshot = self.snapshot.is_some();
        let has_upstream = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.status.upstream.is_some());
        let has_branch = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.status.branch.is_some());
        let header_buttons = vec![
            (HeaderAction::Fetch, fetch, has_snapshot && !busy),
            (
                HeaderAction::Pull,
                pull,
                has_snapshot && has_upstream && !busy,
            ),
            (
                HeaderAction::Push,
                push,
                has_snapshot && has_branch && !busy,
            ),
            (HeaderAction::Refresh, refresh, has_snapshot && !busy),
        ];

        let tabs_height = ui::px(32.0, scale);
        let half = left.width / 2.0;
        let tabs = [
            Rect::new(left.x, left.y, half, tabs_height),
            Rect::new(
                left.x + half,
                left.y,
                (left.width - half).max(1.0),
                tabs_height,
            ),
        ];

        let actions_height = ui::px(76.0, scale);
        let actions = Rect::new(
            left.x,
            (left.bottom() - actions_height).max(left.y + tabs_height),
            left.width,
            actions_height,
        );
        let list_area = Rect::new(
            left.x,
            left.y + tabs_height,
            left.width,
            (actions.y - left.y - tabs_height).max(1.0),
        );

        let left_actions = self.build_left_actions(actions, scale);
        let (change_rows, left_visible) = self.build_change_rows(list_area, scale);
        let (ref_rows, ref_visible) = self.build_ref_rows(list_area, scale);

        let center_header_height = ui::px(34.0, scale);
        let history_list = Rect::new(
            center.x,
            center.y + center_header_height,
            center.width,
            (center.height - center_header_height).max(1.0),
        );
        let (history_rows, history_visible) = self.build_history_rows(history_list, scale);

        let detail_header = Rect::new(
            right.x + padding,
            right.y + padding * 0.6,
            (right.width - padding * 2.0).max(1.0),
            ui::px(76.0, scale),
        );
        let detail = self.detail.as_ref();
        let files = detail.map(|_| {
            let file_h = (right.height * 0.30)
                .clamp(90.0 * scale, 210.0 * scale)
                .min((right.bottom() - detail_header.bottom() - 40.0 * scale).max(60.0 * scale));
            Rect::new(right.x, detail_header.bottom(), right.width, file_h)
        });
        let (file_rows, files_visible) = self.build_file_rows(files, scale);
        let (diff_area, diff_title) = files
            .map(|area| {
                let title = Rect::new(
                    area.x + padding,
                    area.bottom() + padding * 0.5,
                    (area.width - padding * 2.0).max(1.0),
                    (28.0 * scale).round(),
                );
                let text = Rect::new(
                    area.x + padding,
                    title.bottom(),
                    (area.width - padding * 2.0).max(1.0),
                    (right.bottom() - title.bottom() - padding).max(1.0),
                );
                (Some(text), Some(title))
            })
            .unwrap_or((None, None));
        let diff_visible = diff_area
            .map(|area| (area.height / metrics.height).floor().max(1.0) as usize)
            .unwrap_or(1);

        let panel_button_height = ui::px(ui::BUTTON_HEIGHT, scale);
        let panel_button_y = commit_panel.y + (commit_panel.height - panel_button_height) / 2.0;
        let panel_gap = 6.0 * scale;
        let commit_width = ui::px(84.0, scale);
        let amend_width = ui::px(76.0, scale);
        let stash_width = ui::px(64.0, scale);
        let commit_rect = Rect::new(
            width - padding - commit_width,
            panel_button_y,
            commit_width,
            panel_button_height,
        );
        let amend_rect = Rect::new(
            commit_rect.x - panel_gap - amend_width,
            panel_button_y,
            amend_width,
            panel_button_height,
        );
        let stash_rect = Rect::new(
            amend_rect.x - panel_gap - stash_width,
            panel_button_y,
            stash_width,
            panel_button_height,
        );
        let message = Rect::new(
            padding,
            panel_button_y,
            (stash_rect.x - panel_gap - padding).max(1.0),
            panel_button_height,
        );

        let staged = self
            .snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.status.staged_count());
        let has_changes = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.status.entries.is_empty());
        let panel_buttons = vec![
            (
                PanelAction::Stash,
                stash_rect,
                has_snapshot && has_changes && !busy,
            ),
            (PanelAction::Amend, amend_rect, has_snapshot && !busy),
            (
                PanelAction::Commit,
                commit_rect,
                has_snapshot && !busy && staged > 0 && !self.message.trim().is_empty(),
            ),
        ];

        let (dialog_panel, dialog_buttons, dialog_input) = self.build_dialog_layout(scale);

        Layout {
            header,
            footer,
            left,
            center,
            right,
            tabs,
            list_area,
            header_buttons,
            left_actions,
            change_rows,
            ref_rows,
            history_rows,
            history_area: history_list,
            detail_header,
            file_list: files,
            file_rows,
            diff_area,
            diff_title,
            commit_panel,
            message,
            panel_buttons,
            dialog_buttons,
            dialog_panel,
            dialog_input,
            padding,
            left_visible: if self.left_tab == LeftTab::Changes {
                left_visible
            } else {
                ref_visible
            },
            history_visible,
            files_visible,
            diff_visible,
        }
    }

    fn build_left_actions(&self, area: Rect, scale: f32) -> Vec<(LeftAction, Rect, bool)> {
        let busy = self.busy.is_some();
        let mut actions = Vec::new();
        let height = ui::px(28.0, scale);
        let gap = ui::px(5.0, scale);
        let start_x = area.x + ui::px(8.0, scale);
        let right = area.right() - ui::px(8.0, scale);
        let mut x = start_x;
        let mut y = area.y + (area.height - height * 2.0 - gap) / 2.0;

        let mut push = |action: LeftAction, label_width: f32, enabled: bool| {
            if x + label_width > right && x > start_x {
                x = start_x;
                y += height + gap;
            }
            let rect = Rect::new(x, y, label_width, height);
            actions.push((action, rect, enabled));
            x += label_width + gap;
        };

        if self.left_tab == LeftTab::Changes {
            let has_unstaged = self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.status.unstaged_count() > 0);
            let has_staged = self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.status.staged_count() > 0);
            push(
                LeftAction::StageAll,
                ui::px(100.0, scale),
                has_unstaged && !busy,
            );
            push(
                LeftAction::UnstageAll,
                ui::px(108.0, scale),
                has_staged && !busy,
            );
            let has_conflicts = self.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.status.entries.iter().any(|entry| entry.conflicted)
            });
            if has_conflicts {
                push(LeftAction::AbortMerge, ui::px(82.0, scale), !busy);
            }
        } else {
            push(LeftAction::NewBranch, ui::px(64.0, scale), !busy);
            if let Some(target) = self.selected_ref {
                match target {
                    RefTarget::Local(index) => {
                        let current = self
                            .snapshot
                            .as_ref()
                            .and_then(|snapshot| snapshot.refs.local_branches.get(index))
                            .is_some_and(|branch| branch.current);
                        push(LeftAction::Checkout, ui::px(82.0, scale), !current && !busy);
                        push(LeftAction::Merge, ui::px(62.0, scale), !current && !busy);
                        push(LeftAction::Delete, ui::px(66.0, scale), !current && !busy);
                    }
                    RefTarget::Remote(_) => {
                        push(LeftAction::Checkout, ui::px(82.0, scale), !busy);
                    }
                    RefTarget::Stash(_) => {
                        push(LeftAction::StashPop, ui::px(46.0, scale), !busy);
                        push(LeftAction::StashDrop, ui::px(50.0, scale), !busy);
                    }
                    RefTarget::Tag(_) => {}
                }
            }
        }

        actions
    }

    fn rebuild_row_kinds(&mut self) {
        self.change_row_kinds.clear();
        self.ref_row_kinds.clear();
        let Some(snapshot) = &self.snapshot else {
            return;
        };

        self.change_row_kinds.push(ChangeRowKind::Section("Staged"));
        self.change_row_kinds.extend(
            snapshot
                .status
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.staged)
                .map(|(index, _)| ChangeRowKind::Entry(ListKind::Staged, index)),
        );
        self.change_row_kinds
            .push(ChangeRowKind::Section("Changes"));
        self.change_row_kinds.extend(
            snapshot
                .status
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.unstaged)
                .map(|(index, _)| ChangeRowKind::Entry(ListKind::Unstaged, index)),
        );

        self.ref_row_kinds.push(RefRowKind::Section("Branches"));
        self.ref_row_kinds.extend(
            (0..snapshot.refs.local_branches.len())
                .map(|index| RefRowKind::Target(RefTarget::Local(index))),
        );
        self.ref_row_kinds.push(RefRowKind::Section("Remotes"));
        self.ref_row_kinds.extend(
            (0..snapshot.refs.remote_branches.len())
                .map(|index| RefRowKind::Target(RefTarget::Remote(index))),
        );
        self.ref_row_kinds.push(RefRowKind::Section("Tags"));
        self.ref_row_kinds.extend(
            (0..snapshot.refs.tags.len()).map(|index| RefRowKind::Target(RefTarget::Tag(index))),
        );
        if !snapshot.refs.stashes.is_empty() {
            self.ref_row_kinds.push(RefRowKind::Section("Stash"));
            self.ref_row_kinds.extend(
                (0..snapshot.refs.stashes.len())
                    .map(|index| RefRowKind::Target(RefTarget::Stash(index))),
            );
        }
    }

    fn build_change_rows(&mut self, area: Rect, scale: f32) -> (Vec<(ChangeRowKind, Rect)>, usize) {
        let row_height = ui::px(32.0, scale);
        let visible = (area.height / row_height).floor().max(1.0) as usize;
        let mut rows = Vec::new();
        if self.snapshot.is_none() {
            return (rows, visible);
        }

        let selected = self.selected_change.and_then(|selected| {
            self.change_row_kinds.iter().position(|kind| {
                matches!(kind, ChangeRowKind::Entry(list, value) if (*list, *value) == selected)
            })
        });
        if let Some(position) = selected {
            if position < self.changes_offset {
                self.changes_offset = position;
            }
            if position >= self.changes_offset + visible {
                self.changes_offset = position + 1 - visible;
            }
        }
        let len = self.change_row_kinds.len();
        self.changes_offset = self.changes_offset.min(len.saturating_sub(visible));

        let start = self.changes_offset;
        let end = (start + visible).min(len);
        for (position, kind) in self
            .change_row_kinds
            .iter()
            .enumerate()
            .take(end)
            .skip(start)
        {
            rows.push((
                *kind,
                Rect::new(
                    area.x + 6.0 * scale,
                    area.y + (position - start) as f32 * row_height,
                    (area.width - 12.0 * scale).max(1.0),
                    row_height - 2.0,
                ),
            ));
        }

        (rows, visible)
    }

    fn build_ref_rows(&mut self, area: Rect, scale: f32) -> (Vec<(RefRowKind, Rect)>, usize) {
        let row_height = ui::px(32.0, scale);
        let visible = (area.height / row_height).floor().max(1.0) as usize;
        let mut rows = Vec::new();
        if self.snapshot.is_none() {
            return (rows, visible);
        }

        let selected = self.selected_ref.and_then(|target| {
            self.ref_row_kinds
                .iter()
                .position(|kind| matches!(kind, RefRowKind::Target(value) if *value == target))
        });
        if let Some(position) = selected {
            if position < self.refs_offset {
                self.refs_offset = position;
            }
            if position >= self.refs_offset + visible {
                self.refs_offset = position + 1 - visible;
            }
        }
        let len = self.ref_row_kinds.len();
        self.refs_offset = self.refs_offset.min(len.saturating_sub(visible));

        let start = self.refs_offset;
        let end = (start + visible).min(len);
        for (position, kind) in self.ref_row_kinds.iter().enumerate().take(end).skip(start) {
            rows.push((
                *kind,
                Rect::new(
                    area.x + 6.0 * scale,
                    area.y + (position - start) as f32 * row_height,
                    (area.width - 12.0 * scale).max(1.0),
                    row_height - 2.0,
                ),
            ));
        }

        (rows, visible)
    }

    fn build_history_rows(&mut self, area: Rect, scale: f32) -> (Vec<(usize, Rect)>, usize) {
        let row_height = ui::px(40.0, scale);
        let visible = (area.height / row_height).floor().max(1.0) as usize;
        let total = self.commit_count() + 1;

        if self.selected_history < self.history_offset {
            self.history_offset = self.selected_history;
        }
        if self.selected_history >= self.history_offset + visible {
            self.history_offset = self.selected_history + 1 - visible;
        }
        self.history_offset = self.history_offset.min(total.saturating_sub(visible));

        let start = self.history_offset;
        let end = (start + visible).min(total);
        let rows = (start..end)
            .map(|index| {
                (
                    index,
                    Rect::new(
                        area.x + 6.0 * scale,
                        area.y + (index - start) as f32 * row_height,
                        (area.width - 12.0 * scale).max(1.0),
                        row_height - 2.0,
                    ),
                )
            })
            .collect();

        (rows, visible)
    }

    fn build_file_rows(&mut self, area: Option<Rect>, scale: f32) -> (Vec<(usize, Rect)>, usize) {
        let Some(area) = area else {
            return (Vec::new(), 1);
        };
        let title_height = ui::px(28.0, scale);
        let row_height = ui::px(32.0, scale);
        let visible = ((area.height - title_height) / row_height).floor().max(1.0) as usize;
        let total = self.detail.as_ref().map_or(0, |detail| detail.files.len());

        if self.selected_file < self.file_offset {
            self.file_offset = self.selected_file;
        }
        if self.selected_file >= self.file_offset + visible {
            self.file_offset = self.selected_file + 1 - visible;
        }
        self.file_offset = self.file_offset.min(total.saturating_sub(visible));

        let start = self.file_offset;
        let end = (start + visible).min(total);
        let rows = (start..end)
            .map(|index| {
                (
                    index,
                    Rect::new(
                        area.x,
                        area.y + title_height + (index - start) as f32 * row_height,
                        area.width,
                        row_height - 1.0,
                    ),
                )
            })
            .collect();

        (rows, visible)
    }

    fn build_dialog_layout(&self, scale: f32) -> (Option<Rect>, Vec<(bool, Rect)>, Option<Rect>) {
        if self.dialog.is_none() {
            return (None, Vec::new(), None);
        }

        let size = self.window.inner_size();
        let width = size.width.max(1) as f32;
        let height = size.height.max(1) as f32;
        let panel_width = (460.0 * scale).min(width - 40.0 * scale);
        let panel_height = (190.0 * scale).min(height - 40.0 * scale);
        let panel = Rect::new(
            (width - panel_width) / 2.0,
            (height - panel_height) / 2.0,
            panel_width,
            panel_height,
        );

        let button_height = (30.0 * scale).round();
        let button_width = (82.0 * scale).round();
        let confirm = Rect::new(
            panel.right() - 12.0 * scale - button_width,
            panel.bottom() - 12.0 * scale - button_height,
            button_width,
            button_height,
        );
        let cancel = Rect::new(
            confirm.x - 8.0 * scale - button_width,
            confirm.y,
            button_width,
            button_height,
        );

        let input = matches!(self.dialog, Some(Dialog::Input { .. })).then(|| {
            Rect::new(
                panel.x + 14.0 * scale,
                panel.y + 92.0 * scale,
                panel.width - 28.0 * scale,
                (30.0 * scale).round(),
            )
        });

        (Some(panel), vec![(true, confirm), (false, cancel)], input)
    }

    fn draw(&mut self, config: &Config) {
        if self.window.is_minimized().unwrap_or(false) {
            return;
        }
        let theme = &config.theme;
        let scale = self.renderer.scale_factor() as f32;
        let metrics = self.renderer.cell_metrics();
        let ui_font = self.renderer.physical(config.ui_font_size);
        let tokens = Tokens::new(ui_font, scale);
        let cursor = (self.cursor.x as f32, self.cursor.y as f32);
        let layout = self.layout();

        let mut quads = Vec::new();
        let mut labels = Vec::new();

        quads.push(Quad::new(
            0.0,
            0.0,
            self.window.inner_size().width.max(1) as f32,
            self.window.inner_size().height.max(1) as f32,
            to_linear(theme.background, 1.0),
        ));

        if self.dialog.is_some() {
            self.draw_dialog(theme, scale, ui_font, &layout, &mut quads, &mut labels);
            let scene = Scene {
                panes: Vec::new(),
                labels,
                quads,
                images: Vec::new(),
                overlay_quads: Vec::new(),
            };
            if let Err(error) = self.renderer.render(&scene, theme) {
                log::error!("git dialog render failed: {error:#}");
            }
            return;
        }

        self.draw_header(theme, scale, ui_font, &layout, &mut quads, &mut labels);
        self.draw_left(theme, scale, ui_font, &layout, &mut quads, &mut labels);
        self.draw_history(theme, scale, ui_font, &layout, &mut quads, &mut labels);
        let mut scene_panes = Vec::new();
        let mut diff_frames: Vec<(Rect, Frame)> = Vec::new();
        let context = DrawContext {
            theme,
            scale,
            metrics,
            tokens,
            cursor,
        };
        self.draw_detail(&context, &layout, &mut diff_frames, &mut quads, &mut labels);
        for (idx, (area, frame)) in diff_frames.iter().enumerate() {
            scene_panes.push(PaneLayer {
                id: u64::MAX - 1 - idx as u64,
                content: *area,
                frame,
                dirty: true,
                dirty_rows: None,
                scroll_shift: 0,
                ghost: None,
                text_occlusion: None,
                dimmed: false,
            });
        }
        self.draw_commit_panel(theme, scale, ui_font, &layout, &mut quads, &mut labels);
        self.draw_footer(theme, scale, ui_font, &layout, &mut quads, &mut labels);

        let focus_rect = match self.focus {
            Focus::Changes | Focus::Refs => layout.left,
            Focus::History => layout.center,
            Focus::Detail => layout.right,
            Focus::Message => layout.message,
        };
        ui::focus_ring(&mut quads, focus_rect, theme, scale);

        let scene = Scene {
            panes: scene_panes,
            labels,
            quads,
            images: Vec::new(),
            overlay_quads: Vec::new(),
        };
        if let Err(error) = self.renderer.render(&scene, theme) {
            log::error!("git window render failed: {error:#}");
        }
    }

    fn draw_header(
        &self,
        theme: &Theme,
        scale: f32,
        ui_font: f32,
        layout: &Layout,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        quads.push(Quad::new(
            layout.header.x,
            layout.header.y,
            layout.header.width,
            layout.header.height,
            to_linear(theme.sidebar_background, 1.0),
        ));
        quads.push(Quad::new(
            layout.header.x,
            layout.header.bottom() - 1.0,
            layout.header.width,
            1.0,
            to_linear(theme.border, 1.0),
        ));

        let tokens = Tokens::new(ui_font, scale);
        let cursor = (self.cursor.x as f32, self.cursor.y as f32);
        let actions_x = layout
            .header_buttons
            .first()
            .map_or(layout.header.right() - layout.padding, |(_, rect, _)| {
                rect.x
            });
        let context_width = (actions_x - layout.padding - ui::px(16.0, scale)).max(1.0);

        labels.push(Label {
            text: "Git".into(),
            x: layout.padding,
            y: layout.header.y + ui::px(8.0, scale),
            width: ui::px(54.0, scale),
            font_size: tokens.title,
            color: theme.sidebar_text,
            bold: true,
        });

        let repo = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.repo.display().to_string())
            .unwrap_or_else(|| self.directory.display().to_string());
        labels.push(Label {
            text: repo,
            x: layout.padding + ui::px(54.0, scale),
            y: layout.header.y + ui::px(11.0, scale),
            width: context_width,
            font_size: tokens.small,
            color: theme.sidebar_text_dim,
            bold: false,
        });

        let subtitle = match &self.snapshot {
            None => "Loading repository…".to_owned(),
            Some(snapshot) => {
                let branch = snapshot.status.branch.clone().unwrap_or_else(|| {
                    if snapshot.status.detached {
                        "Detached HEAD".to_owned()
                    } else {
                        "no branch".to_owned()
                    }
                });
                let mut value = branch;
                if let Some(upstream) = &snapshot.status.upstream {
                    value.push_str(&format!(
                        " · {upstream}  ↑{} ↓{}",
                        snapshot.status.ahead, snapshot.status.behind
                    ));
                }
                value
            }
        };
        labels.push(Label {
            text: subtitle,
            x: layout.padding + ui::px(54.0, scale),
            y: layout.header.y + ui::px(32.0, scale),
            width: context_width,
            font_size: tokens.caption,
            color: theme.accent,
            bold: false,
        });

        for (action, rect, enabled) in &layout.header_buttons {
            let text = match action {
                HeaderAction::Fetch => "Fetch",
                HeaderAction::Pull => "Pull",
                HeaderAction::Push => "Push",
                HeaderAction::Refresh => "Refresh",
            };
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: *rect,
                    label: text,
                    kind: if *action == HeaderAction::Refresh {
                        ButtonKind::Ghost
                    } else {
                        ButtonKind::Secondary
                    },
                    enabled: *enabled,
                    hovered: rect.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );
        }
    }

    fn draw_left(
        &self,
        theme: &Theme,
        scale: f32,
        ui_font: f32,
        layout: &Layout,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        quads.push(Quad::new(
            layout.left.x,
            layout.left.y,
            layout.left.width,
            layout.left.height,
            to_linear(theme.sidebar_background, 1.0),
        ));
        quads.push(Quad::new(
            layout.left.right() - 1.0,
            layout.left.y,
            1.0,
            layout.left.height,
            to_linear(theme.border, 1.0),
        ));

        let tokens = Tokens::new(ui_font, scale);
        let cursor = (self.cursor.x as f32, self.cursor.y as f32);
        let tabs = ["Changes", "Refs"];
        for (index, rect) in layout.tabs.iter().enumerate() {
            let active = (index == 0 && self.left_tab == LeftTab::Changes)
                || (index == 1 && self.left_tab == LeftTab::Refs);
            let hovered = rect.contains(cursor.0, cursor.1);
            quads.push(Quad::new(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                to_linear(
                    if active {
                        theme.sidebar_active
                    } else if hovered {
                        theme.sidebar_hover
                    } else {
                        theme.sidebar_background
                    },
                    1.0,
                ),
            ));
            if active {
                quads.push(Quad::new(
                    rect.x,
                    rect.bottom() - (2.0 * scale).max(1.0),
                    rect.width,
                    (2.0 * scale).max(1.0),
                    to_linear(theme.accent, 1.0),
                ));
            }
            labels.push(Label {
                text: tabs[index].into(),
                x: rect.x + 10.0 * scale,
                y: rect.y + (rect.height - tokens.caption * 1.35) / 2.0,
                width: (rect.width - 14.0 * scale).max(1.0),
                font_size: tokens.caption,
                color: if active {
                    theme.sidebar_text
                } else {
                    theme.sidebar_text_dim
                },
                bold: active,
            });
        }

        if self.left_tab == LeftTab::Changes {
            self.draw_change_rows(theme, scale, ui_font, layout, quads, labels);
        } else {
            self.draw_ref_rows(theme, scale, ui_font, layout, quads, labels);
        }

        for (action, rect, enabled) in &layout.left_actions {
            let text = match action {
                LeftAction::StageAll => "Stage all",
                LeftAction::UnstageAll => "Unstage all",
                LeftAction::AbortMerge => "Abort",
                LeftAction::NewBranch => "New",
                LeftAction::Checkout => "Checkout",
                LeftAction::Merge => "Merge",
                LeftAction::Delete => "Delete",
                LeftAction::StashPop => "Pop",
                LeftAction::StashDrop => "Drop",
            };
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: *rect,
                    label: text,
                    kind: ButtonKind::Ghost,
                    enabled: *enabled,
                    hovered: rect.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );
        }
    }

    fn draw_change_rows(
        &self,
        theme: &Theme,
        scale: f32,
        ui_font: f32,
        layout: &Layout,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let tokens = Tokens::new(ui_font, scale);
        let cursor = (self.cursor.x as f32, self.cursor.y as f32);
        let Some(snapshot) = &self.snapshot else {
            ui::skeleton_rows(quads, layout.list_area, 4, theme, scale);
            return;
        };

        for (kind, rect) in &layout.change_rows {
            match kind {
                ChangeRowKind::Section(title) => {
                    let text = match *title {
                        "Staged" => format!("Staged {}", snapshot.status.staged_count()),
                        "Changes" => format!("Changes {}", snapshot.status.unstaged_count()),
                        _ => (*title).into(),
                    };
                    labels.push(Label {
                        text,
                        x: rect.x + 8.0 * scale,
                        y: rect.y + (rect.height - tokens.caption * 1.35) / 2.0,
                        width: (rect.width - 16.0 * scale).max(1.0),
                        font_size: tokens.caption,
                        color: theme.sidebar_text_dim,
                        bold: true,
                    });
                }
                ChangeRowKind::Entry(list, index) => {
                    let Some(entry) = snapshot.status.entries.get(*index) else {
                        continue;
                    };
                    let selected = self.selected_change == Some((*list, *index));
                    let hovered = rect.contains(cursor.0, cursor.1);
                    if selected || hovered {
                        quads.push(Quad::new(
                            rect.x,
                            rect.y,
                            rect.width,
                            rect.height,
                            to_linear(
                                if selected {
                                    theme.sidebar_active
                                } else {
                                    theme.sidebar_hover
                                },
                                1.0,
                            ),
                        ));
                    }
                    if selected {
                        quads.push(Quad::new(
                            rect.x,
                            rect.y,
                            2.0 * scale,
                            rect.height,
                            to_linear(theme.accent, 1.0),
                        ));
                    }

                    let color = change_color(entry.kind, theme);
                    labels.push(Label {
                        text: entry.kind.code().into(),
                        x: rect.x + 10.0 * scale,
                        y: rect.y + (rect.height - tokens.small * 1.35) / 2.0,
                        width: 20.0 * scale,
                        font_size: tokens.small,
                        color,
                        bold: true,
                    });
                    labels.push(Label {
                        text: entry.display_path(),
                        x: rect.x + 32.0 * scale,
                        y: rect.y + (rect.height - tokens.small * 1.35) / 2.0,
                        width: (rect.width - 94.0 * scale).max(1.0),
                        font_size: tokens.small,
                        color: theme.sidebar_text,
                        bold: selected,
                    });

                    if *list == ListKind::Staged {
                        labels.push(Label {
                            text: "−".into(),
                            x: rect.right() - 22.0 * scale,
                            y: rect.y + (rect.height - tokens.body * 1.35) / 2.0,
                            width: 16.0 * scale,
                            font_size: tokens.body,
                            color: theme.sidebar_text_dim,
                            bold: false,
                        });
                    } else {
                        labels.push(Label {
                            text: "+".into(),
                            x: rect.right() - 48.0 * scale,
                            y: rect.y + (rect.height - tokens.body * 1.35) / 2.0,
                            width: 16.0 * scale,
                            font_size: tokens.body,
                            color: theme.diff_add_text,
                            bold: true,
                        });
                        labels.push(Label {
                            text: "×".into(),
                            x: rect.right() - 22.0 * scale,
                            y: rect.y + (rect.height - tokens.body * 1.35) / 2.0,
                            width: 16.0 * scale,
                            font_size: tokens.body,
                            color: theme.sidebar_text_dim,
                            bold: false,
                        });
                    }
                }
            }
        }

        if snapshot.status.entries.is_empty() {
            ui::empty_state(
                quads,
                labels,
                layout.list_area,
                "Working tree clean",
                "No pending changes. You can switch branches or review the history.",
                theme,
                tokens,
            );
        } else {
            ui::scrollbar(
                quads,
                layout.list_area,
                self.changes_offset,
                self.change_row_count(),
                layout.left_visible,
                theme,
                scale,
            );
        }
    }

    fn draw_ref_rows(
        &self,
        theme: &Theme,
        scale: f32,
        ui_font: f32,
        layout: &Layout,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let tokens = Tokens::new(ui_font, scale);
        let cursor = (self.cursor.x as f32, self.cursor.y as f32);
        let Some(snapshot) = &self.snapshot else {
            ui::skeleton_rows(quads, layout.list_area, 5, theme, scale);
            return;
        };

        for (kind, rect) in &layout.ref_rows {
            match kind {
                RefRowKind::Section(title) => {
                    labels.push(Label {
                        text: (*title).into(),
                        x: rect.x + 8.0 * scale,
                        y: rect.y + (rect.height - tokens.caption * 1.35) / 2.0,
                        width: (rect.width - 16.0 * scale).max(1.0),
                        font_size: tokens.caption,
                        color: theme.sidebar_text_dim,
                        bold: true,
                    });
                }
                RefRowKind::Target(target) => {
                    let selected = self.selected_ref == Some(*target);
                    let hovered = rect.contains(cursor.0, cursor.1);
                    if selected || hovered {
                        quads.push(Quad::new(
                            rect.x,
                            rect.y,
                            rect.width,
                            rect.height,
                            to_linear(
                                if selected {
                                    theme.sidebar_active
                                } else {
                                    theme.sidebar_hover
                                },
                                1.0,
                            ),
                        ));
                        quads.push(Quad::new(
                            rect.x,
                            rect.y,
                            2.0 * scale,
                            rect.height,
                            to_linear(theme.accent, 1.0),
                        ));
                    }

                    let (text, color, bold) = match *target {
                        RefTarget::Local(index) => {
                            let Some(branch) = snapshot.refs.local_branches.get(index) else {
                                continue;
                            };
                            let marker = if branch.current { "* " } else { "  " };
                            (
                                format!("{marker}{}", branch.name),
                                if branch.current {
                                    theme.accent
                                } else {
                                    theme.sidebar_text
                                },
                                branch.current || selected,
                            )
                        }
                        RefTarget::Remote(index) => {
                            let Some(branch) = snapshot.refs.remote_branches.get(index) else {
                                continue;
                            };
                            (
                                format!("  {}", branch.name),
                                theme.sidebar_text_dim,
                                selected,
                            )
                        }
                        RefTarget::Tag(index) => {
                            let Some(tag) = snapshot.refs.tags.get(index) else {
                                continue;
                            };
                            (format!("  {}", tag.name), theme.diff_hunk_text, selected)
                        }
                        RefTarget::Stash(index) => {
                            let Some(stash) = snapshot.refs.stashes.get(index) else {
                                continue;
                            };
                            (
                                format!("  {}  {}", stash.name, stash.message),
                                theme.sidebar_text,
                                selected,
                            )
                        }
                    };

                    labels.push(Label {
                        text,
                        x: rect.x + 10.0 * scale,
                        y: rect.y + (rect.height - tokens.small * 1.35) / 2.0,
                        width: (rect.width - 18.0 * scale).max(1.0),
                        font_size: tokens.small,
                        color,
                        bold,
                    });
                }
            }
        }

        if self.ref_row_count() == 0 {
            ui::empty_state(
                quads,
                labels,
                layout.list_area,
                "No refs",
                "No branches, remotes, tags, or stashes to show.",
                theme,
                tokens,
            );
        } else {
            ui::scrollbar(
                quads,
                layout.list_area,
                self.refs_offset,
                self.ref_row_count(),
                layout.left_visible,
                theme,
                scale,
            );
        }
    }

    fn draw_history(
        &self,
        theme: &Theme,
        scale: f32,
        ui_font: f32,
        layout: &Layout,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let tokens = Tokens::new(ui_font, scale);
        let cursor = (self.cursor.x as f32, self.cursor.y as f32);
        if self.snapshot.is_none() {
            quads.push(Quad::new(
                layout.center.x,
                layout.center.y,
                layout.center.width,
                layout.center.height,
                to_linear(theme.background, 1.0),
            ));
            ui::skeleton_rows(quads, layout.history_area, 6, theme, scale);
            return;
        }
        quads.push(Quad::new(
            layout.center.x,
            layout.center.y,
            layout.center.width,
            layout.center.height,
            to_linear(theme.background, 1.0),
        ));
        quads.push(Quad::new(
            layout.center.x,
            layout.center.bottom() - 1.0,
            layout.center.width,
            1.0,
            to_linear(theme.border, 1.0),
        ));

        labels.push(Label {
            text: "History".into(),
            x: layout.center.x + layout.padding,
            y: layout.center.y + ui::px(8.0, scale),
            width: (layout.center.width - layout.padding * 2.0).max(1.0),
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: true,
        });

        for (index, rect) in &layout.history_rows {
            let selected = *index == self.selected_history;
            let hovered = rect.contains(cursor.0, cursor.1);
            if selected || hovered {
                quads.push(Quad::new(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    to_linear(
                        if selected {
                            theme.sidebar_active
                        } else {
                            theme.sidebar_hover
                        },
                        1.0,
                    ),
                ));
                quads.push(Quad::new(
                    rect.x,
                    rect.y,
                    2.0 * scale,
                    rect.height,
                    to_linear(theme.accent, 1.0),
                ));
            }

            if *index == 0 {
                let (staged, unstaged) = self.snapshot.as_ref().map_or((0, 0), |snapshot| {
                    (
                        snapshot.status.staged_count(),
                        snapshot.status.unstaged_count(),
                    )
                });
                quads.push(Quad::rounded(
                    rect.x + 12.0 * scale,
                    rect.y + rect.height / 2.0 - 3.0 * scale,
                    6.0 * scale,
                    6.0 * scale,
                    3.0 * scale,
                    to_linear(theme.accent, 1.0),
                ));
                labels.push(Label {
                    text: "Working tree".into(),
                    x: rect.x + 26.0 * scale,
                    y: rect.y + ui::px(5.0, scale),
                    width: (rect.width - 32.0 * scale).max(1.0),
                    font_size: tokens.small,
                    color: theme.sidebar_text,
                    bold: true,
                });
                labels.push(Label {
                    text: format!("{staged} staged · {unstaged} changes"),
                    x: rect.x + 26.0 * scale,
                    y: rect.y + ui::px(23.0, scale),
                    width: (rect.width - 32.0 * scale).max(1.0),
                    font_size: tokens.caption,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
                continue;
            }

            let Some(commit) = self
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.history.commits.get(index - 1))
            else {
                continue;
            };

            quads.push(Quad::rounded(
                rect.x + 12.0 * scale,
                rect.y + rect.height / 2.0 - 3.0 * scale,
                6.0 * scale,
                6.0 * scale,
                3.0 * scale,
                to_linear(theme.diff_hunk_text, 1.0),
            ));
            labels.push(Label {
                text: commit.short.clone(),
                x: rect.x + 24.0 * scale,
                y: rect.y + ui::px(5.0, scale),
                width: 58.0 * scale,
                font_size: tokens.small,
                color: theme.accent,
                bold: false,
            });
            labels.push(Label {
                text: commit.subject.clone(),
                x: rect.x + 84.0 * scale,
                y: rect.y + ui::px(5.0, scale),
                width: (rect.width - 90.0 * scale).max(1.0),
                font_size: tokens.small,
                color: theme.sidebar_text,
                bold: selected,
            });
            labels.push(Label {
                text: format!("{} · {}", commit.author, commit.date),
                x: rect.x + 84.0 * scale,
                y: rect.y + ui::px(23.0, scale),
                width: (rect.width * 0.55).max(1.0),
                font_size: tokens.caption,
                color: theme.sidebar_text_dim,
                bold: false,
            });
            if !commit.refs.is_empty() {
                labels.push(Label {
                    text: commit.refs.join("  ·  "),
                    x: rect.x + rect.width * 0.6,
                    y: rect.y + ui::px(23.0, scale),
                    width: (rect.width * 0.4 - 8.0 * scale).max(1.0),
                    font_size: tokens.caption,
                    color: theme.diff_hunk_text,
                    bold: false,
                });
            }
        }

        if self.commit_count() == 0 {
            ui::empty_state(
                quads,
                labels,
                layout.history_area,
                "No history",
                "This repository does not have any commits yet.",
                theme,
                tokens,
            );
        } else {
            ui::scrollbar(
                quads,
                layout.history_area,
                self.history_offset,
                self.commit_count() + 1,
                layout.history_visible,
                theme,
                scale,
            );
        }
    }

    fn draw_detail(
        &mut self,
        context: &DrawContext<'_>,
        layout: &Layout,
        diff_frames: &mut Vec<(Rect, Frame)>,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let DrawContext {
            theme,
            scale,
            metrics,
            tokens,
            cursor,
        } = *context;

        quads.push(Quad::new(
            layout.right.x,
            layout.right.y,
            layout.right.width,
            layout.right.height,
            to_linear(theme.background, 1.0),
        ));
        quads.push(Quad::new(
            layout.right.x,
            layout.right.y,
            1.0,
            layout.right.height,
            to_linear(theme.border, 1.0),
        ));

        let (title, subtitle) = if self.selected_history == 0 {
            let (staged, unstaged) = self.snapshot.as_ref().map_or((0, 0), |snapshot| {
                (
                    snapshot.status.staged_count(),
                    snapshot.status.unstaged_count(),
                )
            });
            (
                "Working tree".to_owned(),
                format!("{staged} staged · {unstaged} changes"),
            )
        } else if let Some(commit) = self.selected_commit() {
            (
                format!("#{} {}", commit.short, commit.subject),
                format!(
                    "{} · {}{}",
                    commit.author,
                    commit.date,
                    refs_suffix(&commit.refs)
                ),
            )
        } else {
            ("Detail".to_owned(), String::new())
        };

        labels.push(Label {
            text: title,
            x: layout.detail_header.x,
            y: layout.detail_header.y,
            width: layout.detail_header.width,
            font_size: tokens.section,
            color: theme.sidebar_text,
            bold: true,
        });
        labels.push(Label {
            text: subtitle,
            x: layout.detail_header.x,
            y: layout.detail_header.y + ui::px(24.0, scale),
            width: layout.detail_header.width,
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });

        if self.detail_loading {
            labels.push(Label {
                text: "Loading diff…".into(),
                x: layout.detail_header.x,
                y: layout.detail_header.y + ui::px(44.0, scale),
                width: layout.detail_header.width,
                font_size: tokens.small,
                color: theme.sidebar_text_dim,
                bold: false,
            });
        } else if let Some(error) = &self.detail_error {
            labels.push(Label {
                text: error.clone(),
                x: layout.detail_header.x,
                y: layout.detail_header.y + ui::px(44.0, scale),
                width: layout.detail_header.width,
                font_size: tokens.caption,
                color: theme.diff_remove_text,
                bold: false,
            });
        }

        let Some(detail) = &self.detail else {
            if !self.detail_loading && self.detail_error.is_none() {
                ui::empty_state(
                    quads,
                    labels,
                    layout.right,
                    "Nothing selected",
                    "Select a commit or working tree change to view its diff.",
                    theme,
                    tokens,
                );
            }
            return;
        };

        if let Some(files) = layout.file_list {
            labels.push(Label {
                text: format!("Files · {}", detail.files.len()),
                x: files.x + layout.padding,
                y: files.y + ui::px(5.0, scale),
                width: (files.width - layout.padding * 2.0).max(1.0),
                font_size: tokens.caption,
                color: theme.sidebar_text_dim,
                bold: true,
            });

            for (index, rect) in &layout.file_rows {
                let Some(file) = detail.files.get(*index) else {
                    continue;
                };
                let selected = *index == self.selected_file;
                let hovered = rect.contains(cursor.0, cursor.1);
                if selected || hovered {
                    quads.push(Quad::new(
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        to_linear(
                            if selected {
                                theme.sidebar_active
                            } else {
                                theme.sidebar_hover
                            },
                            1.0,
                        ),
                    ));
                    quads.push(Quad::new(
                        rect.x,
                        rect.y,
                        2.0 * scale,
                        rect.height,
                        to_linear(theme.accent, 1.0),
                    ));
                }
                labels.push(Label {
                    text: file_status_code(file.status).into(),
                    x: rect.x + 10.0 * scale,
                    y: rect.y + (rect.height - tokens.small * 1.35) / 2.0,
                    width: 18.0 * scale,
                    font_size: tokens.small,
                    color: file_status_color(file.status, theme),
                    bold: true,
                });
                labels.push(Label {
                    text: file.path.clone(),
                    x: rect.x + 30.0 * scale,
                    y: rect.y + (rect.height - tokens.small * 1.35) / 2.0,
                    width: (rect.width - 130.0 * scale).max(1.0),
                    font_size: tokens.small,
                    color: theme.sidebar_text,
                    bold: selected,
                });
                labels.push(Label {
                    text: format!("+{} −{}", file.additions, file.deletions),
                    x: rect.right() - 90.0 * scale,
                    y: rect.y + (rect.height - tokens.caption * 1.35) / 2.0,
                    width: 80.0 * scale,
                    font_size: tokens.caption,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            }
            ui::scrollbar(
                quads,
                files,
                self.file_offset,
                detail.files.len(),
                layout.files_visible,
                theme,
                scale,
            );
        }

        let Some(file) = detail.files.get(self.selected_file) else {
            self.hunk_buttons.clear();
            self.diff_mode_button = None;
            return;
        };
        self.hunk_buttons.clear();
        self.diff_mode_button = None;
        let stage_tag = match self.detail_target {
            DetailTarget::WorkingStaged => " [Staged]",
            DetailTarget::WorkingUnstaged => " [Unstaged]",
            DetailTarget::Working | DetailTarget::Commit(_) => "",
        };
        if let Some(title) = layout.diff_title {
            let toggle_w = ui::px(64.0, scale);
            let toggle_h = ui::px(22.0, scale).min(title.height);
            let toggle_rect = Rect::new(
                title.right() - toggle_w,
                title.y + (title.height - toggle_h) / 2.0,
                toggle_w,
                toggle_h,
            );
            self.diff_mode_button = Some(toggle_rect);
            let hovered = toggle_rect.contains(cursor.0, cursor.1);
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: toggle_rect,
                    label: self.diff_mode.label(),
                    kind: if self.diff_mode == DiffViewMode::SideBySide {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Secondary
                    },
                    enabled: true,
                    hovered,
                    focused: false,
                },
                theme,
                tokens,
            );
            labels.push(Label {
                text: format!(
                    "{}{stage_tag}  ·  +{} −{}",
                    file.path, file.additions, file.deletions
                ),
                x: title.x,
                y: title.y + ui::px(4.0, scale),
                width: (title.width - toggle_w - ui::px(8.0, scale)).max(1.0),
                font_size: tokens.small,
                color: theme.sidebar_text,
                bold: true,
            });
        }

        if let Some(area) = layout.diff_area {
            quads.push(Quad::new(
                area.x - layout.padding,
                area.y,
                area.width + layout.padding * 2.0,
                area.height,
                to_linear(theme.background, 1.0),
            ));
            if file.binary {
                labels.push(Label {
                    text: "Binary file".into(),
                    x: area.x,
                    y: area.y,
                    width: area.width,
                    font_size: tokens.small,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            } else if file.lines.is_empty() {
                labels.push(Label {
                    text: "No text changes".into(),
                    x: area.x,
                    y: area.y,
                    width: area.width,
                    font_size: tokens.small,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            } else {
                let can_patch_hunks = !file.truncated
                    && !file.untracked
                    && matches!(
                        self.detail_target,
                        DetailTarget::WorkingUnstaged | DetailTarget::WorkingStaged
                    );
                let reserve_hunk = can_patch_hunks || self.diff_mode == DiffViewMode::SideBySide;
                let output = build_file_diff(
                    file,
                    self.diff_mode,
                    area,
                    metrics,
                    theme,
                    self.scroll_row,
                    self.scroll_col,
                    reserve_hunk,
                    quads,
                    scale,
                );
                *diff_frames = output.panes;
                let busy = self.busy.is_some();
                for overlay in &output.hunk_overlays {
                    let mut right_edge = overlay.rect.right() - ui::px(4.0, scale);
                    let btn_h = (overlay.rect.height - ui::px(2.0, scale)).max(ui::px(14.0, scale));
                    let btn_y = overlay.rect.y + (overlay.rect.height - btn_h) * 0.5;
                    if can_patch_hunks {
                        match self.detail_target {
                            DetailTarget::WorkingUnstaged => {
                                let discard_w = ui::px(54.0, scale);
                                let discard_rect =
                                    Rect::new(right_edge - discard_w, btn_y, discard_w, btn_h);
                                right_edge = discard_rect.x - ui::px(4.0, scale);
                                let stage_w = ui::px(48.0, scale);
                                let stage_rect =
                                    Rect::new(right_edge - stage_w, btn_y, stage_w, btn_h);
                                right_edge = stage_rect.x - ui::px(6.0, scale);
                                ui::button(
                                    quads,
                                    labels,
                                    ButtonSpec {
                                        rect: stage_rect,
                                        label: "Stage",
                                        kind: ButtonKind::Primary,
                                        enabled: !busy,
                                        hovered: stage_rect.contains(cursor.0, cursor.1),
                                        focused: false,
                                    },
                                    theme,
                                    tokens,
                                );
                                ui::button(
                                    quads,
                                    labels,
                                    ButtonSpec {
                                        rect: discard_rect,
                                        label: "Discard",
                                        kind: ButtonKind::Danger,
                                        enabled: !busy,
                                        hovered: discard_rect.contains(cursor.0, cursor.1),
                                        focused: false,
                                    },
                                    theme,
                                    tokens,
                                );
                                self.hunk_buttons.push((
                                    HunkButtonKind::Stage,
                                    overlay.hunk_index,
                                    stage_rect,
                                ));
                                self.hunk_buttons.push((
                                    HunkButtonKind::Discard,
                                    overlay.hunk_index,
                                    discard_rect,
                                ));
                            }
                            DetailTarget::WorkingStaged => {
                                let unstage_w = ui::px(60.0, scale);
                                let unstage_rect =
                                    Rect::new(right_edge - unstage_w, btn_y, unstage_w, btn_h);
                                right_edge = unstage_rect.x - ui::px(6.0, scale);
                                ui::button(
                                    quads,
                                    labels,
                                    ButtonSpec {
                                        rect: unstage_rect,
                                        label: "Unstage",
                                        kind: ButtonKind::Secondary,
                                        enabled: !busy,
                                        hovered: unstage_rect.contains(cursor.0, cursor.1),
                                        focused: false,
                                    },
                                    theme,
                                    tokens,
                                );
                                self.hunk_buttons.push((
                                    HunkButtonKind::Unstage,
                                    overlay.hunk_index,
                                    unstage_rect,
                                ));
                            }
                            DetailTarget::Working | DetailTarget::Commit(_) => {}
                        }
                    }
                    if reserve_hunk {
                        labels.push(Label {
                            text: overlay.header.clone(),
                            x: overlay.rect.x + ui::px(6.0, scale),
                            y: overlay.rect.y + (overlay.rect.height - tokens.caption * 1.35) * 0.5,
                            width: (right_edge - overlay.rect.x - ui::px(6.0, scale)).max(1.0),
                            font_size: tokens.caption,
                            color: theme.diff_hunk_text,
                            bold: false,
                        });
                    }
                }
                ui::scrollbar(
                    quads,
                    area,
                    self.scroll_row,
                    output.total_rows,
                    layout.diff_visible,
                    theme,
                    scale,
                );
            }
        }
    }

    fn draw_commit_panel(
        &self,
        theme: &Theme,
        scale: f32,
        ui_font: f32,
        layout: &Layout,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        quads.push(Quad::new(
            layout.commit_panel.x,
            layout.commit_panel.y,
            layout.commit_panel.width,
            layout.commit_panel.height,
            to_linear(theme.sidebar_background, 1.0),
        ));
        quads.push(Quad::new(
            layout.commit_panel.x,
            layout.commit_panel.y,
            layout.commit_panel.width,
            1.0,
            to_linear(theme.border, 1.0),
        ));

        let tokens = Tokens::new(ui_font, scale);
        let cursor = (self.cursor.x as f32, self.cursor.y as f32);
        quads.push(Quad::new(
            layout.message.x,
            layout.message.y,
            layout.message.width,
            layout.message.height,
            to_linear(theme.background, 1.0),
        ));
        push_outline(
            quads,
            layout.message,
            1.0,
            to_linear(
                if self.focus == Focus::Message {
                    theme.accent
                } else {
                    theme.border
                },
                1.0,
            ),
        );

        let text = if self.message.is_empty() {
            "Commit message…".to_owned()
        } else if self.focus == Focus::Message {
            format!("{}▌", self.message)
        } else {
            self.message.clone()
        };
        labels.push(Label {
            text,
            x: layout.message.x + 10.0 * scale,
            y: layout.message.y + (layout.message.height - tokens.small * 1.35) / 2.0,
            width: (layout.message.width - 18.0 * scale).max(1.0),
            font_size: tokens.small,
            color: if self.message.is_empty() {
                theme.sidebar_text_dim
            } else {
                theme.sidebar_text
            },
            bold: false,
        });

        for (action, rect, enabled) in &layout.panel_buttons {
            let text = match action {
                PanelAction::Commit => "Commit",
                PanelAction::Amend => "Amend",
                PanelAction::Stash => "Stash",
            };
            let primary = matches!(action, PanelAction::Commit)
                || matches!(action, PanelAction::Amend) && self.amend;
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: *rect,
                    label: text,
                    kind: if primary {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Ghost
                    },
                    enabled: *enabled,
                    hovered: rect.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );
        }
    }

    fn draw_footer(
        &self,
        theme: &Theme,
        scale: f32,
        ui_font: f32,
        layout: &Layout,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        quads.push(Quad::new(
            layout.footer.x,
            layout.footer.y,
            layout.footer.width,
            layout.footer.height,
            to_linear(theme.sidebar_background, 1.0),
        ));
        quads.push(Quad::new(
            layout.footer.x,
            layout.footer.y,
            layout.footer.width,
            1.0,
            to_linear(theme.border, 1.0),
        ));

        let tokens = Tokens::new(ui_font, scale);
        let hint = match self.focus {
            Focus::Changes => "↑↓ file · Enter stage/unstage · Del discard · R refresh · Tab panel",
            Focus::Refs => "↑↓ branch · Enter checkout · M merge · N new · D delete · R refresh",
            Focus::History => "↑↓ commit · PgUp/PgDn · R refresh · Tab panel",
            Focus::Detail => "↑↓ file · PgUp/PgDn diff · ←→ horizontal · Tab panel",
            Focus::Message => "Enter commit · Esc exit · Cmd/Ctrl+W close",
        };
        labels.push(Label {
            text: hint.into(),
            x: layout.footer.x + layout.padding,
            y: layout.footer.y + (layout.footer.height - tokens.caption * 1.35) / 2.0,
            width: (layout.footer.width * 0.6).max(1.0),
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });

        let (text, color) = if let Some(busy) = &self.busy {
            (format!("{busy}…"), theme.accent)
        } else if let Some((message, is_error, _)) = &self.toast {
            (
                message.clone(),
                if *is_error {
                    theme.diff_remove_text
                } else {
                    theme.diff_add_text
                },
            )
        } else if let Some(error) = &self.error {
            (error.clone(), theme.diff_remove_text)
        } else {
            (String::new(), theme.sidebar_text_dim)
        };

        if !text.is_empty() {
            labels.push(Label {
                text,
                x: layout.footer.x + layout.footer.width * 0.6,
                y: layout.footer.y + (layout.footer.height - tokens.caption * 1.35) / 2.0,
                width: (layout.footer.width * 0.4 - layout.padding).max(1.0),
                font_size: tokens.caption,
                color,
                bold: false,
            });
        }
    }

    fn draw_dialog(
        &self,
        theme: &Theme,
        scale: f32,
        ui_font: f32,
        layout: &Layout,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let tokens = Tokens::new(ui_font, scale);
        let cursor = (self.cursor.x as f32, self.cursor.y as f32);
        quads.push(Quad::new(
            0.0,
            0.0,
            self.window.inner_size().width.max(1) as f32,
            self.window.inner_size().height.max(1) as f32,
            to_linear(theme.background, 1.0),
        ));

        let Some(panel) = layout.dialog_panel else {
            return;
        };
        quads.push(Quad::rounded(
            panel.x,
            panel.y,
            panel.width,
            panel.height,
            8.0 * scale,
            to_linear(theme.sidebar_background, 1.0),
        ));
        push_outline(quads, panel, 1.0, to_linear(theme.border, 1.0));

        let (title, message, input) = match &self.dialog {
            Some(Dialog::Confirm { title, message, .. }) => (title.clone(), message.clone(), None),
            Some(Dialog::Input {
                title,
                prompt,
                value,
                ..
            }) => (title.clone(), prompt.clone(), Some(value.clone())),
            None => return,
        };

        labels.push(Label {
            text: title,
            x: panel.x + 16.0 * scale,
            y: panel.y + ui::px(16.0, scale),
            width: (panel.width - ui::px(32.0, scale)).max(1.0),
            font_size: tokens.section,
            color: theme.sidebar_text,
            bold: true,
        });
        labels.push(Label {
            text: message,
            x: panel.x + 16.0 * scale,
            y: panel.y + ui::px(52.0, scale),
            width: (panel.width - ui::px(32.0, scale)).max(1.0),
            font_size: tokens.small,
            color: theme.sidebar_text_dim,
            bold: false,
        });

        if let (Some(input_value), Some(input_rect)) = (input, layout.dialog_input) {
            quads.push(Quad::new(
                input_rect.x,
                input_rect.y,
                input_rect.width,
                input_rect.height,
                to_linear(theme.background, 1.0),
            ));
            push_outline(quads, input_rect, 1.0, to_linear(theme.accent, 1.0));
            labels.push(Label {
                text: if input_value.is_empty() {
                    "Branch name…▌".to_owned()
                } else {
                    format!("{input_value}▌")
                },
                x: input_rect.x + 8.0 * scale,
                y: input_rect.y + (input_rect.height - tokens.small * 1.35) / 2.0,
                width: (input_rect.width - 14.0 * scale).max(1.0),
                font_size: tokens.small,
                color: if input_value.is_empty() {
                    theme.sidebar_text_dim
                } else {
                    theme.sidebar_text
                },
                bold: false,
            });
        }

        for (confirm, rect) in &layout.dialog_buttons {
            let text = if *confirm {
                if matches!(self.dialog, Some(Dialog::Input { .. })) {
                    "Create"
                } else {
                    "Confirm"
                }
            } else {
                "Cancel"
            };
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: *rect,
                    label: text,
                    kind: if *confirm {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Ghost
                    },
                    enabled: true,
                    hovered: rect.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );
        }

        labels.push(Label {
            text: "Enter confirm · Esc cancel".into(),
            x: panel.x + 16.0 * scale,
            y: panel.bottom() - ui::px(62.0, scale),
            width: (panel.width - ui::px(32.0, scale)).max(1.0),
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });
    }
}

fn entry_paths(entry: &StatusEntry) -> Vec<String> {
    let mut paths = vec![entry.path.clone()];
    if let Some(original) = &entry.original_path {
        paths.push(original.clone());
    }
    paths
}

fn refresh_scope(action: &GitAction) -> RefreshScope {
    match action {
        GitAction::Stage { .. }
        | GitAction::StageAll
        | GitAction::StageHunk { .. }
        | GitAction::Unstage { .. }
        | GitAction::UnstageAll
        | GitAction::UnstageHunk { .. }
        | GitAction::Discard { .. }
        | GitAction::DiscardHunk { .. }
        | GitAction::RevertFile { .. } => RefreshScope::WorkingDetail,
        GitAction::Commit { .. }
        | GitAction::Checkout { .. }
        | GitAction::CreateBranch { .. }
        | GitAction::DeleteBranch { .. }
        | GitAction::Fetch
        | GitAction::Pull
        | GitAction::Push { .. }
        | GitAction::StashSave { .. }
        | GitAction::StashPop { .. }
        | GitAction::StashDrop { .. }
        | GitAction::Merge { .. }
        | GitAction::AbortMerge => RefreshScope::Full,
    }
}

fn append_pasted_message(message: &mut String, text: &str) {
    let mut cleaned = String::with_capacity(text.len());
    let mut pending_space = false;
    for character in text.chars() {
        if character.is_control() || character.is_whitespace() {
            pending_space = !cleaned.is_empty();
            continue;
        }
        if pending_space {
            cleaned.push(' ');
            pending_space = false;
        }
        cleaned.push(character);
    }
    if cleaned.is_empty() {
        return;
    }
    if !message.is_empty() && !message.chars().last().is_some_and(char::is_whitespace) {
        message.push(' ');
    }
    message.push_str(&cleaned);
}

fn file_status_code(status: FileStatus) -> &'static str {
    match status {
        FileStatus::Modified => "M",
        FileStatus::Added => "A",
        FileStatus::Deleted => "D",
        FileStatus::Renamed => "R",
        FileStatus::Binary => "B",
    }
}

fn file_status_color(status: FileStatus, theme: &Theme) -> crate::term::color::Rgb {
    match status {
        FileStatus::Added => theme.diff_add_text,
        FileStatus::Deleted => theme.diff_remove_text,
        FileStatus::Renamed => theme.diff_hunk_text,
        FileStatus::Binary => theme.sidebar_text_dim,
        FileStatus::Modified => theme.diff_meta_text,
    }
}

fn change_color(kind: crate::git::ChangeKind, theme: &Theme) -> crate::term::color::Rgb {
    use crate::git::ChangeKind::*;
    match kind {
        Added | Untracked => theme.diff_add_text,
        Deleted => theme.diff_remove_text,
        Unmerged => theme.diff_remove_text,
        Renamed | Copied => theme.diff_hunk_text,
        Modified | TypeChanged => theme.diff_meta_text,
    }
}

fn refs_suffix(refs: &[String]) -> String {
    if refs.is_empty() {
        String::new()
    } else {
        format!(" · {}", refs.join("  ·  "))
    }
}

fn push_outline(quads: &mut Vec<Quad>, rect: Rect, thickness: f32, color: [f32; 4]) {
    quads.push(Quad::new(rect.x, rect.y, rect.width, thickness, color));
    quads.push(Quad::new(
        rect.x,
        rect.bottom() - thickness,
        rect.width,
        thickness,
        color,
    ));
    quads.push(Quad::new(rect.x, rect.y, thickness, rect.height, color));
    quads.push(Quad::new(
        rect.right() - thickness,
        rect.y,
        thickness,
        rect.height,
        color,
    ));
}

#[cfg(test)]
#[path = "tests/git_window.rs"]
mod tests;
