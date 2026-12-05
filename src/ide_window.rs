//! Dedicated Orca-style Agent IDE window (`Cmd+Shift+I` / `Ctrl+Shift+I`).
//!
//! Layout:
//! * Top window tab bar (`[● Agent ×]`, `[file.rs * ×]`, `[± Changes ×]`, `[$ Shell ×]`, `[+ Shell]`, `[Split]`)
//! * Left resizable sidebar (`+ New Agent` with local-agent dropdown, session list for folders & optional worktrees)
//! * Center workspace (Breadcrumb bar + full syntax-highlighted Editor, live Agent/Shell PTY, Diff view, or opt-in Split)
//! * Right resizable inspector panel (`Files` tree → opens center editor tabs, `Changes` list → opens center diff tab, `Git / PR`)
//! * Bottom status bar

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use alacritty_terminal::event::Event as TermEvent;
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::term::TermMode;
use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{CursorIcon, Window, WindowId};

use crate::agents::{self, AgentState, InstalledAgent};
use crate::config::Config;
use crate::diff_view;
use crate::editor::Editor;
use crate::event::UserEvent;
use crate::explorer::{FileExplorer, FileRow};
use crate::git::ops::{self as git_ops, Action as GitOpsAction};
use crate::git::worktree::{self as git_worktree, MergeStrategy};
use crate::highlight::{self, IdeHighlightRequest, StyledSpan};
use crate::ide_mode::{self, AgentIdeState, DiffCommentPopover, IdeAction, IdeRightTab};
use crate::input;
use crate::layout::Rect;
use crate::pty::Session;
use crate::render::quads::Quad;
use crate::render::scene::{Label, PaneLayer, Scene};
use crate::render::{CellMetrics, Renderer};
use crate::review::{self, FileStatus, ReviewDetail, ReviewKind, ReviewSummary};
use crate::shell::TerminalProfile;
use crate::tasks::{AgentTask, TaskStatus};
use crate::term::color::to_linear;
use crate::term::frame::{Frame, push_frame_quads};
use crate::term::program_status::ProgramState;
use crate::term::{EventProxy, GridSize, Terminal};
use crate::ui::{self, ButtonKind, ButtonSpec, Tokens};
use crate::workspace::PaneId;

/// Pane IDs owned by `IdeWindow` start here so `App` can route PTY/Term events
/// cleanly without colliding with the main terminal window's panes.
pub const IDE_PANE_BASE: u64 = 1_000_000_000;

const TABBAR_HEIGHT: f32 = 38.0;
const BREADCRUMB_HEIGHT: f32 = 28.0;
const FOOTER_HEIGHT: f32 = 26.0;
const DEFAULT_LEFT_WIDTH: f32 = 244.0;
const DEFAULT_RIGHT_WIDTH: f32 = 284.0;
const MIN_LEFT_WIDTH: f32 = 180.0;
const MAX_LEFT_WIDTH: f32 = 420.0;
const MIN_RIGHT_WIDTH: f32 = 200.0;
const MAX_RIGHT_WIDTH: f32 = 480.0;
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(400);
const IDE_HIGHLIGHT_DEBOUNCE: Duration = Duration::from_millis(120);
const IDE_HIGHLIGHT_LIMIT: usize = 64 * 1024;

static TASK_SAVE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

const EDITOR_GUTTER_LAYER_ID: u64 = 900_000_001;
const EDITOR_BODY_LAYER_ID: u64 = 900_000_002;
const DIFF_BODY_LAYER_ID: u64 = 900_000_003;

struct IdeTerminal {
    terminal: Terminal,
    session: Session,
    grid: GridSize,
    dirty: bool,
    program_status_revision: u64,
    frame: Option<Arc<Frame>>,
}

struct MouseGrab {
    pane: PaneId,
    buttons: Vec<MouseButton>,
    cell: (usize, usize),
}

struct IdeSpawnResult {
    pane_id: PaneId,
    grid: GridSize,
    initial_command: Option<String>,
    initial_prompt: Option<String>,
    result: anyhow::Result<Session>,
}

enum IdeTab {
    Agent {
        task_id: String,
        pane_id: PaneId,
        title: String,
    },
    Shell {
        task_id: String,
        pane_id: PaneId,
        title: String,
    },
    Editor {
        path: PathBuf,
        editor: Box<Editor>,
    },
    Diff,
}

impl IdeTab {
    fn label(&self) -> String {
        match self {
            Self::Agent { title, .. } => title.clone(),
            Self::Shell { title, .. } => format!("$ {title}"),
            Self::Editor { path, editor } => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                if editor.dirty {
                    format!("{name} •")
                } else {
                    name.to_owned()
                }
            }
            Self::Diff => "± Changes".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelDrag {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoverTarget {
    None,
    LeftDivider,
    RightDivider,
    Tab(usize),
    TabClose(usize),
    TabScrollLeft,
    TabScrollRight,
    TopButton(u8),
    BreadcrumbSave,
    SidebarButton,
    SidebarFilter(usize),
    SidebarTask(usize),
    SidebarDelete(usize),
    RightTab(usize),
    RightFile(usize),
    RightChange(usize),
    RightButton(u8),
    EditorText,
    Modal,
}

#[derive(Clone, PartialEq, Eq)]
struct EditorBodyCacheKey {
    tab_index: usize,
    revision: u64,
    scroll_row: usize,
    scroll_col: usize,
    highlight_lines: usize,
    highlight_dirty: bool,
    width_px: i32,
    height_px: i32,
}

#[derive(Clone, PartialEq, Eq)]
struct EditorGutterCacheKey {
    tab_index: usize,
    scroll_row: usize,
    cursor_row: usize,
    line_count: usize,
    width_px: i32,
    height_px: i32,
}

struct EditorFrameCache {
    body_key: EditorBodyCacheKey,
    gutter_key: EditorGutterCacheKey,
    gutter: Arc<Frame>,
    body: Arc<Frame>,
}

#[derive(Clone, PartialEq, Eq)]
struct DiffCacheKey {
    generation: u64,
    file_index: usize,
    scroll_row: usize,
    scroll_col: usize,
    width_px: i32,
    height_px: i32,
}

struct DiffFrameCache {
    key: DiffCacheKey,
    frame: Arc<Frame>,
    bg_quads: Vec<Quad>,
}

struct OwnedPaneLayer {
    id: u64,
    content: Rect,
    frame: Arc<Frame>,
    dirty: bool,
    dirty_rows: Option<Vec<usize>>,
}

#[derive(Clone, Debug, Default)]
struct TabHit {
    index: usize,
    rect: Rect,
    close_rect: Rect,
}

#[derive(Clone, Debug, Default)]
struct ChangeRowHit {
    file_index: usize,
    rect: Rect,
}

#[derive(Clone, Debug, Default)]
struct WindowLayout {
    tabbar: Rect,
    tab_strip: Rect,
    btn_tabs_left: Rect,
    btn_tabs_right: Rect,
    tab_max_scroll: f32,
    tab_total_width: f32,
    tab_hits: Vec<TabHit>,
    btn_new_shell: Rect,
    btn_split: Rect,
    btn_yes: Rect,
    btn_enter: Rect,
    btn_ctrl_c: Rect,
    btn_panel: Rect,
    sidebar: Rect,
    center: Rect,
    breadcrumb: Option<Rect>,
    breadcrumb_save: Rect,
    center_body: Rect,
    center_split_agent: Option<Rect>,
    center_term_content: Option<(PaneId, Rect)>,
    split_term_content: Option<(PaneId, Rect)>,
    right_panel: Option<Rect>,
    change_rows: Vec<ChangeRowHit>,
    footer: Rect,
}

pub struct IdeWindow {
    window: Arc<Window>,
    renderer: Renderer,
    proxy: EventLoopProxy<UserEvent>,
    shell_profile: TerminalProfile,
    highlight_tx: Option<Sender<IdeHighlightRequest>>,
    spawn_tx: Sender<IdeSpawnResult>,
    spawn_rx: Receiver<IdeSpawnResult>,
    pending_spawns: HashSet<PaneId>,
    installed_agents_cache: Option<Vec<InstalledAgent>>,
    modifiers: ModifiersState,
    window_focused: bool,
    focus_reported: Option<PaneId>,
    cursor: PhysicalPosition<f64>,
    cursor_icon: CursorIcon,
    hover: HoverTarget,
    mouse_grab: Option<MouseGrab>,
    mouse_cell: Option<(PaneId, usize, usize)>,
    selecting_term: Option<PaneId>,
    last_term_click: Option<(Instant, Point, PaneId)>,
    scroll_accumulators: HashMap<PaneId, f32>,
    clipboard: Option<arboard::Clipboard>,
    close_requested: bool,
    default_cwd: PathBuf,
    ide: AgentIdeState,
    left_width_logical: f32,
    right_width_logical: f32,
    panel_drag: Option<PanelDrag>,
    next_pane_id: u64,
    terminals: HashMap<PaneId, IdeTerminal>,
    tabs: Vec<IdeTab>,
    active_tab: usize,
    tab_scroll_x: f32,
    reveal_active_tab: bool,
    split_agent: bool,
    focus_split_agent: bool,
    editor_dragging: bool,
    last_editor_click: Option<(Instant, usize, usize, u8)>,
    editor_cache: Option<EditorFrameCache>,
    diff_cache: Option<DiffFrameCache>,
    pending_highlight_at: Option<Instant>,
    live_states_cache: HashMap<String, AgentState>,
    live_states_dirty: bool,
    explorer: FileExplorer,
    explorer_scan_id: u64,
    diff_detail: Option<ReviewDetail>,
    diff_file_index: usize,
    diff_scroll_row: usize,
    diff_scroll_col: usize,
    changes_scroll: usize,
    diff_loading: bool,
    diff_generation: u64,
    layout: WindowLayout,
    pty_scratch: Vec<u8>,
    quad_scratch: Vec<Quad>,
    label_scratch: Vec<Label>,
}

impl IdeWindow {
    pub fn new(
        window: Arc<Window>,
        renderer: Renderer,
        initial_cwd: PathBuf,
        shell_profile: TerminalProfile,
        _config: &Config,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        window.set_ime_allowed(true);
        let (spawn_tx, spawn_rx) = mpsc::channel();
        let ide = AgentIdeState::load();

        let explorer_root = ide
            .active_task()
            .map(|t| t.worktree_path.clone())
            .unwrap_or_else(|| initial_cwd.clone());

        Self {
            window,
            renderer,
            proxy,
            shell_profile,
            highlight_tx: None,
            spawn_tx,
            spawn_rx,
            pending_spawns: HashSet::new(),
            installed_agents_cache: None,
            modifiers: ModifiersState::empty(),
            window_focused: true,
            focus_reported: None,
            cursor: PhysicalPosition::new(0.0, 0.0),
            cursor_icon: CursorIcon::Default,
            hover: HoverTarget::None,
            mouse_grab: None,
            mouse_cell: None,
            selecting_term: None,
            last_term_click: None,
            scroll_accumulators: HashMap::new(),
            clipboard: None,
            close_requested: false,
            default_cwd: initial_cwd,
            ide,
            left_width_logical: DEFAULT_LEFT_WIDTH,
            right_width_logical: DEFAULT_RIGHT_WIDTH,
            panel_drag: None,
            next_pane_id: IDE_PANE_BASE,
            terminals: HashMap::new(),
            tabs: Vec::new(),
            active_tab: 0,
            tab_scroll_x: 0.0,
            reveal_active_tab: false,
            split_agent: false,
            focus_split_agent: false,
            editor_dragging: false,
            last_editor_click: None,
            editor_cache: None,
            diff_cache: None,
            pending_highlight_at: None,
            live_states_cache: HashMap::new(),
            live_states_dirty: true,
            explorer: FileExplorer::empty(explorer_root),
            explorer_scan_id: 0,
            diff_detail: None,
            diff_file_index: 0,
            diff_scroll_row: 0,
            diff_scroll_col: 0,
            changes_scroll: 0,
            diff_loading: false,
            diff_generation: 0,
            layout: WindowLayout::default(),
            pty_scratch: Vec::new(),
            quad_scratch: Vec::new(),
            label_scratch: Vec::new(),
        }
    }

    pub fn window_id(&self) -> WindowId {
        self.window.id()
    }

    pub fn close_requested(&self) -> bool {
        self.close_requested
    }

    pub fn focus(&self) {
        self.window.focus_window();
    }

    pub fn apply_config(&mut self, config: &Config) {
        self.renderer.refresh_font_metrics(config);
        self.editor_cache = None;
        self.diff_cache = None;
        self.installed_agents_cache = None;
        for term in self.terminals.values_mut() {
            term.frame = None;
            term.dirty = true;
        }
        self.sync_scrollback_limits(config);
        self.relayout(config);
        self.window.request_redraw();
    }

    pub fn tick(&mut self, config: &Config) -> Option<Duration> {
        let now = Instant::now();
        let mut next_wait: Option<Duration> = None;
        let mut redraw = false;

        if let Some(deadline) = self.pending_highlight_at {
            if now >= deadline {
                self.pending_highlight_at = None;
                self.flush_pending_highlight();
            } else {
                next_wait = Some(deadline.saturating_duration_since(now));
            }
        }

        if let Some(notice) = &self.ide.notice {
            let ttl = Duration::from_secs(6);
            let elapsed = notice.at.elapsed();
            if elapsed >= ttl {
                self.ide.notice = None;
                redraw = true;
            } else {
                let rem = ttl.saturating_sub(elapsed);
                next_wait = Some(next_wait.map_or(rem, |w| w.min(rem)));
            }
        }

        if let Some((_, armed_at)) = &self.ide.delete_armed {
            let ttl = Duration::from_secs(4);
            let elapsed = armed_at.elapsed();
            if elapsed >= ttl {
                self.ide.delete_armed = None;
                redraw = true;
            } else {
                let rem = ttl.saturating_sub(elapsed);
                next_wait = Some(next_wait.map_or(rem, |w| w.min(rem)));
            }
        }

        if redraw {
            self.relayout(config);
            self.window.request_redraw();
        }
        next_wait
    }

    fn flush_pending_highlight(&mut self) {
        let req = match self.tabs.get(self.active_tab) {
            Some(IdeTab::Editor { path, editor })
                if editor.highlight_dirty && editor_byte_len(editor) <= IDE_HIGHLIGHT_LIMIT =>
            {
                Some(IdeHighlightRequest {
                    path: path.clone(),
                    revision: editor.revision,
                    lines: editor.lines.clone(),
                })
            }
            _ => None,
        };
        if let Some(req) = req {
            self.send_highlight_request(req);
        }
    }

    fn is_pane_visible(&self, pane: PaneId) -> bool {
        self.layout
            .center_term_content
            .is_some_and(|(id, _)| id == pane)
            || self
                .layout
                .split_term_content
                .is_some_and(|(id, _)| id == pane)
    }

    fn sync_scrollback_limits(&mut self, config: &Config) {
        let center_pane = self.layout.center_term_content.map(|(id, _)| id);
        let split_pane = self.layout.split_term_content.map(|(id, _)| id);
        for (&pane_id, term) in &mut self.terminals {
            let visible = Some(pane_id) == center_pane || Some(pane_id) == split_pane;
            let limit = if visible {
                config.scrollback_lines
            } else {
                config.hidden_scrollback_lines
            };
            term.terminal.set_scrollback_limit(limit);
        }
    }

    pub fn reveal(&mut self, config: &Config) {
        // Compute initial layout first so async PTY spawns get accurate cols/rows.
        self.relayout(config);

        if let Some(active_id) = self.ide.store.active_task_id.clone() {
            self.select_task(&active_id, config);
        } else {
            let root = self.active_cwd();
            self.load_explorer_root(root);
        }
        self.update_title();

        // Only pre-paint while hidden on Windows to avoid its white-flash bug.
        // On macOS, calling `nextDrawable` on a hidden `CAMetalLayer` can stall
        // before the window is mapped.
        #[cfg(windows)]
        {
            self.draw(config);
            self.window.set_visible(true);
            self.draw(config);
        }
        #[cfg(not(windows))]
        {
            self.window.set_visible(true);
            let live_scale = self.window.scale_factor();
            if (self.renderer.scale_factor() - live_scale).abs() > f64::EPSILON {
                self.renderer.set_scale_factor(live_scale, config);
                self.renderer.resize(self.window.inner_size());
                self.relayout(config);
            }
            self.draw(config);
        }
        self.focus();
    }

    fn save_store_async(&self) {
        let store = self.ide.store.clone();
        let _ = std::thread::Builder::new()
            .name("ide-save-tasks".into())
            .spawn(move || {
                let lock = TASK_SAVE_LOCK.get_or_init(|| Mutex::new(()));
                let _guard = lock.lock();
                if let Err(error) = store.save() {
                    log::warn!("failed to save Agent IDE tasks: {error:#}");
                }
            });
    }

    pub fn drain_pty_spawns(&mut self, config: &Config) {
        let mut changed = false;
        while let Ok(spawned) = self.spawn_rx.try_recv() {
            let pane_id = spawned.pane_id;
            let still_wanted = self.pending_spawns.remove(&pane_id);
            if !still_wanted {
                continue;
            }
            match spawned.result {
                Ok(mut session) => {
                    let _ = session.start_reader();
                    if let Some(cmd) = spawned.initial_command
                        && !cmd.trim().is_empty()
                    {
                        let line = format!("{}\r", cmd.trim());
                        session.write(line.as_bytes());
                    }
                    if let Some(prompt) = spawned.initial_prompt
                        && !prompt.trim().is_empty()
                    {
                        let line = format!("{}\n", prompt.trim());
                        session.write(line.as_bytes());
                    }
                    let terminal = Terminal::new(
                        spawned.grid,
                        EventProxy::new(pane_id, self.proxy.clone()),
                        config.scrollback_lines,
                    );
                    self.terminals.insert(
                        pane_id,
                        IdeTerminal {
                            terminal,
                            session,
                            grid: spawned.grid,
                            dirty: true,
                            program_status_revision: 0,
                            frame: None,
                        },
                    );
                    self.live_states_dirty = true;
                    changed = true;
                }
                Err(error) => {
                    self.ide
                        .set_notice(format!("Failed to spawn terminal: {error:#}"), true);
                    changed = true;
                }
            }
        }
        if changed {
            self.relayout(config);
            self.sync_scrollback_limits(config);
            self.sync_terminal_focus();
            self.window.request_redraw();
        }
    }

    fn update_title(&self) {
        let task = self.ide.active_task().map(|t| t.title.as_str());
        let tab = self.tabs.get(self.active_tab).map(IdeTab::label);
        let title = match (task, tab) {
            (Some(task), Some(tab)) if tab != task => {
                format!("{tab} · {task} — Agent IDE")
            }
            (Some(task), _) => format!("{task} — Agent IDE"),
            (None, Some(tab)) => format!("{tab} — Agent IDE"),
            (None, None) => "Agent IDE — F-Terminal".to_owned(),
        };
        self.window.set_title(&title);
    }

    fn set_cursor_icon(&mut self, icon: CursorIcon) {
        if self.cursor_icon != icon {
            self.cursor_icon = icon;
            self.window.set_cursor(icon);
        }
    }

    pub fn on_pty_ready(&mut self, pane: PaneId) {
        let visible = self.is_pane_visible(pane);
        let Some(term) = self.terminals.get_mut(&pane) else {
            return;
        };
        let mut sync_focus = false;
        let mut needs_redraw = false;
        if let Some(eof) = term.session.take_output(&mut self.pty_scratch) {
            let had_data = !self.pty_scratch.is_empty();
            if had_data {
                term.terminal.feed(&self.pty_scratch);
                for reply in term.terminal.take_program_status_replies() {
                    term.session.write(reply.as_bytes());
                }
                sync_focus = true;
            }
            let status_rev = term.terminal.program_status_revision();
            let status_changed = status_rev != term.program_status_revision;
            if status_changed {
                term.program_status_revision = status_rev;
                self.live_states_dirty = true;
                needs_redraw = true;
            }
            if had_data || eof {
                term.dirty = true;
                if visible {
                    needs_redraw = true;
                }
            }
        }
        if sync_focus {
            self.sync_terminal_focus();
        }
        if needs_redraw {
            self.window.request_redraw();
        }
    }

    pub fn on_term_event(&mut self, pane: PaneId, event: TermEvent) {
        let visible = self.is_pane_visible(pane);
        let Some(term) = self.terminals.get_mut(&pane) else {
            return;
        };
        match event {
            TermEvent::PtyWrite(text) => term.session.write(text.as_bytes()),
            TermEvent::Wakeup => {
                term.dirty = true;
                if visible {
                    self.window.request_redraw();
                }
            }
            _ => {}
        }
    }

    pub fn on_highlight(&mut self, path: PathBuf, revision: u64, spans: Vec<Vec<StyledSpan>>) {
        let mut updated = false;
        for tab in &mut self.tabs {
            if let IdeTab::Editor { path: p, editor } = tab
                && p == &path
                && editor.revision == revision
            {
                editor.highlight = spans.clone();
                editor.highlight_dirty = false;
                updated = true;
            }
        }
        if updated {
            self.editor_cache = None;
            self.window.request_redraw();
        }
    }

    pub fn on_explorer_loaded(
        &mut self,
        root: PathBuf,
        scan_id: u64,
        rows: Vec<FileRow>,
        error: Option<String>,
        config: &Config,
    ) {
        if scan_id != self.explorer_scan_id || self.explorer.root != root {
            return;
        }
        self.explorer.apply_scan(rows, error);
        self.relayout(config);
        self.window.request_redraw();
    }

    pub fn on_diff_loaded(
        &mut self,
        cwd: PathBuf,
        generation: u64,
        result: Result<ReviewDetail, String>,
        config: &Config,
    ) {
        if generation != self.diff_generation {
            return;
        }
        self.diff_loading = false;
        self.diff_cache = None;
        match result {
            Ok(detail) => {
                self.diff_detail = Some(detail);
                let max_idx = self
                    .diff_detail
                    .as_ref()
                    .map(|d| d.files.len().saturating_sub(1))
                    .unwrap_or(0);
                self.diff_file_index = self.diff_file_index.min(max_idx);
                self.changes_scroll = self.changes_scroll.min(max_idx);
                self.diff_scroll_row = 0;
            }
            Err(_) => {
                if self.active_cwd() == cwd {
                    self.diff_detail = None;
                }
            }
        }
        self.relayout(config);
        self.window.request_redraw();
    }

    pub fn on_agent_task_created(&mut self, result: Result<AgentTask, String>, config: &Config) {
        self.ide.busy = false;
        match result {
            Ok(mut task) => {
                let title = task.title.clone();
                let kind = task.kind();
                let prompt = task.prompt.clone();
                let wt = task.worktree_path.clone();
                let cmd = config.agents.launch_command(&kind);
                if let Some(pane_id) = self.spawn_pty_pane(&wt, cmd.as_deref(), prompt.as_deref()) {
                    task.pane_id = Some(pane_id);
                    let task_id = task.id.clone();
                    self.tabs.push(IdeTab::Agent {
                        task_id,
                        pane_id,
                        title: task.title.clone(),
                    });
                    self.active_tab = self.tabs.len().saturating_sub(1);
                    self.reveal_active_tab = true;
                    self.focus_split_agent = false;
                }
                self.ide.store.insert(task);
                self.live_states_dirty = true;
                self.save_store_async();
                self.load_explorer_root(wt.clone());
                self.maybe_request_diff(wt);
                self.ide
                    .set_notice(format!("Session '{title}' ready"), false);
            }
            Err(error) => {
                self.ide.set_notice(format!("Create failed: {error}"), true);
            }
        }
        self.update_title();
        self.relayout(config);
        self.window.request_redraw();
    }

    pub fn on_agent_task_deleted(
        &mut self,
        task_id: &str,
        result: Result<String, String>,
        config: &Config,
    ) {
        self.ide.busy = false;
        match result {
            Ok(msg) => {
                self.ide.store.remove(task_id);
                self.live_states_dirty = true;
                self.save_store_async();
                self.ide.set_notice(msg, false);
            }
            Err(error) => {
                self.ide.set_notice(format!("Remove failed: {error}"), true);
            }
        }
        self.update_title();
        self.relayout(config);
        self.window.request_redraw();
    }

    pub fn on_agent_task_merged(
        &mut self,
        task_id: &str,
        _strategy: MergeStrategy,
        result: Result<String, String>,
    ) {
        self.ide.busy = false;
        match result {
            Ok(msg) => {
                if let Some(task) = self.ide.store.get_mut(task_id) {
                    task.status = TaskStatus::Merged;
                    task.updated_at = crate::tasks::unix_now_secs();
                }
                self.save_store_async();
                self.ide.set_notice(msg, false);
            }
            Err(error) => {
                self.ide.set_notice(format!("Merge failed: {error}"), true);
            }
        }
        self.window.request_redraw();
    }

    pub fn on_agent_task_committed(&mut self, task_id: &str, result: Result<String, String>) {
        self.ide.busy = false;
        match result {
            Ok(msg) => {
                if let Some(task) = self.ide.store.get_mut(task_id) {
                    task.status = TaskStatus::ReadyForReview;
                    task.updated_at = crate::tasks::unix_now_secs();
                }
                self.save_store_async();
                self.ide.set_notice(msg, false);
                let cwd = self.active_cwd();
                self.request_diff(cwd);
            }
            Err(error) => {
                self.ide.set_notice(format!("Commit failed: {error}"), true);
            }
        }
        self.window.request_redraw();
    }

    pub fn on_task_pr_created(
        &mut self,
        task_id: &str,
        result: Result<crate::forge::RemoteChange, String>,
    ) {
        self.ide.busy = false;
        match result {
            Ok(change) => {
                let url = change.web_url.clone();
                if let Some(task) = self.ide.store.get_mut(task_id) {
                    task.status = TaskStatus::ReadyForReview;
                    task.pr_url = Some(url.clone());
                    task.updated_at = crate::tasks::unix_now_secs();
                }
                self.save_store_async();
                self.ide
                    .set_notice(format!("Created {} · {}", change.id_label(), url), false);
            }
            Err(error) => {
                self.ide.set_notice(format!("PR failed: {error}"), true);
            }
        }
        self.window.request_redraw();
    }

    pub fn handle_event(&mut self, event: WindowEvent, config: &Config) {
        match event {
            WindowEvent::CloseRequested => {
                self.close_requested = true;
            }
            WindowEvent::Resized(size) => {
                self.renderer.resize(size);
                self.editor_cache = None;
                self.relayout(config);
                self.window.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.renderer.set_scale_factor(scale_factor, config);
                self.editor_cache = None;
                self.relayout(config);
                self.window.request_redraw();
            }
            WindowEvent::Occluded(false) => {
                self.window.request_redraw();
            }
            WindowEvent::Focused(focused) => {
                self.window_focused = focused;
                if !focused {
                    self.release_mouse_grab();
                    self.mouse_cell = None;
                    self.selecting_term = None;
                    self.editor_dragging = false;
                    self.panel_drag = None;
                }
                self.sync_terminal_focus();
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.on_cursor_moved(position, config);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.on_mouse_input(state, button, config);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.on_wheel(delta, config);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.on_key(event, config);
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                if !self.ide.has_modal_open() {
                    self.send_text_to_focused(&text, config);
                }
            }
            WindowEvent::RedrawRequested => {
                self.draw(config);
            }
            _ => {}
        }
    }

    fn divider_hit(&self, x: f32, y: f32) -> Option<PanelDrag> {
        let scale = self.renderer.scale_factor() as f32;
        let grab = ui::px(5.0, scale).max(4.0);
        let s = self.layout.sidebar;
        if y >= s.y && y <= s.bottom() && (x - s.right()).abs() <= grab {
            return Some(PanelDrag::Left);
        }
        if let Some(rp) = self.layout.right_panel
            && y >= rp.y
            && y <= rp.bottom()
            && (x - rp.x).abs() <= grab
        {
            return Some(PanelDrag::Right);
        }
        None
    }

    fn compute_hover(&self, x: f32, y: f32) -> HoverTarget {
        if self.ide.has_modal_open() {
            return HoverTarget::Modal;
        }
        if let Some(drag) = self.divider_hit(x, y) {
            return match drag {
                PanelDrag::Left => HoverTarget::LeftDivider,
                PanelDrag::Right => HoverTarget::RightDivider,
            };
        }
        if self.layout.tabbar.contains(x, y) {
            if self.layout.btn_tabs_left.width > 1.0 && self.layout.btn_tabs_left.contains(x, y) {
                return HoverTarget::TabScrollLeft;
            }
            if self.layout.btn_tabs_right.width > 1.0 && self.layout.btn_tabs_right.contains(x, y) {
                return HoverTarget::TabScrollRight;
            }
            let btns = [
                self.layout.btn_new_shell,
                self.layout.btn_split,
                self.layout.btn_yes,
                self.layout.btn_enter,
                self.layout.btn_ctrl_c,
                self.layout.btn_panel,
            ];
            for (i, rect) in btns.iter().enumerate() {
                if rect.width > 1.0 && rect.contains(x, y) {
                    return HoverTarget::TopButton(i as u8);
                }
            }
            for hit in &self.layout.tab_hits {
                if hit.close_rect.width > 1.0 && hit.close_rect.contains(x, y) {
                    return HoverTarget::TabClose(hit.index);
                }
                if hit.rect.contains(x, y) {
                    return HoverTarget::Tab(hit.index);
                }
            }
            return HoverTarget::None;
        }
        if self.layout.breadcrumb_save.width > 1.0 && self.layout.breadcrumb_save.contains(x, y) {
            return HoverTarget::BreadcrumbSave;
        }
        if self.layout.sidebar.contains(x, y) {
            let il = &self.ide.last_layout;
            if il.new_task_btn.contains(x, y) {
                return HoverTarget::SidebarButton;
            }
            for (i, r) in il.filter_tabs.iter().enumerate() {
                if r.contains(x, y) {
                    return HoverTarget::SidebarFilter(i);
                }
            }
            for (i, hit) in il.task_rows.iter().enumerate() {
                if hit.delete_rect.contains(x, y) {
                    return HoverTarget::SidebarDelete(i);
                }
                if hit.rect.contains(x, y) {
                    return HoverTarget::SidebarTask(i);
                }
            }
            return HoverTarget::None;
        }
        if let Some(rp) = self.layout.right_panel
            && rp.contains(x, y)
        {
            let il = &self.ide.last_layout;
            for (i, r) in il.right_tabs.iter().enumerate() {
                if r.contains(x, y) {
                    return HoverTarget::RightTab(i);
                }
            }
            let rbtns = [
                il.right_btn_refresh_diff,
                il.right_btn_ask_diff,
                il.right_btn_commit,
                il.right_btn_pr,
                il.right_btn_merge,
                il.right_btn_code_review,
                il.right_btn_git_window,
            ];
            for (i, r) in rbtns.iter().enumerate() {
                if r.width > 1.0 && r.contains(x, y) {
                    return HoverTarget::RightButton(i as u8);
                }
            }
            for hit in &il.right_file_rows {
                if hit.rect.contains(x, y) {
                    return HoverTarget::RightFile(hit.index);
                }
            }
            for hit in &self.layout.change_rows {
                if hit.rect.contains(x, y) {
                    return HoverTarget::RightChange(hit.file_index);
                }
            }
            return HoverTarget::None;
        }
        if self.layout.center_body.contains(x, y)
            && matches!(self.tabs.get(self.active_tab), Some(IdeTab::Editor { .. }))
        {
            return HoverTarget::EditorText;
        }
        HoverTarget::None
    }

    fn on_cursor_moved(&mut self, position: PhysicalPosition<f64>, config: &Config) {
        self.cursor = position;
        let x = position.x as f32;
        let y = position.y as f32;

        if let Some(drag) = self.panel_drag {
            let scale = self.renderer.scale_factor() as f32;
            let width = self.window.inner_size().width.max(1) as f32;
            match drag {
                PanelDrag::Left => {
                    self.left_width_logical = (x / scale).clamp(MIN_LEFT_WIDTH, MAX_LEFT_WIDTH);
                }
                PanelDrag::Right => {
                    self.right_width_logical =
                        ((width - x) / scale).clamp(MIN_RIGHT_WIDTH, MAX_RIGHT_WIDTH);
                }
            }
            self.set_cursor_icon(CursorIcon::ColResize);
            self.relayout(config);
            self.window.request_redraw();
            return;
        }

        if self.editor_dragging {
            if let Some((row, col)) = self.editor_cell_at(x, y)
                && let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab)
            {
                editor.extend_selection_to(row, col);
            }
            self.set_cursor_icon(CursorIcon::Text);
            self.window.request_redraw();
            return;
        }

        if let Some(pane_id) = self.selecting_term {
            if let Some((point, side)) = self.point_for_terminal(pane_id, x, y)
                && let Some(term) = self.terminals.get_mut(&pane_id)
            {
                term.terminal.update_selection(point, side);
                term.dirty = true;
                term.frame = None;
                self.window.request_redraw();
            }
            return;
        }

        self.report_mouse_motion(position);

        let next_hover = self.compute_hover(x, y);
        let icon = match next_hover {
            HoverTarget::LeftDivider | HoverTarget::RightDivider => CursorIcon::ColResize,
            HoverTarget::EditorText => CursorIcon::Text,
            HoverTarget::None => CursorIcon::Default,
            HoverTarget::Modal => CursorIcon::Default,
            _ => CursorIcon::Pointer,
        };
        self.set_cursor_icon(icon);

        // Only redraw when hover target actually changes (or inside open modals for button hover).
        if next_hover != self.hover || next_hover == HoverTarget::Modal {
            self.hover = next_hover;
            self.window.request_redraw();
        }
    }

    fn active_cwd(&self) -> PathBuf {
        self.ide
            .active_task()
            .map(|t| t.worktree_path.clone())
            .unwrap_or_else(|| self.default_cwd.clone())
    }

    fn active_agent_pane(&self) -> Option<PaneId> {
        if let Some(IdeTab::Agent { pane_id, .. } | IdeTab::Shell { pane_id, .. }) =
            self.tabs.get(self.active_tab)
        {
            return Some(*pane_id);
        }
        self.ide.active_task().and_then(|t| t.pane_id)
    }

    fn active_editor_path(&self) -> Option<&Path> {
        match self.tabs.get(self.active_tab) {
            Some(IdeTab::Editor { path, .. }) => Some(path.as_path()),
            _ => None,
        }
    }

    fn send_highlight_request(&mut self, request: IdeHighlightRequest) {
        if self.highlight_tx.is_none() {
            self.highlight_tx = highlight::spawn_ide_worker(self.proxy.clone());
        }
        if let Some(tx) = &self.highlight_tx {
            let _ = tx.send(request);
        }
    }

    fn request_editor_highlight(&mut self, path: &Path, editor: &Editor) {
        if editor_byte_len(editor) > IDE_HIGHLIGHT_LIMIT {
            return;
        }
        self.send_highlight_request(IdeHighlightRequest {
            path: path.to_path_buf(),
            revision: editor.revision,
            lines: editor.lines.clone(),
        });
    }

    fn spawn_pty_pane(
        &mut self,
        cwd: &Path,
        initial_command: Option<&str>,
        initial_prompt: Option<&str>,
    ) -> Option<PaneId> {
        if !cwd.is_dir() {
            self.ide
                .set_notice(format!("Directory does not exist: {}", cwd.display()), true);
            return None;
        }
        let pane_id = PaneId(self.next_pane_id);
        self.next_pane_id += 1;

        let metrics = self.renderer.cell_metrics();
        let area = if self.layout.center_body.width > 10.0 {
            self.layout.center_body
        } else if self.layout.center.width > 10.0 {
            self.layout.center
        } else {
            Rect::new(0.0, 0.0, 900.0, 600.0)
        };
        let cols = (area.width / metrics.width).floor().max(20.0) as usize;
        let rows = (area.height / metrics.height).floor().max(10.0) as usize;
        let grid = GridSize { cols, lines: rows };

        self.pending_spawns.insert(pane_id);
        let tx = self.spawn_tx.clone();
        let proxy = self.proxy.clone();
        let profile = self.shell_profile.clone();
        let cwd_buf = cwd.to_path_buf();
        let cmd_owned = initial_command.map(ToOwned::to_owned);
        let prompt_owned = initial_prompt.map(ToOwned::to_owned);

        let _ = std::thread::Builder::new()
            .name(format!("ide-pty-spawn-{}", pane_id.0))
            .spawn(move || {
                let result = Session::spawn(pane_id, rows, cols, proxy.clone(), &profile, &cwd_buf);
                let _ = tx.send(IdeSpawnResult {
                    pane_id,
                    grid,
                    initial_command: cmd_owned,
                    initial_prompt: prompt_owned,
                    result,
                });
                let _ = proxy.send_event(UserEvent::IdePtySpawnReady);
            });

        Some(pane_id)
    }

    fn select_task(&mut self, task_id: &str, config: &Config) {
        let Some(task) = self.ide.store.get(task_id).cloned() else {
            return;
        };
        if self.ide.store.active_task_id.as_deref() != Some(task.id.as_str()) {
            self.ide.store.active_task_id = Some(task.id.clone());
            self.save_store_async();
        }

        if let Some(idx) = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, IdeTab::Agent { task_id: tid, .. } if tid == task_id))
        {
            self.active_tab = idx;
        } else if let Some(pane_id) = task.pane_id
            && (self.terminals.contains_key(&pane_id) || self.pending_spawns.contains(&pane_id))
        {
            self.tabs.push(IdeTab::Agent {
                task_id: task.id.clone(),
                pane_id,
                title: task.title.clone(),
            });
            self.active_tab = self.tabs.len().saturating_sub(1);
        } else {
            let kind = task.kind();
            let cmd = config.agents.launch_command(&kind);
            if let Some(pane_id) = self.spawn_pty_pane(&task.worktree_path, cmd.as_deref(), None) {
                if let Some(stored) = self.ide.store.get_mut(task_id) {
                    stored.pane_id = Some(pane_id);
                }
                self.tabs.push(IdeTab::Agent {
                    task_id: task.id.clone(),
                    pane_id,
                    title: task.title.clone(),
                });
                self.active_tab = self.tabs.len().saturating_sub(1);
            }
        }

        self.reveal_active_tab = true;
        self.live_states_dirty = true;
        self.load_explorer_root(task.worktree_path.clone());
        self.maybe_request_diff(task.worktree_path);
        self.update_title();
        self.relayout(config);
        self.sync_scrollback_limits(config);
        self.window.request_redraw();
    }

    fn open_editor_tab(&mut self, path: PathBuf, config: &Config) {
        if let Some(idx) = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, IdeTab::Editor { path: p, .. } if p == &path))
        {
            self.active_tab = idx;
            self.reveal_active_tab = true;
            self.focus_split_agent = false;
            self.update_title();
            self.relayout(config);
            self.window.request_redraw();
            return;
        }
        match Editor::open(&path) {
            Ok(editor) => {
                self.request_editor_highlight(&path, &editor);
                self.tabs.push(IdeTab::Editor {
                    path,
                    editor: Box::new(editor),
                });
                self.active_tab = self.tabs.len().saturating_sub(1);
                self.reveal_active_tab = true;
                self.focus_split_agent = false;
                self.update_title();
                self.relayout(config);
                self.window.request_redraw();
            }
            Err(error) => {
                self.ide
                    .set_notice(format!("Could not open file: {error:#}"), true);
            }
        }
    }

    fn open_diff_tab(&mut self, file_index: usize, config: &Config) {
        self.diff_file_index = file_index;
        self.diff_scroll_row = 0;
        let cwd = self.active_cwd();
        if let Some(idx) = self.tabs.iter().position(|tab| matches!(tab, IdeTab::Diff)) {
            self.active_tab = idx;
        } else {
            self.tabs.push(IdeTab::Diff);
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        self.reveal_active_tab = true;
        self.focus_split_agent = false;
        self.request_diff(cwd);
        self.update_title();
        self.relayout(config);
        self.window.request_redraw();
    }

    fn open_shell_tab(&mut self, config: &Config) {
        let cwd = self.active_cwd();
        let task_id = self.ide.store.active_task_id.clone().unwrap_or_default();
        if let Some(pane_id) = self.spawn_pty_pane(&cwd, None, None) {
            let count = self
                .tabs
                .iter()
                .filter(|t| matches!(t, IdeTab::Shell { .. }))
                .count()
                + 1;
            self.tabs.push(IdeTab::Shell {
                task_id,
                pane_id,
                title: format!("Shell {count}"),
            });
            self.active_tab = self.tabs.len().saturating_sub(1);
            self.reveal_active_tab = true;
            self.update_title();
            self.relayout(config);
            self.window.request_redraw();
        }
    }

    fn close_tab(&mut self, index: usize, config: &Config) {
        if index >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(index);
        match removed {
            IdeTab::Agent { .. } => {}
            IdeTab::Shell { pane_id, .. } => {
                self.remove_terminal(pane_id);
            }
            IdeTab::Editor { .. } | IdeTab::Diff => {}
        }
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        self.reveal_active_tab = true;
        self.editor_cache = None;
        self.update_title();
        self.relayout(config);
        self.sync_scrollback_limits(config);
        self.sync_terminal_focus();
        self.window.request_redraw();
    }

    fn remove_terminal(&mut self, pane_id: PaneId) {
        self.pending_spawns.remove(&pane_id);
        self.terminals.remove(&pane_id);
        self.live_states_dirty = true;
        self.scroll_accumulators.remove(&pane_id);
        if self.mouse_grab.as_ref().is_some_and(|g| g.pane == pane_id) {
            self.mouse_grab = None;
        }
        if self.mouse_cell.is_some_and(|(p, _, _)| p == pane_id) {
            self.mouse_cell = None;
        }
        if self.selecting_term == Some(pane_id) {
            self.selecting_term = None;
        }
        if self.focus_reported == Some(pane_id) {
            self.focus_reported = None;
        }
    }

    fn switch_tab(&mut self, index: usize, config: &Config) {
        if index < self.tabs.len() && index != self.active_tab {
            self.active_tab = index;
            self.reveal_active_tab = true;
            self.focus_split_agent = false;
            self.editor_cache = None;
            self.update_title();
            self.relayout(config);
            self.sync_scrollback_limits(config);
            self.sync_terminal_focus();
            self.window.request_redraw();
        }
    }

    fn load_explorer_root(&mut self, root: PathBuf) {
        self.explorer = FileExplorer::empty(root.clone());
        self.ide.files_scroll = 0;
        self.explorer_scan_id = self.explorer_scan_id.wrapping_add(1);
        let scan_id = self.explorer_scan_id;
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new()
            .name("ide-win-explorer".into())
            .spawn(move || {
                let (rows, error) = FileExplorer::scan(&root, &HashSet::new());
                let _ = proxy.send_event(UserEvent::IdeExplorerLoaded {
                    root,
                    scan_id,
                    rows,
                    error,
                });
            });
    }

    fn maybe_request_diff(&mut self, cwd: PathBuf) {
        let wants_diff = (self.ide.right_panel_open && self.ide.right_tab == IdeRightTab::Changes)
            || matches!(self.tabs.get(self.active_tab), Some(IdeTab::Diff));
        if wants_diff {
            self.request_diff(cwd);
        } else {
            self.diff_detail = None;
            self.diff_loading = false;
            self.diff_cache = None;
        }
    }

    fn request_diff(&mut self, cwd: PathBuf) {
        self.diff_generation = self.diff_generation.wrapping_add(1);
        let generation = self.diff_generation;
        self.diff_loading = true;
        let proxy = self.proxy.clone();
        let summary = ReviewSummary {
            title: "Local changes".to_owned(),
            subtitle: String::new(),
            kind: ReviewKind::Working,
        };
        let _ = std::thread::Builder::new()
            .name("ide-win-diff".into())
            .spawn(move || {
                let result = crate::git::repository_root(&cwd)
                    .and_then(|root| review::load_detail(&root, &summary, &Default::default()))
                    .map_err(|err| format!("{err:#}"));
                let _ = proxy.send_event(UserEvent::IdeDiffLoaded {
                    cwd,
                    generation,
                    result,
                });
            });
    }

    fn ensure_live_states(&mut self) {
        if !self.live_states_dirty {
            return;
        }
        self.live_states_cache.clear();
        for task in &self.ide.store.tasks {
            if let Some(state) = self.task_agent_state(task) {
                self.live_states_cache.insert(task.id.clone(), state);
            }
        }
        self.live_states_dirty = false;
    }

    fn relayout(&mut self, config: &Config) {
        let size = self.window.inner_size();
        let width = size.width.max(1) as f32;
        let height = size.height.max(1) as f32;
        let scale = self.renderer.scale_factor() as f32;

        let tabbar_h = ui::px(TABBAR_HEIGHT, scale);
        let footer_h = ui::px(FOOTER_HEIGHT, scale);
        let sidebar_w = ui::px(self.left_width_logical, scale).min(width * 0.36);
        let body_y = tabbar_h;
        let body_h = (height - tabbar_h - footer_h).max(1.0);

        let sidebar = Rect::new(0.0, body_y, sidebar_w, body_h);
        let avail_w = (width - sidebar_w).max(1.0);
        let right_panel = if self.ide.right_panel_open && avail_w > ui::px(440.0, scale) {
            let rw = ui::px(self.right_width_logical, scale).min(avail_w * 0.44);
            Some(Rect::new(width - rw, body_y, rw, body_h))
        } else {
            None
        };
        let center_w = match right_panel {
            Some(rp) => (rp.x - sidebar.right()).max(1.0),
            None => avail_w,
        };
        let center = Rect::new(sidebar.right(), body_y, center_w, body_h);
        let tabbar = Rect::new(0.0, 0.0, width, tabbar_h);
        let footer = Rect::new(0.0, height - footer_h, width, footer_h);

        let pad = ui::px(8.0, scale);
        let gap = ui::px(5.0, scale);
        let bh = ui::px(24.0, scale);
        let by = ((tabbar_h - bh) / 2.0).max(0.0);
        let mut rx = width - pad;
        let mut place_right = |w_logical: f32| -> Rect {
            let w = ui::px(w_logical, scale);
            rx -= w;
            let rect = Rect::new(rx.max(0.0), by, w, bh);
            rx -= gap;
            rect
        };

        let has_agent = self.active_agent_pane().is_some();
        let btn_panel = place_right(66.0);
        let (btn_ctrl_c, btn_enter, btn_yes) = if has_agent {
            let c = place_right(54.0);
            let e = place_right(50.0);
            let y = place_right(40.0);
            (c, e, y)
        } else {
            (
                Rect::new(0.0, 0.0, 0.0, 0.0),
                Rect::new(0.0, 0.0, 0.0, 0.0),
                Rect::new(0.0, 0.0, 0.0, 0.0),
            )
        };
        let btn_split = if has_agent {
            place_right(58.0)
        } else {
            Rect::new(0.0, 0.0, 0.0, 0.0)
        };
        let btn_new_shell = place_right(62.0);

        let tab_limit = (btn_new_shell.x - gap * 2.0).max(pad);
        let tab_h = ui::px(30.0, scale);
        let tab_y = tabbar_h - tab_h;
        let tab_widths: Vec<f32> = self
            .tabs
            .iter()
            .map(|tab| {
                let label = tab.label();
                let extra = if matches!(tab, IdeTab::Agent { .. }) {
                    50.0
                } else {
                    38.0
                };
                (label.chars().count() as f32 * ui::px(7.4, scale) + ui::px(extra, scale))
                    .clamp(ui::px(96.0, scale), ui::px(200.0, scale))
            })
            .collect();
        let reveal_active = std::mem::take(&mut self.reveal_active_tab);
        let strip_layout = compute_tab_strip(
            &tab_widths,
            pad,
            tab_limit,
            tab_y,
            tab_h,
            by,
            bh,
            scale,
            self.tab_scroll_x * scale,
            self.active_tab,
            reveal_active,
        );
        self.tab_scroll_x = strip_layout.scroll_x / scale.max(0.5);
        let tab_strip = strip_layout.strip;
        let btn_tabs_left = strip_layout.btn_left;
        let btn_tabs_right = strip_layout.btn_right;
        let tab_max_scroll = strip_layout.max_scroll;
        let tab_total_width = strip_layout.total_width;
        let tab_hits = strip_layout.hits;

        let is_editor_or_diff = matches!(
            self.tabs.get(self.active_tab),
            Some(IdeTab::Editor { .. } | IdeTab::Diff)
        );
        let has_split_agent = self.split_agent && is_editor_or_diff && has_agent;
        let (center_primary, center_split_agent) =
            if has_split_agent && center.width > ui::px(520.0, scale) {
                let divider_w = ui::px(2.0, scale);
                let left_w = ((center.width - divider_w) * 0.55).round();
                let right_w = (center.width - divider_w - left_w).max(1.0);
                (
                    Rect::new(center.x, center.y, left_w, center.height),
                    Some(Rect::new(
                        center.x + left_w + divider_w,
                        center.y,
                        right_w,
                        center.height,
                    )),
                )
            } else {
                (center, None)
            };

        let (breadcrumb, breadcrumb_save, center_body) = if is_editor_or_diff {
            let bc_h = ui::px(BREADCRUMB_HEIGHT, scale);
            let bc = Rect::new(
                center_primary.x,
                center_primary.y,
                center_primary.width,
                bc_h,
            );
            let show_save = matches!(
                self.tabs.get(self.active_tab),
                Some(IdeTab::Editor { editor, .. }) if editor.dirty
            );
            let save_w = ui::px(54.0, scale);
            let save_h = ui::px(20.0, scale);
            let save_rect = if show_save {
                Rect::new(
                    bc.right() - save_w - ui::px(10.0, scale),
                    bc.y + ((bc_h - save_h) / 2.0).max(0.0),
                    save_w,
                    save_h,
                )
            } else {
                Rect::new(0.0, 0.0, 0.0, 0.0)
            };
            let body = Rect::new(
                center_primary.x,
                bc.bottom(),
                center_primary.width,
                (center_primary.height - bc_h).max(1.0),
            );
            (Some(bc), save_rect, body)
        } else {
            (None, Rect::new(0.0, 0.0, 0.0, 0.0), center_primary)
        };

        let window_rect = Rect::new(0.0, 0.0, width, height);
        self.ensure_live_states();
        self.ide.last_layout = ide_mode::compute_layout(
            sidebar,
            right_panel,
            window_rect,
            &self.ide,
            &self.live_states_cache,
            &self.explorer.rows,
            scale,
        );

        let mut change_rows = Vec::new();
        if self.ide.right_tab == IdeRightTab::Changes
            && let Some(detail) = &self.diff_detail
        {
            let body = self.ide.last_layout.right_body;
            let row_h = ui::px(28.0, scale);
            let mut cy = body.y + ui::px(6.0, scale);
            for (idx, _) in detail.files.iter().enumerate().skip(self.changes_scroll) {
                if cy + row_h > body.bottom() - ui::px(6.0, scale) {
                    break;
                }
                change_rows.push(ChangeRowHit {
                    file_index: idx,
                    rect: Rect::new(
                        body.x + ui::px(6.0, scale),
                        cy,
                        (body.width - ui::px(12.0, scale)).max(1.0),
                        row_h,
                    ),
                });
                cy += row_h + ui::px(2.0, scale);
            }
        }

        let metrics = self.renderer.cell_metrics();
        let pad_x = self.renderer.physical(config.padding_left.max(8.0));
        let center_term_content = match self.tabs.get(self.active_tab) {
            Some(IdeTab::Agent { pane_id, .. } | IdeTab::Shell { pane_id, .. }) => {
                Some((*pane_id, terminal_content_rect(center_body, pad_x)))
            }
            _ => None,
        };
        let split_term_content = center_split_agent.and_then(|split_rect| {
            self.active_agent_pane()
                .map(|agent_pane| (agent_pane, terminal_content_rect(split_rect, pad_x)))
        });

        self.layout = WindowLayout {
            tabbar,
            tab_strip,
            btn_tabs_left,
            btn_tabs_right,
            tab_max_scroll,
            tab_total_width,
            tab_hits,
            btn_new_shell,
            btn_split,
            btn_yes,
            btn_enter,
            btn_ctrl_c,
            btn_panel,
            sidebar,
            center,
            breadcrumb,
            breadcrumb_save,
            center_body,
            center_split_agent,
            center_term_content,
            split_term_content,
            right_panel,
            change_rows,
            footer,
        };

        if let Some((pane_id, content)) = center_term_content {
            self.resize_terminal(pane_id, content, metrics);
        }
        if let Some((agent_pane, content)) = split_term_content {
            self.resize_terminal(agent_pane, content, metrics);
        }
        self.sync_terminal_focus();
    }

    fn resize_terminal(&mut self, pane_id: PaneId, content: Rect, metrics: CellMetrics) {
        let Some(term) = self.terminals.get_mut(&pane_id) else {
            return;
        };
        let cols = (content.width / metrics.width).floor().max(2.0) as usize;
        let rows = (content.height / metrics.height).floor().max(1.0) as usize;
        let next_grid = GridSize { cols, lines: rows };
        if term.grid == next_grid {
            return;
        }
        term.grid = next_grid;
        term.terminal.resize(next_grid);
        term.session.resize(rows, cols);
        term.dirty = true;
        term.frame = None;
    }

    fn focused_terminal_pane(&self) -> Option<PaneId> {
        if self.focus_split_agent
            && self.layout.center_split_agent.is_some()
            && let Some(pane) = self.active_agent_pane()
        {
            return Some(pane);
        }
        match self.tabs.get(self.active_tab) {
            Some(IdeTab::Agent { pane_id, .. } | IdeTab::Shell { pane_id, .. }) => Some(*pane_id),
            _ => None,
        }
    }

    fn terminal_content_for(&self, pane_id: PaneId) -> Option<Rect> {
        if let Some((id, rect)) = self.layout.split_term_content
            && id == pane_id
        {
            return Some(rect);
        }
        if let Some((id, rect)) = self.layout.center_term_content
            && id == pane_id
        {
            return Some(rect);
        }
        None
    }

    fn terminal_at(&self, x: f32, y: f32) -> Option<(PaneId, bool)> {
        if let Some(split_rect) = self.layout.center_split_agent
            && split_rect.contains(x, y)
            && let Some((pane_id, _)) = self.layout.split_term_content
        {
            return Some((pane_id, true));
        }
        if self.layout.center_body.contains(x, y)
            && let Some((pane_id, _)) = self.layout.center_term_content
        {
            return Some((pane_id, false));
        }
        None
    }

    fn cell_in_terminal(&self, pane_id: PaneId, x: f32, y: f32) -> Option<(usize, usize)> {
        let content = self.terminal_content_for(pane_id)?;
        let term = self.terminals.get(&pane_id)?;
        pixel_to_terminal_cell(content, term.grid, self.renderer.cell_metrics(), x, y)
    }

    fn point_for_terminal(&self, pane_id: PaneId, x: f32, y: f32) -> Option<(Point, Side)> {
        let content = self.terminal_content_for(pane_id)?;
        let term = self.terminals.get(&pane_id)?;
        if term.grid.cols == 0 || term.grid.lines == 0 {
            return None;
        }
        let metrics = self.renderer.cell_metrics();
        let local_x = (x - content.x).max(0.0);
        let local_y = (y - content.y).max(0.0);
        let column = ((local_x / metrics.width).floor() as usize).min(term.grid.cols - 1);
        let row = ((local_y / metrics.height).floor() as usize).min(term.grid.lines - 1);
        let offset = local_x - column as f32 * metrics.width;
        let side = if offset < metrics.width / 2.0 {
            Side::Left
        } else {
            Side::Right
        };
        let line = row as i32 - term.terminal.display_offset() as i32;
        Some((Point::new(Line(line), Column(column)), side))
    }

    fn send_mouse_report(
        &self,
        pane_id: PaneId,
        cell: (usize, usize),
        report: input::MouseReport,
    ) -> bool {
        let Some(term) = self.terminals.get(&pane_id) else {
            return false;
        };
        let mode = term.terminal.mode();
        mode.intersects(TermMode::MOUSE_MODE)
            && input::encode_mouse(report, cell.0, cell.1, self.modifiers, mode)
                .is_some_and(|bytes| term.session.try_write(&bytes))
    }

    fn release_mouse_grab(&mut self) {
        if let Some(grab) = self.mouse_grab.take() {
            for button in grab.buttons {
                self.send_mouse_report(grab.pane, grab.cell, input::MouseReport::Release(button));
            }
        }
    }

    fn handle_mouse_grab(
        &mut self,
        state: ElementState,
        button: MouseButton,
        x: f32,
        y: f32,
    ) -> bool {
        let Some(mut grab) = self.mouse_grab.take() else {
            return false;
        };
        let handled = match state {
            ElementState::Pressed => {
                if let Some(cell) = self.cell_in_terminal(grab.pane, x, y)
                    && self.send_mouse_report(grab.pane, cell, input::MouseReport::Press(button))
                {
                    grab.cell = cell;
                    if !grab.buttons.contains(&button) {
                        grab.buttons.push(button);
                    }
                }
                true
            }
            ElementState::Released => {
                if let Some(index) = grab.buttons.iter().position(|held| *held == button) {
                    let cell = self.cell_in_terminal(grab.pane, x, y).unwrap_or(grab.cell);
                    self.send_mouse_report(grab.pane, cell, input::MouseReport::Release(button));
                    grab.buttons.remove(index);
                    true
                } else {
                    false
                }
            }
        };
        if !grab.buttons.is_empty() {
            self.mouse_grab = Some(grab);
        }
        self.mouse_cell = None;
        handled
    }

    fn report_mouse_motion(&mut self, position: PhysicalPosition<f64>) {
        if self.modifiers.shift_key() || !self.window_focused || self.ide.has_modal_open() {
            self.mouse_cell = None;
            return;
        }
        let x = position.x as f32;
        let y = position.y as f32;
        let pane_id = self
            .mouse_grab
            .as_ref()
            .map(|grab| grab.pane)
            .or_else(|| self.terminal_at(x, y).map(|(id, _)| id));
        let Some((pane, column, row)) = pane_id.and_then(|id| {
            let (column, row) = self.cell_in_terminal(id, x, y)?;
            Some((id, column, row))
        }) else {
            self.mouse_cell = None;
            return;
        };
        let cell = (pane, column, row);
        if self.mouse_cell == Some(cell) {
            return;
        }
        self.mouse_cell = Some(cell);
        let button = self.mouse_grab.as_mut().and_then(|grab| {
            grab.cell = (column, row);
            grab.buttons.last().copied()
        });
        if self.terminals.get(&pane).is_some_and(|term| {
            let mode = term.terminal.mode();
            mode.contains(TermMode::MOUSE_MOTION)
                || (button.is_some() && mode.contains(TermMode::MOUSE_DRAG))
        }) {
            self.send_mouse_report(pane, (column, row), input::MouseReport::Motion(button));
        }
    }

    fn sync_terminal_focus(&mut self) {
        let next = if self.window_focused && !self.ide.has_modal_open() {
            self.focused_terminal_pane().filter(|id| {
                self.terminals
                    .get(id)
                    .is_some_and(|t| t.terminal.mode().contains(TermMode::FOCUS_IN_OUT))
            })
        } else {
            None
        };
        if self.focus_reported == next {
            return;
        }
        if let Some(prev) = self.focus_reported
            && let Some(term) = self.terminals.get(&prev)
            && term.terminal.mode().contains(TermMode::FOCUS_IN_OUT)
            && !term.session.try_write(b"\x1b[O")
        {
            return;
        }
        self.focus_reported = None;
        if let Some(next_id) = next
            && let Some(term) = self.terminals.get(&next_id)
            && !term.session.try_write(b"\x1b[I")
        {
            return;
        }
        self.focus_reported = next;
    }

    fn editor_cell_at(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let Some(IdeTab::Editor { editor, .. }) = self.tabs.get(self.active_tab) else {
            return None;
        };
        let metrics = self.renderer.cell_metrics();
        let scale = self.renderer.scale_factor() as f32;
        let pad = ui::px(10.0, scale);
        let digits = editor.gutter_digits();
        let gutter_w = (digits as f32 * metrics.width).ceil() + ui::px(12.0, scale);
        let text_x = self.layout.center_body.x + pad + gutter_w;
        let text_y = self.layout.center_body.y + pad;
        let rel_row = ((y - text_y).max(0.0) / metrics.height).floor() as usize;
        let rel_col = ((x - text_x).max(0.0) / metrics.width).floor() as usize;
        let row = (editor.scroll_row + rel_row).min(editor.lines.len().saturating_sub(1));
        let max_col = editor.lines.get(row).map_or(0, |l| l.chars().count());
        Some((row, (editor.scroll_col + rel_col).min(max_col)))
    }

    fn save_active_editor(&mut self, config: &Config) {
        if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab) {
            match editor.save() {
                Ok(()) => self.ide.set_notice("Saved file", false),
                Err(err) => self.ide.set_notice(format!("Save failed: {err:#}"), true),
            }
            self.update_title();
            self.relayout(config);
            self.window.request_redraw();
        }
    }

    fn on_mouse_input(&mut self, state: ElementState, button: MouseButton, config: &Config) {
        let x = self.cursor.x as f32;
        let y = self.cursor.y as f32;

        if self.handle_mouse_grab(state, button, x, y) {
            return;
        }

        if state == ElementState::Released {
            if button == MouseButton::Left {
                self.editor_dragging = false;
                self.selecting_term = None;
                if self.panel_drag.take().is_some() {
                    self.window.request_redraw();
                }
            }
            return;
        }

        if button != MouseButton::Left {
            if !self.ide.has_modal_open() {
                if button == MouseButton::Middle && self.layout.tabbar.contains(x, y) {
                    let hits = self.layout.tab_hits.clone();
                    for hit in hits {
                        if hit.rect.contains(x, y) {
                            self.close_tab(hit.index, config);
                            return;
                        }
                    }
                    return;
                }
                if let Some((pane_id, is_split)) = self.terminal_at(x, y) {
                    self.focus_split_agent = is_split;
                    self.sync_terminal_focus();
                    if self.try_terminal_mouse_press(pane_id, button, x, y) {
                        return;
                    }
                }
            }
            return;
        }

        if self.ide.has_modal_open() {
            let action = ide_mode::handle_click(&mut self.ide, x, y);
            self.execute_action(action, config);
            self.window.request_redraw();
            return;
        }

        if let Some(drag) = self.divider_hit(x, y) {
            self.panel_drag = Some(drag);
            self.set_cursor_icon(CursorIcon::ColResize);
            return;
        }

        if self.layout.tabbar.contains(x, y) {
            if self.layout.btn_tabs_left.width > 1.0 && self.layout.btn_tabs_left.contains(x, y) {
                self.scroll_tabs_by(-180.0, config);
                return;
            }
            if self.layout.btn_tabs_right.width > 1.0 && self.layout.btn_tabs_right.contains(x, y) {
                self.scroll_tabs_by(180.0, config);
                return;
            }
            if self.layout.btn_new_shell.contains(x, y) {
                self.open_shell_tab(config);
                return;
            }
            if self.layout.btn_split.width > 1.0 && self.layout.btn_split.contains(x, y) {
                self.split_agent = !self.split_agent;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.layout.btn_yes.width > 1.0 && self.layout.btn_yes.contains(x, y) {
                self.send_to_active_agent(b"y\n", "Sent 'y' + Enter");
                return;
            }
            if self.layout.btn_enter.width > 1.0 && self.layout.btn_enter.contains(x, y) {
                self.send_to_active_agent(b"\r", "Sent Enter");
                return;
            }
            if self.layout.btn_ctrl_c.width > 1.0 && self.layout.btn_ctrl_c.contains(x, y) {
                self.send_to_active_agent(&[0x03], "Sent Ctrl+C");
                return;
            }
            if self.layout.btn_panel.contains(x, y) {
                self.ide.right_panel_open = !self.ide.right_panel_open;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            let hits = self.layout.tab_hits.clone();
            for hit in hits {
                if hit.close_rect.width > 1.0 && hit.close_rect.contains(x, y) {
                    self.close_tab(hit.index, config);
                    return;
                }
                if hit.rect.contains(x, y) {
                    self.switch_tab(hit.index, config);
                    return;
                }
            }
            return;
        }

        if self.layout.breadcrumb_save.width > 1.0 && self.layout.breadcrumb_save.contains(x, y) {
            self.save_active_editor(config);
            return;
        }

        if let Some(rp) = self.layout.right_panel
            && rp.contains(x, y)
        {
            if self.ide.right_tab == IdeRightTab::Changes {
                let rows = self.layout.change_rows.clone();
                for hit in rows {
                    if hit.rect.contains(x, y) {
                        self.open_diff_tab(hit.file_index, config);
                        return;
                    }
                }
            }
            let action = ide_mode::handle_click(&mut self.ide, x, y);
            self.execute_action(action, config);
            self.window.request_redraw();
            return;
        }

        if self.layout.sidebar.contains(x, y) {
            let action = ide_mode::handle_click(&mut self.ide, x, y);
            self.execute_action(action, config);
            self.window.request_redraw();
            return;
        }

        if let Some((pane_id, is_split)) = self.terminal_at(x, y) {
            self.focus_split_agent = is_split;
            self.sync_terminal_focus();
            if self.try_terminal_mouse_press(pane_id, button, x, y) {
                self.window.request_redraw();
                return;
            }
            if let Some((point, side)) = self.point_for_terminal(pane_id, x, y) {
                let now = Instant::now();
                let double_click = self.last_term_click.is_some_and(|(at, last_pt, last_p)| {
                    last_p == pane_id
                        && now.duration_since(at) < DOUBLE_CLICK_WINDOW
                        && last_pt == point
                });
                if let Some(term) = self.terminals.get_mut(&pane_id) {
                    if double_click {
                        term.terminal.start_word_selection(point, side);
                    } else {
                        term.terminal.start_selection(point, side);
                    }
                    term.dirty = true;
                    term.frame = None;
                }
                self.last_term_click = Some((now, point, pane_id));
                self.selecting_term = Some(pane_id);
            }
            self.window.request_redraw();
            return;
        }

        if self.layout.center_body.contains(x, y) {
            self.focus_split_agent = false;
            self.sync_terminal_focus();
            if let Some((row, col)) = self.editor_cell_at(x, y) {
                let now = Instant::now();
                let clicks = match self.last_editor_click {
                    Some((at, pr, pc, count))
                        if at.elapsed() <= DOUBLE_CLICK_WINDOW && pr == row && pc == col =>
                    {
                        (count % 3) + 1
                    }
                    _ => 1,
                };
                self.last_editor_click = Some((now, row, col, clicks));
                let shift = self.modifiers.shift_key();
                if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab) {
                    match clicks {
                        2 => editor.select_word_at(row, col),
                        3 => editor.select_line(row),
                        _ if shift => editor.extend_selection_to(row, col),
                        _ => {
                            editor.set_cursor(row, col);
                            self.editor_dragging = true;
                        }
                    }
                }
            }
            self.window.request_redraw();
        }
    }

    fn try_terminal_mouse_press(
        &mut self,
        pane_id: PaneId,
        button: MouseButton,
        x: f32,
        y: f32,
    ) -> bool {
        let mode = self
            .terminals
            .get(&pane_id)
            .map(|t| t.terminal.mode())
            .unwrap_or_default();
        if !mode.intersects(TermMode::MOUSE_MODE) || self.modifiers.shift_key() {
            return false;
        }
        if let Some(cell) = self.cell_in_terminal(pane_id, x, y)
            && self.send_mouse_report(pane_id, cell, input::MouseReport::Press(button))
        {
            self.mouse_cell = Some((pane_id, cell.0, cell.1));
            self.mouse_grab = Some(MouseGrab {
                pane: pane_id,
                buttons: vec![button],
                cell,
            });
        }
        true
    }

    fn scroll_tabs_by(&mut self, delta_logical: f32, config: &Config) {
        if self.layout.tab_max_scroll <= 0.0 || delta_logical == 0.0 {
            return;
        }
        let scale = (self.renderer.scale_factor() as f32).max(0.5);
        let max_logical = self.layout.tab_max_scroll / scale;
        let next = (self.tab_scroll_x + delta_logical).clamp(0.0, max_logical);
        if (next - self.tab_scroll_x).abs() > 0.05 {
            self.tab_scroll_x = next;
            self.relayout(config);
            self.window.request_redraw();
        }
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta, config: &Config) {
        if self.ide.has_modal_open() {
            return;
        }
        let x = self.cursor.x as f32;
        let y = self.cursor.y as f32;

        if self.layout.tabbar.contains(x, y) && self.layout.tab_max_scroll > 0.0 {
            let scale = (self.renderer.scale_factor() as f32).max(0.5);
            let delta_logical = match delta {
                MouseScrollDelta::LineDelta(dx, dy) => {
                    if dx.abs() > dy.abs() {
                        -dx * 48.0
                    } else {
                        -dy * 48.0
                    }
                }
                MouseScrollDelta::PixelDelta(pos) => {
                    if pos.x.abs() > pos.y.abs() {
                        -(pos.x as f32) / scale
                    } else {
                        -(pos.y as f32) / scale
                    }
                }
            };
            self.scroll_tabs_by(delta_logical, config);
            return;
        }

        if let Some((pane_id, _)) = self.terminal_at(x, y) {
            let metrics = self.renderer.cell_metrics();
            let (rows, wheel_notches) = match delta {
                MouseScrollDelta::LineDelta(_, dy) => (dy * 3.0, dy),
                MouseScrollDelta::PixelDelta(pos) => {
                    let r = pos.y as f32 / metrics.height;
                    (r, r)
                }
            };
            if rows == 0.0 {
                return;
            }
            let mode = self
                .terminals
                .get(&pane_id)
                .map(|t| t.terminal.mode())
                .unwrap_or_default();
            if mode.intersects(TermMode::MOUSE_MODE) && !self.modifiers.shift_key() {
                if let Some(cell) = self.cell_in_terminal(pane_id, x, y) {
                    self.send_mouse_report(
                        pane_id,
                        cell,
                        input::MouseReport::Wheel {
                            up: wheel_notches > 0.0,
                        },
                    );
                }
                return;
            }
            if mode.contains(TermMode::ALT_SCREEN) {
                if mode.contains(TermMode::ALTERNATE_SCROLL) {
                    let seq: &[u8] = if wheel_notches > 0.0 {
                        b"\x1b[A"
                    } else {
                        b"\x1b[B"
                    };
                    let count = (wheel_notches.abs().ceil() as usize).min(5);
                    if let Some(term) = self.terminals.get(&pane_id) {
                        for _ in 0..count {
                            term.session.write(seq);
                        }
                    }
                }
                return;
            }
            let acc = self.scroll_accumulators.entry(pane_id).or_insert(0.0);
            *acc += rows;
            let whole_rows = acc.trunc();
            if whole_rows != 0.0 {
                *acc -= whole_rows;
                if let Some(term) = self.terminals.get_mut(&pane_id) {
                    term.terminal.scroll(Scroll::Delta(whole_rows as i32));
                    term.dirty = true;
                    term.frame = None;
                    self.window.request_redraw();
                }
            }
            return;
        }

        let lines = match delta {
            MouseScrollDelta::LineDelta(_, dy) => -dy.round() as isize,
            MouseScrollDelta::PixelDelta(pos) => -(pos.y / 24.0).round() as isize,
        };
        if lines == 0 {
            return;
        }

        if self.ide.right_panel_open && self.ide.last_layout.right_body.contains(x, y) {
            if self.ide.right_tab == IdeRightTab::Files {
                let max_s = self.explorer.rows.len().saturating_sub(1);
                self.ide.files_scroll =
                    (self.ide.files_scroll as isize + lines).clamp(0, max_s as isize) as usize;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.ide.right_tab == IdeRightTab::Changes {
                let max_s = self
                    .diff_detail
                    .as_ref()
                    .map(|d| d.files.len().saturating_sub(1))
                    .unwrap_or(0);
                self.changes_scroll =
                    (self.changes_scroll as isize + lines).clamp(0, max_s as isize) as usize;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
        }

        if self.layout.center_body.contains(x, y) {
            match self.tabs.get_mut(self.active_tab) {
                Some(IdeTab::Editor { editor, .. }) => {
                    let max_s = editor.lines.len().saturating_sub(1);
                    editor.scroll_row =
                        (editor.scroll_row as isize + lines).clamp(0, max_s as isize) as usize;
                }
                Some(IdeTab::Diff) => {
                    let max_s = self
                        .diff_detail
                        .as_ref()
                        .and_then(|d| d.files.get(self.diff_file_index))
                        .map(|f| f.lines.len().saturating_sub(1))
                        .unwrap_or(0);
                    self.diff_scroll_row =
                        (self.diff_scroll_row as isize + lines).clamp(0, max_s as isize) as usize;
                }
                _ => {}
            }
            self.window.request_redraw();
        }
    }

    fn clipboard_get(&mut self) -> Option<String> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        self.clipboard.as_mut()?.get_text().ok()
    }

    fn clipboard_set(&mut self, text: &str) {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        if let Some(clip) = &mut self.clipboard {
            let _ = clip.set_text(text.to_owned());
        }
    }

    fn on_key(&mut self, event: KeyEvent, config: &Config) {
        if event.state != ElementState::Pressed {
            return;
        }

        if self.ide.has_modal_open() {
            if let Some(action) = ide_mode::handle_modal_key(
                &mut self.ide,
                event.physical_key,
                &event.logical_key,
                event.text.as_deref(),
            ) {
                self.execute_action(action, config);
                self.window.request_redraw();
            }
            return;
        }

        let macos = cfg!(target_os = "macos");
        let ctrl = self.modifiers.control_key();
        let alt = self.modifiers.alt_key();
        let shift = self.modifiers.shift_key();
        let super_key = self.modifiers.super_key();
        let cmd = if macos {
            super_key && !ctrl
        } else {
            ctrl && !super_key
        };
        let editor_focused = !self.focus_split_agent
            && matches!(self.tabs.get(self.active_tab), Some(IdeTab::Editor { .. }));

        if cmd && let PhysicalKey::Code(code) = event.physical_key {
            // Tab switching: Cmd+1..9 (macOS) / Ctrl+1..9 (Win/Linux)
            let digit_tab = match code {
                KeyCode::Digit1 => Some(0),
                KeyCode::Digit2 => Some(1),
                KeyCode::Digit3 => Some(2),
                KeyCode::Digit4 => Some(3),
                KeyCode::Digit5 => Some(4),
                KeyCode::Digit6 => Some(5),
                KeyCode::Digit7 => Some(6),
                KeyCode::Digit8 => Some(7),
                KeyCode::Digit9 => Some(8),
                _ => None,
            };
            if let Some(idx) = digit_tab
                && !shift
                && !alt
            {
                self.switch_tab(idx, config);
                return;
            }

            match code {
                KeyCode::BracketLeft if shift && !self.tabs.is_empty() => {
                    let prev = if self.active_tab == 0 {
                        self.tabs.len() - 1
                    } else {
                        self.active_tab - 1
                    };
                    self.switch_tab(prev, config);
                    return;
                }
                KeyCode::BracketRight if shift && !self.tabs.is_empty() => {
                    let next = (self.active_tab + 1) % self.tabs.len();
                    self.switch_tab(next, config);
                    return;
                }
                KeyCode::KeyB if macos || shift => {
                    self.ide.right_panel_open = !self.ide.right_panel_open;
                    self.relayout(config);
                    self.window.request_redraw();
                    return;
                }
                KeyCode::KeyS if !shift && editor_focused => {
                    self.save_active_editor(config);
                    return;
                }
                KeyCode::KeyW if macos || shift || editor_focused => {
                    if !self.tabs.is_empty() {
                        let idx = self.active_tab;
                        self.close_tab(idx, config);
                    } else {
                        self.close_requested = true;
                    }
                    return;
                }
                KeyCode::KeyN if shift => {
                    self.execute_action(IdeAction::OpenNewTask, config);
                    return;
                }
                KeyCode::KeyA if editor_focused => {
                    if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab)
                    {
                        editor.select_all();
                        self.window.request_redraw();
                    }
                    return;
                }
                KeyCode::KeyC if editor_focused => {
                    let selected = match self.tabs.get(self.active_tab) {
                        Some(IdeTab::Editor { editor, .. }) => editor.selected_text(),
                        _ => None,
                    };
                    if let Some(text) = selected {
                        self.clipboard_set(&text);
                    }
                    return;
                }
                KeyCode::KeyC if !editor_focused && (macos || shift) => {
                    if let Some(pane_id) = self.focused_terminal_pane()
                        && let Some(text) = self
                            .terminals
                            .get(&pane_id)
                            .and_then(|t| t.terminal.selection_to_string())
                    {
                        self.clipboard_set(&text);
                        if let Some(term) = self.terminals.get_mut(&pane_id) {
                            term.terminal.clear_selection();
                            term.dirty = true;
                            term.frame = None;
                        }
                        self.window.request_redraw();
                        return;
                    }
                    if macos {
                        return;
                    }
                }
                KeyCode::KeyX if editor_focused => {
                    let cut = match self.tabs.get_mut(self.active_tab) {
                        Some(IdeTab::Editor { editor, .. }) => editor.cut_selection(),
                        _ => None,
                    };
                    if let Some(text) = cut {
                        self.clipboard_set(&text);
                        self.after_editor_edit(config);
                    }
                    return;
                }
                KeyCode::KeyV if macos || shift || editor_focused => {
                    if let Some(text) = self.clipboard_get() {
                        self.paste_text_to_focused(text, config);
                    }
                    return;
                }
                KeyCode::KeyZ if editor_focused => {
                    if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab)
                    {
                        if shift {
                            editor.redo();
                        } else {
                            editor.undo();
                        }
                    }
                    self.after_editor_edit(config);
                    return;
                }
                KeyCode::KeyY if !macos && editor_focused => {
                    if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab)
                    {
                        editor.redo();
                    }
                    self.after_editor_edit(config);
                    return;
                }
                KeyCode::ArrowUp if macos && editor_focused => {
                    if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab)
                    {
                        editor.move_doc_start_selecting(shift);
                    }
                    self.ensure_editor_cursor_visible();
                    self.window.request_redraw();
                    return;
                }
                KeyCode::ArrowDown if macos && editor_focused => {
                    if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab)
                    {
                        editor.move_doc_end_selecting(shift);
                    }
                    self.ensure_editor_cursor_visible();
                    self.window.request_redraw();
                    return;
                }
                KeyCode::ArrowLeft if macos && editor_focused => {
                    if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab)
                    {
                        editor.move_home_selecting(shift);
                    }
                    self.ensure_editor_cursor_visible();
                    self.window.request_redraw();
                    return;
                }
                KeyCode::ArrowRight if macos && editor_focused => {
                    if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab)
                    {
                        editor.move_end_selecting(shift);
                    }
                    self.ensure_editor_cursor_visible();
                    self.window.request_redraw();
                    return;
                }
                KeyCode::Backspace if macos && editor_focused => {
                    if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab)
                    {
                        editor.delete_to_line_start();
                    }
                    self.after_editor_edit(config);
                    return;
                }
                _ => {}
            }
        }

        if self.focus_split_agent
            && self.layout.center_split_agent.is_some()
            && let Some(pane) = self.active_agent_pane()
        {
            self.send_key_to_pty(pane, &event, config);
            return;
        }

        match self.tabs.get_mut(self.active_tab) {
            Some(IdeTab::Agent { pane_id, .. } | IdeTab::Shell { pane_id, .. }) => {
                let pid = *pane_id;
                self.send_key_to_pty(pid, &event, config);
            }
            Some(IdeTab::Editor { editor, .. }) => {
                let word_mod = if macos { alt } else { ctrl || alt };
                let metrics = self.renderer.cell_metrics();
                let vis_rows = ((self.layout.center_body.height - 20.0) / metrics.height)
                    .floor()
                    .max(1.0) as usize;
                let mut mutated = false;
                match &event.logical_key {
                    Key::Named(NamedKey::Escape) => editor.clear_selection(),
                    Key::Named(NamedKey::ArrowUp) => editor.move_up_selecting(shift),
                    Key::Named(NamedKey::ArrowDown) => editor.move_down_selecting(shift),
                    Key::Named(NamedKey::ArrowLeft) if word_mod => {
                        editor.move_word_left_selecting(shift);
                    }
                    Key::Named(NamedKey::ArrowRight) if word_mod => {
                        editor.move_word_right_selecting(shift);
                    }
                    Key::Named(NamedKey::ArrowLeft) => editor.move_left_selecting(shift),
                    Key::Named(NamedKey::ArrowRight) => editor.move_right_selecting(shift),
                    Key::Named(NamedKey::Home) if !macos && ctrl => {
                        editor.move_doc_start_selecting(shift);
                    }
                    Key::Named(NamedKey::End) if !macos && ctrl => {
                        editor.move_doc_end_selecting(shift);
                    }
                    Key::Named(NamedKey::Home) => editor.move_home_selecting(shift),
                    Key::Named(NamedKey::End) => editor.move_end_selecting(shift),
                    Key::Named(NamedKey::PageUp) => editor.page_up_selecting(vis_rows, shift),
                    Key::Named(NamedKey::PageDown) => editor.page_down_selecting(vis_rows, shift),
                    Key::Named(NamedKey::Backspace) if word_mod => {
                        editor.delete_word_backward();
                        mutated = true;
                    }
                    Key::Named(NamedKey::Delete) if word_mod => {
                        editor.delete_word_forward();
                        mutated = true;
                    }
                    Key::Named(NamedKey::Backspace) => {
                        editor.backspace();
                        mutated = true;
                    }
                    Key::Named(NamedKey::Delete) => {
                        editor.delete();
                        mutated = true;
                    }
                    Key::Named(NamedKey::Enter) => {
                        editor.insert_newline();
                        mutated = true;
                    }
                    Key::Named(NamedKey::Tab) => {
                        if shift {
                            editor.unindent();
                        } else {
                            editor.indent();
                        }
                        mutated = true;
                    }
                    _ => {
                        let shortcut_mod = cmd || (ctrl && !alt);
                        if !shortcut_mod && let Some(text) = &event.text {
                            let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                            if !clean.is_empty() {
                                editor.insert_str(&clean);
                                mutated = true;
                            }
                        }
                    }
                }
                if mutated {
                    self.after_editor_edit(config);
                } else {
                    self.ensure_editor_cursor_visible();
                    self.window.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn after_editor_edit(&mut self, config: &Config) {
        let had_save = self.layout.breadcrumb_save.width > 1.0;
        self.ensure_editor_cursor_visible();
        let now_dirty = matches!(
            self.tabs.get(self.active_tab),
            Some(IdeTab::Editor { editor, .. }) if editor.dirty
        );
        if matches!(
            self.tabs.get(self.active_tab),
            Some(IdeTab::Editor { editor, .. })
                if editor.highlight_dirty && editor_byte_len(editor) <= IDE_HIGHLIGHT_LIMIT
        ) {
            self.pending_highlight_at = Some(Instant::now() + IDE_HIGHLIGHT_DEBOUNCE);
        }
        if had_save != now_dirty {
            self.update_title();
            self.relayout(config);
        }
        self.window.request_redraw();
    }

    fn ensure_editor_cursor_visible(&mut self) {
        let metrics = self.renderer.cell_metrics();
        let scale = self.renderer.scale_factor() as f32;
        let pad = ui::px(10.0, scale);
        let gutter_gap = ui::px(12.0, scale);
        if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab) {
            let digits = editor.gutter_digits();
            let gutter_w = (digits as f32 * metrics.width).ceil();
            let body_w = (self.layout.center_body.width - pad * 2.0 - gutter_w - gutter_gap)
                .max(metrics.width);
            let body_h = (self.layout.center_body.height - pad * 2.0).max(metrics.height);
            let vis_rows = (body_h / metrics.height).floor().max(1.0) as usize;
            let vis_cols = (body_w / metrics.width).floor().max(1.0) as usize;
            editor.ensure_visible(vis_rows, vis_cols);
        }
    }

    fn send_key_to_pty(&mut self, pane_id: PaneId, event: &KeyEvent, config: &Config) {
        let Some(term) = self.terminals.get(&pane_id) else {
            return;
        };
        if let Some(bytes) = input::encode_key(
            event,
            self.modifiers,
            term.terminal.mode(),
            config.option_as_meta,
        ) {
            term.session.write(&bytes);
        }
    }

    fn paste_text_to_focused(&mut self, text: String, config: &Config) {
        if let Some(pane_id) = self.focused_terminal_pane() {
            if let Some(term) = self.terminals.get(&pane_id) {
                let bytes = input::encode_paste(text, term.terminal.mode());
                term.session.write(&bytes);
            }
            return;
        }
        self.send_text_to_focused(&text, config);
    }

    fn send_text_to_focused(&mut self, text: &str, config: &Config) {
        if self.focus_split_agent
            && self.layout.center_split_agent.is_some()
            && let Some(pane) = self.active_agent_pane()
        {
            if let Some(term) = self.terminals.get(&pane) {
                term.session.write(text.as_bytes());
            }
            return;
        }
        let mut edited = false;
        match self.tabs.get_mut(self.active_tab) {
            Some(IdeTab::Agent { pane_id, .. } | IdeTab::Shell { pane_id, .. }) => {
                let pid = *pane_id;
                if let Some(term) = self.terminals.get(&pid) {
                    term.session.write(text.as_bytes());
                }
            }
            Some(IdeTab::Editor { editor, .. }) => {
                editor.insert_str(text);
                edited = true;
            }
            _ => {}
        }
        if edited {
            self.after_editor_edit(config);
        }
    }

    fn send_to_active_agent(&mut self, bytes: &[u8], notice: &str) {
        if let Some(pane) = self.active_agent_pane()
            && let Some(term) = self.terminals.get(&pane)
        {
            term.session.write(bytes);
            self.ide.set_notice(notice, false);
            self.window.request_redraw();
        }
    }

    fn execute_action(&mut self, action: IdeAction, config: &Config) {
        match action {
            IdeAction::None | IdeAction::CloseModals | IdeAction::SetFilter(_) => {
                self.relayout(config);
            }
            IdeAction::SetRightTab(tab) => {
                self.ide.right_tab = tab;
                self.ide.right_panel_open = true;
                if tab == IdeRightTab::Changes {
                    let cwd = self.active_cwd();
                    self.request_diff(cwd);
                }
                self.relayout(config);
            }
            IdeAction::SelectTask(task_id) => {
                self.select_task(&task_id, config);
            }
            IdeAction::ClickExplorerRow(idx) => {
                let row = self.explorer.rows.get(idx).cloned();
                if let Some(row) = row {
                    if row.is_dir {
                        self.explorer.toggle_expanded(&row.path);
                        let root = self.explorer.root.clone();
                        let expanded = self.explorer.expanded().clone();
                        self.explorer_scan_id = self.explorer_scan_id.wrapping_add(1);
                        let scan_id = self.explorer_scan_id;
                        let proxy = self.proxy.clone();
                        let _ = std::thread::Builder::new()
                            .name("ide-win-explorer".into())
                            .spawn(move || {
                                let (rows, error) = FileExplorer::scan(&root, &expanded);
                                let _ = proxy.send_event(UserEvent::IdeExplorerLoaded {
                                    root,
                                    scan_id,
                                    rows,
                                    error,
                                });
                            });
                    } else {
                        self.open_editor_tab(row.path, config);
                    }
                }
            }
            IdeAction::RefreshDiff => {
                let cwd = self.active_cwd();
                self.request_diff(cwd);
            }
            IdeAction::OpenDiffComment => {
                let file_path = self
                    .diff_detail
                    .as_ref()
                    .and_then(|d| d.files.get(self.diff_file_index))
                    .map(|f| f.path.clone())
                    .unwrap_or_else(|| "current changes".to_owned());
                self.ide.diff_comment = Some(DiffCommentPopover {
                    file_path,
                    line_number: None,
                    draft: String::new(),
                });
                self.relayout(config);
            }
            IdeAction::SubmitDiffComment(prompt) => {
                self.send_to_active_agent(prompt.as_bytes(), "Sent review comment to agent");
                self.relayout(config);
            }
            IdeAction::OpenNewTask => {
                let cwd = self.active_cwd();
                let git_branch = fast_git_branch(&cwd);
                let available = self
                    .installed_agents_cache
                    .get_or_insert_with(|| {
                        agents::discover_installed_agents(&config.agents.presets)
                    })
                    .clone();
                self.ide.new_task.open_for(
                    cwd,
                    git_branch,
                    available,
                    &config.agents.default_agent,
                );
                self.relayout(config);
            }
            IdeAction::SubmitNewTask => {
                let modal = self.ide.new_task.clone();
                let title = if modal.title.trim().is_empty() {
                    format!("{} session", modal.agent_kind().label())
                } else {
                    modal.title.trim().to_owned()
                };
                let prompt =
                    (!modal.prompt.trim().is_empty()).then(|| modal.prompt.trim().to_owned());
                let kind = modal.agent_kind();
                let raw_dir = modal.directory.trim();
                let target_dir = if raw_dir.is_empty() {
                    self.active_cwd()
                } else if raw_dir == "~" || raw_dir.starts_with("~/") || raw_dir.starts_with("~\\")
                {
                    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
                    match home {
                        Some(home) => {
                            let rest = raw_dir
                                .trim_start_matches('~')
                                .trim_start_matches(['/', '\\']);
                            if rest.is_empty() {
                                PathBuf::from(home)
                            } else {
                                PathBuf::from(home).join(rest)
                            }
                        }
                        None => PathBuf::from(raw_dir),
                    }
                } else {
                    PathBuf::from(raw_dir)
                };
                if !target_dir.is_dir() {
                    self.ide.set_notice(
                        format!("Directory does not exist: {}", target_dir.display()),
                        true,
                    );
                    return;
                }
                self.ide.new_task.open = false;
                self.ide.busy = true;
                self.ide.set_notice(
                    if modal.use_worktree {
                        format!("Creating worktree for '{title}'…")
                    } else {
                        format!("Launching '{}' in {}…", title, target_dir.display())
                    },
                    false,
                );
                self.relayout(config);

                let use_worktree = modal.use_worktree;
                let worktree_base = config.agents.effective_worktree_dir();
                let branch_prefix = config.agents.branch_prefix.clone();
                let setup_cmd = config.agents.worktree_setup_command.clone();
                let proxy = self.proxy.clone();

                let _ = std::thread::Builder::new()
                    .name("ide-create-task".into())
                    .spawn(move || {
                        let result = (|| -> anyhow::Result<AgentTask> {
                            let slug = git_worktree::sanitize_slug(&title);
                            let detected_repo = crate::git::repository_root(&target_dir).ok();
                            let base_branch = detected_repo
                                .as_deref()
                                .and_then(|r| git_worktree::current_branch(r).ok())
                                .unwrap_or_else(|| "main".to_owned());
                            let repo_root = detected_repo.unwrap_or_else(|| target_dir.clone());

                            let (worktree_path, branch, actually_worktree) = if use_worktree {
                                let base_dir = worktree_base.ok_or_else(|| {
                                    anyhow::anyhow!("could not resolve worktree base directory")
                                })?;
                                let target =
                                    git_worktree::worktree_path_for(&base_dir, &repo_root, &slug);
                                let branch_name = format!("{branch_prefix}{slug}");
                                let info = git_worktree::create(
                                    &repo_root,
                                    &target,
                                    &branch_name,
                                    &base_branch,
                                )?;
                                if let Some(cmd) = setup_cmd
                                    && !cmd.trim().is_empty()
                                {
                                    #[cfg(windows)]
                                    let _ = crate::process::command("cmd")
                                        .args(["/C", &cmd])
                                        .current_dir(&info.path)
                                        .status();
                                    #[cfg(not(windows))]
                                    let _ = crate::process::command("sh")
                                        .args(["-lc", &cmd])
                                        .current_dir(&info.path)
                                        .status();
                                }
                                (info.path, info.branch.unwrap_or(branch_name), true)
                            } else {
                                (target_dir.clone(), base_branch.clone(), false)
                            };

                            let now = crate::tasks::unix_now_secs();
                            Ok(AgentTask {
                                id: crate::tasks::new_task_id(&title),
                                title,
                                prompt,
                                repo_root,
                                worktree_path,
                                branch,
                                base_branch,
                                agent_kind: kind.command_name().unwrap_or("claude").to_owned(),
                                uses_worktree: actually_worktree,
                                status: TaskStatus::Active,
                                pr_url: None,
                                created_at: now,
                                updated_at: now,
                                pane_id: None,
                            })
                        })()
                        .map_err(|err| format!("{err:#}"));

                        let _ = proxy.send_event(UserEvent::AgentTaskCreated { result });
                    });
            }
            IdeAction::DeleteTask(task_id) => {
                let Some(task) = self.ide.store.get(&task_id).cloned() else {
                    return;
                };
                if let Some(pane_id) = task.pane_id {
                    self.remove_terminal(pane_id);
                }
                let mut panes_to_remove = Vec::new();
                self.tabs.retain(|tab| match tab {
                    IdeTab::Agent {
                        task_id: tid,
                        pane_id,
                        ..
                    }
                    | IdeTab::Shell {
                        task_id: tid,
                        pane_id,
                        ..
                    } if tid == &task_id => {
                        panes_to_remove.push(*pane_id);
                        false
                    }
                    _ => true,
                });
                for pane_id in panes_to_remove {
                    self.remove_terminal(pane_id);
                }
                if self.active_tab >= self.tabs.len() {
                    self.active_tab = self.tabs.len().saturating_sub(1);
                }
                self.ide.busy = true;
                self.ide
                    .set_notice(format!("Removing '{}'…", task.title), false);
                let proxy = self.proxy.clone();
                let _ = std::thread::Builder::new()
                    .name("ide-delete-task".into())
                    .spawn(move || {
                        let result = if task.uses_worktree {
                            git_worktree::remove(
                                &task.repo_root,
                                &task.worktree_path,
                                true,
                                Some(&task.branch),
                            )
                            .map(|()| format!("Removed task & worktree '{}'", task.title))
                            .map_err(|err| format!("{err:#}"))
                        } else {
                            Ok(format!("Removed session '{}'", task.title))
                        };
                        let _ = proxy.send_event(UserEvent::AgentTaskDeleted { task_id, result });
                    });
            }
            IdeAction::OpenGitPrModal(mode) => {
                let default_input = self
                    .ide
                    .active_task()
                    .map(|t| t.title.clone())
                    .unwrap_or_default();
                self.ide.git_pr.open = true;
                self.ide.git_pr.mode = mode;
                self.ide.git_pr.input = default_input;
                self.ide.git_pr.draft = false;
                self.relayout(config);
            }
            IdeAction::SubmitCommit(message) => {
                let Some(task) = self.ide.active_task().cloned() else {
                    return;
                };
                if message.is_empty() {
                    self.ide.set_notice("Commit message cannot be empty", true);
                    return;
                }
                self.ide.busy = true;
                self.ide.set_notice("Staging & committing changes…", false);
                let proxy = self.proxy.clone();
                let task_id = task.id.clone();
                let _ = std::thread::Builder::new()
                    .name("ide-commit".into())
                    .spawn(move || {
                        let result = git_ops::apply(&task.worktree_path, &GitOpsAction::StageAll)
                            .and_then(|_| {
                                git_ops::apply(
                                    &task.worktree_path,
                                    &GitOpsAction::Commit {
                                        message,
                                        amend: false,
                                    },
                                )
                            })
                            .map_err(|err| format!("{err:#}"));
                        let _ = proxy.send_event(UserEvent::AgentTaskCommitted { task_id, result });
                    });
            }
            IdeAction::SubmitPullRequest { title, draft } => {
                let Some(task) = self.ide.active_task().cloned() else {
                    return;
                };
                let title = if title.is_empty() {
                    task.title.clone()
                } else {
                    title
                };
                self.ide.busy = true;
                self.ide
                    .set_notice(format!("Pushing {} & creating PR…", task.branch), false);
                let proxy = self.proxy.clone();
                let tokens = config.forge_tokens.clone();
                let task_id = task.id.clone();
                let _ = std::thread::Builder::new()
                    .name("ide-create-pr".into())
                    .spawn(move || {
                        let result = git_ops::apply(
                            &task.worktree_path,
                            &GitOpsAction::Push {
                                branch: task.branch.clone(),
                                set_upstream: true,
                            },
                        )
                        .and_then(|_| {
                            let req = crate::forge::CreateChangeRequest {
                                title,
                                body: task.prompt.clone().unwrap_or_default(),
                                source_branch: task.branch.clone(),
                                target_branch: task.base_branch.clone(),
                                draft,
                            };
                            crate::forge::create_change(&task.worktree_path, &req, &tokens)
                        })
                        .map_err(|err| format!("{err:#}"));
                        let _ =
                            proxy.send_event(UserEvent::TaskPullRequestCreated { task_id, result });
                    });
            }
            IdeAction::SubmitMerge(strategy) => {
                let Some(task) = self.ide.active_task().cloned() else {
                    return;
                };
                self.ide.busy = true;
                self.ide.set_notice(
                    format!("Merging {} into {}…", task.branch, task.base_branch),
                    false,
                );
                let proxy = self.proxy.clone();
                let task_id = task.id.clone();
                let _ = std::thread::Builder::new()
                    .name("ide-merge-task".into())
                    .spawn(move || {
                        let result = git_worktree::merge_into_base(
                            &task.repo_root,
                            &task.base_branch,
                            &task.branch,
                            task.uses_worktree.then_some(task.worktree_path.as_path()),
                            strategy,
                        )
                        .map_err(|err| format!("{err:#}"));
                        let _ = proxy.send_event(UserEvent::AgentTaskMerged {
                            task_id,
                            strategy,
                            result,
                        });
                    });
            }
            IdeAction::OpenCodeReviewWindow => {
                let cwd = self.active_cwd();
                let _ = self.proxy.send_event(UserEvent::OpenCodeReview { cwd });
            }
            IdeAction::OpenGitManagerWindow => {
                let cwd = self.active_cwd();
                let _ = self.proxy.send_event(UserEvent::OpenGitManager { cwd });
            }
        }
    }

    fn task_agent_state(&self, task: &AgentTask) -> Option<AgentState> {
        let pane_id = task.pane_id?;
        let term = self.terminals.get(&pane_id)?;
        let records = term.terminal.program_status();
        let rec = records.first()?;
        Some(match rec.state {
            ProgramState::Working => AgentState::Working,
            ProgramState::Blocked => rec
                .kind
                .map(AgentState::Blocked)
                .unwrap_or(AgentState::Attention),
            ProgramState::Done => AgentState::Done,
            ProgramState::Error => AgentState::Error,
            ProgramState::Idle => AgentState::Idle,
        })
    }

    fn draw(&mut self, config: &Config) {
        let theme = &config.theme;
        let scale = self.renderer.scale_factor() as f32;
        let metrics = self.renderer.cell_metrics();
        let ui_font = self.renderer.physical(config.ui_font_size);
        let tokens = Tokens::new(ui_font, scale);
        let (cx, cy) = (self.cursor.x as f32, self.cursor.y as f32);

        let mut quads = std::mem::take(&mut self.quad_scratch);
        quads.clear();
        let mut labels = std::mem::take(&mut self.label_scratch);
        labels.clear();

        self.ensure_live_states();

        // 1. Top Window Tab Bar
        let tb = self.layout.tabbar;
        quads.push(Quad::new(
            tb.x,
            tb.y,
            tb.width,
            tb.height,
            to_linear(theme.sidebar_background, 1.0),
        ));
        quads.push(Quad::new(
            tb.x,
            tb.bottom() - 1.0,
            tb.width,
            1.0,
            to_linear(theme.border, 1.0),
        ));

        for hit in &self.layout.tab_hits {
            let Some(tab) = self.tabs.get(hit.index) else {
                continue;
            };
            let active = hit.index == self.active_tab;
            let hovered = hit.rect.contains(cx, cy);
            let bg = if active {
                theme.background
            } else if hovered {
                theme.sidebar_hover
            } else {
                ui::mix(theme.sidebar_background, theme.background, 0.22)
            };
            let tab_height = if active {
                hit.rect.height + 1.0
            } else {
                hit.rect.height - 1.0
            };
            quads.push(Quad::rounded_corners(
                hit.rect.x,
                hit.rect.y,
                hit.rect.width,
                tab_height,
                [ui::px(6.0, scale), ui::px(6.0, scale), 0.0, 0.0],
                to_linear(bg, 1.0),
            ));
            if active {
                quads.push(Quad::new(
                    hit.rect.x,
                    hit.rect.y,
                    hit.rect.width,
                    ui::px(2.0, scale),
                    to_linear(theme.accent, 1.0),
                ));
            }
            let mut label_x = hit.rect.x + ui::px(10.0, scale);
            if let IdeTab::Agent { task_id, .. } = tab
                && hit.rect.width >= ui::px(24.0, scale)
            {
                let dot_color = match self.live_states_cache.get(task_id) {
                    Some(AgentState::Blocked(_)) | Some(AgentState::Attention) => theme.ansi[3],
                    Some(AgentState::Error) => theme.ansi[1],
                    Some(AgentState::Done) => theme.ansi[2],
                    Some(AgentState::Working) => theme.accent,
                    _ => theme.sidebar_text_dim,
                };
                let dot = ui::px(7.0, scale);
                quads.push(Quad::rounded(
                    label_x,
                    hit.rect.y + ((hit.rect.height - dot) / 2.0).max(0.0),
                    dot,
                    dot,
                    dot / 2.0,
                    to_linear(dot_color, 1.0),
                ));
                label_x += dot + ui::px(6.0, scale);
            }
            let text_right = if hit.close_rect.width > 1.0 {
                hit.close_rect.x - ui::px(4.0, scale)
            } else {
                hit.rect.right() - ui::px(6.0, scale)
            };
            let text_w = text_right - label_x;
            if text_w >= ui::px(14.0, scale) {
                labels.push(Label {
                    text: tab.label(),
                    x: label_x,
                    y: hit.rect.y + ((hit.rect.height - tokens.small) / 2.0).max(0.0),
                    width: text_w,
                    font_size: tokens.small,
                    color: if active {
                        theme.foreground
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: active,
                });
            }
            if hit.close_rect.width > 1.0 {
                let close_hover = hit.close_rect.contains(cx, cy);
                if close_hover {
                    quads.push(Quad::rounded(
                        hit.close_rect.x,
                        hit.close_rect.y,
                        hit.close_rect.width,
                        hit.close_rect.height,
                        ui::px(3.0, scale),
                        to_linear(theme.sidebar_active, 1.0),
                    ));
                }
                labels.push(Label {
                    text: "×".to_owned(),
                    x: hit.close_rect.x + ui::px(4.0, scale),
                    y: hit.close_rect.y + ui::px(1.0, scale),
                    width: hit.close_rect.width,
                    font_size: tokens.small,
                    color: if close_hover {
                        theme.foreground
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: false,
                });
            }
        }

        if self.layout.btn_tabs_left.width > 1.0 {
            let can_left = self.tab_scroll_x > 0.5;
            let can_right = self.tab_scroll_x * scale < self.layout.tab_max_scroll - 0.5;
            ui::button(
                &mut quads,
                &mut labels,
                ButtonSpec {
                    rect: self.layout.btn_tabs_left,
                    label: "‹",
                    kind: ButtonKind::Secondary,
                    enabled: can_left,
                    hovered: can_left && self.layout.btn_tabs_left.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
            ui::button(
                &mut quads,
                &mut labels,
                ButtonSpec {
                    rect: self.layout.btn_tabs_right,
                    label: "›",
                    kind: ButtonKind::Secondary,
                    enabled: can_right,
                    hovered: can_right && self.layout.btn_tabs_right.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
            // Subtle bottom scroll indicator so the user always sees tab position.
            if self.layout.tab_total_width > self.layout.tab_strip.width
                && self.layout.tab_max_scroll > 0.0
            {
                let strip = self.layout.tab_strip;
                let ratio = (strip.width / self.layout.tab_total_width).clamp(0.1, 1.0);
                let thumb_w = (strip.width * ratio).max(ui::px(24.0, scale));
                let progress =
                    ((self.tab_scroll_x * scale) / self.layout.tab_max_scroll).clamp(0.0, 1.0);
                let thumb_x = strip.x + (strip.width - thumb_w) * progress;
                let thumb_h = ui::px(2.0, scale);
                quads.push(Quad::rounded(
                    thumb_x,
                    tb.bottom() - thumb_h,
                    thumb_w,
                    thumb_h,
                    thumb_h / 2.0,
                    to_linear(theme.accent, 0.7),
                ));
            }
        }

        let has_agent = self.active_agent_pane().is_some();
        let tabbar_buttons = [
            (
                self.layout.btn_new_shell,
                "+ Shell",
                ButtonKind::Secondary,
                true,
            ),
            (
                self.layout.btn_split,
                if self.split_agent {
                    "Split ✓"
                } else {
                    "Split"
                },
                if self.split_agent {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                },
                has_agent,
            ),
            (self.layout.btn_yes, "Yes", ButtonKind::Secondary, has_agent),
            (
                self.layout.btn_enter,
                "Enter",
                ButtonKind::Secondary,
                has_agent,
            ),
            (
                self.layout.btn_ctrl_c,
                "Ctrl+C",
                ButtonKind::Danger,
                has_agent,
            ),
            (
                self.layout.btn_panel,
                if self.ide.right_panel_open {
                    "Panel ✓"
                } else {
                    "Panel"
                },
                if self.ide.right_panel_open {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                },
                true,
            ),
        ];
        for (rect, label, kind, enabled) in tabbar_buttons {
            if rect.width <= 1.0 {
                continue;
            }
            ui::button(
                &mut quads,
                &mut labels,
                ButtonSpec {
                    rect,
                    label,
                    kind,
                    enabled,
                    hovered: rect.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
        }

        // 2. Left Sidebar + Right Inspector Panel
        let active_ed_path = self.active_editor_path().map(Path::to_path_buf);
        ide_mode::draw_sidebars(
            &mut quads,
            &mut labels,
            &self.ide.last_layout,
            &self.ide,
            &self.live_states_cache,
            &self.explorer.rows,
            active_ed_path.as_deref(),
            theme,
            ui_font,
            scale,
            (cx, cy),
        );

        // Highlight resizable panel dividers on hover / active drag
        if self.panel_drag == Some(PanelDrag::Left) || self.hover == HoverTarget::LeftDivider {
            let s = self.layout.sidebar;
            quads.push(Quad::new(
                s.right() - ui::px(1.5, scale),
                s.y,
                ui::px(3.0, scale),
                s.height,
                to_linear(theme.accent, 0.85),
            ));
        }
        if (self.panel_drag == Some(PanelDrag::Right) || self.hover == HoverTarget::RightDivider)
            && let Some(rp) = self.layout.right_panel
        {
            quads.push(Quad::new(
                rp.x - ui::px(1.5, scale),
                rp.y,
                ui::px(3.0, scale),
                rp.height,
                to_linear(theme.accent, 0.85),
            ));
        }

        // Changes list inside right panel (with color-coded status badge & +/- stats)
        if self.ide.right_panel_open && self.ide.right_tab == IdeRightTab::Changes {
            let body = self.ide.last_layout.right_body;
            let rpad = ui::px(10.0, scale);
            if self.diff_loading {
                labels.push(Label {
                    text: "Loading Git changes…".to_owned(),
                    x: body.x + rpad,
                    y: body.y + ui::px(14.0, scale),
                    width: (body.width - rpad * 2.0).max(1.0),
                    font_size: tokens.small,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            } else if let Some(detail) = &self.diff_detail {
                if detail.files.is_empty() {
                    labels.push(Label {
                        text: "Working tree clean.".to_owned(),
                        x: body.x + rpad,
                        y: body.y + ui::px(14.0, scale),
                        width: (body.width - rpad * 2.0).max(1.0),
                        font_size: tokens.small,
                        color: theme.sidebar_text_dim,
                        bold: false,
                    });
                } else {
                    for hit in &self.layout.change_rows {
                        let Some(file) = detail.files.get(hit.file_index) else {
                            continue;
                        };
                        let active = hit.file_index == self.diff_file_index
                            && matches!(self.tabs.get(self.active_tab), Some(IdeTab::Diff));
                        if active || hit.rect.contains(cx, cy) {
                            quads.push(Quad::rounded(
                                hit.rect.x,
                                hit.rect.y,
                                hit.rect.width,
                                hit.rect.height,
                                ui::px(4.0, scale),
                                to_linear(
                                    if active {
                                        theme.sidebar_active
                                    } else {
                                        theme.sidebar_hover
                                    },
                                    1.0,
                                ),
                            ));
                        }
                        let (badge, badge_color) = match file.status {
                            FileStatus::Added => ("A", theme.ansi[2]),
                            FileStatus::Deleted => ("D", theme.ansi[1]),
                            FileStatus::Renamed => ("R", theme.ansi[6]),
                            FileStatus::Modified => ("M", theme.ansi[3]),
                            FileStatus::Binary => ("B", theme.sidebar_text_dim),
                        };
                        let text_y = hit.rect.y + ((hit.rect.height - tokens.small) / 2.0).max(0.0);
                        labels.push(Label {
                            text: badge.to_owned(),
                            x: hit.rect.x + ui::px(8.0, scale),
                            y: text_y,
                            width: ui::px(14.0, scale),
                            font_size: tokens.small,
                            color: badge_color,
                            bold: true,
                        });
                        let stats_w = ui::px(64.0, scale);
                        labels.push(Label {
                            text: file.path.clone(),
                            x: hit.rect.x + ui::px(24.0, scale),
                            y: text_y,
                            width: (hit.rect.width - stats_w - ui::px(28.0, scale)).max(1.0),
                            font_size: tokens.small,
                            color: if active {
                                theme.accent
                            } else {
                                theme.foreground
                            },
                            bold: active,
                        });
                        labels.push(Label {
                            text: format!("+{} -{}", file.additions, file.deletions),
                            x: hit.rect.right() - stats_w - ui::px(6.0, scale),
                            y: text_y,
                            width: stats_w,
                            font_size: tokens.caption,
                            color: theme.sidebar_text_dim,
                            bold: false,
                        });
                    }
                }
            } else {
                labels.push(Label {
                    text: "Not a Git repository.".to_owned(),
                    x: body.x + rpad,
                    y: body.y + ui::px(14.0, scale),
                    width: (body.width - rpad * 2.0).max(1.0),
                    font_size: tokens.small,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            }
        }

        // 3. Center Breadcrumb Bar (for Editor & Diff tabs)
        if let Some(bc) = self.layout.breadcrumb {
            quads.push(Quad::new(
                bc.x,
                bc.y,
                bc.width,
                bc.height,
                to_linear(
                    ui::mix(theme.background, theme.sidebar_background, 0.45),
                    1.0,
                ),
            ));
            quads.push(Quad::new(
                bc.x,
                bc.bottom() - 1.0,
                bc.width,
                1.0,
                to_linear(theme.border, 0.7),
            ));
            let root = self.active_cwd();
            let bc_text = match self.tabs.get(self.active_tab) {
                Some(IdeTab::Editor { path, editor }) => {
                    let rel = path
                        .strip_prefix(&root)
                        .unwrap_or(path)
                        .display()
                        .to_string();
                    let status = if editor.dirty { " · Modified" } else { "" };
                    format!(
                        "{rel}   ·   Ln {}, Col {}{status}",
                        editor.cursor_row + 1,
                        editor.cursor_col + 1
                    )
                }
                Some(IdeTab::Diff) => self
                    .diff_detail
                    .as_ref()
                    .and_then(|d| d.files.get(self.diff_file_index))
                    .map(|f| format!("Diff: {}   (+{} -{})", f.path, f.additions, f.deletions))
                    .unwrap_or_else(|| "Working Tree Diff".to_owned()),
                _ => String::new(),
            };
            let bc_right = if self.layout.breadcrumb_save.width > 1.0 {
                self.layout.breadcrumb_save.x - ui::px(8.0, scale)
            } else {
                bc.right() - ui::px(10.0, scale)
            };
            labels.push(Label {
                text: bc_text,
                x: bc.x + ui::px(12.0, scale),
                y: bc.y + ((bc.height - tokens.caption) / 2.0).max(0.0),
                width: (bc_right - bc.x - ui::px(12.0, scale)).max(1.0),
                font_size: tokens.caption,
                color: theme.sidebar_text_dim,
                bold: false,
            });
            if self.layout.breadcrumb_save.width > 1.0 {
                ui::button(
                    &mut quads,
                    &mut labels,
                    ButtonSpec {
                        rect: self.layout.breadcrumb_save,
                        label: "Save",
                        kind: ButtonKind::Primary,
                        enabled: true,
                        hovered: self.layout.breadcrumb_save.contains(cx, cy),
                        focused: false,
                    },
                    theme,
                    tokens,
                );
            }
        }

        // 4. Center Workspace
        let modal_occlusion = self
            .ide
            .has_modal_open()
            .then_some(self.ide.last_layout.modal_card);

        let pad_x = self.renderer.physical(config.padding_left.max(8.0));
        let mut owned_frames: Vec<OwnedPaneLayer> = Vec::new();

        if self.tabs.is_empty() {
            let c = self.layout.center;
            labels.push(Label {
                text: "F-Terminal Agent IDE".to_owned(),
                x: c.x + ui::px(36.0, scale),
                y: c.y + ui::px(48.0, scale),
                width: (c.width - ui::px(72.0, scale)).max(1.0),
                font_size: tokens.title,
                color: theme.foreground,
                bold: true,
            });
            labels.push(Label {
                text: "Click '+ New Agent' on the left to launch Antigravity, Claude Code, Codex or any local CLI — or click any file on the right to edit it in the center.".to_owned(),
                x: c.x + ui::px(36.0, scale),
                y: c.y + ui::px(84.0, scale),
                width: (c.width - ui::px(72.0, scale)).max(1.0),
                font_size: tokens.body,
                color: theme.sidebar_text_dim,
                bold: false,
            });
        } else {
            let body = self.layout.center_body;
            match self.tabs.get(self.active_tab) {
                Some(tab @ (IdeTab::Agent { pane_id, .. } | IdeTab::Shell { pane_id, .. })) => {
                    let pid = *pane_id;
                    let tab_label = tab.label();
                    if let Some(term) = self.terminals.get_mut(&pid) {
                        let (frame, dirty, dirty_rows) = update_terminal_frame(term, theme);
                        let content = terminal_content_rect(body, pad_x);
                        push_frame_quads(
                            &mut quads,
                            content,
                            frame.as_ref(),
                            metrics,
                            theme,
                            scale,
                        );
                        owned_frames.push(OwnedPaneLayer {
                            id: pid.0,
                            content,
                            frame,
                            dirty,
                            dirty_rows,
                        });
                    } else if self.pending_spawns.contains(&pid) {
                        labels.push(Label {
                            text: format!("Starting {tab_label}…"),
                            x: body.x + ui::px(20.0, scale),
                            y: body.y + ui::px(20.0, scale),
                            width: (body.width - ui::px(40.0, scale)).max(1.0),
                            font_size: tokens.body,
                            color: theme.sidebar_text_dim,
                            bold: false,
                        });
                    }
                }
                Some(IdeTab::Editor { editor, .. }) => {
                    let pad = ui::px(10.0, scale);
                    let digits = editor.gutter_digits();
                    let gutter_w = (digits as f32 * metrics.width).ceil();
                    let gutter_gap = ui::px(12.0, scale);
                    let gutter_rect = Rect::new(
                        body.x + pad,
                        body.y + pad,
                        gutter_w,
                        (body.height - pad * 2.0).max(1.0),
                    );
                    let body_rect = Rect::new(
                        gutter_rect.right() + gutter_gap,
                        body.y + pad,
                        (body.right() - pad - gutter_rect.right() - gutter_gap).max(1.0),
                        (body.height - pad * 2.0).max(1.0),
                    );
                    let body_key = EditorBodyCacheKey {
                        tab_index: self.active_tab,
                        revision: editor.revision,
                        scroll_row: editor.scroll_row,
                        scroll_col: editor.scroll_col,
                        highlight_lines: editor.highlight.len(),
                        highlight_dirty: editor.highlight_dirty,
                        width_px: body_rect.width.round() as i32,
                        height_px: body_rect.height.round() as i32,
                    };
                    let gutter_key = EditorGutterCacheKey {
                        tab_index: self.active_tab,
                        scroll_row: editor.scroll_row,
                        cursor_row: editor.cursor_row,
                        line_count: editor.lines.len(),
                        width_px: gutter_rect.width.round() as i32,
                        height_px: gutter_rect.height.round() as i32,
                    };
                    let show_cursor = !self.focus_split_agent;
                    let (gutter_frame, gutter_dirty, body_frame, body_dirty) =
                        match &mut self.editor_cache {
                            Some(cached) if cached.body_key == body_key => {
                                let (g_frame, g_dirty) = if cached.gutter_key == gutter_key {
                                    (cached.gutter.clone(), false)
                                } else {
                                    let g = Arc::new(editor.build_gutter_frame(
                                        gutter_rect,
                                        digits,
                                        metrics,
                                        theme,
                                    ));
                                    cached.gutter_key = gutter_key;
                                    cached.gutter = g.clone();
                                    (g, true)
                                };
                                // Update beam cursor in-place without rebuilding or reshaping rows.
                                let rows = cached.body.rows.len();
                                let cols = cached.body.cols;
                                let next_cursor = if show_cursor {
                                    editor.cursor_in_viewport(rows, cols)
                                } else {
                                    None
                                };
                                Arc::make_mut(&mut cached.body).cursor = next_cursor;
                                (g_frame, g_dirty, cached.body.clone(), false)
                            }
                            _ => {
                                let gutter = Arc::new(editor.build_gutter_frame(
                                    gutter_rect,
                                    digits,
                                    metrics,
                                    theme,
                                ));
                                let body_f = Arc::new(editor.build_frame(
                                    body_rect,
                                    metrics,
                                    theme,
                                    show_cursor,
                                ));
                                self.editor_cache = Some(EditorFrameCache {
                                    body_key,
                                    gutter_key,
                                    gutter: gutter.clone(),
                                    body: body_f.clone(),
                                });
                                (gutter, true, body_f, true)
                            }
                        };
                    editor.push_overlay_quads(
                        body_rect,
                        Rect::new(body.x, body_rect.y, body.width, body_rect.height),
                        body_frame.as_ref(),
                        metrics,
                        theme,
                        &mut quads,
                    );
                    push_frame_quads(
                        &mut quads,
                        body_rect,
                        body_frame.as_ref(),
                        metrics,
                        theme,
                        scale,
                    );
                    owned_frames.push(OwnedPaneLayer {
                        id: EDITOR_GUTTER_LAYER_ID,
                        content: gutter_rect,
                        frame: gutter_frame,
                        dirty: gutter_dirty,
                        dirty_rows: None,
                    });
                    owned_frames.push(OwnedPaneLayer {
                        id: EDITOR_BODY_LAYER_ID,
                        content: body_rect,
                        frame: body_frame,
                        dirty: body_dirty,
                        dirty_rows: None,
                    });
                }
                Some(IdeTab::Diff) => {
                    let pad = ui::px(10.0, scale);
                    let body_rect = Rect::new(
                        body.x + pad,
                        body.y + pad,
                        (body.width - pad * 2.0).max(1.0),
                        (body.height - pad * 2.0).max(1.0),
                    );
                    if let Some(file) = self
                        .diff_detail
                        .as_ref()
                        .and_then(|d| d.files.get(self.diff_file_index))
                    {
                        let key = DiffCacheKey {
                            generation: self.diff_generation,
                            file_index: self.diff_file_index,
                            scroll_row: self.diff_scroll_row,
                            scroll_col: self.diff_scroll_col,
                            width_px: body_rect.width.round() as i32,
                            height_px: body_rect.height.round() as i32,
                        };
                        let (frame, dirty) = match &self.diff_cache {
                            Some(cached) if cached.key == key => {
                                quads.extend_from_slice(&cached.bg_quads);
                                (cached.frame.clone(), false)
                            }
                            _ => {
                                let mut bg_quads = Vec::new();
                                let frame = Arc::new(diff_view::build_file_frame(
                                    file,
                                    body_rect,
                                    metrics,
                                    theme,
                                    self.diff_scroll_row,
                                    self.diff_scroll_col,
                                    &mut bg_quads,
                                ));
                                quads.extend_from_slice(&bg_quads);
                                self.diff_cache = Some(DiffFrameCache {
                                    key,
                                    frame: frame.clone(),
                                    bg_quads,
                                });
                                (frame, true)
                            }
                        };
                        owned_frames.push(OwnedPaneLayer {
                            id: DIFF_BODY_LAYER_ID,
                            content: body_rect,
                            frame,
                            dirty,
                            dirty_rows: None,
                        });
                    } else {
                        labels.push(Label {
                            text: "No diff selected.".to_owned(),
                            x: body_rect.x,
                            y: body_rect.y,
                            width: body_rect.width,
                            font_size: tokens.body,
                            color: theme.sidebar_text_dim,
                            bold: false,
                        });
                    }
                }
                None => {}
            }

            if let Some(split_rect) = self.layout.center_split_agent
                && let Some(agent_pane) = self.active_agent_pane()
            {
                quads.push(Quad::new(
                    split_rect.x - ui::px(2.0, scale),
                    split_rect.y,
                    ui::px(2.0, scale),
                    split_rect.height,
                    to_linear(
                        if self.focus_split_agent {
                            theme.accent
                        } else {
                            theme.border
                        },
                        1.0,
                    ),
                ));
                if let Some(term) = self.terminals.get_mut(&agent_pane) {
                    let (frame, dirty, dirty_rows) = update_terminal_frame(term, theme);
                    let content = terminal_content_rect(split_rect, pad_x);
                    push_frame_quads(&mut quads, content, frame.as_ref(), metrics, theme, scale);
                    owned_frames.push(OwnedPaneLayer {
                        id: agent_pane.0,
                        content,
                        frame,
                        dirty,
                        dirty_rows,
                    });
                }
            }
        }

        // 5. Footer bar
        let ft = self.layout.footer;
        quads.push(Quad::new(
            ft.x,
            ft.y,
            ft.width,
            ft.height,
            to_linear(theme.sidebar_background, 1.0),
        ));
        quads.push(Quad::new(
            ft.x,
            ft.y,
            ft.width,
            1.0,
            to_linear(theme.border, 1.0),
        ));
        let footer_text = if let Some(notice) = self.ide.active_notice() {
            (
                notice.text.clone(),
                if notice.error {
                    theme.ansi[1]
                } else {
                    theme.accent
                },
            )
        } else if let Some(task) = self.ide.active_task() {
            let status = self
                .task_agent_state(task)
                .map(|s| s.label())
                .unwrap_or_else(|| task.status.label());
            (
                format!(
                    "{}  ·  {}  ·  {status}  ·  Cmd/Ctrl+1..9 Tabs · Cmd/Ctrl+S Save · Cmd/Ctrl+W Close",
                    task.worktree_path.display(),
                    if task.uses_worktree {
                        format!("worktree {}", task.branch)
                    } else {
                        "direct folder".to_owned()
                    }
                ),
                theme.sidebar_text_dim,
            )
        } else {
            (
                format!(
                    "{}  ·  Agent IDE  ·  Cmd/Ctrl+Shift+N New Agent · Cmd+B Panel",
                    self.default_cwd.display()
                ),
                theme.sidebar_text_dim,
            )
        };
        labels.push(Label {
            text: footer_text.0,
            x: ft.x + ui::px(12.0, scale),
            y: ft.y + ((ft.height - tokens.caption) / 2.0).max(0.0),
            width: (ft.width - ui::px(24.0, scale)).max(1.0),
            font_size: tokens.caption,
            color: footer_text.1,
            bold: false,
        });

        // 6. Opaque modal overlay (strip overlapped labels + occlude all panes)
        if let Some(card) = modal_occlusion {
            labels.retain(|label| {
                let lh = label.font_size * 1.35;
                label.x + label.width <= card.x
                    || label.x >= card.right()
                    || label.y + lh <= card.y
                    || label.y >= card.bottom()
            });
            let size = self.window.inner_size();
            let window_rect = Rect::new(0.0, 0.0, size.width as f32, size.height as f32);
            ide_mode::draw_modals(
                &mut quads,
                &mut labels,
                &self.ide.last_layout,
                &self.ide,
                window_rect,
                theme,
                ui_font,
                scale,
                (cx, cy),
            );
        }

        let scene_panes: Vec<PaneLayer<'_>> = owned_frames
            .iter()
            .map(|layer| PaneLayer {
                id: layer.id,
                content: layer.content,
                frame: layer.frame.as_ref(),
                dirty: layer.dirty,
                dirty_rows: layer.dirty_rows.clone(),
                scroll_shift: 0,
                ghost: None,
                text_occlusion: modal_occlusion,
            })
            .collect();

        let scene = Scene {
            panes: scene_panes,
            labels,
            quads,
        };
        if let Err(error) = self.renderer.render(&scene, theme) {
            log::error!("ide window render failed: {error:#}");
        }
        let Scene {
            panes: _,
            labels,
            quads,
        } = scene;
        self.label_scratch = labels;
        self.quad_scratch = quads;
    }
}

fn editor_byte_len(editor: &Editor) -> usize {
    editor.lines.iter().map(|line| line.len() + 1).sum()
}

fn update_terminal_frame(
    term: &mut IdeTerminal,
    theme: &crate::term::color::Theme,
) -> (Arc<Frame>, bool, Option<Vec<usize>>) {
    if term.frame.is_none() {
        let frame = Arc::new(term.terminal.frame(theme));
        term.frame = Some(frame.clone());
        term.dirty = false;
        return (frame, true, None);
    }
    if term.dirty {
        term.dirty = false;
        let frame = term.frame.as_mut().expect("checked above");
        let changed = term.terminal.update_frame(theme, Arc::make_mut(frame));
        let dirty = !changed.is_empty();
        let dirty_rows = dirty.then_some(changed);
        return (frame.clone(), dirty, dirty_rows);
    }
    (term.frame.clone().expect("checked above"), false, None)
}

fn terminal_content_rect(pane_rect: Rect, pad_x: f32) -> Rect {
    Rect::new(
        pane_rect.x + pad_x,
        pane_rect.y + 4.0,
        (pane_rect.width - pad_x * 2.0).max(1.0),
        (pane_rect.height - 8.0).max(1.0),
    )
}

fn pixel_to_terminal_cell(
    content: Rect,
    grid: GridSize,
    metrics: CellMetrics,
    x: f32,
    y: f32,
) -> Option<(usize, usize)> {
    if grid.cols == 0 || grid.lines == 0 || metrics.width <= 0.0 || metrics.height <= 0.0 {
        return None;
    }
    let local_x = (x - content.x).max(0.0);
    let local_y = (y - content.y).max(0.0);
    let col = ((local_x / metrics.width).floor() as usize).min(grid.cols - 1);
    let row = ((local_y / metrics.height).floor() as usize).min(grid.lines - 1);
    Some((col, row))
}

#[derive(Clone, Debug, Default)]
struct TabStripLayout {
    strip: Rect,
    btn_left: Rect,
    btn_right: Rect,
    hits: Vec<TabHit>,
    scroll_x: f32,
    max_scroll: f32,
    total_width: f32,
}

#[allow(clippy::too_many_arguments)]
fn compute_tab_strip(
    tab_widths: &[f32],
    avail_x: f32,
    avail_right: f32,
    tab_y: f32,
    tab_h: f32,
    btn_y: f32,
    btn_h: f32,
    scale: f32,
    scroll_px: f32,
    active_tab: usize,
    reveal_active: bool,
) -> TabStripLayout {
    let gap = ui::px(4.0, scale);
    let close_sz = ui::px(16.0, scale);
    let avail_w = (avail_right - avail_x).max(0.0);

    let mut spans = Vec::with_capacity(tab_widths.len());
    let mut cursor = 0.0f32;
    for (idx, &w) in tab_widths.iter().enumerate() {
        if idx > 0 {
            cursor += gap;
        }
        spans.push((cursor, cursor + w));
        cursor += w;
    }
    let total_width = cursor;
    let overflows = total_width > avail_w + 0.5 && avail_w > ui::px(80.0, scale);

    let (strip, btn_left, btn_right) = if overflows {
        let nav_w = ui::px(22.0, scale);
        let nav_gap = ui::px(4.0, scale);
        let left = Rect::new(avail_x, btn_y, nav_w, btn_h);
        let right = Rect::new(avail_right - nav_w, btn_y, nav_w, btn_h);
        let strip_x = left.right() + nav_gap;
        let strip_w = (right.x - nav_gap - strip_x).max(1.0);
        (Rect::new(strip_x, tab_y, strip_w, tab_h), left, right)
    } else {
        (
            Rect::new(avail_x, tab_y, avail_w.max(1.0), tab_h),
            Rect::default(),
            Rect::default(),
        )
    };

    let max_scroll = (total_width - strip.width).max(0.0);
    let mut scroll = scroll_px.clamp(0.0, max_scroll);
    if reveal_active && let Some(&(ax0, ax1)) = spans.get(active_tab) {
        if ax0 < scroll {
            scroll = ax0;
        } else if ax1 > scroll + strip.width {
            scroll = ax1 - strip.width;
        }
        scroll = scroll.clamp(0.0, max_scroll);
    }

    let mut hits = Vec::new();
    for (index, &(vx0, vx1)) in spans.iter().enumerate() {
        let x0 = strip.x + vx0 - scroll;
        let x1 = strip.x + vx1 - scroll;
        let vis_x0 = x0.max(strip.x);
        let vis_x1 = x1.min(strip.right());
        if vis_x1 - vis_x0 < ui::px(6.0, scale) {
            continue;
        }
        let rect = Rect::new(vis_x0, tab_y, vis_x1 - vis_x0, tab_h);
        let raw_close_x = x1 - close_sz - ui::px(6.0, scale);
        let close_rect =
            if raw_close_x >= vis_x0 + ui::px(4.0, scale) && raw_close_x + close_sz <= vis_x1 {
                Rect::new(
                    raw_close_x,
                    tab_y + ((tab_h - close_sz) / 2.0).max(0.0),
                    close_sz,
                    close_sz,
                )
            } else {
                Rect::default()
            };
        hits.push(TabHit {
            index,
            rect,
            close_rect,
        });
    }

    TabStripLayout {
        strip,
        btn_left,
        btn_right,
        hits,
        scroll_x: scroll,
        max_scroll,
        total_width,
    }
}

fn fast_git_branch(cwd: &Path) -> Option<String> {
    for dir in cwd.ancestors() {
        let dot_git = dir.join(".git");
        let head_path = if dot_git.is_dir() {
            dot_git.join("HEAD")
        } else if dot_git.is_file() {
            let text = std::fs::read_to_string(&dot_git).ok()?;
            let raw = text.trim().strip_prefix("gitdir:")?.trim();
            let gitdir = if Path::new(raw).is_absolute() {
                PathBuf::from(raw)
            } else {
                dir.join(raw)
            };
            gitdir.join("HEAD")
        } else {
            continue;
        };
        let head = std::fs::read_to_string(head_path).ok()?;
        let head = head.trim();
        if let Some(branch) = head.strip_prefix("ref: refs/heads/") {
            return Some(branch.to_owned());
        }
        if head.len() >= 7 {
            return Some(head[..7].to_owned());
        }
        return (!head.is_empty()).then(|| head.to_owned());
    }
    None
}

#[cfg(test)]
#[path = "tests/ide_window.rs"]
mod tests;
