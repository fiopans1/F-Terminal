//! Dedicated Orca-style Agent IDE window (`Cmd+Shift+I` / `Ctrl+Shift+I`).
//!
//! Architecture:
//! * Top window tab bar (`[● Agent]`, `[📄 file.rs ×]`, `[± Changes ×]`, `[$ Shell ×]`, `[+]`, `[Split]`)
//! * Left sidebar (`+ New Agent` with local-agent dropdown, task list for folders & optional worktrees)
//! * Center workspace (Editor with line numbers, live interactive Agent/Shell PTY, Diff view, or 50/50 Split)
//! * Right inspector panel (`Files` tree → opens center editor tabs, `Changes` list → opens center diff tab, `Git / PR`)
//! * Bottom status bar

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use alacritty_terminal::event::Event as TermEvent;
use alacritty_terminal::grid::Scroll;
use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::agents::{self, AgentState};
use crate::config::Config;
use crate::diff_view;
use crate::editor::Editor;
use crate::event::UserEvent;
use crate::explorer::{FileExplorer, FileRow};
use crate::git::ops::{self as git_ops, Action as GitOpsAction};
use crate::git::worktree::{self as git_worktree, MergeStrategy};
use crate::ide_mode::{self, AgentIdeState, DiffCommentPopover, IdeAction, IdeRightTab};
use crate::input;
use crate::layout::Rect;
use crate::pty::Session;
use crate::render::quads::Quad;
use crate::render::scene::{Label, PaneLayer, Scene};
use crate::render::{CellMetrics, Renderer};
use crate::review::{self, ReviewDetail, ReviewKind, ReviewSummary};
use crate::shell::{ShellCatalog, TerminalProfile};
use crate::tasks::{AgentTask, TaskStatus};
use crate::term::color::{Theme, to_linear};
use crate::term::frame::{Cursor, CursorShapeKind, Frame, Row, Run};
use crate::term::program_status::ProgramState;
use crate::term::{EventProxy, GridSize, Terminal};
use crate::ui::{self, ButtonKind, ButtonSpec, Tokens};
use crate::workspace::PaneId;

/// Pane IDs owned by `IdeWindow` start here so `App` can route PTY/Term events
/// cleanly without colliding with the main terminal window's panes.
pub const IDE_PANE_BASE: u64 = 1_000_000_000;

const TABBAR_HEIGHT: f32 = 38.0;
const FOOTER_HEIGHT: f32 = 26.0;
const LEFT_SIDEBAR_WIDTH: f32 = 240.0;
const RIGHT_PANEL_WIDTH: f32 = 280.0;

const EDITOR_GUTTER_LAYER_ID: u64 = 900_000_001;
const EDITOR_BODY_LAYER_ID: u64 = 900_000_002;
const DIFF_BODY_LAYER_ID: u64 = 900_000_003;

struct IdeTerminal {
    terminal: Terminal,
    session: Session,
    dirty: bool,
    frame: Option<Arc<Frame>>,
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
            Self::Agent { title, .. } => format!("● {title}"),
            Self::Shell { title, .. } => format!("$ {title}"),
            Self::Editor { path, editor } => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                if editor.dirty {
                    format!("{name} *")
                } else {
                    name.to_owned()
                }
            }
            Self::Diff => "± Changes".to_owned(),
        }
    }

    fn closable(&self) -> bool {
        true
    }
}

#[derive(Clone, Debug, Default)]
struct TabHit {
    index: usize,
    rect: Rect,
    close_rect: Option<Rect>,
}

#[derive(Clone, Debug, Default)]
struct ChangeRowHit {
    file_index: usize,
    rect: Rect,
}

#[derive(Clone, Debug, Default)]
struct WindowLayout {
    tabbar: Rect,
    tab_hits: Vec<TabHit>,
    btn_new_shell: Rect,
    btn_split: Rect,
    btn_yes: Rect,
    btn_enter: Rect,
    btn_ctrl_c: Rect,
    btn_panel: Rect,
    sidebar: Rect,
    center: Rect,
    center_primary: Rect,
    center_split_agent: Option<Rect>,
    right_panel: Option<Rect>,
    change_rows: Vec<ChangeRowHit>,
    footer: Rect,
}

pub struct IdeWindow {
    window: Arc<Window>,
    renderer: Renderer,
    proxy: EventLoopProxy<UserEvent>,
    shell_profile: TerminalProfile,
    modifiers: ModifiersState,
    cursor: PhysicalPosition<f64>,
    clipboard: Option<arboard::Clipboard>,
    close_requested: bool,
    default_cwd: PathBuf,
    ide: AgentIdeState,
    next_pane_id: u64,
    terminals: HashMap<PaneId, IdeTerminal>,
    tabs: Vec<IdeTab>,
    active_tab: usize,
    split_agent: bool,
    focus_split_agent: bool,
    explorer: FileExplorer,
    explorer_scan_id: u64,
    diff_detail: Option<ReviewDetail>,
    diff_file_index: usize,
    diff_scroll_row: usize,
    diff_scroll_col: usize,
    diff_loading: bool,
    diff_generation: u64,
    layout: WindowLayout,
    pty_scratch: Vec<u8>,
}

impl IdeWindow {
    pub fn new(
        window: Arc<Window>,
        renderer: Renderer,
        initial_cwd: PathBuf,
        config: &Config,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        window.set_ime_allowed(true);
        let catalog = ShellCatalog::detect(config.shell.as_deref());
        let shell_profile = catalog.default_profile().clone();

        let mut ide = AgentIdeState::load();
        ide.store.reconcile_worktrees();

        let explorer_root = ide
            .active_task()
            .map(|t| t.worktree_path.clone())
            .unwrap_or_else(|| initial_cwd.clone());

        let mut this = Self {
            window,
            renderer,
            proxy,
            shell_profile,
            modifiers: ModifiersState::empty(),
            cursor: PhysicalPosition::new(0.0, 0.0),
            clipboard: None,
            close_requested: false,
            default_cwd: initial_cwd,
            ide,
            next_pane_id: IDE_PANE_BASE,
            terminals: HashMap::new(),
            tabs: Vec::new(),
            active_tab: 0,
            split_agent: true,
            focus_split_agent: false,
            explorer: FileExplorer::empty(explorer_root),
            explorer_scan_id: 0,
            diff_detail: None,
            diff_file_index: 0,
            diff_scroll_row: 0,
            diff_scroll_col: 0,
            diff_loading: false,
            diff_generation: 0,
            layout: WindowLayout::default(),
            pty_scratch: Vec::new(),
        };
        this.relayout(config);
        this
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
        self.relayout(config);
        self.window.request_redraw();
    }

    pub fn reveal(&mut self, config: &Config) {
        log::info!("IdeWindow::reveal start");
        self.relayout(config);
        self.draw(config);
        self.window.set_visible(true);
        self.draw(config);
        self.focus();

        // Kick off background explorer/diff and restore active task AFTER the window is visible.
        if let Some(active_id) = self.ide.store.active_task_id.clone() {
            log::info!("IdeWindow::reveal restoring active task {active_id}");
            self.select_task(&active_id, config);
        } else {
            let root = self.active_cwd();
            self.load_explorer_root(root.clone());
            self.request_diff(root);
        }
        self.window.request_redraw();
        log::info!("IdeWindow::reveal done");
    }

    pub fn on_pty_ready(&mut self, pane: PaneId) {
        let Some(term) = self.terminals.get_mut(&pane) else {
            return;
        };
        if let Some(_eof) = term.session.take_output(&mut self.pty_scratch)
            && !self.pty_scratch.is_empty()
        {
            term.terminal.feed(&self.pty_scratch);
            for reply in term.terminal.take_program_status_replies() {
                term.session.write(reply.as_bytes());
            }
            term.dirty = true;
            term.frame = None;
            self.window.request_redraw();
        }
    }

    pub fn on_term_event(&mut self, pane: PaneId, event: TermEvent) {
        let Some(term) = self.terminals.get_mut(&pane) else {
            return;
        };
        match event {
            TermEvent::PtyWrite(text) => term.session.write(text.as_bytes()),
            TermEvent::Wakeup => {
                term.dirty = true;
                term.frame = None;
                self.window.request_redraw();
            }
            _ => {}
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
        match result {
            Ok(detail) => {
                self.diff_detail = Some(detail);
                self.diff_file_index = self.diff_file_index.min(
                    self.diff_detail
                        .as_ref()
                        .map(|d| d.files.len().saturating_sub(1))
                        .unwrap_or(0),
                );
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
                if let Some(pane_id) = self.spawn_pty_pane(&wt, cmd.as_deref(), config) {
                    task.pane_id = Some(pane_id);
                    if let Some(p) = prompt
                        && let Some(term) = self.terminals.get(&pane_id)
                    {
                        let line = format!("{p}\n");
                        term.session.write(line.as_bytes());
                    }
                    let task_id = task.id.clone();
                    self.tabs.push(IdeTab::Agent {
                        task_id: task_id.clone(),
                        pane_id,
                        title: task.title.clone(),
                    });
                    self.active_tab = self.tabs.len().saturating_sub(1);
                    self.focus_split_agent = true;
                }
                self.ide.store.insert(task);
                let _ = self.ide.store.save();
                self.load_explorer_root(wt.clone());
                self.request_diff(wt);
                self.ide
                    .set_notice(format!("Session '{title}' ready"), false);
            }
            Err(error) => {
                self.ide.set_notice(format!("Create failed: {error}"), true);
            }
        }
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
                let _ = self.ide.store.save();
                self.ide.set_notice(msg, false);
            }
            Err(error) => {
                self.ide.set_notice(format!("Remove failed: {error}"), true);
            }
        }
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
                let _ = self.ide.store.save();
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
                let _ = self.ide.store.save();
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
                let _ = self.ide.store.save();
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
                self.relayout(config);
                self.window.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.renderer.set_scale_factor(scale_factor, config);
                self.relayout(config);
                self.window.request_redraw();
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = position;
                self.window.request_redraw();
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                self.on_left_click(config);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.on_wheel(delta, config);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.on_key(event, config);
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                if !self.ide.has_modal_open() {
                    self.send_text_to_focused(&text);
                }
            }
            WindowEvent::RedrawRequested => {
                self.draw(config);
            }
            _ => {}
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

    fn spawn_pty_pane(
        &mut self,
        cwd: &Path,
        initial_command: Option<&str>,
        config: &Config,
    ) -> Option<PaneId> {
        if !cwd.is_dir() {
            self.ide
                .set_notice(format!("Directory does not exist: {}", cwd.display()), true);
            return None;
        }
        let pane_id = PaneId(self.next_pane_id);
        self.next_pane_id += 1;

        let metrics = self.renderer.cell_metrics();
        let area = if self.layout.center.width > 10.0 {
            self.layout.center
        } else {
            Rect::new(0.0, 0.0, 900.0, 600.0)
        };
        let cols = (area.width / metrics.width).floor().max(20.0) as usize;
        let rows = (area.height / metrics.height).floor().max(10.0) as usize;

        let mut session = match Session::spawn(
            pane_id,
            rows,
            cols,
            self.proxy.clone(),
            &self.shell_profile,
            cwd,
        ) {
            Ok(session) => session,
            Err(error) => {
                self.ide
                    .set_notice(format!("Failed to spawn terminal: {error:#}"), true);
                return None;
            }
        };
        let _ = session.start_reader();
        if let Some(cmd) = initial_command
            && !cmd.trim().is_empty()
        {
            let line = format!("{}\r", cmd.trim());
            session.write(line.as_bytes());
        }

        let terminal = Terminal::new(
            GridSize { cols, lines: rows },
            EventProxy::new(pane_id, self.proxy.clone()),
            config.scrollback_lines,
        );
        self.terminals.insert(
            pane_id,
            IdeTerminal {
                terminal,
                session,
                dirty: true,
                frame: None,
            },
        );
        Some(pane_id)
    }

    fn select_task(&mut self, task_id: &str, config: &Config) {
        let Some(task) = self.ide.store.get(task_id).cloned() else {
            return;
        };
        self.ide.store.active_task_id = Some(task.id.clone());
        let _ = self.ide.store.save();

        // 1. If the agent tab is already open in the tab bar, focus it.
        if let Some(idx) = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, IdeTab::Agent { task_id: tid, .. } if tid == task_id))
        {
            self.active_tab = idx;
        } else if let Some(pane_id) = task.pane_id
            && self.terminals.contains_key(&pane_id)
        {
            // 2. Process is still running in the background after its tab was closed: re-open tab.
            self.tabs.push(IdeTab::Agent {
                task_id: task.id.clone(),
                pane_id,
                title: task.title.clone(),
            });
            self.active_tab = self.tabs.len().saturating_sub(1);
        } else {
            // 3. First open: spawn the agent PTY.
            let kind = task.kind();
            let cmd = config.agents.launch_command(&kind);
            if let Some(pane_id) = self.spawn_pty_pane(&task.worktree_path, cmd.as_deref(), config)
            {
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

        self.load_explorer_root(task.worktree_path.clone());
        self.request_diff(task.worktree_path);
        self.relayout(config);
        self.window.request_redraw();
    }

    fn open_editor_tab(&mut self, path: PathBuf, config: &Config) {
        if let Some(idx) = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, IdeTab::Editor { path: p, .. } if p == &path))
        {
            self.active_tab = idx;
            self.focus_split_agent = false;
            self.relayout(config);
            self.window.request_redraw();
            return;
        }
        match Editor::open(&path) {
            Ok(editor) => {
                self.tabs.push(IdeTab::Editor {
                    path,
                    editor: Box::new(editor),
                });
                self.active_tab = self.tabs.len().saturating_sub(1);
                self.focus_split_agent = false;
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
        self.focus_split_agent = false;
        self.request_diff(cwd);
        self.relayout(config);
        self.window.request_redraw();
    }

    fn open_shell_tab(&mut self, config: &Config) {
        let cwd = self.active_cwd();
        let task_id = self.ide.store.active_task_id.clone().unwrap_or_default();
        if let Some(pane_id) = self.spawn_pty_pane(&cwd, None, config) {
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
            // Agent tabs belong to a sidebar session: closing the tab only hides it
            // while keeping the underlying PTY process alive so clicking the session
            // in the sidebar re-attaches instantly.
            IdeTab::Agent { .. } => {}
            // Standalone shell tabs are not sidebar sessions: closing them terminates the PTY.
            IdeTab::Shell { pane_id, .. } => {
                self.terminals.remove(&pane_id);
            }
            IdeTab::Editor { .. } | IdeTab::Diff => {}
        }
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        self.relayout(config);
        self.window.request_redraw();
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

    fn relayout(&mut self, config: &Config) {
        let size = self.window.inner_size();
        let width = size.width.max(1) as f32;
        let height = size.height.max(1) as f32;
        let scale = self.renderer.scale_factor() as f32;

        let tabbar_h = ui::px(TABBAR_HEIGHT, scale);
        let footer_h = ui::px(FOOTER_HEIGHT, scale);
        let sidebar_w = ui::px(LEFT_SIDEBAR_WIDTH, scale).min(width * 0.30);
        let body_y = tabbar_h;
        let body_h = (height - tabbar_h - footer_h).max(1.0);

        let sidebar = Rect::new(0.0, body_y, sidebar_w, body_h);
        let avail_w = (width - sidebar_w).max(1.0);
        let right_panel = if self.ide.right_panel_open && avail_w > ui::px(480.0, scale) {
            let rw = ui::px(RIGHT_PANEL_WIDTH, scale).min(avail_w * 0.38);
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

        // Top window tab bar controls (right-aligned)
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

        let btn_panel = place_right(66.0);
        let btn_ctrl_c = place_right(54.0);
        let btn_enter = place_right(50.0);
        let btn_yes = place_right(40.0);
        let btn_split = place_right(58.0);
        let btn_new_shell = place_right(62.0);

        // Window tabs on the left of the tabbar (starting after a brand pill)
        let mut tx = pad;
        let tab_limit = (btn_new_shell.x - gap).max(tx);
        let tab_h = ui::px(28.0, scale);
        let tab_y = tabbar_h - tab_h;
        let close_sz = ui::px(16.0, scale);
        let mut tab_hits = Vec::new();
        for (index, tab) in self.tabs.iter().enumerate() {
            let label = tab.label();
            let est_w = (label.chars().count() as f32 * ui::px(7.4, scale) + ui::px(38.0, scale))
                .clamp(ui::px(96.0, scale), ui::px(190.0, scale));
            if tx + est_w > tab_limit {
                break;
            }
            let rect = Rect::new(tx, tab_y, est_w, tab_h);
            let close_rect = tab.closable().then(|| {
                Rect::new(
                    rect.right() - close_sz - ui::px(6.0, scale),
                    rect.y + ((rect.height - close_sz) / 2.0).max(0.0),
                    close_sz,
                    close_sz,
                )
            });
            tab_hits.push(TabHit {
                index,
                rect,
                close_rect,
            });
            tx += est_w + ui::px(4.0, scale);
        }

        // Center split layout: when Split is active and primary tab is Editor/Diff + agent PTY exists
        let is_editor_or_diff = matches!(
            self.tabs.get(self.active_tab),
            Some(IdeTab::Editor { .. } | IdeTab::Diff)
        );
        let has_split_agent =
            self.split_agent && is_editor_or_diff && self.active_agent_pane().is_some();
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

        // Reuse `ide_mode::compute_layout` for left sidebar, right panel & modals.
        let window_rect = Rect::new(0.0, 0.0, width, height);
        self.ide.last_layout = ide_mode::compute_layout(
            sidebar,
            Rect::new(0.0, 0.0, 0.0, 0.0),
            right_panel,
            window_rect,
            &self.ide,
            &Default::default(),
            &self.explorer.rows,
            scale,
        );

        // Compute clickable change rows in right panel when Changes tab is active
        let mut change_rows = Vec::new();
        if self.ide.right_tab == IdeRightTab::Changes
            && let Some(detail) = &self.diff_detail
        {
            let body = self.ide.last_layout.right_body;
            let row_h = ui::px(28.0, scale);
            let mut cy = body.y + ui::px(6.0, scale);
            for (idx, _) in detail.files.iter().enumerate() {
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

        self.layout = WindowLayout {
            tabbar,
            tab_hits,
            btn_new_shell,
            btn_split,
            btn_yes,
            btn_enter,
            btn_ctrl_c,
            btn_panel,
            sidebar,
            center,
            center_primary,
            center_split_agent,
            right_panel,
            change_rows,
            footer,
        };

        // Resize visible PTY panes to match their current rects.
        let metrics = self.renderer.cell_metrics();
        let pad_x = self.renderer.physical(config.padding_left.max(6.0));
        if let Some(IdeTab::Agent { pane_id, .. } | IdeTab::Shell { pane_id, .. }) =
            self.tabs.get(self.active_tab)
        {
            let pane_id = *pane_id;
            self.resize_terminal(pane_id, center_primary, pad_x, metrics);
        }
        if let Some(split_rect) = center_split_agent
            && let Some(agent_pane) = self.active_agent_pane()
        {
            self.resize_terminal(agent_pane, split_rect, pad_x, metrics);
        }
    }

    fn resize_terminal(&mut self, pane_id: PaneId, rect: Rect, pad_x: f32, metrics: CellMetrics) {
        let Some(term) = self.terminals.get_mut(&pane_id) else {
            return;
        };
        let cols = ((rect.width - pad_x * 2.0) / metrics.width)
            .floor()
            .max(2.0) as usize;
        let rows = ((rect.height - 8.0) / metrics.height).floor().max(1.0) as usize;
        term.terminal.resize(GridSize { cols, lines: rows });
        term.session.resize(rows, cols);
        term.dirty = true;
        term.frame = None;
    }

    fn on_left_click(&mut self, config: &Config) {
        let x = self.cursor.x as f32;
        let y = self.cursor.y as f32;

        // Modals capture clicks first
        if self.ide.has_modal_open() {
            let action = ide_mode::handle_click(&mut self.ide, x, y, false);
            self.execute_action(action, config);
            self.window.request_redraw();
            return;
        }

        // Top window tab bar
        if self.layout.tabbar.contains(x, y) {
            if self.layout.btn_new_shell.contains(x, y) {
                self.open_shell_tab(config);
                return;
            }
            if self.layout.btn_split.contains(x, y) {
                self.split_agent = !self.split_agent;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.layout.btn_yes.contains(x, y) {
                self.send_to_active_agent(b"y\n", "Sent 'y' + Enter");
                return;
            }
            if self.layout.btn_enter.contains(x, y) {
                self.send_to_active_agent(b"\r", "Sent Enter");
                return;
            }
            if self.layout.btn_ctrl_c.contains(x, y) {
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
                if let Some(close) = hit.close_rect
                    && close.contains(x, y)
                {
                    self.close_tab(hit.index, config);
                    return;
                }
                if hit.rect.contains(x, y) {
                    self.active_tab = hit.index;
                    self.focus_split_agent = false;
                    self.relayout(config);
                    self.window.request_redraw();
                    return;
                }
            }
            return;
        }

        // Right panel: handle Changes file rows first, then delegate tabs/files/git to ide_mode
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
            let action = ide_mode::handle_click(&mut self.ide, x, y, false);
            self.execute_action(action, config);
            self.window.request_redraw();
            return;
        }

        // Left sidebar
        if self.layout.sidebar.contains(x, y) {
            let action = ide_mode::handle_click(&mut self.ide, x, y, false);
            self.execute_action(action, config);
            self.window.request_redraw();
            return;
        }

        // Center area: focus split agent or place cursor in center editor
        if let Some(split_rect) = self.layout.center_split_agent
            && split_rect.contains(x, y)
        {
            self.focus_split_agent = true;
            self.window.request_redraw();
            return;
        }
        if self.layout.center_primary.contains(x, y) {
            self.focus_split_agent = false;
            let metrics = self.renderer.cell_metrics();
            let scale = self.renderer.scale_factor() as f32;
            let pad = ui::px(10.0, scale);
            if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab) {
                let digits = editor.lines.len().max(1).to_string().len().max(3);
                let gutter_w = (digits as f32 * metrics.width).ceil() + ui::px(14.0, scale);
                let text_x = self.layout.center_primary.x + pad + gutter_w;
                let text_y = self.layout.center_primary.y + pad;
                let rel_row = ((y - text_y).max(0.0) / metrics.height).floor() as usize;
                let rel_col = ((x - text_x).max(0.0) / metrics.width).floor() as usize;
                let row = (editor.scroll_row + rel_row).min(editor.lines.len().saturating_sub(1));
                let max_col = editor
                    .lines
                    .get(row)
                    .map(|l| l.chars().count())
                    .unwrap_or(0);
                editor.cursor_row = row;
                editor.cursor_col = (editor.scroll_col + rel_col).min(max_col);
                editor.selection_anchor = None;
            }
            self.window.request_redraw();
        }
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta, config: &Config) {
        let x = self.cursor.x as f32;
        let y = self.cursor.y as f32;
        let lines = match delta {
            MouseScrollDelta::LineDelta(_, dy) => -dy.round() as isize,
            MouseScrollDelta::PixelDelta(pos) => -(pos.y / 24.0).round() as isize,
        };
        if lines == 0 {
            return;
        }

        // Scroll right panel Files list
        if self.ide.right_panel_open
            && self.ide.right_tab == IdeRightTab::Files
            && self.ide.last_layout.right_body.contains(x, y)
        {
            let max_s = self.explorer.rows.len().saturating_sub(1);
            self.ide.files_scroll =
                (self.ide.files_scroll as isize + lines).clamp(0, max_s as isize) as usize;
            self.relayout(config);
            self.window.request_redraw();
            return;
        }

        // Scroll split agent terminal
        if let Some(split_rect) = self.layout.center_split_agent
            && split_rect.contains(x, y)
            && let Some(pane) = self.active_agent_pane()
            && let Some(term) = self.terminals.get_mut(&pane)
        {
            term.terminal.scroll(Scroll::Delta(-lines as i32));
            term.dirty = true;
            term.frame = None;
            self.window.request_redraw();
            return;
        }

        // Scroll primary center tab
        if self.layout.center_primary.contains(x, y) {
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
                Some(IdeTab::Agent { pane_id, .. } | IdeTab::Shell { pane_id, .. }) => {
                    let pid = *pane_id;
                    if let Some(term) = self.terminals.get_mut(&pid) {
                        term.terminal.scroll(Scroll::Delta(-lines as i32));
                        term.dirty = true;
                        term.frame = None;
                    }
                }
                None => {}
            }
            self.window.request_redraw();
        }
    }

    fn on_key(&mut self, event: KeyEvent, config: &Config) {
        if event.state != ElementState::Pressed {
            return;
        }

        // Modals capture all keyboard input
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
        let cmd = if macos {
            self.modifiers.super_key() && !self.modifiers.control_key()
        } else {
            self.modifiers.control_key() && !self.modifiers.super_key()
        };
        let shift = self.modifiers.shift_key();

        if cmd && let PhysicalKey::Code(code) = event.physical_key {
            match code {
                KeyCode::KeyS if !shift => {
                    if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab)
                    {
                        match editor.save() {
                            Ok(()) => self.ide.set_notice("Saved file", false),
                            Err(err) => self.ide.set_notice(format!("Save failed: {err:#}"), true),
                        }
                        self.window.request_redraw();
                    }
                    return;
                }
                KeyCode::KeyW => {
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
                KeyCode::KeyV => {
                    let clip = self.clipboard.get_or_insert_with(|| {
                        arboard::Clipboard::new()
                            .ok()
                            .unwrap_or_else(|| arboard::Clipboard::new().expect("clipboard"))
                    });
                    if let Ok(text) = clip.get_text() {
                        self.send_text_to_focused(&text);
                    }
                    return;
                }
                KeyCode::KeyZ => {
                    if !self.focus_split_agent
                        && let Some(IdeTab::Editor { editor, .. }) =
                            self.tabs.get_mut(self.active_tab)
                    {
                        if shift {
                            editor.redo();
                        } else {
                            editor.undo();
                        }
                        self.window.request_redraw();
                        return;
                    }
                }
                _ => {}
            }
        }

        // Route to focused split agent PTY if focused
        if self.focus_split_agent
            && self.layout.center_split_agent.is_some()
            && let Some(pane) = self.active_agent_pane()
        {
            self.send_key_to_pty(pane, &event, config);
            return;
        }

        // Route to active center tab
        match self.tabs.get_mut(self.active_tab) {
            Some(IdeTab::Agent { pane_id, .. } | IdeTab::Shell { pane_id, .. }) => {
                let pid = *pane_id;
                self.send_key_to_pty(pid, &event, config);
            }
            Some(IdeTab::Editor { editor, .. }) => {
                match &event.logical_key {
                    Key::Named(NamedKey::ArrowUp) => editor.move_up_selecting(shift),
                    Key::Named(NamedKey::ArrowDown) => editor.move_down_selecting(shift),
                    Key::Named(NamedKey::ArrowLeft) => editor.move_left_selecting(shift),
                    Key::Named(NamedKey::ArrowRight) => editor.move_right_selecting(shift),
                    Key::Named(NamedKey::Home) => editor.move_home_selecting(shift),
                    Key::Named(NamedKey::End) => editor.move_end_selecting(shift),
                    Key::Named(NamedKey::Backspace) => editor.backspace(),
                    Key::Named(NamedKey::Delete) => editor.delete(),
                    Key::Named(NamedKey::Enter) => editor.insert_newline(),
                    Key::Named(NamedKey::Tab) => editor.insert_str("    "),
                    _ => {
                        if !cmd
                            && !self.modifiers.control_key()
                            && let Some(text) = &event.text
                        {
                            let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                            if !clean.is_empty() {
                                editor.insert_str(&clean);
                            }
                        }
                    }
                }
                self.ensure_editor_cursor_visible();
                self.window.request_redraw();
            }
            _ => {}
        }
    }

    fn ensure_editor_cursor_visible(&mut self) {
        let metrics = self.renderer.cell_metrics();
        let vis_rows = ((self.layout.center_primary.height - 20.0) / metrics.height)
            .floor()
            .max(1.0) as usize;
        if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab) {
            if editor.cursor_row < editor.scroll_row {
                editor.scroll_row = editor.cursor_row;
            } else if editor.cursor_row >= editor.scroll_row + vis_rows {
                editor.scroll_row = editor.cursor_row + 1 - vis_rows;
            }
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

    fn send_text_to_focused(&mut self, text: &str) {
        if self.focus_split_agent
            && self.layout.center_split_agent.is_some()
            && let Some(pane) = self.active_agent_pane()
        {
            if let Some(term) = self.terminals.get(&pane) {
                term.session.write(text.as_bytes());
            }
            return;
        }
        match self.tabs.get_mut(self.active_tab) {
            Some(IdeTab::Agent { pane_id, .. } | IdeTab::Shell { pane_id, .. }) => {
                let pid = *pane_id;
                if let Some(term) = self.terminals.get(&pid) {
                    term.session.write(text.as_bytes());
                }
            }
            Some(IdeTab::Editor { editor, .. }) => {
                editor.insert_str(text);
                self.window.request_redraw();
            }
            _ => {}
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
            IdeAction::None
            | IdeAction::CloseModals
            | IdeAction::SetFilter(_)
            | IdeAction::ToggleAuxShell
            | IdeAction::CloseIdeEditor
            | IdeAction::ExitIdeMode => {
                self.relayout(config);
            }
            IdeAction::ToggleRightPanel => {
                self.ide.right_panel_open = !self.ide.right_panel_open;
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
            IdeAction::QuickYes => self.send_to_active_agent(b"y\n", "Sent 'y' + Enter"),
            IdeAction::QuickEnter => self.send_to_active_agent(b"\r", "Sent Enter"),
            IdeAction::QuickCtrlC => self.send_to_active_agent(&[0x03], "Sent Ctrl+C"),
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
                let git_repo = crate::git::repository_root(&cwd).ok().map(|root| {
                    let branch =
                        git_worktree::current_branch(&root).unwrap_or_else(|_| "main".into());
                    (root, branch)
                });
                let available = agents::discover_installed_agents(&config.agents.presets);
                self.ide
                    .new_task
                    .open_for(cwd, git_repo, available, &config.agents.default_agent);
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
                                aux_pane_id: None,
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
                    self.terminals.remove(&pane_id);
                }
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
                        self.terminals.remove(pane_id);
                        false
                    }
                    _ => true,
                });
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

        let mut quads = Vec::new();
        let mut labels = Vec::new();

        // 1. Top Window Tab Bar (Orca-style)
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
                ui::mix(theme.sidebar_background, theme.background, 0.25)
            };
            quads.push(Quad::rounded_corners(
                hit.rect.x,
                hit.rect.y,
                hit.rect.width,
                hit.rect.height,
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
            let text_w =
                hit.rect.width - ui::px(if hit.close_rect.is_some() { 30.0 } else { 14.0 }, scale);
            labels.push(Label {
                text: tab.label(),
                x: hit.rect.x + ui::px(10.0, scale),
                y: hit.rect.y + ((hit.rect.height - tokens.small) / 2.0).max(0.0),
                width: text_w.max(1.0),
                font_size: tokens.small,
                color: if active {
                    theme.foreground
                } else {
                    theme.sidebar_text_dim
                },
                bold: active,
            });
            if let Some(close) = hit.close_rect {
                labels.push(Label {
                    text: "×".to_owned(),
                    x: close.x + ui::px(4.0, scale),
                    y: close.y + ui::px(1.0, scale),
                    width: close.width,
                    font_size: tokens.small,
                    color: if close.contains(cx, cy) {
                        theme.foreground
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: false,
                });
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
                true,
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

        // 2. Left Sidebar + Right Panel via ide_mode::draw_chrome
        // Pass empty topbar so ide_mode only paints left sidebar & right inspector panel.
        ide_mode::draw_chrome(
            &mut quads,
            &mut labels,
            &self.ide.last_layout,
            &self.ide,
            &Default::default(),
            &self.explorer.rows,
            false,
            theme,
            ui_font,
            scale,
            (cx, cy),
            false,
        );

        // Paint live Changes file list inside the right panel when Changes tab is active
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
                        labels.push(Label {
                            text: format!(
                                "{}  (+{} -{})",
                                file.path, file.additions, file.deletions
                            ),
                            x: hit.rect.x + ui::px(8.0, scale),
                            y: hit.rect.y + ((hit.rect.height - tokens.small) / 2.0).max(0.0),
                            width: (hit.rect.width - ui::px(16.0, scale)).max(1.0),
                            font_size: tokens.small,
                            color: if active {
                                theme.accent
                            } else {
                                theme.foreground
                            },
                            bold: active,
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

        // 3. Center Workspace: Empty state, Center Editor, Center Diff, or Live PTY (+ Split Agent)
        let modal_occlusion = self
            .ide
            .has_modal_open()
            .then_some(self.ide.last_layout.modal_card);

        let pad_x = self.renderer.physical(config.padding_left.max(8.0));
        let mut owned_frames: Vec<(u64, Rect, Arc<Frame>, bool)> = Vec::new();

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
            let primary = self.layout.center_primary;
            match self.tabs.get(self.active_tab) {
                Some(IdeTab::Agent { pane_id, .. } | IdeTab::Shell { pane_id, .. }) => {
                    let pid = *pane_id;
                    if let Some(term) = self.terminals.get_mut(&pid) {
                        let dirty = term.dirty || term.frame.is_none();
                        let frame = if dirty {
                            let f = Arc::new(term.terminal.frame(theme));
                            term.frame = Some(f.clone());
                            term.dirty = false;
                            f
                        } else {
                            term.frame.clone().unwrap()
                        };
                        let content = Rect::new(
                            primary.x + pad_x,
                            primary.y + 4.0,
                            (primary.width - pad_x * 2.0).max(1.0),
                            (primary.height - 8.0).max(1.0),
                        );
                        owned_frames.push((pid.0, content, frame, dirty));
                    }
                }
                Some(IdeTab::Editor { editor, .. }) => {
                    let pad = ui::px(10.0, scale);
                    let digits = editor.lines.len().max(1).to_string().len().max(3);
                    let gutter_w = (digits as f32 * metrics.width).ceil();
                    let gutter_gap = ui::px(12.0, scale);
                    let gutter_rect = Rect::new(
                        primary.x + pad,
                        primary.y + pad,
                        gutter_w,
                        (primary.height - pad * 2.0).max(1.0),
                    );
                    let body_rect = Rect::new(
                        gutter_rect.right() + gutter_gap,
                        primary.y + pad,
                        (primary.right() - pad - gutter_rect.right() - gutter_gap).max(1.0),
                        (primary.height - pad * 2.0).max(1.0),
                    );
                    let gutter_frame = Arc::new(build_editor_gutter(
                        editor,
                        gutter_rect,
                        digits,
                        metrics,
                        theme,
                    ));
                    let body_frame = Arc::new(build_editor_body(
                        editor,
                        body_rect,
                        metrics,
                        theme,
                        !self.focus_split_agent,
                    ));
                    owned_frames.push((EDITOR_GUTTER_LAYER_ID, gutter_rect, gutter_frame, true));
                    owned_frames.push((EDITOR_BODY_LAYER_ID, body_rect, body_frame, true));
                }
                Some(IdeTab::Diff) => {
                    let pad = ui::px(10.0, scale);
                    let body_rect = Rect::new(
                        primary.x + pad,
                        primary.y + pad,
                        (primary.width - pad * 2.0).max(1.0),
                        (primary.height - pad * 2.0).max(1.0),
                    );
                    if let Some(file) = self
                        .diff_detail
                        .as_ref()
                        .and_then(|d| d.files.get(self.diff_file_index))
                    {
                        let frame = Arc::new(diff_view::build_file_frame(
                            file,
                            body_rect,
                            metrics,
                            theme,
                            self.diff_scroll_row,
                            self.diff_scroll_col,
                            &mut quads,
                        ));
                        owned_frames.push((DIFF_BODY_LAYER_ID, body_rect, frame, true));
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

            // Optional Split Agent Terminal on the right half of center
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
                    let dirty = term.dirty || term.frame.is_none();
                    let frame = if dirty {
                        let f = Arc::new(term.terminal.frame(theme));
                        term.frame = Some(f.clone());
                        term.dirty = false;
                        f
                    } else {
                        term.frame.clone().unwrap()
                    };
                    let content = Rect::new(
                        split_rect.x + pad_x,
                        split_rect.y + 4.0,
                        (split_rect.width - pad_x * 2.0).max(1.0),
                        (split_rect.height - 8.0).max(1.0),
                    );
                    owned_frames.push((agent_pane.0, content, frame, dirty));
                }
            }
        }

        // 4. Footer bar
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
                    "{}  ·  {}  ·  {status}  ·  Cmd/Ctrl+S Save · Cmd/Ctrl+W Close Tab",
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
                format!("{}  ·  Agent IDE", self.default_cwd.display()),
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

        // 5. Opaque modal overlay (strip overlapped labels + occlude all panes)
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
            .map(|(id, content, frame, dirty)| PaneLayer {
                id: *id,
                content: *content,
                frame: frame.as_ref(),
                dirty: *dirty,
                dirty_rows: None,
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
    }
}

fn build_editor_gutter(
    editor: &Editor,
    area: Rect,
    digits: usize,
    metrics: CellMetrics,
    theme: &Theme,
) -> Frame {
    let rows = (area.height / metrics.height).floor().max(1.0) as usize;
    let mut frame_rows = Vec::with_capacity(rows);
    for offset in 0..rows {
        let line_idx = editor.scroll_row + offset;
        let mut row = Row::default();
        if line_idx < editor.lines.len() {
            let text = format!("{:>width$}", line_idx + 1, width = digits);
            let color = if line_idx == editor.cursor_row {
                theme.foreground
            } else {
                theme.sidebar_text_dim
            };
            row.runs.push(Run::plain(0..text.len(), color));
            row.text = text;
        }
        frame_rows.push(row);
    }
    Frame {
        rows: frame_rows,
        cols: digits,
        cursor: None,
        background: theme.background,
    }
}

fn build_editor_body(
    editor: &Editor,
    area: Rect,
    metrics: CellMetrics,
    theme: &Theme,
    show_cursor: bool,
) -> Frame {
    let cols = (area.width / metrics.width).floor().max(1.0) as usize;
    let rows = (area.height / metrics.height).floor().max(1.0) as usize;
    let mut frame_rows = Vec::with_capacity(rows);
    for offset in 0..rows {
        let line_idx = editor.scroll_row + offset;
        let mut row = Row::default();
        if let Some(line) = editor.lines.get(line_idx) {
            let text: String = line.chars().skip(editor.scroll_col).take(cols).collect();
            if !text.is_empty() {
                row.runs.push(Run::plain(0..text.len(), theme.foreground));
                row.text = text;
            }
        }
        frame_rows.push(row);
    }
    let cursor = if show_cursor
        && editor.cursor_row >= editor.scroll_row
        && editor.cursor_row < editor.scroll_row + rows
        && editor.cursor_col >= editor.scroll_col
    {
        let c = editor.cursor_col - editor.scroll_col;
        (c < cols).then_some(Cursor {
            row: editor.cursor_row - editor.scroll_row,
            col: c,
            shape: CursorShapeKind::Beam,
        })
    } else {
        None
    };
    Frame {
        rows: frame_rows,
        cols,
        cursor,
        background: theme.background,
    }
}
