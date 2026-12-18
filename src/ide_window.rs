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
use winit::window::{CursorIcon, UserAttentionType, Window, WindowId};

use crate::agents::{self, AgentState, InstalledAgent};
use crate::config::Config;
use crate::diff_view::{self, DiffViewMode, HunkOverlay};
use crate::editor::{Editor, Pos};
use crate::event::UserEvent;
use crate::explorer::{FileExplorer, FileRow};
use crate::explorer_ops;
use crate::git::ops::{self as git_ops, Action as GitOpsAction};
use crate::git::worktree::{self as git_worktree, MergeStrategy};
use crate::highlight::{self, IdeHighlightRequest, StyledSpan};
use crate::ide::formatter;
use crate::ide::git_gutter::{self, FileGutterDiff};
use crate::ide::lsp::{
    self, LspCompletionItem, LspDiagnostic, LspEvent, LspLocation, LspManager, LspWorkspaceEdit,
};
use crate::ide::render_extra::{self, ConflictBannerLayout, ImageToolbarLayout, JsonBarLayout};
use crate::ide::session::{IdeSessionState, SavedIdeTab, SavedWorkspaceSession};
use crate::ide::symbols_extra::{self, DocumentSymbol};
use crate::ide::viewers::{
    self, CsvTable, HexViewer, ImageViewerState, JsonInspection, LargeFileViewer, MdBlock,
    OpenFileKind, StructuredPreviewKind,
};
use crate::ide::watcher::IdeFileWatcher;
use crate::ide_mode::{self, AgentIdeState, DiffCommentPopover, IdeAction, IdeRightTab};
use crate::ide_search::{self, FileMatch, ProjectMatch, ProjectReplaceReport, SearchOptions};
use crate::ide_symbols::{
    self, DefinitionKind, DefinitionLookup, HoverSymbol, ResolveRequest, SymbolDefinition,
};
use crate::input;
use crate::layout::Rect;
use crate::menu;
use crate::notify::{NotificationEvent, NotifyChannel, NotifyUrgency};
use crate::pty::Session;
use crate::render::quads::Quad;
use crate::render::scene::{ImageLayer, Label, PaneLayer, Scene};
use crate::render::{CellMetrics, Renderer};
use crate::review::{self, FileStatus, ReviewDetail, ReviewKind, ReviewSummary};
use crate::shell::TerminalProfile;
use crate::shell::quote::format_dropped_path;
use crate::tasks::{AgentTask, TaskStatus};
use crate::term::color::{Theme, to_linear};
use crate::term::frame::{Frame, push_frame_quads};
use crate::term::links::{LinkStatCache, TerminalLink};
use crate::term::program_status::{BlockKind, NotificationSource, ProgramState};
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
const MAX_RIGHT_WIDTH: f32 = 640.0;
const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(400);
const IDE_HIGHLIGHT_DEBOUNCE: Duration = Duration::from_millis(120);
const IDE_HIGHLIGHT_LIMIT: usize = 2 * 1024 * 1024;
const MAX_NAV_HISTORY: usize = 64;

static TASK_SAVE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

const EDITOR_GUTTER_LAYER_ID: u64 = 900_000_001;
const EDITOR_BODY_LAYER_ID: u64 = 900_000_002;
const DIFF_BODY_LAYER_ID: u64 = 900_000_003;
const DIFF_RIGHT_LAYER_ID: u64 = 900_000_004;
const SPLIT_EDITOR_GUTTER_LAYER_ID: u64 = 900_000_005;
const SPLIT_EDITOR_BODY_LAYER_ID: u64 = 900_000_006;
const VIEWER_TEXT_LAYER_ID: u64 = 900_000_007;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum EditorViewMode {
    #[default]
    Source,
    SplitPreview,
    Preview,
}

impl EditorViewMode {
    fn next(self, supports_split: bool) -> Self {
        match (self, supports_split) {
            (Self::Source, true) => Self::SplitPreview,
            (Self::Source, false) => Self::Preview,
            (Self::SplitPreview, _) => Self::Preview,
            (Self::Preview, _) => Self::Source,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Source => "Preview",
            Self::SplitPreview => "Split",
            Self::Preview => "Source",
        }
    }

    fn as_session_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::SplitPreview => "split",
            Self::Preview => "preview",
        }
    }

    fn from_session_str(s: &str) -> Self {
        match s {
            "split" => Self::SplitPreview,
            "preview" => Self::Preview,
            _ => Self::Source,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ProjectSearchField {
    #[default]
    Query,
    Glob,
    Replace,
}

#[derive(Clone, Debug)]
struct OutlineModal {
    query: String,
    symbols: Vec<DocumentSymbol>,
    selected: usize,
}

impl OutlineModal {
    fn filtered_indices(&self) -> Vec<usize> {
        let q = self.query.trim();
        if q.is_empty() {
            return (0..self.symbols.len()).collect();
        }
        let mut scored: Vec<(i32, usize)> = self
            .symbols
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                let target = match &s.container {
                    Some(c) => format!("{c}::{}", s.name),
                    None => s.name.clone(),
                };
                ide_search::fuzzy_score(q, &target).map(|sc| (sc, i))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, i)| i).collect()
    }
}

#[derive(Clone, Debug)]
struct RenameSymbolModal {
    path: PathBuf,
    row: usize,
    col: usize,
    old_name: String,
    input: String,
}

#[derive(Clone, Debug)]
struct HoverPopoverState {
    text: String,
    anchor: (f32, f32),
}

#[derive(Clone, Debug)]
struct CompletionPopupState {
    path: PathBuf,
    row: usize,
    col: usize,
    items: Vec<LspCompletionItem>,
    selected: usize,
    anchor: (f32, f32),
}

struct IdeTerminal {
    terminal: Terminal,
    session: Session,
    grid: GridSize,
    cwd: PathBuf,
    dirty: bool,
    program_status_revision: u64,
    frame: Option<Arc<Frame>>,
}

#[derive(Clone, Debug, PartialEq)]
struct IdeLinkHover {
    pane: PaneId,
    link: TerminalLink,
    range: std::ops::RangeInclusive<Point>,
}

struct MouseGrab {
    pane: PaneId,
    buttons: Vec<MouseButton>,
    cell: (usize, usize),
}

struct IdeSpawnResult {
    pane_id: PaneId,
    grid: GridSize,
    cwd: PathBuf,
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
        external_conflict: bool,
        view_mode: EditorViewMode,
        preview_scroll: f32,
        preview_scroll_col: usize,
    },
    Image {
        path: PathBuf,
        viewer: Box<ImageViewerState>,
    },
    LargeFile {
        path: PathBuf,
        viewer: Box<LargeFileViewer>,
    },
    Hex {
        path: PathBuf,
        viewer: Box<HexViewer>,
    },
    Diff,
}

impl IdeTab {
    fn label(&self) -> String {
        match self {
            Self::Agent { title, .. } => title.clone(),
            Self::Shell { title, .. } => format!("$ {title}"),
            Self::Editor { path, editor, .. } => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                if editor.dirty {
                    format!("{name} •")
                } else {
                    name.to_owned()
                }
            }
            Self::Image { path, .. } => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("image");
                format!("▣ {name}")
            }
            Self::LargeFile { path, .. } => {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                format!("≡ {name}")
            }
            Self::Hex { path, .. } => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("binary");
                format!("0x {name}")
            }
            Self::Diff => "± Changes".to_owned(),
        }
    }

    fn file_path(&self) -> Option<&Path> {
        match self {
            Self::Editor { path, .. }
            | Self::Image { path, .. }
            | Self::LargeFile { path, .. }
            | Self::Hex { path, .. } => Some(path.as_path()),
            _ => None,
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
    BreadcrumbOpenFile,
    FindControl(u8),
    SidebarButton,
    SidebarFilter(usize),
    SidebarTask(usize),
    SidebarDelete(usize),
    RightTab(usize),
    RightFile(usize),
    RightSearchResult(usize),
    RightChange(usize),
    RightButton(u8),
    EditorText,
    Modal,
}

#[derive(Clone, Debug, Default)]
struct QuickOpenModal {
    open: bool,
    query: String,
    selected: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FindField {
    #[default]
    Find,
    Replace,
}

#[derive(Clone, Debug, Default)]
struct FileFindState {
    open: bool,
    replace_open: bool,
    focused: bool,
    focus_field: FindField,
    query: String,
    replace_query: String,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    regex_error: Option<String>,
    matches: Vec<FileMatch>,
    current: usize,
}

impl FileFindState {
    fn options(&self) -> SearchOptions {
        SearchOptions {
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            regex: self.regex,
            file_filter: String::new(),
        }
    }
}

#[derive(Clone, Debug)]
struct CloseConfirmModal {
    tab_index: usize,
    filename: String,
}

#[derive(Clone, Debug)]
struct CreatePathModal {
    parent_dir: PathBuf,
    is_dir: bool,
    input: String,
}

#[derive(Clone, Debug)]
struct RenamePathModal {
    path: PathBuf,
    is_dir: bool,
    input: String,
}

#[derive(Clone, Debug)]
struct DeletePathConfirmModal {
    path: PathBuf,
    is_dir: bool,
    display_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileMenuAction {
    NewFile,
    NewFolder,
    Rename,
    Duplicate,
    CopyPath,
    CopyRelativePath,
    Delete,
}

#[derive(Clone, Debug)]
struct IdeFileMenu {
    path: PathBuf,
    is_dir: bool,
    anchor: (f32, f32),
}

#[derive(Clone, Debug)]
struct IdeFileMenuLayout {
    rect: Rect,
    items: Vec<(FileMenuAction, &'static str, Rect, bool)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NavLocation {
    path: PathBuf,
    row: usize,
    col: usize,
}

#[derive(Clone, Debug)]
struct DefinitionPickerModal {
    symbol: String,
    origin: NavLocation,
    candidates: Vec<SymbolDefinition>,
    selected: usize,
    scroll: usize,
}

#[derive(Clone, Debug, Default)]
struct SearchResultHit {
    index: usize,
    rect: Rect,
}

#[derive(Clone, PartialEq, Eq)]
struct EditorBodyCacheKey {
    tab_index: usize,
    revision: u64,
    scroll_row: usize,
    scroll_col: usize,
    highlight_lines: usize,
    highlight_dirty: bool,
    word_wrap: bool,
    fold_count: usize,
    width_px: i32,
    height_px: i32,
}

#[derive(Clone, PartialEq, Eq)]
struct EditorGutterCacheKey {
    tab_index: usize,
    scroll_row: usize,
    cursor_row: usize,
    line_count: usize,
    word_wrap: bool,
    fold_count: usize,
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
    mode: DiffViewMode,
    scroll_row: usize,
    scroll_col: usize,
    width_px: i32,
    height_px: i32,
}

struct DiffFrameCache {
    key: DiffCacheKey,
    panes: Vec<(Rect, Arc<Frame>)>,
    total_rows: usize,
    hunk_overlays: Vec<HunkOverlay>,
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
    btn_split_editor: Rect,
    btn_follow: Rect,
    btn_yes: Rect,
    btn_enter: Rect,
    btn_ctrl_c: Rect,
    btn_panel: Rect,
    sidebar: Rect,
    center: Rect,
    breadcrumb: Option<Rect>,
    breadcrumb_save: Rect,
    breadcrumb_view_mode: Rect,
    breadcrumb_ask_agent: Rect,
    breadcrumb_format: Rect,
    breadcrumb_wrap: Rect,
    breadcrumb_open_file: Rect,
    breadcrumb_diff_mode: Rect,
    find_bar: Option<Rect>,
    find_replace_toggle: Rect,
    find_input: Rect,
    find_case: Rect,
    find_whole_word: Rect,
    find_regex: Rect,
    find_prev: Rect,
    find_next: Rect,
    find_close: Rect,
    replace_input: Rect,
    btn_replace: Rect,
    btn_replace_all: Rect,
    conflict_banner: ConflictBannerLayout,
    image_toolbar: ImageToolbarLayout,
    json_bar: JsonBarLayout,
    center_body: Rect,
    center_split_editor: Option<Rect>,
    center_split_agent: Option<Rect>,
    center_term_content: Option<(PaneId, Rect)>,
    split_term_content: Option<(PaneId, Rect)>,
    right_panel: Option<Rect>,
    change_rows: Vec<ChangeRowHit>,
    search_result_hits: Vec<SearchResultHit>,
    overlay_card: Rect,
    overlay_rows: Vec<Rect>,
    overlay_btn_primary: Rect,
    overlay_btn_secondary: Rect,
    overlay_btn_cancel: Rect,
    completion_card: Rect,
    completion_rows: Vec<Rect>,
    footer: Rect,
    footer_eol_chip: Rect,
    footer_wrap_chip: Rect,
    footer_lsp_chip: Rect,
}

pub struct IdeWindow {
    window: Arc<Window>,
    renderer: Renderer,
    proxy: EventLoopProxy<UserEvent>,
    shell_profile: TerminalProfile,
    shell_integration: bool,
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
    split_editor_tab: Option<usize>,
    focus_split_editor: bool,
    dragging_tab: Option<usize>,
    image_dragging: Option<(f32, f32)>,
    word_wrap: bool,
    follow_agent: bool,
    agent_touched_files: HashSet<PathBuf>,
    editor_dragging: bool,
    last_editor_click: Option<(Instant, usize, usize, u8)>,
    editor_cache: Option<EditorFrameCache>,
    split_editor_cache: Option<EditorFrameCache>,
    diff_cache: Option<DiffFrameCache>,
    md_preview_cache: Option<(PathBuf, u64, String, Vec<MdBlock>)>,
    csv_preview_cache: Option<(PathBuf, u64, CsvTable)>,
    json_preview_cache: Option<(PathBuf, u64, JsonInspection)>,
    git_gutters: HashMap<PathBuf, FileGutterDiff>,
    lsp: LspManager,
    lsp_diagnostics: HashMap<PathBuf, Vec<LspDiagnostic>>,
    lsp_req_id: u64,
    hover_popover: Option<HoverPopoverState>,
    completion_popup: Option<CompletionPopupState>,
    outline_modal: Option<OutlineModal>,
    rename_symbol: Option<RenameSymbolModal>,
    watcher: Option<IdeFileWatcher>,
    ide_session: IdeSessionState,
    pending_highlight_at: Option<Instant>,
    pending_gutter_at: Option<Instant>,
    live_states_cache: HashMap<String, AgentState>,
    live_states_dirty: bool,
    last_program_states: HashMap<PaneId, (ProgramState, Option<BlockKind>)>,
    pending_os_notifications: Vec<NotificationEvent>,
    quick_open: QuickOpenModal,
    file_find: FileFindState,
    close_confirm: Option<CloseConfirmModal>,
    create_path: Option<CreatePathModal>,
    rename_path: Option<RenamePathModal>,
    delete_confirm: Option<DeletePathConfirmModal>,
    file_menu: Option<IdeFileMenu>,
    definition_picker: Option<DefinitionPickerModal>,
    definition_req_id: u64,
    hovered_symbol: Option<HoverSymbol>,
    hovered_term_link: Option<IdeLinkHover>,
    link_stat_cache: LinkStatCache,
    file_drop_hover: bool,
    nav_back: Vec<NavLocation>,
    nav_forward: Vec<NavLocation>,
    workspace_files: Vec<String>,
    workspace_files_root: PathBuf,
    workspace_index_gen: u64,
    project_search_query: String,
    project_search_glob: String,
    project_search_replace: String,
    project_search_field: ProjectSearchField,
    project_search_focused: bool,
    project_search_case: bool,
    project_search_whole_word: bool,
    project_search_regex: bool,
    project_search_error: Option<String>,
    project_search_loading: bool,
    project_search_gen: u64,
    project_search_results: Vec<ProjectMatch>,
    project_search_scroll: usize,
    file_statuses: HashMap<PathBuf, crate::git::status::ChangeKind>,
    git_status_gen: u64,
    editor_scroll_accum_y: f32,
    editor_scroll_accum_x: f32,
    ui_scroll_accum: f32,
    explorer: FileExplorer,
    explorer_scan_id: u64,
    diff_detail: Option<ReviewDetail>,
    diff_file_index: usize,
    diff_mode: DiffViewMode,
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
        config: &Config,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        window.set_ime_allowed(true);
        let (spawn_tx, spawn_rx) = mpsc::channel();
        let ide_session = if config.ide.restore_session {
            IdeSessionState::load()
        } else {
            IdeSessionState::default()
        };
        let mut ide = AgentIdeState::load();
        if let Some(open) = ide_session.right_panel_open {
            ide.right_panel_open = open;
        }
        if let Some(tab) = ide_session.right_tab_enum() {
            ide.right_tab = tab;
        }
        let left_width_logical = ide_session
            .left_width_logical
            .unwrap_or(DEFAULT_LEFT_WIDTH)
            .clamp(MIN_LEFT_WIDTH, MAX_LEFT_WIDTH);
        let right_width_logical = ide_session
            .right_width_logical
            .unwrap_or(DEFAULT_RIGHT_WIDTH)
            .clamp(MIN_RIGHT_WIDTH, MAX_RIGHT_WIDTH);
        let word_wrap = ide_session.word_wrap.unwrap_or(config.ide.word_wrap);
        let follow_agent = ide_session.follow_agent.unwrap_or(config.ide.follow_agent);
        let watcher = if config.ide.watch_files {
            IdeFileWatcher::spawn(proxy.clone())
        } else {
            None
        };
        let lsp = LspManager::new(proxy.clone());

        let explorer_root = ide
            .active_task()
            .map(|t| t.worktree_path.clone())
            .unwrap_or_else(|| initial_cwd.clone());

        Self {
            window,
            renderer,
            proxy,
            shell_profile,
            shell_integration: config.shell_integration,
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
            left_width_logical,
            right_width_logical,
            panel_drag: None,
            next_pane_id: IDE_PANE_BASE,
            terminals: HashMap::new(),
            tabs: Vec::new(),
            active_tab: 0,
            tab_scroll_x: 0.0,
            reveal_active_tab: false,
            split_agent: false,
            focus_split_agent: false,
            split_editor_tab: None,
            focus_split_editor: false,
            dragging_tab: None,
            image_dragging: None,
            word_wrap,
            follow_agent,
            agent_touched_files: HashSet::new(),
            editor_dragging: false,
            last_editor_click: None,
            editor_cache: None,
            split_editor_cache: None,
            diff_cache: None,
            md_preview_cache: None,
            csv_preview_cache: None,
            json_preview_cache: None,
            git_gutters: HashMap::new(),
            lsp,
            lsp_diagnostics: HashMap::new(),
            lsp_req_id: 0,
            hover_popover: None,
            completion_popup: None,
            outline_modal: None,
            rename_symbol: None,
            watcher,
            ide_session,
            pending_highlight_at: None,
            pending_gutter_at: None,
            live_states_cache: HashMap::new(),
            live_states_dirty: true,
            last_program_states: HashMap::new(),
            pending_os_notifications: Vec::new(),
            quick_open: QuickOpenModal::default(),
            file_find: FileFindState::default(),
            close_confirm: None,
            create_path: None,
            rename_path: None,
            delete_confirm: None,
            file_menu: None,
            definition_picker: None,
            definition_req_id: 0,
            hovered_symbol: None,
            hovered_term_link: None,
            link_stat_cache: LinkStatCache::default(),
            file_drop_hover: false,
            nav_back: Vec::new(),
            nav_forward: Vec::new(),
            workspace_files: Vec::new(),
            workspace_files_root: PathBuf::new(),
            workspace_index_gen: 0,
            project_search_query: String::new(),
            project_search_glob: String::new(),
            project_search_replace: String::new(),
            project_search_field: ProjectSearchField::Query,
            project_search_focused: false,
            project_search_case: false,
            project_search_whole_word: false,
            project_search_regex: false,
            project_search_error: None,
            project_search_loading: false,
            project_search_gen: 0,
            project_search_results: Vec::new(),
            project_search_scroll: 0,
            file_statuses: HashMap::new(),
            git_status_gen: 0,
            editor_scroll_accum_y: 0.0,
            editor_scroll_accum_x: 0.0,
            ui_scroll_accum: 0.0,
            explorer: FileExplorer::empty(explorer_root),
            explorer_scan_id: 0,
            diff_detail: None,
            diff_file_index: 0,
            diff_mode: config.diff_view,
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

    pub fn is_focused(&self) -> bool {
        self.window_focused
    }

    pub fn request_attention(&self, urgency: NotifyUrgency) {
        let attention = match urgency {
            NotifyUrgency::Critical => UserAttentionType::Critical,
            NotifyUrgency::Normal => UserAttentionType::Informational,
        };
        self.window.request_user_attention(Some(attention));
    }

    pub fn clear_attention(&self) {
        self.window.request_user_attention(None);
    }

    pub fn take_os_notifications(&mut self) -> Vec<NotificationEvent> {
        std::mem::take(&mut self.pending_os_notifications)
    }

    fn pane_notification_label(&self, pane: PaneId) -> (String, String) {
        if let Some(task) = self
            .ide
            .store
            .tasks
            .iter()
            .find(|t| t.pane_id == Some(pane))
        {
            return (
                agents::AgentKind::from_app(&task.agent_kind).label(),
                task.title.clone(),
            );
        }
        for tab in &self.tabs {
            match tab {
                IdeTab::Agent { pane_id, title, .. } | IdeTab::Shell { pane_id, title, .. }
                    if *pane_id == pane =>
                {
                    return ("Agent IDE".to_owned(), title.clone());
                }
                _ => {}
            }
        }
        ("Agent IDE".to_owned(), "Terminal".to_owned())
    }

    pub fn focus(&self) {
        self.window.focus_window();
    }

    pub fn apply_config(&mut self, config: &Config) {
        self.diff_mode = config.diff_view;
        self.shell_integration = config.shell_integration;
        self.renderer.refresh_font_metrics(config);
        self.editor_cache = None;
        self.split_editor_cache = None;
        self.diff_cache = None;
        self.md_preview_cache = None;
        self.installed_agents_cache = None;
        self.lsp.reset_unavailable();
        if !config.ide.lsp.enabled {
            self.lsp.shutdown_all();
            self.lsp_diagnostics.clear();
        }
        if config.ide.watch_files && self.watcher.is_none() {
            self.watcher = IdeFileWatcher::spawn(self.proxy.clone());
            self.sync_watcher_targets();
        } else if !config.ide.watch_files {
            self.watcher = None;
        }
        for term in self.terminals.values_mut() {
            term.frame = None;
            term.dirty = true;
        }
        let mut rehighlight: Vec<IdeHighlightRequest> = Vec::new();
        for tab in &mut self.tabs {
            if let IdeTab::Editor { path, editor, .. } = tab
                && editor_byte_len(editor) <= IDE_HIGHLIGHT_LIMIT
            {
                editor.highlight_dirty = true;
                rehighlight.push(IdeHighlightRequest {
                    path: path.clone(),
                    revision: editor.revision,
                    lines: editor.lines.clone(),
                    theme: config.theme,
                });
            }
        }
        for req in rehighlight {
            self.send_highlight_request(req);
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
                self.flush_pending_highlight(config);
            } else {
                next_wait = Some(deadline.saturating_duration_since(now));
            }
        }

        if let Some(deadline) = self.pending_gutter_at {
            if now >= deadline {
                self.pending_gutter_at = None;
                if let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(self.active_tab) {
                    let p = path.clone();
                    let rev = editor.revision;
                    let lines = editor.lines.clone();
                    self.request_git_gutter_raw(p, rev, lines);
                }
            } else {
                let rem = deadline.saturating_duration_since(now);
                next_wait = Some(next_wait.map_or(rem, |w| w.min(rem)));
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

    fn flush_pending_highlight(&mut self, config: &Config) {
        let req = match self.tabs.get(self.active_tab) {
            Some(IdeTab::Editor { path, editor, .. })
                if editor.highlight_dirty && editor_byte_len(editor) <= IDE_HIGHLIGHT_LIMIT =>
            {
                Some(IdeHighlightRequest {
                    path: path.clone(),
                    revision: editor.revision,
                    lines: editor.lines.clone(),
                    theme: config.theme,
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
        if config.ide.restore_session {
            self.restore_workspace_session(config);
        }
        self.sync_watcher_targets();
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
                            cwd: spawned.cwd,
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
        let mut osc_notifications = Vec::new();
        let mut program_root = None;
        if let Some(eof) = term.session.take_output(&mut self.pty_scratch) {
            let had_data = !self.pty_scratch.is_empty();
            if had_data {
                term.terminal.feed(&self.pty_scratch);
                for reply in term.terminal.take_pty_writes() {
                    term.session.write(reply.as_bytes());
                }
                for reply in term.terminal.take_program_status_replies() {
                    term.session.write(reply.as_bytes());
                }
                if let Some(cwd) = term.terminal.take_cwd() {
                    term.cwd = cwd;
                }
                osc_notifications = term.terminal.take_program_notifications();
                sync_focus = true;
            }
            let status_rev = term.terminal.program_status_revision();
            let status_changed = status_rev != term.program_status_revision;
            if status_changed {
                term.program_status_revision = status_rev;
                program_root = term.terminal.program_status().into_iter().next();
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
        if let Some(record) = program_root {
            let next_key = (record.state, record.kind);
            let prev_key = self.last_program_states.insert(pane, next_key);
            if prev_key != Some(next_key) {
                let (agent_label, task_title) = self.pane_notification_label(pane);
                let agent_name = record
                    .app
                    .as_deref()
                    .map(|app| agents::AgentKind::from_app(app).label())
                    .unwrap_or(agent_label);
                let detail = record
                    .message
                    .or(record.title)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(task_title);
                match record.state {
                    ProgramState::Blocked => {
                        let kind_label = match record.kind {
                            Some(BlockKind::Permission) => "Needs permission",
                            Some(BlockKind::Question) => "Needs input",
                            Some(BlockKind::Auth) => "Needs login",
                            None => "Needs attention",
                        };
                        self.pending_os_notifications.push(NotificationEvent {
                            pane,
                            channel: NotifyChannel::AgentBlocked,
                            urgency: NotifyUrgency::Critical,
                            title: format!("{agent_name} — {kind_label}"),
                            body: detail,
                        });
                    }
                    ProgramState::Done => {
                        self.pending_os_notifications.push(NotificationEvent {
                            pane,
                            channel: NotifyChannel::AgentDone,
                            urgency: NotifyUrgency::Normal,
                            title: format!("{agent_name} — Finished"),
                            body: detail,
                        });
                    }
                    ProgramState::Error => {
                        self.pending_os_notifications.push(NotificationEvent {
                            pane,
                            channel: NotifyChannel::AgentError,
                            urgency: NotifyUrgency::Critical,
                            title: format!("{agent_name} — Error"),
                            body: detail,
                        });
                    }
                    ProgramState::Idle | ProgramState::Working => {}
                }
            }
        }
        for notification in osc_notifications {
            if notification.source == NotificationSource::Osc9 && notification.message.is_none() {
                continue;
            }
            let (agent_label, task_title) = self.pane_notification_label(pane);
            let title = notification.title.unwrap_or(agent_label);
            let body = notification.message.unwrap_or(task_title);
            self.pending_os_notifications.push(NotificationEvent {
                pane,
                channel: NotifyChannel::Osc,
                urgency: NotifyUrgency::Normal,
                title,
                body,
            });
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
            TermEvent::Bell => {
                let (agent_label, task_title) = self.pane_notification_label(pane);
                self.pending_os_notifications.push(NotificationEvent {
                    pane,
                    channel: NotifyChannel::Bell,
                    urgency: NotifyUrgency::Normal,
                    title: format!("{agent_label} — Bell"),
                    body: task_title,
                });
            }
            _ => {}
        }
    }

    pub fn on_highlight(&mut self, path: PathBuf, revision: u64, spans: Vec<Vec<StyledSpan>>) {
        let mut updated = false;
        for tab in &mut self.tabs {
            if let IdeTab::Editor {
                path: p, editor, ..
            } = tab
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
            self.split_editor_cache = None;
            self.window.request_redraw();
        }
    }

    pub fn on_workspace_indexed(&mut self, root: PathBuf, generation: u64, files: Vec<String>) {
        if generation != self.workspace_index_gen {
            return;
        }
        self.workspace_files_root = root;
        self.workspace_files = files;
        if self.quick_open.open {
            self.quick_open.selected = 0;
            self.window.request_redraw();
        }
    }

    pub fn on_project_search_loaded(
        &mut self,
        _root: PathBuf,
        generation: u64,
        _query: String,
        result: Result<Vec<ProjectMatch>, String>,
        config: &Config,
    ) {
        if generation != self.project_search_gen {
            return;
        }
        self.project_search_loading = false;
        match result {
            Ok(matches) => {
                self.project_search_error = None;
                self.project_search_results = matches;
                self.project_search_scroll = 0;
            }
            Err(err) => {
                self.project_search_error = Some(err.clone());
                self.project_search_results.clear();
                self.ide.set_notice(format!("Search failed: {err}"), true);
            }
        }
        self.relayout(config);
        self.window.request_redraw();
    }

    pub fn on_git_status_loaded(
        &mut self,
        root: PathBuf,
        generation: u64,
        statuses: Vec<(PathBuf, crate::git::status::ChangeKind)>,
    ) {
        if generation != self.git_status_gen || self.explorer.root != root {
            return;
        }
        self.file_statuses.clear();
        for (path, status) in statuses {
            self.file_statuses.insert(path, status);
        }
        self.window.request_redraw();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_definition_resolved(
        &mut self,
        request_id: u64,
        symbol: String,
        origin_path: PathBuf,
        origin_row: usize,
        origin_col: usize,
        result: DefinitionLookup,
        config: &Config,
    ) {
        if request_id != self.definition_req_id {
            return;
        }
        let origin = NavLocation {
            path: origin_path,
            row: origin_row,
            col: origin_col,
        };
        match result {
            DefinitionLookup::Jump(def) => {
                self.definition_picker = None;
                self.push_nav_origin(origin);
                self.open_editor_at(def.path, Some(def.row), Some(def.col), config);
            }
            DefinitionLookup::Multiple(candidates) => {
                self.definition_picker = Some(DefinitionPickerModal {
                    symbol,
                    origin,
                    candidates,
                    selected: 0,
                    scroll: 0,
                });
                self.hovered_symbol = None;
                self.relayout(config);
                self.window.request_redraw();
            }
            DefinitionLookup::AlreadyAtDefinition => {
                if !symbol.is_empty() {
                    self.ide
                        .set_notice(format!("Already at definition of '{symbol}'"), false);
                    self.window.request_redraw();
                }
            }
            DefinitionLookup::NotFound => {
                if !symbol.is_empty() {
                    self.ide
                        .set_notice(format!("No definition found for '{symbol}'"), false);
                    self.window.request_redraw();
                }
            }
        }
    }

    fn goto_modifier(&self) -> bool {
        let ctrl = self.modifiers.control_key();
        let super_key = self.modifiers.super_key();
        let alt = self.modifiers.alt_key();
        let shift = self.modifiers.shift_key();
        if cfg!(target_os = "macos") {
            super_key && !ctrl && !alt && !shift
        } else {
            ctrl && !super_key && !alt && !shift
        }
    }

    fn current_editor_nav_location(&self) -> Option<NavLocation> {
        match self.tabs.get(self.active_tab) {
            Some(IdeTab::Editor { path, editor, .. }) => Some(NavLocation {
                path: path.clone(),
                row: editor.cursor_row,
                col: editor.cursor_col,
            }),
            _ => None,
        }
    }

    fn push_nav_origin(&mut self, origin: NavLocation) {
        if self
            .nav_back
            .last()
            .is_some_and(|prev| prev.path == origin.path && prev.row == origin.row)
        {
            return;
        }
        self.nav_back.push(origin);
        if self.nav_back.len() > MAX_NAV_HISTORY {
            self.nav_back.remove(0);
        }
        self.nav_forward.clear();
    }

    fn navigate_back(&mut self, config: &Config) {
        let Some(target) = self.nav_back.pop() else {
            return;
        };
        if let Some(current) = self.current_editor_nav_location() {
            self.nav_forward.push(current);
            if self.nav_forward.len() > MAX_NAV_HISTORY {
                self.nav_forward.remove(0);
            }
        }
        self.open_editor_at(target.path, Some(target.row), Some(target.col), config);
    }

    fn navigate_forward(&mut self, config: &Config) {
        let Some(target) = self.nav_forward.pop() else {
            return;
        };
        if let Some(current) = self.current_editor_nav_location() {
            self.nav_back.push(current);
            if self.nav_back.len() > MAX_NAV_HISTORY {
                self.nav_back.remove(0);
            }
        }
        self.open_editor_at(target.path, Some(target.row), Some(target.col), config);
    }

    pub fn on_git_gutter_loaded(&mut self, path: PathBuf, revision: u64, diff: FileGutterDiff) {
        let matches_open = self.tabs.iter().any(|tab| {
            matches!(tab, IdeTab::Editor { path: p, editor, .. } if p == &path && editor.revision == revision)
        });
        if matches_open {
            self.git_gutters.insert(path, diff);
            self.window.request_redraw();
        }
    }

    pub fn on_format_finished(
        &mut self,
        path: PathBuf,
        revision: u64,
        save_after: bool,
        result: Result<String, String>,
        config: &Config,
    ) {
        match result {
            Ok(formatted) => {
                let mut changed = false;
                let mut saved_ok = false;
                for tab in &mut self.tabs {
                    if let IdeTab::Editor {
                        path: p,
                        editor,
                        external_conflict,
                        ..
                    } = tab
                        && p == &path
                        && editor.revision == revision
                    {
                        changed = editor.replace_entire_text(&formatted);
                        if save_after && editor.save().is_ok() {
                            *external_conflict = false;
                            saved_ok = true;
                        }
                    }
                }
                if changed {
                    self.editor_cache = None;
                    self.split_editor_cache = None;
                    self.md_preview_cache = None;
                    self.csv_preview_cache = None;
                    self.json_preview_cache = None;
                    self.after_editor_edit(config);
                }
                if saved_ok {
                    let root = self.active_cwd();
                    if let Some(IdeTab::Editor { editor, .. }) = self
                        .tabs
                        .iter()
                        .find(|t| matches!(t, IdeTab::Editor { path: p, .. } if p == &path))
                    {
                        self.lsp.did_save(&root, &path, &editor.lines.join("\n"));
                    }
                    self.request_git_status(root);
                    self.ide.set_notice("Formatted & saved file", false);
                } else if changed {
                    self.ide.set_notice("Formatted document", false);
                } else {
                    self.ide.set_notice("Document already formatted", false);
                }
                self.update_title();
                self.relayout(config);
                self.window.request_redraw();
            }
            Err(err) => {
                if save_after {
                    // Formatting failed/missing: still save cleanly without blocking user.
                    self.save_active_editor_direct(config);
                } else {
                    self.ide.set_notice(err, true);
                    self.window.request_redraw();
                }
            }
        }
    }

    pub fn on_files_changed(
        &mut self,
        root: PathBuf,
        modified_files: Vec<PathBuf>,
        tree_changed: bool,
        config: &Config,
    ) {
        if root != self.active_cwd() && modified_files.is_empty() {
            return;
        }
        let agent_running = self
            .ide
            .active_task()
            .and_then(|t| self.task_agent_state(t))
            .is_some_and(|st| matches!(st, AgentState::Working));

        let mut changed_any = false;
        let mut follow_target: Option<PathBuf> = None;

        for path in &modified_files {
            if agent_running || self.follow_agent {
                self.agent_touched_files.insert(path.clone());
                follow_target = Some(path.clone());
            }
            for tab in &mut self.tabs {
                match tab {
                    IdeTab::Editor {
                        path: p,
                        editor,
                        external_conflict,
                        ..
                    } if p == path => {
                        if !editor.dirty && config.ide.auto_reload_clean {
                            if editor.reload_from_disk().is_ok() {
                                editor.word_wrap = self.word_wrap;
                                *external_conflict = false;
                                changed_any = true;
                            }
                        } else if editor.dirty {
                            *external_conflict = true;
                            changed_any = true;
                        }
                    }
                    IdeTab::Image { path: p, viewer } if p == path => {
                        if viewer.reload().is_ok() {
                            changed_any = true;
                        }
                    }
                    _ => {}
                }
            }
        }

        if changed_any {
            self.editor_cache = None;
            self.split_editor_cache = None;
            self.md_preview_cache = None;
            self.csv_preview_cache = None;
            self.json_preview_cache = None;
            let mut reqs = Vec::new();
            let mut gutters = Vec::new();
            let cwd = self.active_cwd();
            for tab in &self.tabs {
                if let IdeTab::Editor { path, editor, .. } = tab
                    && modified_files.contains(path)
                {
                    if editor_byte_len(editor) <= IDE_HIGHLIGHT_LIMIT {
                        reqs.push(IdeHighlightRequest {
                            path: path.clone(),
                            revision: editor.revision,
                            lines: editor.lines.clone(),
                            theme: config.theme,
                        });
                    }
                    gutters.push((path.clone(), editor.revision, editor.lines.clone()));
                    self.lsp
                        .did_change(&cwd, path, &editor.lines.join("\n"), &config.ide.lsp);
                }
            }
            for req in reqs {
                self.send_highlight_request(req);
            }
            for (p, rev, lines) in gutters {
                self.request_git_gutter_raw(p, rev, lines);
            }
            self.recompute_file_find(false);
        }

        if tree_changed || !modified_files.is_empty() {
            if tree_changed {
                self.refresh_explorer_preserving_expanded();
            }
            let cwd = self.active_cwd();
            self.request_git_status(cwd.clone());
            if self.ide.right_tab == IdeRightTab::Changes
                || matches!(self.tabs.get(self.active_tab), Some(IdeTab::Diff))
            {
                self.request_diff(cwd);
            }
        }

        if self.follow_agent
            && let Some(target) = follow_target
            && target.is_file()
        {
            self.open_editor_tab(target, config);
        } else if changed_any {
            self.relayout(config);
            self.window.request_redraw();
        }
    }

    pub fn on_project_replace_finished(
        &mut self,
        root: PathBuf,
        result: Result<ProjectReplaceReport, String>,
        config: &Config,
    ) {
        match result {
            Ok(report) => {
                if report.replacements == 0 {
                    self.ide
                        .set_notice("Project replace: no occurrences matched", false);
                } else {
                    self.ide.set_notice(
                        format!(
                            "Replaced {} occurrence{} across {} file{}",
                            report.replacements,
                            if report.replacements == 1 { "" } else { "s" },
                            report.files_changed,
                            if report.files_changed == 1 { "" } else { "s" },
                        ),
                        false,
                    );
                    self.sync_open_editors_with_disk(config);
                    self.request_git_status(root);
                    self.run_project_search();
                }
                self.window.request_redraw();
            }
            Err(err) => {
                self.project_search_error = Some(err.clone());
                self.ide.set_notice(err, true);
                self.window.request_redraw();
            }
        }
    }

    pub fn on_lsp_event(&mut self, event: LspEvent, config: &Config) {
        match event {
            LspEvent::ServerStarted {
                language,
                server_name,
            } => {
                self.ide
                    .set_notice(format!("LSP connected: {server_name} ({language})"), false);
                self.window.request_redraw();
            }
            LspEvent::Diagnostics { path, items } => {
                if items.is_empty() {
                    self.lsp_diagnostics.remove(&path);
                } else {
                    self.lsp_diagnostics.insert(path, items);
                }
                self.window.request_redraw();
            }
            LspEvent::Definition {
                request_id,
                origin_path,
                origin_row,
                origin_col,
                locations,
            } => {
                if request_id != self.definition_req_id {
                    return;
                }
                if locations.is_empty() {
                    // Fall back to built-in zero-dep symbol resolver!
                    self.request_builtin_goto_definition(origin_row, origin_col, true);
                    return;
                }
                self.handle_lsp_locations(
                    "definition".to_owned(),
                    origin_path,
                    origin_row,
                    origin_col,
                    locations,
                    config,
                );
            }
            LspEvent::References {
                request_id,
                symbol,
                locations,
            } => {
                if request_id != self.lsp_req_id {
                    return;
                }
                if locations.is_empty() {
                    self.ide
                        .set_notice(format!("No references found for '{symbol}'"), false);
                    self.window.request_redraw();
                    return;
                }
                let origin = self.current_editor_nav_location().unwrap_or(NavLocation {
                    path: self.active_cwd(),
                    row: 0,
                    col: 0,
                });
                self.handle_lsp_locations(
                    format!("references: {symbol}"),
                    origin.path,
                    origin.row,
                    origin.col,
                    locations,
                    config,
                );
            }
            LspEvent::Hover {
                request_id,
                path,
                row,
                col,
                text,
            } => {
                if request_id != self.lsp_req_id {
                    return;
                }
                if self.active_editor_path() != Some(path.as_path()) {
                    return;
                }
                if let Some(content) = text {
                    let anchor = self
                        .editor_cursor_screen_pos()
                        .unwrap_or((self.cursor.x as f32, self.cursor.y as f32));
                    let _ = (row, col);
                    self.hover_popover = Some(HoverPopoverState {
                        text: content,
                        anchor,
                    });
                    self.window.request_redraw();
                } else {
                    self.ide.set_notice("No hover info available", false);
                    self.window.request_redraw();
                }
            }
            LspEvent::Completion {
                request_id,
                path,
                row,
                col,
                items,
            } => {
                if request_id != self.lsp_req_id {
                    return;
                }
                if items.is_empty() {
                    self.completion_popup = None;
                    self.ide.set_notice("No completions", false);
                    self.window.request_redraw();
                    return;
                }
                let anchor = self.editor_cursor_screen_pos().unwrap_or((
                    self.layout.center_body.x + 80.0,
                    self.layout.center_body.y + 80.0,
                ));
                self.completion_popup = Some(CompletionPopupState {
                    path,
                    row,
                    col,
                    items,
                    selected: 0,
                    anchor,
                });
                self.window.request_redraw();
            }
            LspEvent::Rename { request_id, edits } => {
                if request_id != self.lsp_req_id {
                    return;
                }
                self.apply_lsp_workspace_edit(edits, config);
            }
            LspEvent::DocumentSymbols {
                request_id,
                path,
                symbols,
            } => {
                if request_id != self.lsp_req_id || symbols.is_empty() {
                    return;
                }
                let is_active = self.active_editor_path() == Some(path.as_path());
                if is_active && let Some(outline) = &mut self.outline_modal {
                    outline.symbols = symbols;
                    outline.selected = 0;
                    self.window.request_redraw();
                }
            }
        }
    }

    fn handle_lsp_locations(
        &mut self,
        label: String,
        origin_path: PathBuf,
        origin_row: usize,
        origin_col: usize,
        locations: Vec<LspLocation>,
        config: &Config,
    ) {
        let origin = NavLocation {
            path: origin_path,
            row: origin_row,
            col: origin_col,
        };
        if locations.len() == 1 {
            let loc = &locations[0];
            self.push_nav_origin(origin);
            self.open_editor_at(loc.path.clone(), Some(loc.row), Some(loc.col), config);
            return;
        }
        let root = self.active_cwd();
        let candidates: Vec<SymbolDefinition> = locations
            .into_iter()
            .map(|loc| {
                let rel = loc
                    .path
                    .strip_prefix(&root)
                    .unwrap_or(&loc.path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let preview = std::fs::read_to_string(&loc.path)
                    .ok()
                    .and_then(|s| {
                        s.lines()
                            .nth(loc.row)
                            .map(|l| l.trim().chars().take(100).collect())
                    })
                    .unwrap_or_else(|| format!("{rel}:{}", loc.row + 1));
                SymbolDefinition {
                    path: loc.path,
                    rel_path: rel,
                    row: loc.row,
                    col: loc.col,
                    kind: DefinitionKind::Function,
                    container: None,
                    preview,
                    score: 1000,
                }
            })
            .collect();
        self.definition_picker = Some(DefinitionPickerModal {
            symbol: label,
            origin,
            candidates,
            selected: 0,
            scroll: 0,
        });
        self.relayout(config);
        self.window.request_redraw();
    }

    fn apply_lsp_workspace_edit(&mut self, edit: LspWorkspaceEdit, config: &Config) {
        if edit.changes.is_empty() {
            self.ide.set_notice("LSP rename produced no edits", false);
            self.window.request_redraw();
            return;
        }
        let mut files_touched = 0usize;
        let mut edit_count = 0usize;
        for (path, edits) in edit.changes {
            if let Some(IdeTab::Editor { editor, .. }) = self
                .tabs
                .iter_mut()
                .find(|t| matches!(t, IdeTab::Editor { path: p, .. } if p == &path))
            {
                let mut lines = editor.lines.clone();
                let applied = lsp::apply_text_edits_to_lines(&mut lines, &edits);
                if applied > 0 && editor.replace_entire_text(&lines.join("\n")) {
                    files_touched += 1;
                    edit_count += applied;
                }
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
                let normalized = text.replace("\r\n", "\n");
                let mut lines: Vec<String> =
                    normalized.split('\n').map(ToOwned::to_owned).collect();
                let applied = lsp::apply_text_edits_to_lines(&mut lines, &edits);
                if applied > 0 && std::fs::write(&path, lines.join(eol)).is_ok() {
                    files_touched += 1;
                    edit_count += applied;
                }
            }
        }
        self.editor_cache = None;
        self.split_editor_cache = None;
        self.after_editor_edit(config);
        self.ide.set_notice(
            format!("Renamed across {files_touched} file(s) ({edit_count} edits)"),
            false,
        );
        self.window.request_redraw();
    }

    fn request_git_gutter_raw(&self, path: PathBuf, revision: u64, lines: Vec<String>) {
        let root = self.active_cwd();
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new()
            .name("ide-git-gutter".into())
            .spawn(move || {
                let Ok(repo_root) = crate::git::repository_root(&root) else {
                    return;
                };
                let diff = git_gutter::compute_git_gutter(&repo_root, &path, &lines);
                let _ = proxy.send_event(UserEvent::IdeGitGutterLoaded {
                    path,
                    revision,
                    diff,
                });
            });
    }

    fn request_format_active(&mut self, save_after: bool, config: &Config) {
        let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(self.active_tab) else {
            return;
        };
        let path = path.clone();
        let revision = editor.revision;
        let text = editor.lines.join("\n");
        let cwd = self.active_cwd();
        let overrides = config.ide.formatters.clone();
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new()
            .name("ide-formatter".into())
            .spawn(move || {
                let result = formatter::format_text(&cwd, &path, &text, &overrides);
                let _ = proxy.send_event(UserEvent::IdeFormatFinished {
                    path,
                    revision,
                    save_after,
                    result,
                });
            });
    }

    fn open_outline_modal(&mut self, config: &Config) {
        let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(self.active_tab) else {
            return;
        };
        let symbols = symbols_extra::extract_document_symbols(path, &editor.lines);
        let p = path.clone();
        self.outline_modal = Some(OutlineModal {
            query: String::new(),
            symbols,
            selected: 0,
        });
        let root = self.active_cwd();
        self.lsp_req_id = self.lsp_req_id.wrapping_add(1);
        let req_id = self.lsp_req_id;
        self.lsp.request_document_symbols(&root, &p, req_id);
        self.relayout(config);
        self.window.request_redraw();
    }

    fn submit_outline_modal(&mut self, config: &Config) {
        let Some(modal) = self.outline_modal.take() else {
            return;
        };
        let filtered = modal.filtered_indices();
        if let Some(&idx) = filtered.get(modal.selected)
            && let Some(sym) = modal.symbols.get(idx)
        {
            if let Some(origin) = self.current_editor_nav_location() {
                self.push_nav_origin(origin);
            }
            if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab) {
                editor.set_cursor(sym.row, sym.col);
            }
            self.center_editor_on_row(sym.row);
        }
        self.relayout(config);
        self.window.request_redraw();
    }

    fn open_rename_symbol_modal(&mut self, config: &Config) {
        let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(self.active_tab) else {
            return;
        };
        let root = self.active_cwd();
        if !self.lsp.has_client_for(&root, path) {
            self.ide.set_notice(
                "No active LSP server for symbol rename (use Ctrl+H / Cmd+Alt+F or Ctrl+D)",
                false,
            );
            self.window.request_redraw();
            return;
        }
        let line = editor
            .lines
            .get(editor.cursor_row)
            .map(String::as_str)
            .unwrap_or("");
        let word = word_under_cursor(line, editor.cursor_col).unwrap_or_default();
        self.rename_symbol = Some(RenameSymbolModal {
            path: path.clone(),
            row: editor.cursor_row,
            col: editor.cursor_col,
            old_name: word.clone(),
            input: word,
        });
        self.relayout(config);
        self.window.request_redraw();
    }

    fn submit_rename_symbol_modal(&mut self, config: &Config) {
        let Some(modal) = self.rename_symbol.take() else {
            return;
        };
        let new_name = modal.input.trim().to_owned();
        if new_name.is_empty() || new_name == modal.old_name {
            self.relayout(config);
            self.window.request_redraw();
            return;
        }
        let root = self.active_cwd();
        self.lsp_req_id = self.lsp_req_id.wrapping_add(1);
        let req_id = self.lsp_req_id;
        if !self
            .lsp
            .request_rename(&root, &modal.path, modal.row, modal.col, &new_name, req_id)
        {
            self.ide.set_notice("LSP rename unavailable", true);
        }
        self.relayout(config);
        self.window.request_redraw();
    }

    fn request_lsp_references(&mut self) {
        let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(self.active_tab) else {
            return;
        };
        let p = path.clone();
        let row = editor.cursor_row;
        let col = editor.cursor_col;
        let symbol = editor
            .lines
            .get(row)
            .and_then(|l| word_under_cursor(l, col))
            .unwrap_or_else(|| "symbol".to_owned());
        let root = self.active_cwd();
        self.lsp_req_id = self.lsp_req_id.wrapping_add(1);
        let req_id = self.lsp_req_id;
        if !self
            .lsp
            .request_references(&root, &p, row, col, symbol, req_id)
        {
            self.ide
                .set_notice("Find References requires an active LSP server", false);
            self.window.request_redraw();
        }
    }

    fn request_lsp_hover(&mut self) {
        let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(self.active_tab) else {
            return;
        };
        let p = path.clone();
        let row = editor.cursor_row;
        let col = editor.cursor_col;
        let root = self.active_cwd();
        self.lsp_req_id = self.lsp_req_id.wrapping_add(1);
        let req_id = self.lsp_req_id;
        if !self.lsp.request_hover(&root, &p, row, col, req_id) {
            // Fall back to showing any diagnostic on the cursor line if LSP hover isn't active.
            if let Some(diag) = self
                .lsp_diagnostics
                .get(&p)
                .and_then(|list| list.iter().find(|d| d.row == row))
            {
                let anchor = self
                    .editor_cursor_screen_pos()
                    .unwrap_or((self.cursor.x as f32, self.cursor.y as f32));
                self.hover_popover = Some(HoverPopoverState {
                    text: diag.message.clone(),
                    anchor,
                });
                self.window.request_redraw();
            }
        }
    }

    fn request_lsp_completion(&mut self) {
        let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(self.active_tab) else {
            return;
        };
        let p = path.clone();
        let row = editor.cursor_row;
        let col = editor.cursor_col;
        let root = self.active_cwd();
        self.lsp_req_id = self.lsp_req_id.wrapping_add(1);
        let req_id = self.lsp_req_id;
        if !self.lsp.request_completion(&root, &p, row, col, req_id) {
            self.ide
                .set_notice("Code completion requires an installed LSP server", false);
            self.window.request_redraw();
        }
    }

    fn accept_completion(&mut self, config: &Config) {
        let Some(popup) = self.completion_popup.take() else {
            return;
        };
        let Some(item) = popup.items.get(popup.selected) else {
            return;
        };
        let insert_text = item.insert_text.clone();
        if let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get_mut(self.active_tab)
            && *path == popup.path
            && editor.cursor_row == popup.row
        {
            // Replace the partial identifier prefix immediately before the cursor.
            let line = editor
                .lines
                .get(popup.row)
                .map(String::as_str)
                .unwrap_or("");
            let chars: Vec<char> = line.chars().collect();
            let end_col = editor.cursor_col.max(popup.col).min(chars.len());
            let mut start_col = end_col;
            while start_col > 0
                && (chars[start_col - 1].is_alphanumeric() || chars[start_col - 1] == '_')
            {
                start_col -= 1;
            }
            editor.replace_range(
                Pos::new(popup.row, start_col),
                Pos::new(popup.row, end_col),
                &insert_text,
            );
            self.after_editor_edit(config);
        }
        self.window.request_redraw();
    }

    fn editor_cursor_screen_pos(&self) -> Option<(f32, f32)> {
        let Some(IdeTab::Editor { editor, .. }) = self.tabs.get(self.active_tab) else {
            return None;
        };
        let metrics = self.renderer.cell_metrics();
        let scale = self.renderer.scale_factor() as f32;
        let pad = ui::px(10.0, scale);
        let gutter_w = (editor.gutter_digits() as f32 * metrics.width).ceil() + ui::px(12.0, scale);
        let body = self.layout.center_body;
        let text_x = body.x + pad + gutter_w;
        let text_y = body.y + pad;
        let vis_rows = ((body.height - pad * 2.0) / metrics.height)
            .floor()
            .max(1.0) as usize;
        let vis_cols = ((body.width - pad * 2.0 - gutter_w) / metrics.width)
            .floor()
            .max(1.0) as usize;
        let cur = editor.cursor_in_viewport(vis_rows, vis_cols)?;
        Some((
            text_x + cur.col as f32 * metrics.width,
            text_y + (cur.row + 1) as f32 * metrics.height,
        ))
    }

    fn open_send_selection_to_agent(&mut self, config: &Config) {
        let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(self.active_tab) else {
            return;
        };
        let root = self.active_cwd();
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let (start_line, end_line, snippet) = if let Some((s, e)) = editor.selection_range() {
            let text = editor.selected_text().unwrap_or_default();
            let trimmed: String = text.chars().take(1200).collect();
            (
                Some(s.row as u32 + 1),
                Some(e.row as u32 + 1),
                Some(trimmed),
            )
        } else {
            let line = editor
                .lines
                .get(editor.cursor_row)
                .cloned()
                .unwrap_or_default();
            (Some(editor.cursor_row as u32 + 1), None, Some(line))
        };
        self.ide.diff_comment = Some(DiffCommentPopover {
            file_path: rel,
            line_number: start_line,
            end_line,
            snippet,
            draft: String::new(),
        });
        self.relayout(config);
        self.window.request_redraw();
    }

    fn toggle_split_editor(&mut self, config: &Config) {
        if self.split_editor_tab.is_some() {
            self.split_editor_tab = None;
            self.focus_split_editor = false;
            self.split_editor_cache = None;
        } else {
            // Prefer another open editor tab; otherwise split the current editor side-by-side.
            let other = self.tabs.iter().enumerate().find_map(|(i, t)| {
                (i != self.active_tab && matches!(t, IdeTab::Editor { .. })).then_some(i)
            });
            let target = other.or_else(|| {
                matches!(self.tabs.get(self.active_tab), Some(IdeTab::Editor { .. }))
                    .then_some(self.active_tab)
            });
            if let Some(idx) = target {
                self.split_editor_tab = Some(idx);
                self.split_agent = false;
                self.focus_split_agent = false;
            }
        }
        self.save_ide_session();
        self.relayout(config);
        self.window.request_redraw();
    }

    fn toggle_word_wrap(&mut self, config: &Config) {
        self.word_wrap = !self.word_wrap;
        for tab in &mut self.tabs {
            if let IdeTab::Editor { editor, .. } = tab {
                editor.word_wrap = self.word_wrap;
                if self.word_wrap {
                    editor.scroll_col = 0;
                }
            }
        }
        self.editor_cache = None;
        self.split_editor_cache = None;
        self.ide.set_notice(
            if self.word_wrap {
                "Word wrap enabled"
            } else {
                "Word wrap disabled"
            },
            false,
        );
        self.save_ide_session();
        self.relayout(config);
        self.window.request_redraw();
    }

    fn save_ide_session(&mut self) {
        self.ide_session.left_width_logical = Some(self.left_width_logical);
        self.ide_session.right_width_logical = Some(self.right_width_logical);
        self.ide_session.right_panel_open = Some(self.ide.right_panel_open);
        self.ide_session.set_right_tab(self.ide.right_tab);
        self.ide_session.word_wrap = Some(self.word_wrap);
        self.ide_session.follow_agent = Some(self.follow_agent);

        let root = self.active_cwd();
        let mut saved_tabs = Vec::new();
        for tab in &self.tabs {
            match tab {
                IdeTab::Editor {
                    path,
                    editor,
                    view_mode,
                    ..
                } => {
                    saved_tabs.push(SavedIdeTab {
                        path: path.clone(),
                        cursor_row: editor.cursor_row,
                        cursor_col: editor.cursor_col,
                        scroll_row: editor.scroll_row,
                        scroll_col: editor.scroll_col,
                        view_mode: view_mode.as_session_str().to_owned(),
                    });
                }
                IdeTab::Image { path, .. }
                | IdeTab::LargeFile { path, .. }
                | IdeTab::Hex { path, .. } => {
                    saved_tabs.push(SavedIdeTab {
                        path: path.clone(),
                        cursor_row: 0,
                        cursor_col: 0,
                        scroll_row: 0,
                        scroll_col: 0,
                        view_mode: "viewer".to_owned(),
                    });
                }
                _ => {}
            }
        }
        let active_path = self
            .tabs
            .get(self.active_tab)
            .and_then(IdeTab::file_path)
            .map(Path::to_path_buf);
        let split_path = self
            .split_editor_tab
            .and_then(|idx| self.tabs.get(idx))
            .and_then(IdeTab::file_path)
            .map(Path::to_path_buf);
        self.ide_session.set_workspace(
            &root,
            SavedWorkspaceSession {
                tabs: saved_tabs,
                active_path,
                split_path,
                split_agent: self.split_agent,
            },
        );
        let snapshot = self.ide_session.clone();
        let _ = std::thread::Builder::new()
            .name("ide-session-save".into())
            .spawn(move || {
                let _ = snapshot.save();
            });
    }

    fn restore_workspace_session(&mut self, config: &Config) {
        let root = self.active_cwd();
        let Some(ws) = self.ide_session.workspace(&root).cloned() else {
            return;
        };
        for saved in ws.tabs {
            if !saved.path.is_file() {
                continue;
            }
            self.open_editor_at(
                saved.path.clone(),
                Some(saved.cursor_row),
                Some(saved.cursor_col),
                config,
            );
            if let Some(IdeTab::Editor {
                editor, view_mode, ..
            }) = self
                .tabs
                .iter_mut()
                .find(|t| matches!(t, IdeTab::Editor { path: p, .. } if *p == saved.path))
            {
                editor.scroll_row = saved.scroll_row.min(editor.lines.len().saturating_sub(1));
                editor.scroll_col = saved.scroll_col;
                *view_mode = EditorViewMode::from_session_str(&saved.view_mode);
            }
        }
        if let Some(active) = ws.active_path
            && let Some(idx) = self
                .tabs
                .iter()
                .position(|t| t.file_path() == Some(active.as_path()))
        {
            self.active_tab = idx;
        }
        if let Some(split) = ws.split_path
            && let Some(idx) = self
                .tabs
                .iter()
                .position(|t| t.file_path() == Some(split.as_path()))
        {
            self.split_editor_tab = Some(idx);
        }
        self.split_agent = ws.split_agent;
    }

    fn sync_watcher_targets(&self) {
        let Some(watcher) = &self.watcher else {
            return;
        };
        let root = self.active_cwd();
        let expanded: Vec<PathBuf> = self.explorer.expanded().iter().cloned().collect();
        let open_files: Vec<PathBuf> = self
            .tabs
            .iter()
            .filter_map(|t| t.file_path().map(Path::to_path_buf))
            .collect();
        watcher.update_targets(root, expanded, open_files);
    }

    fn request_goto_definition(&mut self, row: usize, col: usize, allow_trailing_cursor: bool) {
        let Some(IdeTab::Editor { path, .. }) = self.tabs.get(self.active_tab) else {
            return;
        };
        let origin_path = path.clone();
        let root = self.active_cwd();
        self.definition_req_id = self.definition_req_id.wrapping_add(1);
        let request_id = self.definition_req_id;
        if self
            .lsp
            .request_definition(&root, &origin_path, row, col, request_id)
        {
            return;
        }
        self.request_builtin_goto_definition(row, col, allow_trailing_cursor);
    }

    fn request_builtin_goto_definition(
        &mut self,
        row: usize,
        col: usize,
        allow_trailing_cursor: bool,
    ) {
        let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(self.active_tab) else {
            return;
        };
        let Some(lang) = ide_symbols::Language::from_path(path) else {
            return;
        };
        let origin_path = path.clone();
        let lines = editor.lines.clone();
        let root = self.active_cwd();
        let workspace_files = if self.workspace_files_root == root {
            self.workspace_files.clone()
        } else {
            Vec::new()
        };
        let mut open_buffers = HashMap::new();
        for tab in &self.tabs {
            if let IdeTab::Editor {
                path: tab_path,
                editor: tab_editor,
                ..
            } = tab
                && ide_symbols::Language::from_path(tab_path) == Some(lang)
            {
                open_buffers.insert(tab_path.clone(), tab_editor.lines.clone());
            }
        }

        self.definition_req_id = self.definition_req_id.wrapping_add(1);
        let request_id = self.definition_req_id;
        let proxy = self.proxy.clone();
        let req = ResolveRequest {
            root,
            path: origin_path.clone(),
            row,
            col,
            allow_trailing_cursor,
            lines,
            workspace_files,
            open_buffers,
        };
        let _ = std::thread::Builder::new()
            .name("ide-goto-definition".into())
            .spawn(move || {
                let (symbol, result) = ide_symbols::resolve_definition(&req);
                let _ = proxy.send_event(UserEvent::IdeDefinitionResolved {
                    request_id,
                    symbol,
                    origin_path,
                    origin_row: row,
                    origin_col: col,
                    result,
                });
            });
    }

    fn submit_definition_picker(&mut self, config: &Config) {
        let Some(picker) = self.definition_picker.take() else {
            return;
        };
        if let Some(target) = picker.candidates.get(picker.selected) {
            self.push_nav_origin(picker.origin);
            self.open_editor_at(
                target.path.clone(),
                Some(target.row),
                Some(target.col),
                config,
            );
        } else {
            self.relayout(config);
            self.window.request_redraw();
        }
    }

    fn update_hovered_symbol(&mut self) -> bool {
        let next = if !self.has_any_modal()
            && self.goto_modifier()
            && !self.editor_dragging
            && self.panel_drag.is_none()
            && self
                .layout
                .center_body
                .contains(self.cursor.x as f32, self.cursor.y as f32)
            && let Some((row, col)) =
                self.editor_exact_cell_at(self.cursor.x as f32, self.cursor.y as f32)
            && let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(self.active_tab)
        {
            ide_symbols::hover_symbol_at(path, &editor.lines, row, col)
        } else {
            None
        };
        if next != self.hovered_symbol {
            self.hovered_symbol = next;
            true
        } else {
            false
        }
    }

    fn has_any_modal(&self) -> bool {
        self.ide.has_modal_open()
            || self.quick_open.open
            || self.close_confirm.is_some()
            || self.create_path.is_some()
            || self.rename_path.is_some()
            || self.delete_confirm.is_some()
            || self.definition_picker.is_some()
            || self.outline_modal.is_some()
            || self.rename_symbol.is_some()
    }

    fn request_workspace_index(&mut self, root: PathBuf) {
        self.workspace_index_gen = self.workspace_index_gen.wrapping_add(1);
        let generation = self.workspace_index_gen;
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new()
            .name("ide-workspace-index".into())
            .spawn(move || {
                let files = ide_search::index_workspace_files(&root);
                let _ = proxy.send_event(UserEvent::IdeWorkspaceIndexed {
                    root,
                    generation,
                    files,
                });
            });
    }

    fn request_git_status(&mut self, root: PathBuf) {
        self.git_status_gen = self.git_status_gen.wrapping_add(1);
        let generation = self.git_status_gen;
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new()
            .name("ide-git-status".into())
            .spawn(move || {
                let Ok(repo_root) = crate::git::repository_root(&root) else {
                    return;
                };
                let Ok(snapshot) = crate::git::status::load(&repo_root) else {
                    return;
                };
                let mut map: HashMap<PathBuf, crate::git::status::ChangeKind> = HashMap::new();
                for entry in snapshot.entries {
                    map.entry(repo_root.join(entry.path)).or_insert(entry.kind);
                }
                let _ = proxy.send_event(UserEvent::IdeGitStatusLoaded {
                    root,
                    generation,
                    statuses: map.into_iter().collect(),
                });
            });
    }

    fn project_search_options(&self) -> SearchOptions {
        SearchOptions {
            case_sensitive: self.project_search_case,
            whole_word: self.project_search_whole_word,
            regex: self.project_search_regex,
            file_filter: self.project_search_glob.clone(),
        }
    }

    fn run_project_search(&mut self) {
        let query = self.project_search_query.trim().to_owned();
        self.project_search_gen = self.project_search_gen.wrapping_add(1);
        let generation = self.project_search_gen;
        self.project_search_error = None;
        if query.is_empty() {
            self.project_search_loading = false;
            self.project_search_results.clear();
            self.project_search_scroll = 0;
            return;
        }
        self.project_search_loading = true;
        let root = self.active_cwd();
        let opts = self.project_search_options();
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new()
            .name("ide-project-search".into())
            .spawn(move || {
                let result = ide_search::search_project_opts(&root, &query, &opts, 250);
                let _ = proxy.send_event(UserEvent::IdeProjectSearchLoaded {
                    root,
                    generation,
                    query,
                    result,
                });
            });
    }

    fn run_project_replace(&mut self) {
        let query = self.project_search_query.trim().to_owned();
        if query.is_empty() {
            self.ide
                .set_notice("Enter a search query before replacing in project", true);
            return;
        }
        let replacement = self.project_search_replace.clone();
        let root = self.active_cwd();
        let opts = self.project_search_options();
        let proxy = self.proxy.clone();
        self.ide.set_notice("Replacing across project…", false);
        let _ = std::thread::Builder::new()
            .name("ide-project-replace".into())
            .spawn(move || {
                let result = ide_search::replace_in_project(&root, &query, &replacement, &opts);
                let _ = proxy.send_event(UserEvent::IdeProjectReplaceFinished { root, result });
            });
    }

    fn sync_open_editors_with_disk(&mut self, config: &Config) {
        let mut reloaded_notice: Option<String> = None;
        let mut highlight_reqs: Vec<IdeHighlightRequest> = Vec::new();
        let mut changed = false;

        for tab in &mut self.tabs {
            if let IdeTab::Editor {
                path,
                editor,
                external_conflict,
                ..
            } = tab
                && editor.disk_changed()
            {
                if !editor.dirty {
                    if editor.reload_from_disk().is_ok() {
                        editor.word_wrap = self.word_wrap;
                        *external_conflict = false;
                        changed = true;
                        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                        reloaded_notice = Some(format!("Reloaded {name} (updated on disk)"));
                        if editor_byte_len(editor) <= IDE_HIGHLIGHT_LIMIT {
                            highlight_reqs.push(IdeHighlightRequest {
                                path: path.clone(),
                                revision: editor.revision,
                                lines: editor.lines.clone(),
                                theme: config.theme,
                            });
                        }
                    }
                } else if !*external_conflict {
                    *external_conflict = true;
                    changed = true;
                }
            }
        }

        for req in highlight_reqs {
            self.send_highlight_request(req);
        }
        if let Some(msg) = reloaded_notice {
            self.ide.set_notice(msg, false);
        }
        if changed {
            self.editor_cache = None;
            self.split_editor_cache = None;
            self.md_preview_cache = None;
            self.csv_preview_cache = None;
            self.json_preview_cache = None;
            self.recompute_file_find(false);
            self.relayout(config);
            self.window.request_redraw();
        }
    }

    fn recompute_file_find(&mut self, jump_to_nearest: bool) {
        self.file_find.regex_error = None;
        if !self.file_find.open || self.file_find.query.is_empty() {
            self.file_find.matches.clear();
            self.file_find.current = 0;
            return;
        }
        let Some(IdeTab::Editor { editor, .. }) = self.tabs.get(self.active_tab) else {
            self.file_find.matches.clear();
            self.file_find.current = 0;
            return;
        };
        let opts = self.file_find.options();
        match ide_search::find_in_lines_opts(&editor.lines, &self.file_find.query, &opts) {
            Ok(matches) => self.file_find.matches = matches,
            Err(err) => {
                self.file_find.regex_error = Some(err);
                self.file_find.matches.clear();
                self.file_find.current = 0;
                return;
            }
        }
        if self.file_find.matches.is_empty() {
            self.file_find.current = 0;
            return;
        }
        if jump_to_nearest {
            let cur = (editor.cursor_row, editor.cursor_col);
            self.file_find.current = self
                .file_find
                .matches
                .iter()
                .position(|m| (m.row, m.col_start) >= cur)
                .unwrap_or(0);
            self.jump_to_current_find_match();
        } else if self.file_find.current >= self.file_find.matches.len() {
            self.file_find.current = 0;
        }
    }

    fn jump_to_current_find_match(&mut self) {
        let Some(m) = self.file_find.matches.get(self.file_find.current).cloned() else {
            return;
        };
        if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab) {
            editor.set_cursor(m.row, m.col_start);
            self.center_editor_on_row(m.row);
        }
    }

    fn step_file_find(&mut self, forward: bool) {
        let len = self.file_find.matches.len();
        if len == 0 {
            return;
        }
        self.file_find.current = if forward {
            (self.file_find.current + 1) % len
        } else {
            (self.file_find.current + len - 1) % len
        };
        self.jump_to_current_find_match();
        self.window.request_redraw();
    }

    fn replace_current_match(&mut self, config: &Config) {
        if !self.file_find.open || self.file_find.query.is_empty() {
            return;
        }
        if self.file_find.matches.is_empty() {
            self.recompute_file_find(false);
        }
        let Some(m) = self.file_find.matches.get(self.file_find.current).cloned() else {
            return;
        };
        let replacement = self.file_find.replace_query.clone();
        let new_end =
            if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab) {
                editor.replace_range(
                    Pos::new(m.row, m.col_start),
                    Pos::new(m.row, m.col_end),
                    &replacement,
                )
            } else {
                return;
            };
        self.after_editor_edit(config);
        if !self.file_find.matches.is_empty() {
            let after = (new_end.row, new_end.col);
            self.file_find.current = self
                .file_find
                .matches
                .iter()
                .position(|hit| (hit.row, hit.col_start) >= after)
                .unwrap_or(0);
            self.jump_to_current_find_match();
            self.window.request_redraw();
        }
    }

    fn replace_all_matches(&mut self, config: &Config) {
        if !self.file_find.open || self.file_find.query.is_empty() {
            return;
        }
        let query = self.file_find.query.clone();
        let replacement = self.file_find.replace_query.clone();
        let opts = self.file_find.options();
        let result = if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab)
        {
            editor.replace_all_with_options(&query, &replacement, &opts)
        } else {
            Ok(0)
        };
        match result {
            Ok(count) if count > 0 => {
                self.after_editor_edit(config);
                self.ide.set_notice(
                    format!(
                        "Replaced {count} occurrence{}",
                        if count == 1 { "" } else { "s" }
                    ),
                    false,
                );
                self.window.request_redraw();
            }
            Ok(_) => {}
            Err(err) => {
                self.file_find.regex_error = Some(err.clone());
                self.ide.set_notice(err, true);
                self.window.request_redraw();
            }
        }
    }

    fn center_editor_on_row(&mut self, row: usize) {
        let metrics = self.renderer.cell_metrics();
        let scale = self.renderer.scale_factor() as f32;
        let pad = ui::px(10.0, scale);
        let vis_rows = ((self.layout.center_body.height - pad * 2.0) / metrics.height)
            .floor()
            .max(1.0) as usize;
        if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab) {
            let max_scroll = editor.lines.len().saturating_sub(vis_rows);
            editor.scroll_row = row.saturating_sub(vis_rows / 3).min(max_scroll);
        }
        self.ensure_editor_cursor_visible();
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
        let vis = self.ide.last_layout.right_file_rows.len().max(1);
        let max_scroll = self.explorer.rows.len().saturating_sub(vis);
        self.ide.files_scroll = self.ide.files_scroll.min(max_scroll);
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
            WindowEvent::Occluded(true) => {
                self.renderer.release_idle_caches();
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
                    let cleared = self.hovered_symbol.take().is_some()
                        | self.hovered_term_link.take().is_some();
                    if cleared {
                        self.window.request_redraw();
                    }
                } else {
                    self.window.request_user_attention(None);
                    self.sync_open_editors_with_disk(config);
                    let root = self.explorer.root.clone();
                    self.request_git_status(root);
                }
                self.sync_terminal_focus();
            }
            WindowEvent::CursorLeft { .. } => {
                if self.hovered_symbol.take().is_some() | self.hovered_term_link.take().is_some() {
                    self.set_cursor_icon(CursorIcon::Default);
                    self.window.request_redraw();
                }
            }
            WindowEvent::HoveredFile(_) => {
                if !self.file_drop_hover {
                    self.file_drop_hover = true;
                    self.window.request_redraw();
                }
            }
            WindowEvent::HoveredFileCancelled => {
                if self.file_drop_hover {
                    self.file_drop_hover = false;
                    self.window.request_redraw();
                }
            }
            WindowEvent::DroppedFile(path) => {
                self.file_drop_hover = false;
                self.handle_dropped_file(path, config);
                self.window.request_redraw();
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
                let sym_changed = self.update_hovered_symbol();
                let link_changed = self.update_hovered_term_link();
                if sym_changed || link_changed {
                    let x = self.cursor.x as f32;
                    let y = self.cursor.y as f32;
                    let target = self.compute_hover(x, y);
                    if self.hovered_term_link.is_some()
                        || (target == HoverTarget::EditorText && self.hovered_symbol.is_some())
                    {
                        self.set_cursor_icon(CursorIcon::Pointer);
                    } else if target == HoverTarget::EditorText {
                        self.set_cursor_icon(CursorIcon::Text);
                    } else {
                        self.set_cursor_icon(CursorIcon::Default);
                    }
                    self.window.request_redraw();
                }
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
                if self.quick_open.open {
                    for ch in text.chars().filter(|c| !c.is_control()) {
                        self.quick_open.query.push(ch);
                    }
                    self.quick_open.selected = 0;
                    self.window.request_redraw();
                } else if let Some(modal) = &mut self.create_path {
                    for ch in text.chars().filter(|c| !c.is_control()) {
                        modal.input.push(ch);
                    }
                    self.window.request_redraw();
                } else if let Some(modal) = &mut self.rename_path {
                    for ch in text.chars().filter(|c| !c.is_control()) {
                        modal.input.push(ch);
                    }
                    self.window.request_redraw();
                } else if self.file_find.open && self.file_find.focused {
                    let target = match self.file_find.focus_field {
                        FindField::Find => &mut self.file_find.query,
                        FindField::Replace => &mut self.file_find.replace_query,
                    };
                    for ch in text.chars().filter(|c| !c.is_control()) {
                        target.push(ch);
                    }
                    if self.file_find.focus_field == FindField::Find {
                        self.recompute_file_find(true);
                    }
                    self.window.request_redraw();
                } else if self.project_search_focused
                    && self.ide.right_panel_open
                    && self.ide.right_tab == IdeRightTab::Search
                {
                    for ch in text.chars().filter(|c| !c.is_control()) {
                        self.project_search_query.push(ch);
                    }
                    self.window.request_redraw();
                } else if !self.has_any_modal() {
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
        if self.has_any_modal() || self.file_menu.is_some() {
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
        if self.layout.breadcrumb_open_file.width > 1.0
            && self.layout.breadcrumb_open_file.contains(x, y)
        {
            return HoverTarget::BreadcrumbOpenFile;
        }
        if self.layout.breadcrumb_diff_mode.width > 1.0
            && self.layout.breadcrumb_diff_mode.contains(x, y)
        {
            return HoverTarget::BreadcrumbOpenFile;
        }
        if let Some(fb) = self.layout.find_bar
            && fb.contains(x, y)
        {
            for (i, r) in [
                self.layout.find_replace_toggle,
                self.layout.find_case,
                self.layout.find_prev,
                self.layout.find_next,
                self.layout.find_close,
                self.layout.btn_replace,
                self.layout.btn_replace_all,
            ]
            .iter()
            .enumerate()
            {
                if r.width > 1.0 && r.contains(x, y) {
                    return HoverTarget::FindControl(i as u8);
                }
            }
            if self.layout.find_input.contains(x, y)
                || (self.layout.replace_input.width > 1.0
                    && self.layout.replace_input.contains(x, y))
            {
                return HoverTarget::EditorText;
            }
            return HoverTarget::None;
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
                il.right_btn_new_file,
                il.right_btn_new_folder,
                il.right_btn_refresh_files,
                il.right_search_case,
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
            if il.right_search_input.width > 1.0 && il.right_search_input.contains(x, y) {
                return HoverTarget::EditorText;
            }
            for hit in &il.right_file_rows {
                if hit.rect.contains(x, y) {
                    return HoverTarget::RightFile(hit.index);
                }
            }
            for hit in &self.layout.search_result_hits {
                if hit.rect.contains(x, y) {
                    return HoverTarget::RightSearchResult(hit.index);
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

        if let Some(drag_idx) = self.dragging_tab
            && self.layout.tab_strip.contains(x, y)
        {
            if let Some(target_idx) = self
                .layout
                .tab_hits
                .iter()
                .find(|h| h.rect.contains(x, y))
                .map(|h| h.index)
                && target_idx != drag_idx
                && drag_idx < self.tabs.len()
                && target_idx < self.tabs.len()
            {
                let moved = self.tabs.remove(drag_idx);
                self.tabs.insert(target_idx, moved);
                if self.active_tab == drag_idx {
                    self.active_tab = target_idx;
                } else if drag_idx < self.active_tab && target_idx >= self.active_tab {
                    self.active_tab -= 1;
                } else if drag_idx > self.active_tab && target_idx <= self.active_tab {
                    self.active_tab += 1;
                }
                self.dragging_tab = Some(target_idx);
                self.editor_cache = None;
                self.split_editor_cache = None;
                self.relayout(config);
                self.window.request_redraw();
            }
            return;
        }

        if let Some((last_x, last_y)) = self.image_dragging {
            let dx = x - last_x;
            let dy = y - last_y;
            self.image_dragging = Some((x, y));
            if let Some(IdeTab::Image { viewer, .. }) = self.tabs.get_mut(self.active_tab) {
                viewer.fit_to_window = false;
                viewer.pan_x += dx;
                viewer.pan_y += dy;
                self.window.request_redraw();
            }
            return;
        }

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

        let symbol_changed = self.update_hovered_symbol();
        let link_changed = self.update_hovered_term_link();
        let next_hover = self.compute_hover(x, y);
        let icon = match next_hover {
            HoverTarget::LeftDivider | HoverTarget::RightDivider => CursorIcon::ColResize,
            HoverTarget::EditorText if self.hovered_symbol.is_some() => CursorIcon::Pointer,
            HoverTarget::EditorText => CursorIcon::Text,
            HoverTarget::None if self.hovered_term_link.is_some() => CursorIcon::Pointer,
            HoverTarget::None => CursorIcon::Default,
            HoverTarget::Modal => CursorIcon::Default,
            _ => CursorIcon::Pointer,
        };
        self.set_cursor_icon(icon);

        // Only redraw when hover target actually changes (or inside open modals for button hover).
        if symbol_changed
            || link_changed
            || next_hover != self.hover
            || next_hover == HoverTarget::Modal
        {
            self.hover = next_hover;
            self.window.request_redraw();
        }
    }

    fn update_hovered_term_link(&mut self) -> bool {
        let mut hovered = None;
        let x = self.cursor.x as f32;
        let y = self.cursor.y as f32;
        let detect_files = self.goto_modifier();
        if !self.has_any_modal()
            && let Some((pane_id, _)) = self.terminal_at(x, y)
            && let Some((point, _)) = self.point_for_terminal(pane_id, x, y)
            && let Some((link, range)) = self.link_in_terminal(pane_id, point, detect_files)
        {
            hovered = Some(IdeLinkHover {
                pane: pane_id,
                link,
                range,
            });
        }
        if self.hovered_term_link != hovered {
            self.hovered_term_link = hovered;
            true
        } else {
            false
        }
    }

    fn link_in_terminal(
        &mut self,
        pane_id: PaneId,
        point: Point,
        detect_files: bool,
    ) -> Option<(TerminalLink, std::ops::RangeInclusive<Point>)> {
        let cwd = self
            .terminals
            .get(&pane_id)
            .map(|t| t.cwd.clone())
            .unwrap_or_else(|| self.active_cwd());
        let distro = self.shell_profile.wsl_distro_name().map(ToOwned::to_owned);
        let term = self.terminals.get(&pane_id)?;
        term.terminal.link_at_with_context(
            point,
            Some(&cwd),
            distro.as_deref(),
            detect_files,
            Some(&mut self.link_stat_cache),
        )
    }

    fn handle_dropped_file(&mut self, path: PathBuf, config: &Config) {
        let x = self.cursor.x as f32;
        let y = self.cursor.y as f32;
        if let Some((pane_id, is_split)) = self.terminal_at(x, y) {
            self.focus_split_agent = is_split;
            let formatted = format_dropped_path(&path, &self.shell_profile);
            self.paste_text_to_terminal(pane_id, formatted);
            return;
        }
        if self.layout.center_body.contains(x, y)
            && matches!(self.tabs.get(self.active_tab), Some(IdeTab::Editor { .. }))
            && path.is_file()
        {
            self.open_editor_at(path, None, None, config);
            return;
        }
        if let Some(pane_id) = self.focused_terminal_pane() {
            let formatted = format_dropped_path(&path, &self.shell_profile);
            self.paste_text_to_terminal(pane_id, formatted);
        } else if path.is_file() {
            self.open_editor_at(path, None, None, config);
        }
    }

    fn paste_text_to_terminal(&mut self, pane_id: PaneId, text: String) {
        let text = if text.contains("\x1b[201~") {
            text.replace("\x1b[201~", "")
        } else {
            text
        };
        if text.is_empty() {
            return;
        }
        if let Some(term) = self.terminals.get(&pane_id) {
            let bytes = input::encode_paste(text, term.terminal.mode());
            term.session.write(&bytes);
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
        self.tabs.get(self.active_tab).and_then(IdeTab::file_path)
    }

    fn send_highlight_request(&mut self, request: IdeHighlightRequest) {
        if self.highlight_tx.is_none() {
            self.highlight_tx = highlight::spawn_ide_worker(self.proxy.clone());
        }
        if let Some(tx) = &self.highlight_tx {
            let _ = tx.send(request);
        }
    }

    fn request_editor_highlight(&mut self, path: &Path, editor: &Editor, theme: Theme) {
        if editor_byte_len(editor) > IDE_HIGHLIGHT_LIMIT {
            return;
        }
        self.send_highlight_request(IdeHighlightRequest {
            path: path.to_path_buf(),
            revision: editor.revision,
            lines: editor.lines.clone(),
            theme,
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
        let shell_integration = self.shell_integration;
        let cwd_buf = cwd.to_path_buf();
        let cmd_owned = initial_command.map(ToOwned::to_owned);
        let prompt_owned = initial_prompt.map(ToOwned::to_owned);

        let _ = std::thread::Builder::new()
            .name(format!("ide-pty-spawn-{}", pane_id.0))
            .spawn(move || {
                let result = Session::spawn(
                    pane_id,
                    rows,
                    cols,
                    proxy.clone(),
                    &profile,
                    &cwd_buf,
                    shell_integration,
                );
                let _ = tx.send(IdeSpawnResult {
                    pane_id,
                    grid,
                    cwd: cwd_buf,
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
        self.open_editor_at(path, None, None, config);
    }

    fn open_editor_at(
        &mut self,
        path: PathBuf,
        line_zero_based: Option<usize>,
        col_zero_based: Option<usize>,
        config: &Config,
    ) {
        self.hovered_symbol = None;
        self.hover_popover = None;
        self.completion_popup = None;
        if let Some(idx) = self
            .tabs
            .iter()
            .position(|tab| tab.file_path() == Some(path.as_path()))
        {
            self.active_tab = idx;
            self.reveal_active_tab = true;
            self.focus_split_agent = false;
            self.focus_split_editor = false;
            self.project_search_focused = false;
            self.sync_open_editors_with_disk(config);
            if let Some(row) = line_zero_based {
                match self.tabs.get_mut(self.active_tab) {
                    Some(IdeTab::Editor { editor, .. }) => {
                        let target_row = row.min(editor.lines.len().saturating_sub(1));
                        let max_col = editor
                            .lines
                            .get(target_row)
                            .map_or(0, |l| l.chars().count());
                        let target_col = col_zero_based.unwrap_or(0).min(max_col);
                        editor.set_cursor(target_row, target_col);
                        self.center_editor_on_row(row);
                    }
                    Some(IdeTab::LargeFile { viewer, .. }) => {
                        viewer.goto_line(row + 1);
                    }
                    _ => {}
                }
            }
            self.recompute_file_find(false);
            self.update_title();
            self.relayout(config);
            self.window.request_redraw();
            return;
        }

        match viewers::classify_file_for_ide(&path) {
            OpenFileKind::Image => match ImageViewerState::open(&path) {
                Ok(viewer) => {
                    self.tabs.push(IdeTab::Image {
                        path,
                        viewer: Box::new(viewer),
                    });
                    self.activate_newest_file_tab(config);
                    return;
                }
                Err(_) => {
                    // Fall through to Hex/Text viewer if image decoding fails.
                }
            },
            OpenFileKind::LargeText => match LargeFileViewer::open(&path) {
                Ok(mut viewer) => {
                    if let Some(row) = line_zero_based {
                        viewer.goto_line(row + 1);
                    }
                    self.tabs.push(IdeTab::LargeFile {
                        path,
                        viewer: Box::new(viewer),
                    });
                    self.activate_newest_file_tab(config);
                    return;
                }
                Err(error) => {
                    self.ide
                        .set_notice(format!("Could not open large file: {error:#}"), true);
                    return;
                }
            },
            OpenFileKind::BinaryHex => match HexViewer::open(&path) {
                Ok(viewer) => {
                    self.tabs.push(IdeTab::Hex {
                        path,
                        viewer: Box::new(viewer),
                    });
                    self.activate_newest_file_tab(config);
                    return;
                }
                Err(error) => {
                    self.ide
                        .set_notice(format!("Could not open binary file: {error:#}"), true);
                    return;
                }
            },
            OpenFileKind::TextEditor => {}
        }

        self.open_file_in_source_editor(path, line_zero_based, col_zero_based, config);
    }

    fn open_file_in_source_editor(
        &mut self,
        path: PathBuf,
        line_zero_based: Option<usize>,
        col_zero_based: Option<usize>,
        config: &Config,
    ) {
        match Editor::open(&path) {
            Ok(mut editor) => {
                if editor.editorconfig.tab_width.is_none()
                    && editor.editorconfig.indent_size.is_none()
                {
                    editor.tab_width = match editor.indent_style {
                        crate::editor::IndentStyle::Spaces(n) => n,
                        crate::editor::IndentStyle::Tabs => config.ide.tab_width,
                    };
                }
                editor.word_wrap = self.word_wrap;
                if let Some(row) = line_zero_based {
                    let target_row = row.min(editor.lines.len().saturating_sub(1));
                    let max_col = editor
                        .lines
                        .get(target_row)
                        .map_or(0, |l| l.chars().count());
                    let target_col = col_zero_based.unwrap_or(0).min(max_col);
                    editor.set_cursor(target_row, target_col);
                }
                self.request_editor_highlight(&path, &editor, config.theme);
                self.request_git_gutter_raw(path.clone(), editor.revision, editor.lines.clone());
                let cwd = self.active_cwd();
                self.lsp
                    .did_open(&cwd, &path, &editor.lines.join("\n"), &config.ide.lsp);

                // Replace an existing Image tab (e.g., SVG Source toggle) in place if present.
                if let Some(idx) = self
                    .tabs
                    .iter()
                    .position(|t| matches!(t, IdeTab::Image { path: p, .. } if p == &path))
                {
                    self.tabs[idx] = IdeTab::Editor {
                        path,
                        editor: Box::new(editor),
                        external_conflict: false,
                        view_mode: EditorViewMode::Source,
                        preview_scroll: 0.0,
                        preview_scroll_col: 0,
                    };
                    self.active_tab = idx;
                } else {
                    self.tabs.push(IdeTab::Editor {
                        path,
                        editor: Box::new(editor),
                        external_conflict: false,
                        view_mode: EditorViewMode::Source,
                        preview_scroll: 0.0,
                        preview_scroll_col: 0,
                    });
                    self.active_tab = self.tabs.len().saturating_sub(1);
                }
                self.reveal_active_tab = true;
                self.focus_split_agent = false;
                self.focus_split_editor = false;
                self.project_search_focused = false;
                self.relayout(config);
                if let Some(row) = line_zero_based {
                    self.center_editor_on_row(row);
                }
                self.recompute_file_find(false);
                self.sync_watcher_targets();
                self.save_ide_session();
                self.update_title();
                self.window.request_redraw();
            }
            Err(error) => {
                // Binary fallback if sniffing missed a late NUL byte.
                if let Ok(viewer) = HexViewer::open(&path) {
                    self.tabs.push(IdeTab::Hex {
                        path,
                        viewer: Box::new(viewer),
                    });
                    self.activate_newest_file_tab(config);
                } else {
                    self.ide
                        .set_notice(format!("Could not open file: {error:#}"), true);
                }
            }
        }
    }

    fn activate_newest_file_tab(&mut self, config: &Config) {
        self.active_tab = self.tabs.len().saturating_sub(1);
        self.reveal_active_tab = true;
        self.focus_split_agent = false;
        self.focus_split_editor = false;
        self.project_search_focused = false;
        self.recompute_file_find(false);
        self.sync_watcher_targets();
        self.save_ide_session();
        self.update_title();
        self.relayout(config);
        self.window.request_redraw();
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
        if let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(index)
            && editor.dirty
        {
            let filename = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_owned();
            self.close_confirm = Some(CloseConfirmModal {
                tab_index: index,
                filename,
            });
            self.relayout(config);
            self.window.request_redraw();
            return;
        }
        self.force_close_tab(index, config);
    }

    fn force_close_tab(&mut self, index: usize, config: &Config) {
        if index >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(index);
        match removed {
            IdeTab::Agent { .. } => {}
            IdeTab::Shell { pane_id, .. } => {
                self.remove_terminal(pane_id);
            }
            IdeTab::Editor { path, .. } => {
                let cwd = self.active_cwd();
                self.lsp.did_close(&cwd, &path);
                self.git_gutters.remove(&path);
            }
            IdeTab::Image { .. } | IdeTab::LargeFile { .. } | IdeTab::Hex { .. } | IdeTab::Diff => {
            }
        }
        if let Some(split_idx) = self.split_editor_tab {
            if split_idx == index {
                self.split_editor_tab = None;
                self.focus_split_editor = false;
            } else if split_idx > index {
                self.split_editor_tab = Some(split_idx - 1);
            }
        }
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len().saturating_sub(1);
        }
        self.reveal_active_tab = true;
        self.editor_cache = None;
        self.split_editor_cache = None;
        self.hover_popover = None;
        self.completion_popup = None;
        self.recompute_file_find(false);
        self.sync_watcher_targets();
        self.save_ide_session();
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
            self.project_search_focused = false;
            self.hovered_symbol = None;
            self.editor_cache = None;
            self.sync_open_editors_with_disk(config);
            self.recompute_file_find(false);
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
        self.file_statuses.clear();
        self.explorer_scan_id = self.explorer_scan_id.wrapping_add(1);
        let scan_id = self.explorer_scan_id;
        let proxy = self.proxy.clone();
        let scan_root = root.clone();
        let _ = std::thread::Builder::new()
            .name("ide-win-explorer".into())
            .spawn(move || {
                let (rows, error) = FileExplorer::scan(&scan_root, &HashSet::new());
                let _ = proxy.send_event(UserEvent::IdeExplorerLoaded {
                    root: scan_root,
                    scan_id,
                    rows,
                    error,
                });
            });
        self.request_workspace_index(root.clone());
        self.request_git_status(root);
    }

    fn refresh_explorer_preserving_expanded(&mut self) {
        let root = self.explorer.root.clone();
        let expanded = self.explorer.expanded().clone();
        self.explorer_scan_id = self.explorer_scan_id.wrapping_add(1);
        let scan_id = self.explorer_scan_id;
        let proxy = self.proxy.clone();
        let scan_root = root.clone();
        let _ = std::thread::Builder::new()
            .name("ide-win-explorer".into())
            .spawn(move || {
                let (rows, error) = FileExplorer::scan(&scan_root, &expanded);
                let _ = proxy.send_event(UserEvent::IdeExplorerLoaded {
                    root: scan_root,
                    scan_id,
                    rows,
                    error,
                });
            });
        self.request_workspace_index(root.clone());
        self.request_git_status(root);
    }

    fn sync_after_path_rename(&mut self, old_path: &Path, new_path: &Path) {
        self.explorer.remap_expanded_prefix(old_path, new_path);
        let mut updated_any = false;
        for tab in &mut self.tabs {
            if let IdeTab::Editor { path, editor, .. } = tab
                && let Some(mapped) =
                    explorer_ops::remap_path_after_rename(path, old_path, new_path)
            {
                *path = mapped.clone();
                editor.path = mapped;
                updated_any = true;
            }
        }
        for loc in self.nav_back.iter_mut().chain(self.nav_forward.iter_mut()) {
            if let Some(mapped) =
                explorer_ops::remap_path_after_rename(&loc.path, old_path, new_path)
            {
                loc.path = mapped;
            }
        }
        if updated_any {
            self.editor_cache = None;
            self.update_title();
        }
    }

    fn sync_after_path_delete(&mut self, deleted_path: &Path, config: &Config) {
        self.explorer.remove_expanded_prefix(deleted_path);
        let is_deleted = |p: &Path| p == deleted_path || p.starts_with(deleted_path);
        self.nav_back.retain(|loc| !is_deleted(&loc.path));
        self.nav_forward.retain(|loc| !is_deleted(&loc.path));
        let mut to_close = Vec::new();
        let mut kept_dirty = false;
        for (idx, tab) in self.tabs.iter().enumerate() {
            if let IdeTab::Editor { path, editor, .. } = tab
                && is_deleted(path)
            {
                if editor.dirty {
                    kept_dirty = true;
                } else {
                    to_close.push(idx);
                }
            }
        }
        for idx in to_close.into_iter().rev() {
            self.force_close_tab(idx, config);
        }
        if kept_dirty {
            self.ide
                .set_notice("Deleted on disk; open unsaved tab kept in editor", false);
        }
    }

    fn file_menu_layout(&self) -> Option<IdeFileMenuLayout> {
        let menu = self.file_menu.as_ref()?;
        let scale = self.renderer.scale_factor() as f32;
        let size = self.window.inner_size();
        let win_w = size.width.max(1) as f32;
        let win_h = size.height.max(1) as f32;
        let width = ui::px(188.0, scale);
        let row_h = ui::px(26.0, scale);
        let pad = ui::px(6.0, scale);
        let entries: &[(FileMenuAction, &'static str, bool)] = &[
            (FileMenuAction::NewFile, "New File…", false),
            (FileMenuAction::NewFolder, "New Folder…", false),
            (FileMenuAction::Rename, "Rename…", false),
            (FileMenuAction::Duplicate, "Duplicate", false),
            (FileMenuAction::CopyPath, "Copy Path", false),
            (
                FileMenuAction::CopyRelativePath,
                "Copy Relative Path",
                false,
            ),
            (FileMenuAction::Delete, "Delete", true),
        ];
        let height = pad * 2.0 + entries.len() as f32 * row_h;
        let margin = ui::px(8.0, scale);
        let x = menu.anchor.0.min((win_w - width - margin).max(margin));
        let y = menu.anchor.1.min((win_h - height - margin).max(margin));
        let rect = Rect::new(x, y, width, height);
        let items = entries
            .iter()
            .enumerate()
            .map(|(i, &(action, label, danger))| {
                (
                    action,
                    label,
                    Rect::new(
                        x + pad,
                        y + pad + i as f32 * row_h,
                        width - pad * 2.0,
                        row_h,
                    ),
                    danger,
                )
            })
            .collect();
        Some(IdeFileMenuLayout { rect, items })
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
            place_right(54.0)
        } else {
            Rect::new(0.0, 0.0, 0.0, 0.0)
        };
        let btn_split_editor = place_right(54.0);
        let btn_follow = place_right(58.0);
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

        let is_editor_or_viewer = matches!(
            self.tabs.get(self.active_tab),
            Some(
                IdeTab::Editor { .. }
                    | IdeTab::Image { .. }
                    | IdeTab::LargeFile { .. }
                    | IdeTab::Hex { .. }
                    | IdeTab::Diff
            )
        );
        let has_split_agent = self.split_agent && is_editor_or_viewer && has_agent;
        let has_split_editor = !has_split_agent
            && self
                .split_editor_tab
                .is_some_and(|idx| matches!(self.tabs.get(idx), Some(IdeTab::Editor { .. })))
            && matches!(self.tabs.get(self.active_tab), Some(IdeTab::Editor { .. }));

        let (center_primary, center_split_editor, center_split_agent) =
            if has_split_agent && center.width > ui::px(520.0, scale) {
                let divider_w = ui::px(2.0, scale);
                let left_w = ((center.width - divider_w) * 0.55).round();
                let right_w = (center.width - divider_w - left_w).max(1.0);
                (
                    Rect::new(center.x, center.y, left_w, center.height),
                    None,
                    Some(Rect::new(
                        center.x + left_w + divider_w,
                        center.y,
                        right_w,
                        center.height,
                    )),
                )
            } else if has_split_editor && center.width > ui::px(520.0, scale) {
                let divider_w = ui::px(2.0, scale);
                let left_w = ((center.width - divider_w) * 0.5).round();
                let right_w = (center.width - divider_w - left_w).max(1.0);
                (
                    Rect::new(center.x, center.y, left_w, center.height),
                    Some(Rect::new(
                        center.x + left_w + divider_w,
                        center.y,
                        right_w,
                        center.height,
                    )),
                    None,
                )
            } else {
                (center, None, None)
            };

        let is_editor = matches!(self.tabs.get(self.active_tab), Some(IdeTab::Editor { .. }));
        let is_diff = matches!(self.tabs.get(self.active_tab), Some(IdeTab::Diff));
        let (
            breadcrumb,
            breadcrumb_save,
            breadcrumb_view_mode,
            breadcrumb_ask_agent,
            breadcrumb_format,
            breadcrumb_wrap,
            breadcrumb_open_file,
            breadcrumb_diff_mode,
            after_bc_rect,
        ) = if is_editor_or_viewer {
            let bc_h = ui::px(BREADCRUMB_HEIGHT, scale);
            let bc = Rect::new(
                center_primary.x,
                center_primary.y,
                center_primary.width,
                bc_h,
            );
            let save_h = ui::px(20.0, scale);
            let btn_y = bc.y + ((bc_h - save_h) / 2.0).max(0.0);
            let mut brx = bc.right() - ui::px(10.0, scale);
            let bgap = ui::px(5.0, scale);

            let show_save = matches!(
                self.tabs.get(self.active_tab),
                Some(IdeTab::Editor { editor, .. }) if editor.dirty
            );
            let save_rect = if show_save {
                let w = ui::px(48.0, scale);
                brx -= w;
                let r = Rect::new(brx, btn_y, w, save_h);
                brx -= bgap;
                r
            } else {
                Rect::default()
            };

            let (bc_view_mode, bc_ask_agent, bc_format, bc_wrap) = if is_editor {
                let has_preview = self
                    .tabs
                    .get(self.active_tab)
                    .and_then(IdeTab::file_path)
                    .and_then(viewers::structured_preview_for)
                    .is_some();
                let vm = if has_preview {
                    let w = ui::px(58.0, scale);
                    brx -= w;
                    let r = Rect::new(brx, btn_y, w, save_h);
                    brx -= bgap;
                    r
                } else {
                    Rect::default()
                };
                let ask = if has_agent {
                    let w = ui::px(74.0, scale);
                    brx -= w;
                    let r = Rect::new(brx, btn_y, w, save_h);
                    brx -= bgap;
                    r
                } else {
                    Rect::default()
                };
                let fmt_w = ui::px(52.0, scale);
                brx -= fmt_w;
                let fmt = Rect::new(brx, btn_y, fmt_w, save_h);
                brx -= bgap;
                let wrap_w = ui::px(46.0, scale);
                brx -= wrap_w;
                let wrap = Rect::new(brx, btn_y, wrap_w, save_h);
                (vm, ask, fmt, wrap)
            } else {
                (
                    Rect::default(),
                    Rect::default(),
                    Rect::default(),
                    Rect::default(),
                )
            };

            let show_open_file = is_diff
                && self
                    .diff_detail
                    .as_ref()
                    .and_then(|d| d.files.get(self.diff_file_index))
                    .is_some();
            let open_w = ui::px(76.0, scale);
            let open_rect = if show_open_file {
                Rect::new(
                    bc.right() - open_w - ui::px(10.0, scale),
                    btn_y,
                    open_w,
                    save_h,
                )
            } else {
                Rect::default()
            };
            let diff_mode_w = ui::px(64.0, scale);
            let diff_mode_rect = if show_open_file {
                Rect::new(
                    (open_rect.x - diff_mode_w - ui::px(6.0, scale)).max(bc.x),
                    open_rect.y,
                    diff_mode_w,
                    save_h,
                )
            } else {
                Rect::default()
            };
            let body = Rect::new(
                center_primary.x,
                bc.bottom(),
                center_primary.width,
                (center_primary.height - bc_h).max(1.0),
            );
            (
                Some(bc),
                save_rect,
                bc_view_mode,
                bc_ask_agent,
                bc_format,
                bc_wrap,
                open_rect,
                diff_mode_rect,
                body,
            )
        } else {
            (
                None,
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                center_primary,
            )
        };

        let (
            find_bar,
            find_replace_toggle,
            find_input,
            find_case,
            find_whole_word,
            find_regex,
            find_prev,
            find_next,
            find_close,
            replace_input,
            btn_replace,
            btn_replace_all,
            after_find_rect,
        ) = if is_editor && self.file_find.open {
            let row_h = ui::px(22.0, scale);
            let fpad = ui::px(8.0, scale);
            let fgap = ui::px(4.0, scale);
            let vpad = ui::px(5.0, scale);
            let fb_h = if self.file_find.replace_open {
                vpad * 2.0 + row_h * 2.0 + ui::px(6.0, scale)
            } else {
                vpad * 2.0 + row_h
            };
            let fb = Rect::new(after_bc_rect.x, after_bc_rect.y, after_bc_rect.width, fb_h);
            let fy = fb.y + vpad;
            let toggle_w = ui::px(20.0, scale);
            let f_toggle = Rect::new(fb.x + fpad, fy, toggle_w, row_h);
            let mut frx = fb.right() - fpad;
            let close_w = ui::px(22.0, scale);
            frx -= close_w;
            let f_close = Rect::new(frx, fy, close_w, row_h);
            frx -= fgap + close_w;
            let f_next = Rect::new(frx, fy, close_w, row_h);
            frx -= fgap + close_w;
            let f_prev = Rect::new(frx, fy, close_w, row_h);
            let opt_w = ui::px(26.0, scale);
            frx -= fgap + opt_w;
            let f_regex = Rect::new(frx, fy, opt_w, row_h);
            frx -= fgap + opt_w;
            let f_word = Rect::new(frx, fy, opt_w, row_h);
            frx -= fgap + opt_w;
            let f_case = Rect::new(frx, fy, opt_w, row_h);
            let count_reserve = ui::px(64.0, scale);
            let in_x = f_toggle.right() + fgap;
            let in_w = (f_case.x - count_reserve - fgap - in_x)
                .clamp(ui::px(70.0, scale), ui::px(300.0, scale));
            let f_in = Rect::new(in_x, fy, in_w, row_h);

            let (r_in, r_btn, r_all) = if self.file_find.replace_open {
                let ry = fy + row_h + ui::px(6.0, scale);
                let r_in = Rect::new(in_x, ry, in_w, row_h);
                let bw = ui::px(64.0, scale);
                let baw = ui::px(42.0, scale);
                let r_btn = Rect::new(r_in.right() + ui::px(8.0, scale), ry, bw, row_h);
                let r_all = Rect::new(r_btn.right() + fgap, ry, baw, row_h);
                (r_in, r_btn, r_all)
            } else {
                (Rect::default(), Rect::default(), Rect::default())
            };

            let body = Rect::new(
                after_bc_rect.x,
                fb.bottom(),
                after_bc_rect.width,
                (after_bc_rect.height - fb_h).max(1.0),
            );
            (
                Some(fb),
                f_toggle,
                f_in,
                f_case,
                f_word,
                f_regex,
                f_prev,
                f_next,
                f_close,
                r_in,
                r_btn,
                r_all,
                body,
            )
        } else {
            (
                None,
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                after_bc_rect,
            )
        };

        let has_conflict = matches!(
            self.tabs.get(self.active_tab),
            Some(IdeTab::Editor {
                external_conflict: true,
                ..
            })
        );
        let center_body = if has_conflict {
            let bh = ui::px(28.0, scale);
            Rect::new(
                after_find_rect.x,
                after_find_rect.y + bh,
                after_find_rect.width,
                (after_find_rect.height - bh).max(1.0),
            )
        } else {
            after_find_rect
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
                        (body.width - ui::px(18.0, scale)).max(1.0),
                        row_h,
                    ),
                });
                cy += row_h + ui::px(2.0, scale);
            }
        }

        let mut search_result_hits = Vec::new();
        if self.ide.right_tab == IdeRightTab::Search && !self.project_search_results.is_empty() {
            let body = self.ide.last_layout.right_body;
            let row_h = ui::px(42.0, scale);
            let mut sy = body.y + ui::px(6.0, scale);
            for (idx, _) in self
                .project_search_results
                .iter()
                .enumerate()
                .skip(self.project_search_scroll)
            {
                if sy + row_h > body.bottom() - ui::px(6.0, scale) {
                    break;
                }
                search_result_hits.push(SearchResultHit {
                    index: idx,
                    rect: Rect::new(
                        body.x + ui::px(6.0, scale),
                        sy,
                        (body.width - ui::px(18.0, scale)).max(1.0),
                        row_h,
                    ),
                });
                sy += row_h + ui::px(3.0, scale);
            }
        }

        // Overlay modal geometry for Quick Open, Unsaved Close Confirm, or New File/Folder.
        let mut overlay_card = Rect::default();
        let mut overlay_rows = Vec::new();
        let mut overlay_btn_primary = Rect::default();
        let mut overlay_btn_secondary = Rect::default();
        let mut overlay_btn_cancel = Rect::default();
        if self.quick_open.open || self.outline_modal.is_some() {
            let card_w = ui::px(560.0, scale).min((width - ui::px(40.0, scale)).max(260.0));
            let row_h = ui::px(30.0, scale);
            let visible_rows = 10usize;
            let card_h = (ui::px(78.0, scale) + visible_rows as f32 * row_h)
                .min((height - ui::px(80.0, scale)).max(200.0));
            overlay_card = Rect::new(
                (width - card_w) / 2.0,
                ui::px(64.0, scale).min((height - card_h) / 2.0).max(16.0),
                card_w,
                card_h,
            );
            let mut ry = overlay_card.y + ui::px(56.0, scale);
            for _ in 0..visible_rows {
                if ry + row_h > overlay_card.bottom() - ui::px(10.0, scale) {
                    break;
                }
                overlay_rows.push(Rect::new(
                    overlay_card.x + ui::px(10.0, scale),
                    ry,
                    (overlay_card.width - ui::px(20.0, scale)).max(1.0),
                    row_h - ui::px(2.0, scale),
                ));
                ry += row_h;
            }
        } else if let Some(picker) = &self.definition_picker {
            let card_w = ui::px(640.0, scale).min((width - ui::px(40.0, scale)).max(300.0));
            let row_h = ui::px(44.0, scale);
            let visible_rows = picker.candidates.len().clamp(1, 8);
            let header_h = ui::px(44.0, scale);
            let card_h = (header_h + ui::px(14.0, scale) + visible_rows as f32 * row_h)
                .min((height - ui::px(80.0, scale)).max(180.0));
            overlay_card = Rect::new(
                (width - card_w) / 2.0,
                ui::px(72.0, scale).min((height - card_h) / 2.0).max(16.0),
                card_w,
                card_h,
            );
            let mut ry = overlay_card.y + header_h;
            for _ in 0..visible_rows {
                if ry + row_h > overlay_card.bottom() - ui::px(8.0, scale) {
                    break;
                }
                overlay_rows.push(Rect::new(
                    overlay_card.x + ui::px(10.0, scale),
                    ry,
                    (overlay_card.width - ui::px(20.0, scale)).max(1.0),
                    row_h - ui::px(3.0, scale),
                ));
                ry += row_h;
            }
        } else if self.close_confirm.is_some() {
            let card_w = ui::px(420.0, scale).min((width - ui::px(40.0, scale)).max(260.0));
            let card_h = ui::px(156.0, scale);
            overlay_card = Rect::new(
                (width - card_w) / 2.0,
                (height - card_h) / 2.0,
                card_w,
                card_h,
            );
            let bpad = ui::px(16.0, scale);
            let bgap = ui::px(8.0, scale);
            let bw = ui::px(104.0, scale);
            let bh_m = ui::px(30.0, scale);
            let by_m = overlay_card.bottom() - bh_m - bpad;
            overlay_btn_primary = Rect::new(overlay_card.right() - bpad - bw, by_m, bw, bh_m);
            overlay_btn_secondary = Rect::new(
                overlay_btn_primary.x - bgap - ui::px(84.0, scale),
                by_m,
                ui::px(84.0, scale),
                bh_m,
            );
            overlay_btn_cancel = Rect::new(
                overlay_btn_secondary.x - bgap - ui::px(76.0, scale),
                by_m,
                ui::px(76.0, scale),
                bh_m,
            );
        } else if self.create_path.is_some()
            || self.rename_path.is_some()
            || self.delete_confirm.is_some()
            || self.rename_symbol.is_some()
        {
            let card_w = ui::px(440.0, scale).min((width - ui::px(40.0, scale)).max(260.0));
            let card_h = ui::px(156.0, scale);
            overlay_card = Rect::new(
                (width - card_w) / 2.0,
                (height - card_h) / 2.0,
                card_w,
                card_h,
            );
            let bpad = ui::px(16.0, scale);
            let bgap = ui::px(8.0, scale);
            let bw = ui::px(96.0, scale);
            let bh_m = ui::px(30.0, scale);
            let by_m = overlay_card.bottom() - bh_m - bpad;
            overlay_btn_primary = Rect::new(overlay_card.right() - bpad - bw, by_m, bw, bh_m);
            overlay_btn_cancel = Rect::new(
                overlay_btn_primary.x - bgap - ui::px(76.0, scale),
                by_m,
                ui::px(76.0, scale),
                bh_m,
            );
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

        let footer_chip_h = ui::px(18.0, scale);
        let footer_chip_y = footer.y + ((footer.height - footer_chip_h) * 0.5).max(0.0);
        let mut frx = footer.right() - ui::px(10.0, scale);
        let (footer_eol_chip, footer_wrap_chip, footer_lsp_chip) = if is_editor {
            let eol_w = ui::px(42.0, scale);
            frx -= eol_w;
            let eol_r = Rect::new(frx, footer_chip_y, eol_w, footer_chip_h);
            frx -= ui::px(6.0, scale);
            let wrap_w = ui::px(48.0, scale);
            frx -= wrap_w;
            let wrap_r = Rect::new(frx, footer_chip_y, wrap_w, footer_chip_h);
            frx -= ui::px(6.0, scale);
            let lsp_w = ui::px(110.0, scale);
            frx -= lsp_w;
            let lsp_r = Rect::new(frx, footer_chip_y, lsp_w, footer_chip_h);
            (eol_r, wrap_r, lsp_r)
        } else {
            (Rect::default(), Rect::default(), Rect::default())
        };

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
            btn_split_editor,
            btn_follow,
            btn_yes,
            btn_enter,
            btn_ctrl_c,
            btn_panel,
            sidebar,
            center,
            breadcrumb,
            breadcrumb_save,
            breadcrumb_view_mode,
            breadcrumb_ask_agent,
            breadcrumb_format,
            breadcrumb_wrap,
            breadcrumb_open_file,
            breadcrumb_diff_mode,
            find_bar,
            find_replace_toggle,
            find_input,
            find_case,
            find_whole_word,
            find_regex,
            find_prev,
            find_next,
            find_close,
            replace_input,
            btn_replace,
            btn_replace_all,
            conflict_banner: ConflictBannerLayout::default(),
            image_toolbar: ImageToolbarLayout::default(),
            json_bar: JsonBarLayout::default(),
            center_body,
            center_split_editor,
            center_split_agent,
            center_term_content,
            split_term_content,
            right_panel,
            change_rows,
            search_result_hits,
            overlay_card,
            overlay_rows,
            overlay_btn_primary,
            overlay_btn_secondary,
            overlay_btn_cancel,
            completion_card: Rect::default(),
            completion_rows: Vec::new(),
            footer,
            footer_eol_chip,
            footer_wrap_chip,
            footer_lsp_chip,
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
        if self.modifiers.shift_key() || !self.window_focused || self.has_any_modal() {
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
        let next = if self.window_focused && !self.has_any_modal() {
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

    fn focused_editor_tab_index(&self) -> Option<usize> {
        if self.focus_split_agent {
            return None;
        }
        let idx = if self.focus_split_editor && self.layout.center_split_editor.is_some() {
            self.split_editor_tab.unwrap_or(self.active_tab)
        } else {
            self.active_tab
        };
        matches!(self.tabs.get(idx), Some(IdeTab::Editor { .. })).then_some(idx)
    }

    fn active_editor_area(&self) -> Rect {
        let body = self.layout.center_body;
        if let Some(IdeTab::Editor {
            path,
            view_mode: EditorViewMode::SplitPreview,
            ..
        }) = self.tabs.get(self.active_tab)
            && viewers::structured_preview_for(path).is_some()
        {
            let half = (body.width * 0.5).round();
            Rect::new(body.x, body.y, half.max(1.0), body.height)
        } else {
            body
        }
    }

    fn editor_cell_in_rect(
        &self,
        tab_idx: usize,
        area: Rect,
        x: f32,
        y: f32,
    ) -> Option<(usize, usize)> {
        let Some(IdeTab::Editor { editor, .. }) = self.tabs.get(tab_idx) else {
            return None;
        };
        let metrics = self.renderer.cell_metrics();
        let scale = self.renderer.scale_factor() as f32;
        let pad = ui::px(10.0, scale);
        let digits = editor.gutter_digits();
        let gutter_w = (digits as f32 * metrics.width).ceil() + ui::px(12.0, scale);
        let text_x = area.x + pad + gutter_w;
        let text_y = area.y + pad;
        let text_cols = ((area.width - pad * 2.0 - gutter_w) / metrics.width)
            .floor()
            .max(1.0) as usize;
        let rel_row = ((y - text_y).max(0.0) / metrics.height).floor() as usize;
        let rel_col = ((x - text_x).max(0.0) / metrics.width).floor() as usize;
        Some(editor.viewport_cell_to_pos(rel_row, rel_col, text_cols))
    }

    fn editor_gutter_row_at(&self, x: f32, y: f32) -> Option<usize> {
        let Some(IdeTab::Editor { editor, .. }) = self.tabs.get(self.active_tab) else {
            return None;
        };
        let area = self.active_editor_area();
        let metrics = self.renderer.cell_metrics();
        let scale = self.renderer.scale_factor() as f32;
        let pad = ui::px(10.0, scale);
        let digits = editor.gutter_digits();
        let gutter_w = (digits as f32 * metrics.width).ceil();
        let gutter_right = area.x + pad + gutter_w + ui::px(8.0, scale);
        if x > gutter_right || y < area.y + pad {
            return None;
        }
        let text_cols = ((area.width - pad * 2.0 - gutter_w - ui::px(12.0, scale)) / metrics.width)
            .floor()
            .max(1.0) as usize;
        let rel_row = ((y - (area.y + pad)) / metrics.height).floor() as usize;
        let vis = editor.visible_visual_rows(rel_row + 1, text_cols);
        vis.get(rel_row).map(|vr| vr.logical_row)
    }

    fn editor_cell_at(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let area = self.active_editor_area();
        self.editor_cell_in_rect(self.active_tab, area, x, y)
    }

    fn editor_exact_cell_at(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let Some(IdeTab::Editor { editor, .. }) = self.tabs.get(self.active_tab) else {
            return None;
        };
        let area = self.active_editor_area();
        let metrics = self.renderer.cell_metrics();
        let scale = self.renderer.scale_factor() as f32;
        let pad = ui::px(10.0, scale);
        let digits = editor.gutter_digits();
        let gutter_w = (digits as f32 * metrics.width).ceil() + ui::px(12.0, scale);
        let text_x = area.x + pad + gutter_w;
        let text_y = area.y + pad;
        if x < text_x || y < text_y {
            return None;
        }
        let text_cols = ((area.width - pad * 2.0 - gutter_w) / metrics.width)
            .floor()
            .max(1.0) as usize;
        let rel_row = ((y - text_y) / metrics.height).floor() as usize;
        let rel_col = ((x - text_x) / metrics.width).floor() as usize;
        editor.viewport_cell_to_exact_pos(rel_row, rel_col, text_cols)
    }

    fn save_active_editor(&mut self, config: &Config) {
        if config.ide.format_on_save
            && matches!(self.tabs.get(self.active_tab), Some(IdeTab::Editor { .. }))
        {
            self.request_format_active(true, config);
            return;
        }
        self.save_active_editor_direct(config);
    }

    fn save_active_editor_direct(&mut self, config: &Config) {
        let saved_info = if let Some(IdeTab::Editor {
            path,
            editor,
            external_conflict,
            ..
        }) = self.tabs.get_mut(self.active_tab)
        {
            match editor.save() {
                Ok(()) => {
                    *external_conflict = false;
                    self.ide.set_notice("Saved file", false);
                    Some((path.clone(), editor.revision, editor.lines.clone()))
                }
                Err(err) => {
                    self.ide.set_notice(format!("Save failed: {err:#}"), true);
                    None
                }
            }
        } else {
            None
        };
        if let Some((path, rev, lines)) = saved_info {
            let root = self.active_cwd();
            self.lsp.did_save(&root, &path, &lines.join("\n"));
            self.request_git_gutter_raw(path, rev, lines);
            self.request_git_status(root);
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
                self.dragging_tab = None;
                self.image_dragging = None;
                if self.panel_drag.take().is_some() {
                    self.window.request_redraw();
                }
            }
            return;
        }

        if button != MouseButton::Left {
            if self.file_menu.is_some() {
                self.file_menu = None;
                self.window.request_redraw();
            }
            if !self.has_any_modal() {
                if button == MouseButton::Right
                    && self.ide.right_panel_open
                    && self.ide.right_tab == IdeRightTab::Files
                    && self.layout.right_panel.is_some_and(|rp| rp.contains(x, y))
                {
                    for hit in &self.ide.last_layout.right_file_rows {
                        if hit.rect.contains(x, y)
                            && let Some(row) = self.explorer.rows.get(hit.index)
                        {
                            self.file_menu = Some(IdeFileMenu {
                                path: row.path.clone(),
                                is_dir: row.is_dir,
                                anchor: (x, y),
                            });
                            self.window.request_redraw();
                            return;
                        }
                    }
                }
                if button == MouseButton::Back {
                    self.navigate_back(config);
                    return;
                }
                if button == MouseButton::Forward {
                    self.navigate_forward(config);
                    return;
                }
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

        if self.hover_popover.take().is_some() {
            self.window.request_redraw();
        }

        if let Some(layout) = self.file_menu_layout() {
            let clicked = layout
                .items
                .iter()
                .find(|(_, _, rect, _)| rect.contains(x, y))
                .map(|(action, _, _, _)| *action);
            let menu = self.file_menu.take();
            if let (Some(action), Some(menu)) = (clicked, menu) {
                self.execute_file_menu_action(action, menu, config);
            } else {
                self.window.request_redraw();
            }
            return;
        }

        if let Some(popup) = &mut self.completion_popup {
            if self.layout.completion_card.contains(x, y) {
                let rows = self.layout.completion_rows.clone();
                let scroll = popup.selected.saturating_sub(rows.len().saturating_sub(1));
                for (slot, rect) in rows.into_iter().enumerate() {
                    if rect.contains(x, y) {
                        let idx = scroll + slot;
                        if idx < popup.items.len() {
                            popup.selected = idx;
                            self.accept_completion(config);
                        }
                        return;
                    }
                }
                return;
            }
            self.completion_popup = None;
            self.window.request_redraw();
        }

        if self.outline_modal.is_some() {
            if !self.layout.overlay_card.contains(x, y) {
                self.outline_modal = None;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            let rows = self.layout.overlay_rows.clone();
            if let Some(modal) = &mut self.outline_modal {
                let filtered = modal.filtered_indices();
                let scroll = modal.selected.saturating_sub(rows.len().saturating_sub(1));
                for (slot, rect) in rows.into_iter().enumerate() {
                    if rect.contains(x, y) && scroll + slot < filtered.len() {
                        modal.selected = scroll + slot;
                        self.submit_outline_modal(config);
                        return;
                    }
                }
            }
            return;
        }

        if self.rename_symbol.is_some() {
            if !self.layout.overlay_card.contains(x, y)
                || self.layout.overlay_btn_cancel.contains(x, y)
            {
                self.rename_symbol = None;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.layout.overlay_btn_primary.contains(x, y) {
                self.submit_rename_symbol_modal(config);
                return;
            }
            return;
        }

        if self.quick_open.open {
            if !self.layout.overlay_card.contains(x, y) {
                self.quick_open.open = false;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            for (idx, rect) in self.layout.overlay_rows.clone().into_iter().enumerate() {
                if rect.contains(x, y) {
                    self.quick_open.selected = idx;
                    self.submit_quick_open(config);
                    return;
                }
            }
            return;
        }

        if self.definition_picker.is_some() {
            if !self.layout.overlay_card.contains(x, y) {
                self.definition_picker = None;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            for (vis_idx, rect) in self.layout.overlay_rows.clone().into_iter().enumerate() {
                if rect.contains(x, y) {
                    if let Some(picker) = &mut self.definition_picker {
                        let candidate_idx = picker.scroll + vis_idx;
                        if candidate_idx < picker.candidates.len() {
                            picker.selected = candidate_idx;
                            self.submit_definition_picker(config);
                        }
                    }
                    return;
                }
            }
            return;
        }

        if let Some(confirm) = self.close_confirm.clone() {
            if !self.layout.overlay_card.contains(x, y)
                || self.layout.overlay_btn_cancel.contains(x, y)
            {
                self.close_confirm = None;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.layout.overlay_btn_primary.contains(x, y) {
                self.save_and_close_tab(confirm.tab_index, config);
                return;
            }
            if self.layout.overlay_btn_secondary.contains(x, y) {
                self.close_confirm = None;
                self.force_close_tab(confirm.tab_index, config);
                return;
            }
            return;
        }

        if self.create_path.is_some() {
            if !self.layout.overlay_card.contains(x, y)
                || self.layout.overlay_btn_cancel.contains(x, y)
            {
                self.create_path = None;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.layout.overlay_btn_primary.contains(x, y) {
                self.submit_create_path(config);
                return;
            }
            return;
        }

        if self.rename_path.is_some() {
            if !self.layout.overlay_card.contains(x, y)
                || self.layout.overlay_btn_cancel.contains(x, y)
            {
                self.rename_path = None;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.layout.overlay_btn_primary.contains(x, y) {
                self.submit_rename_path(config);
                return;
            }
            return;
        }

        if self.delete_confirm.is_some() {
            if !self.layout.overlay_card.contains(x, y)
                || self.layout.overlay_btn_cancel.contains(x, y)
            {
                self.delete_confirm = None;
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.layout.overlay_btn_primary.contains(x, y) {
                self.confirm_delete_path(config);
                return;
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
                if self.split_agent {
                    self.split_editor_tab = None;
                    self.focus_split_editor = false;
                }
                self.save_ide_session();
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.layout.btn_split_editor.width > 1.0
                && self.layout.btn_split_editor.contains(x, y)
            {
                self.toggle_split_editor(config);
                return;
            }
            if self.layout.btn_follow.width > 1.0 && self.layout.btn_follow.contains(x, y) {
                self.follow_agent = !self.follow_agent;
                self.ide.set_notice(
                    if self.follow_agent {
                        "Follow Agent enabled (auto-opens agent edits)"
                    } else {
                        "Follow Agent disabled"
                    },
                    false,
                );
                self.save_ide_session();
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
                self.save_ide_session();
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
                    self.dragging_tab = Some(hit.index);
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

        if self.layout.breadcrumb_view_mode.width > 1.0
            && self.layout.breadcrumb_view_mode.contains(x, y)
        {
            if let Some(IdeTab::Editor {
                path,
                view_mode,
                preview_scroll,
                preview_scroll_col,
                ..
            }) = self.tabs.get_mut(self.active_tab)
            {
                let supports_split = matches!(
                    viewers::structured_preview_for(path),
                    Some(StructuredPreviewKind::Markdown)
                );
                *view_mode = view_mode.next(supports_split);
                *preview_scroll = 0.0;
                *preview_scroll_col = 0;
            }
            self.editor_cache = None;
            self.save_ide_session();
            self.relayout(config);
            self.window.request_redraw();
            return;
        }

        if self.layout.breadcrumb_ask_agent.width > 1.0
            && self.layout.breadcrumb_ask_agent.contains(x, y)
        {
            self.open_send_selection_to_agent(config);
            return;
        }

        if self.layout.breadcrumb_format.width > 1.0 && self.layout.breadcrumb_format.contains(x, y)
        {
            self.request_format_active(false, config);
            return;
        }

        if self.layout.breadcrumb_wrap.width > 1.0 && self.layout.breadcrumb_wrap.contains(x, y) {
            self.toggle_word_wrap(config);
            return;
        }

        if self.layout.breadcrumb_diff_mode.width > 1.0
            && self.layout.breadcrumb_diff_mode.contains(x, y)
        {
            self.diff_mode = self.diff_mode.toggle();
            self.diff_scroll_row = 0;
            self.diff_scroll_col = 0;
            self.diff_cache = None;
            self.window.request_redraw();
            return;
        }

        if self.layout.breadcrumb_open_file.width > 1.0
            && self.layout.breadcrumb_open_file.contains(x, y)
        {
            if let Some(rel) = self
                .diff_detail
                .as_ref()
                .and_then(|d| d.files.get(self.diff_file_index))
                .map(|f| f.path.clone())
            {
                let full = self.active_cwd().join(rel);
                self.open_editor_tab(full, config);
            }
            return;
        }

        if let Some(fb) = self.layout.find_bar
            && fb.contains(x, y)
        {
            self.project_search_focused = false;
            if self.layout.find_replace_toggle.contains(x, y) {
                self.file_find.replace_open = !self.file_find.replace_open;
                if !self.file_find.replace_open {
                    self.file_find.focus_field = FindField::Find;
                }
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.layout.find_close.contains(x, y) {
                self.file_find.open = false;
                self.file_find.focused = false;
                self.file_find.matches.clear();
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.layout.find_case.contains(x, y) {
                self.file_find.case_sensitive = !self.file_find.case_sensitive;
                self.recompute_file_find(true);
                self.window.request_redraw();
                return;
            }
            if self.layout.find_whole_word.width > 1.0 && self.layout.find_whole_word.contains(x, y)
            {
                self.file_find.whole_word = !self.file_find.whole_word;
                self.recompute_file_find(true);
                self.window.request_redraw();
                return;
            }
            if self.layout.find_regex.width > 1.0 && self.layout.find_regex.contains(x, y) {
                self.file_find.regex = !self.file_find.regex;
                self.recompute_file_find(true);
                self.window.request_redraw();
                return;
            }
            if self.layout.find_prev.contains(x, y) {
                self.step_file_find(false);
                return;
            }
            if self.layout.find_next.contains(x, y) {
                self.step_file_find(true);
                return;
            }
            if self.layout.btn_replace.width > 1.0 && self.layout.btn_replace.contains(x, y) {
                self.replace_current_match(config);
                return;
            }
            if self.layout.btn_replace_all.width > 1.0 && self.layout.btn_replace_all.contains(x, y)
            {
                self.replace_all_matches(config);
                return;
            }
            if self.layout.find_input.contains(x, y) {
                self.file_find.focused = true;
                self.file_find.focus_field = FindField::Find;
                self.window.request_redraw();
            } else if self.layout.replace_input.width > 1.0
                && self.layout.replace_input.contains(x, y)
            {
                self.file_find.focused = true;
                self.file_find.focus_field = FindField::Replace;
                self.window.request_redraw();
            }
            return;
        }

        if let Some(rp) = self.layout.right_panel
            && rp.contains(x, y)
        {
            self.file_find.focused = false;
            if self.ide.right_tab == IdeRightTab::Search {
                let hits = self.layout.search_result_hits.clone();
                for hit in hits {
                    if hit.rect.contains(x, y) {
                        if let Some(m) = self.project_search_results.get(hit.index).cloned() {
                            self.open_editor_at(
                                m.path,
                                Some(m.line.saturating_sub(1)),
                                Some(m.col.saturating_sub(1)),
                                config,
                            );
                        }
                        return;
                    }
                }
            }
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
            self.file_find.focused = false;
            self.project_search_focused = false;
            let action = ide_mode::handle_click(&mut self.ide, x, y);
            self.execute_action(action, config);
            self.window.request_redraw();
            return;
        }

        if let Some((pane_id, is_split)) = self.terminal_at(x, y) {
            self.file_find.focused = false;
            self.project_search_focused = false;
            self.focus_split_agent = is_split;
            self.sync_terminal_focus();
            if button == MouseButton::Left
                && self.goto_modifier()
                && let Some((point, _)) = self.point_for_terminal(pane_id, x, y)
                && let Some((link, _)) = self.link_in_terminal(pane_id, point, true)
            {
                match link {
                    TerminalLink::Url(uri) => {
                        menu::open_url(&uri);
                    }
                    TerminalLink::File { path, line, col } => {
                        self.focus_split_agent = false;
                        self.open_editor_at(
                            path,
                            line.map(|l| l.saturating_sub(1)),
                            col.map(|c| c.saturating_sub(1)),
                            config,
                        );
                    }
                }
                self.window.request_redraw();
                return;
            }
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
                }
                self.last_term_click = Some((now, point, pane_id));
                self.selecting_term = Some(pane_id);
            }
            self.window.request_redraw();
            return;
        }

        // External modification conflict banner buttons
        if self.layout.conflict_banner.bar.width > 1.0
            && self.layout.conflict_banner.bar.contains(x, y)
        {
            if self.layout.conflict_banner.btn_reload.contains(x, y) {
                let mut reloaded_info = None;
                if let Some(IdeTab::Editor {
                    path,
                    editor,
                    external_conflict,
                    ..
                }) = self.tabs.get_mut(self.active_tab)
                {
                    match editor.reload_from_disk() {
                        Ok(()) => {
                            *external_conflict = false;
                            reloaded_info =
                                Some((path.clone(), editor.revision, editor.lines.clone()));
                        }
                        Err(err) => {
                            self.ide.set_notice(format!("Reload failed: {err:#}"), true);
                        }
                    }
                }
                if let Some((path, rev, lines)) = reloaded_info {
                    let text = lines.join("\n");
                    if text.len() <= IDE_HIGHLIGHT_LIMIT {
                        self.send_highlight_request(IdeHighlightRequest {
                            path: path.clone(),
                            revision: rev,
                            lines: lines.clone(),
                            theme: config.theme,
                        });
                    }
                    self.request_git_gutter_raw(path.clone(), rev, lines);
                    let root = self.active_cwd();
                    self.lsp.did_change(&root, &path, &text, &config.ide.lsp);
                    self.editor_cache = None;
                    self.split_editor_cache = None;
                    self.ide.set_notice("Reloaded file from disk", false);
                }
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if self.layout.conflict_banner.btn_keep.contains(x, y) {
                if let Some(IdeTab::Editor {
                    external_conflict, ..
                }) = self.tabs.get_mut(self.active_tab)
                {
                    *external_conflict = false;
                }
                self.ide
                    .set_notice("Kept local edits — save to overwrite disk", false);
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            return;
        }

        // Footer interactive chips (EOL toggle, Wrap toggle, LSP status/retry)
        if self.layout.footer.contains(x, y) {
            if self.layout.footer_eol_chip.width > 1.0 && self.layout.footer_eol_chip.contains(x, y)
            {
                let mut new_eol = None;
                if let Some(idx) = self.focused_editor_tab_index()
                    && let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(idx)
                {
                    editor.toggle_line_ending();
                    new_eol = Some(editor.line_ending.label());
                }
                if let Some(lbl) = new_eol {
                    self.ide
                        .set_notice(format!("Line endings set to {lbl}"), false);
                    self.after_editor_edit(config);
                }
                return;
            }
            if self.layout.footer_wrap_chip.width > 1.0
                && self.layout.footer_wrap_chip.contains(x, y)
            {
                self.toggle_word_wrap(config);
                return;
            }
            if self.layout.footer_lsp_chip.width > 1.0 && self.layout.footer_lsp_chip.contains(x, y)
            {
                if let Some(idx) = self.focused_editor_tab_index()
                    && let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(idx)
                {
                    let root = self.active_cwd();
                    let path = path.clone();
                    if self.lsp.has_client_for(&root, &path) {
                        let diags = self.lsp_diagnostics.get(&path).map(Vec::len).unwrap_or(0);
                        self.ide.set_notice(
                            format!("LSP active — {diags} diagnostic(s) in current file"),
                            false,
                        );
                    } else if config.ide.lsp.enabled {
                        let text = editor.lines.join("\n");
                        self.lsp.reset_unavailable();
                        self.lsp.did_open(&root, &path, &text, &config.ide.lsp);
                        self.ide
                            .set_notice("Re-checking language server for current file…", false);
                    } else {
                        self.ide.set_notice(
                            "LSP disabled — set [ide.lsp] enabled = true in config.toml",
                            false,
                        );
                    }
                    self.window.request_redraw();
                }
                return;
            }
        }

        // Click inside side-by-side split editor pane
        if let Some(split_rect) = self.layout.center_split_editor
            && split_rect.contains(x, y)
            && let Some(split_idx) = self.split_editor_tab
        {
            self.file_find.focused = false;
            self.project_search_focused = false;
            self.focus_split_agent = false;
            self.focus_split_editor = true;
            self.sync_terminal_focus();
            let alt_mc = self.modifiers.alt_key() && !self.goto_modifier();
            let shift = self.modifiers.shift_key();
            if let Some((row, col)) = self.editor_cell_in_rect(split_idx, split_rect, x, y)
                && let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(split_idx)
            {
                if alt_mc {
                    editor.add_cursor_at(row, col);
                } else if shift {
                    editor.extend_selection_to(row, col);
                } else {
                    editor.clear_extra_cursors();
                    editor.set_cursor(row, col);
                }
                self.split_editor_cache = None;
            }
            self.window.request_redraw();
            return;
        }

        if self.layout.center_body.contains(x, y) {
            self.file_find.focused = false;
            self.project_search_focused = false;
            self.focus_split_agent = false;
            self.focus_split_editor = false;
            self.sync_terminal_focus();

            // Image Viewer toolbar & canvas pan drag
            if matches!(self.tabs.get(self.active_tab), Some(IdeTab::Image { .. })) {
                let tb = self.layout.image_toolbar.clone();
                if tb.btn_source.width > 1.0 && tb.btn_source.contains(x, y) {
                    if let Some(IdeTab::Image { path, .. }) = self.tabs.get(self.active_tab) {
                        let p = path.clone();
                        self.open_file_in_source_editor(p, None, None, config);
                    }
                    return;
                }
                if let Some(IdeTab::Image { viewer, .. }) = self.tabs.get_mut(self.active_tab) {
                    if tb.btn_zoom_out.contains(x, y) {
                        viewer.zoom_by(1.0 / 1.25);
                    } else if tb.btn_zoom_reset.contains(x, y) {
                        viewer.reset_zoom();
                    } else if tb.btn_zoom_in.contains(x, y) {
                        viewer.zoom_by(1.25);
                    } else if tb.btn_checker.contains(x, y) {
                        viewer.checkerboard = !viewer.checkerboard;
                    } else if tb.canvas.contains(x, y) {
                        self.image_dragging = Some((x, y));
                    }
                }
                self.window.request_redraw();
                return;
            }

            // Structured preview (JSON Format/Minify bar, Preview-only/SplitPreview hit guard)
            if let Some(IdeTab::Editor {
                path,
                editor,
                view_mode,
                ..
            }) = self.tabs.get(self.active_tab)
                && *view_mode != EditorViewMode::Source
                && let Some(preview_kind) = viewers::structured_preview_for(path)
            {
                if preview_kind == StructuredPreviewKind::Json {
                    if self.layout.json_bar.btn_format.width > 1.0
                        && self.layout.json_bar.btn_format.contains(x, y)
                    {
                        match viewers::JsonInspection::format_pretty(&editor.lines) {
                            Ok(pretty) => {
                                if let Some(IdeTab::Editor { editor, .. }) =
                                    self.tabs.get_mut(self.active_tab)
                                {
                                    editor.replace_entire_text(&pretty);
                                }
                                self.ide.set_notice("Formatted JSON", false);
                                self.after_editor_edit(config);
                            }
                            Err(err) => {
                                self.ide
                                    .set_notice(format!("JSON format error: {err}"), true);
                                self.window.request_redraw();
                            }
                        }
                        return;
                    }
                    if self.layout.json_bar.btn_minify.width > 1.0
                        && self.layout.json_bar.btn_minify.contains(x, y)
                    {
                        match viewers::JsonInspection::format_minify(&editor.lines) {
                            Ok(mini) => {
                                if let Some(IdeTab::Editor { editor, .. }) =
                                    self.tabs.get_mut(self.active_tab)
                                {
                                    editor.replace_entire_text(&mini);
                                }
                                self.ide.set_notice("Minified JSON", false);
                                self.after_editor_edit(config);
                            }
                            Err(err) => {
                                self.ide
                                    .set_notice(format!("JSON minify error: {err}"), true);
                                self.window.request_redraw();
                            }
                        }
                        return;
                    }
                }
                if *view_mode == EditorViewMode::Preview {
                    return;
                }
                if *view_mode == EditorViewMode::SplitPreview {
                    let mid = self.layout.center_body.x + self.layout.center_body.width * 0.5;
                    if x >= mid {
                        return;
                    }
                }
            }

            // Click on a Diff line opens a review comment pre-tagged with `file:line`.
            if matches!(self.tabs.get(self.active_tab), Some(IdeTab::Diff)) {
                let scale = self.renderer.scale_factor() as f32;
                let pad = ui::px(10.0, scale);
                let metrics = self.renderer.cell_metrics();
                let body_rect = Rect::new(
                    self.layout.center_body.x + pad,
                    self.layout.center_body.y + pad,
                    (self.layout.center_body.width - pad * 2.0).max(1.0),
                    (self.layout.center_body.height - pad * 2.0).max(1.0),
                );
                if let Some(file) = self
                    .diff_detail
                    .as_ref()
                    .and_then(|d| d.files.get(self.diff_file_index))
                {
                    let line_number = diff_view::hit_test_line(
                        file,
                        self.diff_mode,
                        body_rect,
                        self.diff_scroll_row,
                        metrics,
                        x,
                        y,
                    );
                    self.ide.diff_comment = Some(DiffCommentPopover {
                        file_path: file.path.clone(),
                        line_number,
                        end_line: None,
                        snippet: None,
                        draft: String::new(),
                    });
                    self.relayout(config);
                    self.window.request_redraw();
                }
                return;
            }

            if let Some(gutter_row) = self.editor_gutter_row_at(x, y) {
                let alt_held = self.modifiers.alt_key();
                let shift_held = self.modifiers.shift_key();
                if alt_held {
                    let path_opt = self
                        .tabs
                        .get(self.active_tab)
                        .and_then(IdeTab::file_path)
                        .map(Path::to_path_buf);
                    if let Some(p) = path_opt
                        && let Some(diff) = self.git_gutters.get(&p).cloned()
                        && let Some(IdeTab::Editor { editor, .. }) =
                            self.tabs.get_mut(self.active_tab)
                        && git_gutter::revert_hunk_at_row(editor, &diff, gutter_row)
                    {
                        self.ide.set_notice("Reverted Git hunk", false);
                        self.after_editor_edit(config);
                        return;
                    }
                }
                if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab) {
                    if editor.fold_end_for_start(gutter_row).is_some()
                        || (shift_held && editor.toggle_fold_at(gutter_row))
                    {
                        if !shift_held {
                            editor.toggle_fold_at(gutter_row);
                        }
                        self.editor_cache = None;
                    } else {
                        editor.select_line(gutter_row);
                    }
                }
                self.window.request_redraw();
                return;
            }

            if self.goto_modifier()
                && let Some((row, col)) = self.editor_exact_cell_at(x, y)
                && let Some(IdeTab::Editor { path, editor, .. }) =
                    self.tabs.get_mut(self.active_tab)
                && ide_symbols::hover_symbol_at(path, &editor.lines, row, col).is_some()
            {
                editor.clear_extra_cursors();
                editor.set_cursor(row, col);
                self.last_editor_click = None;
                self.request_goto_definition(row, col, false);
                self.window.request_redraw();
                return;
            }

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
                let alt = self.modifiers.alt_key() && !self.goto_modifier();
                if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(self.active_tab) {
                    if alt {
                        editor.add_cursor_at(row, col);
                    } else {
                        match clicks {
                            2 => {
                                editor.clear_extra_cursors();
                                editor.select_word_at(row, col);
                            }
                            3 => {
                                editor.clear_extra_cursors();
                                editor.select_line(row);
                            }
                            _ if shift => editor.extend_selection_to(row, col),
                            _ => {
                                editor.clear_extra_cursors();
                                editor.set_cursor(row, col);
                                self.editor_dragging = true;
                            }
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
        if let Some(picker) = &mut self.definition_picker {
            let step: isize = match delta {
                MouseScrollDelta::LineDelta(_, dy) => {
                    if dy > 0.0 {
                        -1
                    } else if dy < 0.0 {
                        1
                    } else {
                        0
                    }
                }
                MouseScrollDelta::PixelDelta(pos) => {
                    if pos.y > 4.0 {
                        -1
                    } else if pos.y < -4.0 {
                        1
                    } else {
                        0
                    }
                }
            };
            if step != 0 {
                let vis = self.layout.overlay_rows.len().max(1);
                let max_scroll = picker.candidates.len().saturating_sub(vis);
                let next = (picker.scroll as isize + step).clamp(0, max_scroll as isize) as usize;
                if next != picker.scroll {
                    picker.scroll = next;
                    self.window.request_redraw();
                }
            }
            return;
        }
        if self.has_any_modal() {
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
                    self.window.request_redraw();
                }
            }
            return;
        }

        let metrics = self.renderer.cell_metrics();
        let scale = (self.renderer.scale_factor() as f32).max(0.5);
        let (dy_rows, dx_cols) = match delta {
            MouseScrollDelta::LineDelta(dx, dy) => {
                if self.modifiers.shift_key() && dx == 0.0 {
                    (0.0, -dy * 4.0)
                } else {
                    (-dy * 3.0, -dx * 4.0)
                }
            }
            MouseScrollDelta::PixelDelta(pos) => {
                let ry = -(pos.y as f32) / metrics.height.max(1.0);
                let rx = -(pos.x as f32) / metrics.width.max(1.0);
                if self.modifiers.shift_key() && rx.abs() < 0.01 {
                    (0.0, ry * 2.0)
                } else {
                    (ry, rx)
                }
            }
        };

        // Side-by-side split editor pane scroll
        if let Some(split_rect) = self.layout.center_split_editor
            && split_rect.contains(x, y)
            && let Some(split_idx) = self.split_editor_tab
        {
            self.editor_scroll_accum_y += dy_rows;
            self.editor_scroll_accum_x += dx_cols;
            let step_y = self.editor_scroll_accum_y.trunc() as isize;
            let step_x = self.editor_scroll_accum_x.trunc() as isize;
            self.editor_scroll_accum_y -= step_y as f32;
            self.editor_scroll_accum_x -= step_x as f32;
            if step_y == 0 && step_x == 0 {
                return;
            }
            let pad = ui::px(10.0, scale);
            let vis_rows = ((split_rect.height - pad * 2.0) / metrics.height)
                .floor()
                .max(1.0) as usize;
            if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(split_idx) {
                let max_r = editor
                    .lines
                    .len()
                    .saturating_sub(vis_rows.min(editor.lines.len()));
                let next_r =
                    (editor.scroll_row as isize + step_y).clamp(0, max_r as isize) as usize;
                let next_c = if editor.word_wrap {
                    0
                } else {
                    (editor.scroll_col as isize + step_x).max(0) as usize
                };
                if next_r != editor.scroll_row || next_c != editor.scroll_col {
                    editor.scroll_row = next_r;
                    editor.scroll_col = next_c;
                    self.split_editor_cache = None;
                    self.window.request_redraw();
                }
            }
            return;
        }

        // Smooth fractional scroll for Center Editor, Viewers & Diff (vertical + horizontal).
        if self.layout.center_body.contains(x, y) {
            // Image viewer: scroll zooms cleanly
            if let Some(IdeTab::Image { viewer, .. }) = self.tabs.get_mut(self.active_tab) {
                if dy_rows.abs() > 0.05 {
                    let factor = if dy_rows < 0.0 { 1.15 } else { 1.0 / 1.15 };
                    viewer.zoom_by(factor);
                    self.window.request_redraw();
                }
                return;
            }

            // Markdown preview / SplitPreview right-half smooth pixel scroll
            let in_preview_pane = match self.tabs.get(self.active_tab) {
                Some(IdeTab::Editor {
                    path, view_mode, ..
                }) if viewers::structured_preview_for(path).is_some() => match view_mode {
                    EditorViewMode::Preview => true,
                    EditorViewMode::SplitPreview => {
                        x >= self.layout.center_body.x + self.layout.center_body.width * 0.5
                    }
                    EditorViewMode::Source => false,
                },
                _ => false,
            };
            if in_preview_pane
                && let Some(IdeTab::Editor {
                    path,
                    preview_scroll,
                    preview_scroll_col,
                    ..
                }) = self.tabs.get_mut(self.active_tab)
            {
                match viewers::structured_preview_for(path) {
                    Some(StructuredPreviewKind::Markdown) => {
                        let delta_px = dy_rows * metrics.height * 1.4;
                        *preview_scroll = (*preview_scroll + delta_px).max(0.0);
                        self.window.request_redraw();
                        return;
                    }
                    Some(StructuredPreviewKind::CsvTable | StructuredPreviewKind::Json) => {
                        self.editor_scroll_accum_y += dy_rows;
                        self.editor_scroll_accum_x += dx_cols;
                        let step_y = self.editor_scroll_accum_y.trunc() as isize;
                        let step_x = self.editor_scroll_accum_x.trunc() as isize;
                        self.editor_scroll_accum_y -= step_y as f32;
                        self.editor_scroll_accum_x -= step_x as f32;
                        if step_y != 0 || step_x != 0 {
                            *preview_scroll = (*preview_scroll + step_y as f32).max(0.0);
                            *preview_scroll_col =
                                (*preview_scroll_col as isize + step_x).max(0) as usize;
                            self.window.request_redraw();
                        }
                        return;
                    }
                    None => {}
                }
            }

            self.editor_scroll_accum_y += dy_rows;
            self.editor_scroll_accum_x += dx_cols;
            let step_y = self.editor_scroll_accum_y.trunc() as isize;
            let step_x = self.editor_scroll_accum_x.trunc() as isize;
            self.editor_scroll_accum_y -= step_y as f32;
            self.editor_scroll_accum_x -= step_x as f32;
            if step_y == 0 && step_x == 0 {
                return;
            }
            let pad = ui::px(10.0, scale);
            let vis_rows = ((self.layout.center_body.height - pad * 2.0) / metrics.height)
                .floor()
                .max(1.0) as usize;
            let mut changed = false;
            match self.tabs.get_mut(self.active_tab) {
                Some(IdeTab::Editor { editor, .. }) => {
                    let max_r = editor
                        .lines
                        .len()
                        .saturating_sub(vis_rows.min(editor.lines.len()));
                    let next_r =
                        (editor.scroll_row as isize + step_y).clamp(0, max_r as isize) as usize;
                    let next_c = if editor.word_wrap {
                        0
                    } else {
                        (editor.scroll_col as isize + step_x).max(0) as usize
                    };
                    if next_r != editor.scroll_row || next_c != editor.scroll_col {
                        editor.scroll_row = next_r;
                        editor.scroll_col = next_c;
                        changed = true;
                    }
                }
                Some(IdeTab::LargeFile { viewer, .. }) => {
                    let max_r = viewer
                        .line_count()
                        .saturating_sub(vis_rows.min(viewer.line_count()));
                    let next_r =
                        (viewer.scroll_row as isize + step_y).clamp(0, max_r as isize) as usize;
                    let next_c = (viewer.scroll_col as isize + step_x).max(0) as usize;
                    if next_r != viewer.scroll_row || next_c != viewer.scroll_col {
                        viewer.scroll_row = next_r;
                        viewer.scroll_col = next_c;
                        changed = true;
                    }
                }
                Some(IdeTab::Hex { viewer, .. }) => {
                    let max_r = viewer
                        .total_rows()
                        .saturating_sub(vis_rows.min(viewer.total_rows()));
                    let next_r =
                        (viewer.scroll_row as isize + step_y).clamp(0, max_r as isize) as usize;
                    if next_r != viewer.scroll_row {
                        viewer.scroll_row = next_r;
                        changed = true;
                    }
                }
                Some(IdeTab::Diff) => {
                    let total = self
                        .diff_detail
                        .as_ref()
                        .and_then(|d| d.files.get(self.diff_file_index))
                        .map(|f| diff_view::total_rows(f, self.diff_mode))
                        .unwrap_or(0);
                    let max_r = total.saturating_sub(vis_rows.min(total));
                    let next_r =
                        (self.diff_scroll_row as isize + step_y).clamp(0, max_r as isize) as usize;
                    let next_c = (self.diff_scroll_col as isize + step_x).max(0) as usize;
                    if next_r != self.diff_scroll_row || next_c != self.diff_scroll_col {
                        self.diff_scroll_row = next_r;
                        self.diff_scroll_col = next_c;
                        changed = true;
                    }
                }
                _ => {}
            }
            if changed {
                self.update_hovered_symbol();
                self.window.request_redraw();
            }
            return;
        }

        // Smooth fractional scroll for Left Sidebar and Right Inspector panels.
        self.ui_scroll_accum += dy_rows;
        let lines = self.ui_scroll_accum.trunc() as isize;
        self.ui_scroll_accum -= lines as f32;
        if lines == 0 {
            return;
        }

        if self.layout.sidebar.contains(x, y) {
            self.ensure_live_states();
            let total = self.ide.filtered_tasks(&self.live_states_cache).len();
            let max_s = total.saturating_sub(1);
            let next = (self.ide.scroll as isize + lines).clamp(0, max_s as isize) as usize;
            if next != self.ide.scroll {
                self.ide.scroll = next;
                self.relayout(config);
                self.window.request_redraw();
            }
            return;
        }

        if self.ide.right_panel_open && self.ide.last_layout.right_body.contains(x, y) {
            match self.ide.right_tab {
                IdeRightTab::Files => {
                    let vis = self.ide.last_layout.right_file_rows.len().max(1);
                    let max_s = self.explorer.rows.len().saturating_sub(vis);
                    let next =
                        (self.ide.files_scroll as isize + lines).clamp(0, max_s as isize) as usize;
                    if next != self.ide.files_scroll {
                        self.ide.files_scroll = next;
                        self.relayout(config);
                        self.window.request_redraw();
                    }
                }
                IdeRightTab::Search => {
                    let max_s = self.project_search_results.len().saturating_sub(1);
                    let next = (self.project_search_scroll as isize + lines)
                        .clamp(0, max_s as isize) as usize;
                    if next != self.project_search_scroll {
                        self.project_search_scroll = next;
                        self.relayout(config);
                        self.window.request_redraw();
                    }
                }
                IdeRightTab::Changes => {
                    let max_s = self
                        .diff_detail
                        .as_ref()
                        .map(|d| d.files.len().saturating_sub(1))
                        .unwrap_or(0);
                    let next =
                        (self.changes_scroll as isize + lines).clamp(0, max_s as isize) as usize;
                    if next != self.changes_scroll {
                        self.changes_scroll = next;
                        self.relayout(config);
                        self.window.request_redraw();
                    }
                }
                IdeRightTab::Git => {}
            }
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

    fn submit_quick_open(&mut self, config: &Config) {
        let query = self.quick_open.query.trim().to_owned();
        if let Some(rest) = query.strip_prefix(':') {
            if let Ok(line_num) = rest.trim().parse::<usize>()
                && line_num > 0
            {
                match self.tabs.get_mut(self.active_tab) {
                    Some(IdeTab::Editor { editor, .. }) => {
                        let row = (line_num - 1).min(editor.lines.len().saturating_sub(1));
                        editor.set_cursor(row, 0);
                        self.quick_open.open = false;
                        self.center_editor_on_row(row);
                        self.relayout(config);
                        self.window.request_redraw();
                        return;
                    }
                    Some(IdeTab::LargeFile { viewer, .. }) => {
                        viewer.goto_line(line_num);
                        self.quick_open.open = false;
                        self.relayout(config);
                        self.window.request_redraw();
                        return;
                    }
                    _ => {}
                }
            }
            self.quick_open.open = false;
            self.relayout(config);
            self.window.request_redraw();
            return;
        }
        let ranked = ide_search::rank_files(&self.workspace_files, &query, 10);
        let picked = ranked
            .get(self.quick_open.selected)
            .or_else(|| ranked.first())
            .map(|s| (*s).to_owned());
        self.quick_open.open = false;
        if let Some(rel) = picked {
            let base = if self.workspace_files_root.is_dir() {
                self.workspace_files_root.clone()
            } else {
                self.active_cwd()
            };
            self.open_editor_tab(base.join(rel), config);
        } else {
            self.relayout(config);
            self.window.request_redraw();
        }
    }

    fn save_and_close_tab(&mut self, index: usize, config: &Config) {
        self.close_confirm = None;
        if let Some(IdeTab::Editor {
            editor,
            external_conflict,
            ..
        }) = self.tabs.get_mut(index)
        {
            if let Err(err) = editor.save() {
                self.ide.set_notice(format!("Save failed: {err:#}"), true);
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            *external_conflict = false;
        }
        let root = self.explorer.root.clone();
        self.request_git_status(root);
        self.force_close_tab(index, config);
    }

    fn submit_create_path(&mut self, config: &Config) {
        let Some(modal) = self.create_path.take() else {
            return;
        };
        let raw = modal.input.trim();
        if raw.is_empty() {
            self.relayout(config);
            self.window.request_redraw();
            return;
        }
        let target = modal.parent_dir.join(raw);
        let result: anyhow::Result<PathBuf> = if !raw.contains(['/', '\\']) {
            explorer_ops::create_entry(&modal.parent_dir, raw, modal.is_dir)
        } else if modal.is_dir {
            std::fs::create_dir_all(&target)
                .map(|()| target.clone())
                .map_err(Into::into)
        } else {
            if let Some(parent) = target.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if target.exists() {
                Ok(target.clone())
            } else {
                std::fs::write(&target, "")
                    .map(|()| target.clone())
                    .map_err(Into::into)
            }
        };
        match result {
            Ok(created) => {
                if modal.parent_dir != self.explorer.root {
                    self.explorer.expand(&modal.parent_dir);
                }
                self.refresh_explorer_preserving_expanded();
                if modal.is_dir {
                    self.ide.set_notice(format!("Created folder {raw}"), false);
                } else {
                    self.open_editor_tab(created, config);
                    self.ide.set_notice(format!("Opened {raw}"), false);
                }
            }
            Err(err) => {
                self.ide.set_notice(format!("Create failed: {err}"), true);
            }
        }
        self.relayout(config);
        self.window.request_redraw();
    }

    fn submit_rename_path(&mut self, config: &Config) {
        let Some(modal) = self.rename_path.take() else {
            return;
        };
        let raw = modal.input.trim();
        if raw.is_empty() {
            self.relayout(config);
            self.window.request_redraw();
            return;
        }
        match explorer_ops::rename_entry(&modal.path, raw) {
            Ok(new_path) => {
                if new_path != modal.path {
                    self.sync_after_path_rename(&modal.path, &new_path);
                    self.refresh_explorer_preserving_expanded();
                    self.ide.set_notice(format!("Renamed to {raw}"), false);
                }
            }
            Err(err) => {
                self.ide.set_notice(format!("Rename failed: {err}"), true);
            }
        }
        self.relayout(config);
        self.window.request_redraw();
    }

    fn confirm_delete_path(&mut self, config: &Config) {
        let Some(modal) = self.delete_confirm.take() else {
            return;
        };
        let root = self.explorer.root.clone();
        match explorer_ops::delete_entry(&modal.path, &root) {
            Ok(()) => {
                self.sync_after_path_delete(&modal.path, config);
                self.refresh_explorer_preserving_expanded();
                self.ide
                    .set_notice(format!("Deleted {}", modal.display_name), false);
            }
            Err(err) => {
                self.ide.set_notice(format!("Delete failed: {err}"), true);
            }
        }
        self.relayout(config);
        self.window.request_redraw();
    }

    fn execute_file_menu_action(
        &mut self,
        action: FileMenuAction,
        menu: IdeFileMenu,
        config: &Config,
    ) {
        let parent_dir = if menu.is_dir {
            menu.path.clone()
        } else {
            menu.path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.explorer.root.clone())
        };
        match action {
            FileMenuAction::NewFile => {
                self.create_path = Some(CreatePathModal {
                    parent_dir,
                    is_dir: false,
                    input: String::new(),
                });
                self.relayout(config);
            }
            FileMenuAction::NewFolder => {
                self.create_path = Some(CreatePathModal {
                    parent_dir,
                    is_dir: true,
                    input: String::new(),
                });
                self.relayout(config);
            }
            FileMenuAction::Rename => {
                let current_name = menu
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_owned();
                self.rename_path = Some(RenamePathModal {
                    path: menu.path,
                    is_dir: menu.is_dir,
                    input: current_name,
                });
                self.relayout(config);
            }
            FileMenuAction::Duplicate => match explorer_ops::duplicate_entry(&menu.path) {
                Ok(created) => {
                    self.refresh_explorer_preserving_expanded();
                    let name = created
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("copy");
                    self.ide.set_notice(format!("Duplicated as {name}"), false);
                }
                Err(err) => {
                    self.ide
                        .set_notice(format!("Duplicate failed: {err}"), true);
                }
            },
            FileMenuAction::CopyPath => {
                let text = menu.path.display().to_string();
                self.clipboard_set(&text);
                self.ide.set_notice("Copied path to clipboard", false);
            }
            FileMenuAction::CopyRelativePath => {
                let text = explorer_ops::display_relative_path(&menu.path, &self.explorer.root);
                self.clipboard_set(&text);
                self.ide
                    .set_notice("Copied relative path to clipboard", false);
            }
            FileMenuAction::Delete => {
                let display_name =
                    explorer_ops::display_relative_path(&menu.path, &self.explorer.root);
                self.delete_confirm = Some(DeletePathConfirmModal {
                    path: menu.path,
                    is_dir: menu.is_dir,
                    display_name,
                });
                self.relayout(config);
            }
        }
        self.window.request_redraw();
    }

    fn on_key(&mut self, event: KeyEvent, config: &Config) {
        if event.state != ElementState::Pressed {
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

        if self.file_menu.is_some() {
            self.file_menu = None;
            self.window.request_redraw();
            if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
                return;
            }
        }

        // 0a. Outline / Go to Symbol in File modal
        if self.outline_modal.is_some() {
            if cmd && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)) {
                if let Some(clip) = self.clipboard_get()
                    && let Some(modal) = &mut self.outline_modal
                {
                    for ch in clip.chars().filter(|c| !c.is_control()) {
                        modal.query.push(ch);
                    }
                    modal.selected = 0;
                    self.window.request_redraw();
                }
                return;
            }
            let count = self
                .outline_modal
                .as_ref()
                .map(|m| m.filtered_indices().len().max(1))
                .unwrap_or(1);
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.outline_modal = None;
                    self.relayout(config);
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::Enter) => {
                    self.submit_outline_modal(config);
                }
                Key::Named(NamedKey::ArrowDown) => {
                    if let Some(modal) = &mut self.outline_modal {
                        modal.selected = (modal.selected + 1) % count;
                    }
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::ArrowUp) => {
                    if let Some(modal) = &mut self.outline_modal {
                        modal.selected = (modal.selected + count - 1) % count;
                    }
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::Backspace) => {
                    if let Some(modal) = &mut self.outline_modal {
                        modal.query.pop();
                        modal.selected = 0;
                    }
                    self.window.request_redraw();
                }
                _ => {
                    if !(cmd || (ctrl && !alt))
                        && let Some(t) = &event.text
                        && let Some(modal) = &mut self.outline_modal
                    {
                        for ch in t.chars().filter(|c| !c.is_control()) {
                            modal.query.push(ch);
                        }
                        modal.selected = 0;
                        self.window.request_redraw();
                    }
                }
            }
            return;
        }

        // 0b. LSP Rename Symbol modal
        if self.rename_symbol.is_some() {
            if cmd && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)) {
                if let Some(clip) = self.clipboard_get()
                    && let Some(modal) = &mut self.rename_symbol
                {
                    for ch in clip.chars().filter(|c| !c.is_control()) {
                        modal.input.push(ch);
                    }
                    self.window.request_redraw();
                }
                return;
            }
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.rename_symbol = None;
                    self.relayout(config);
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::Enter) => {
                    self.submit_rename_symbol_modal(config);
                }
                Key::Named(NamedKey::Backspace) => {
                    if let Some(modal) = &mut self.rename_symbol {
                        modal.input.pop();
                    }
                    self.window.request_redraw();
                }
                _ => {
                    if !(cmd || (ctrl && !alt))
                        && let Some(t) = &event.text
                        && let Some(modal) = &mut self.rename_symbol
                    {
                        for ch in t.chars().filter(|c| !c.is_control()) {
                            modal.input.push(ch);
                        }
                        self.window.request_redraw();
                    }
                }
            }
            return;
        }

        // 0c. LSP Completion popup navigation
        if self.completion_popup.is_some() {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.completion_popup = None;
                    self.window.request_redraw();
                    return;
                }
                Key::Named(NamedKey::Enter | NamedKey::Tab) => {
                    self.accept_completion(config);
                    return;
                }
                Key::Named(NamedKey::ArrowDown) => {
                    if let Some(popup) = &mut self.completion_popup
                        && !popup.items.is_empty()
                    {
                        popup.selected = (popup.selected + 1) % popup.items.len();
                    }
                    self.window.request_redraw();
                    return;
                }
                Key::Named(NamedKey::ArrowUp) => {
                    if let Some(popup) = &mut self.completion_popup
                        && !popup.items.is_empty()
                    {
                        popup.selected =
                            (popup.selected + popup.items.len() - 1) % popup.items.len();
                    }
                    self.window.request_redraw();
                    return;
                }
                _ => {
                    self.completion_popup = None;
                }
            }
        }

        // 1. Quick Open / Go to Line modal
        if self.quick_open.open {
            if cmd && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)) {
                if let Some(clip) = self.clipboard_get() {
                    for ch in clip.chars().filter(|c| !c.is_control()) {
                        self.quick_open.query.push(ch);
                    }
                    self.quick_open.selected = 0;
                    self.window.request_redraw();
                }
                return;
            }
            let count = ide_search::rank_files(&self.workspace_files, &self.quick_open.query, 10)
                .len()
                .max(1);
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.quick_open.open = false;
                    self.relayout(config);
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::Enter) => {
                    self.submit_quick_open(config);
                }
                Key::Named(NamedKey::ArrowDown) => {
                    self.quick_open.selected = (self.quick_open.selected + 1) % count;
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::ArrowUp) => {
                    self.quick_open.selected = (self.quick_open.selected + count - 1) % count;
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::Backspace) => {
                    self.quick_open.query.pop();
                    self.quick_open.selected = 0;
                    self.window.request_redraw();
                }
                _ => {
                    if !(cmd || (ctrl && !alt))
                        && let Some(t) = &event.text
                    {
                        for ch in t.chars().filter(|c| !c.is_control()) {
                            self.quick_open.query.push(ch);
                        }
                        self.quick_open.selected = 0;
                        self.window.request_redraw();
                    }
                }
            }
            return;
        }

        // 1b. Go-to-Definition disambiguation modal
        if self.definition_picker.is_some() {
            let vis = self.layout.overlay_rows.len().max(1);
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.definition_picker = None;
                    self.relayout(config);
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::Enter) => {
                    self.submit_definition_picker(config);
                }
                Key::Named(NamedKey::ArrowDown) => {
                    if let Some(picker) = &mut self.definition_picker
                        && !picker.candidates.is_empty()
                    {
                        picker.selected = (picker.selected + 1) % picker.candidates.len();
                        keep_picker_selection_visible(picker, vis);
                        self.window.request_redraw();
                    }
                }
                Key::Named(NamedKey::ArrowUp) => {
                    if let Some(picker) = &mut self.definition_picker
                        && !picker.candidates.is_empty()
                    {
                        picker.selected = (picker.selected + picker.candidates.len() - 1)
                            % picker.candidates.len();
                        keep_picker_selection_visible(picker, vis);
                        self.window.request_redraw();
                    }
                }
                Key::Named(NamedKey::Home) => {
                    if let Some(picker) = &mut self.definition_picker {
                        picker.selected = 0;
                        picker.scroll = 0;
                        self.window.request_redraw();
                    }
                }
                Key::Named(NamedKey::End) => {
                    if let Some(picker) = &mut self.definition_picker
                        && !picker.candidates.is_empty()
                    {
                        picker.selected = picker.candidates.len() - 1;
                        keep_picker_selection_visible(picker, vis);
                        self.window.request_redraw();
                    }
                }
                Key::Named(NamedKey::PageDown) => {
                    if let Some(picker) = &mut self.definition_picker
                        && !picker.candidates.is_empty()
                    {
                        picker.selected = (picker.selected + vis).min(picker.candidates.len() - 1);
                        keep_picker_selection_visible(picker, vis);
                        self.window.request_redraw();
                    }
                }
                Key::Named(NamedKey::PageUp) => {
                    if let Some(picker) = &mut self.definition_picker {
                        picker.selected = picker.selected.saturating_sub(vis);
                        keep_picker_selection_visible(picker, vis);
                        self.window.request_redraw();
                    }
                }
                _ => {}
            }
            return;
        }

        // 2. Unsaved-changes confirmation modal
        if let Some(confirm) = self.close_confirm.clone() {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.close_confirm = None;
                    self.relayout(config);
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::Enter) => {
                    self.save_and_close_tab(confirm.tab_index, config);
                }
                Key::Character(c) if c.eq_ignore_ascii_case("d") => {
                    self.close_confirm = None;
                    self.force_close_tab(confirm.tab_index, config);
                }
                _ => {}
            }
            return;
        }

        // 3. New File / Folder modal
        if self.create_path.is_some() {
            if cmd && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)) {
                if let Some(clip) = self.clipboard_get()
                    && let Some(modal) = &mut self.create_path
                {
                    for ch in clip.chars().filter(|c| !c.is_control()) {
                        modal.input.push(ch);
                    }
                    self.window.request_redraw();
                }
                return;
            }
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.create_path = None;
                    self.relayout(config);
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::Enter) => {
                    self.submit_create_path(config);
                }
                Key::Named(NamedKey::Backspace) => {
                    if let Some(modal) = &mut self.create_path {
                        modal.input.pop();
                    }
                    self.window.request_redraw();
                }
                _ => {
                    if !(cmd || (ctrl && !alt))
                        && let Some(t) = &event.text
                        && let Some(modal) = &mut self.create_path
                    {
                        for ch in t.chars().filter(|c| !c.is_control()) {
                            modal.input.push(ch);
                        }
                        self.window.request_redraw();
                    }
                }
            }
            return;
        }

        // 3b. Rename File / Folder modal
        if self.rename_path.is_some() {
            if cmd && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)) {
                if let Some(clip) = self.clipboard_get()
                    && let Some(modal) = &mut self.rename_path
                {
                    for ch in clip.chars().filter(|c| !c.is_control()) {
                        modal.input.push(ch);
                    }
                    self.window.request_redraw();
                }
                return;
            }
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.rename_path = None;
                    self.relayout(config);
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::Enter) => {
                    self.submit_rename_path(config);
                }
                Key::Named(NamedKey::Backspace) => {
                    if let Some(modal) = &mut self.rename_path {
                        modal.input.pop();
                    }
                    self.window.request_redraw();
                }
                _ => {
                    if !(cmd || (ctrl && !alt))
                        && let Some(t) = &event.text
                        && let Some(modal) = &mut self.rename_path
                    {
                        for ch in t.chars().filter(|c| !c.is_control()) {
                            modal.input.push(ch);
                        }
                        self.window.request_redraw();
                    }
                }
            }
            return;
        }

        // 3c. Delete confirmation modal
        if self.delete_confirm.is_some() {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.delete_confirm = None;
                    self.relayout(config);
                    self.window.request_redraw();
                }
                Key::Named(NamedKey::Enter) => {
                    self.confirm_delete_path(config);
                }
                _ => {}
            }
            return;
        }

        // 4. ide_mode modals (NewTask / GitPr / DiffComment) — now with Cmd/Ctrl+V paste!
        if self.ide.has_modal_open() {
            if cmd && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)) {
                if let Some(clip) = self.clipboard_get()
                    && ide_mode::paste_into_modal(&mut self.ide, &clip)
                {
                    self.window.request_redraw();
                }
                return;
            }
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

        if cmd
            && shift
            && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV))
            && matches!(self.tabs.get(self.active_tab), Some(IdeTab::Diff))
        {
            self.diff_mode = self.diff_mode.toggle();
            self.diff_scroll_row = 0;
            self.diff_scroll_col = 0;
            self.diff_cache = None;
            self.window.request_redraw();
            return;
        }

        // Cross-platform Go to Line: Ctrl+G
        if ctrl
            && !alt
            && !super_key
            && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyG))
        {
            self.quick_open.open = true;
            self.quick_open.query = ":".to_owned();
            self.quick_open.selected = 0;
            self.file_find.focused = false;
            self.project_search_focused = false;
            self.relayout(config);
            self.window.request_redraw();
            return;
        }

        let is_replace_shortcut = if macos {
            cmd && alt && !shift && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyF))
        } else {
            cmd && !alt && !shift && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyH))
        };

        // 5. Focused In-File Find / Replace input bar
        if self.file_find.open && self.file_find.focused {
            if is_replace_shortcut {
                self.file_find.replace_open = true;
                self.file_find.focus_field = if self.file_find.query.is_empty() {
                    FindField::Find
                } else {
                    FindField::Replace
                };
                self.relayout(config);
                self.window.request_redraw();
                return;
            }
            if cmd && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)) {
                if let Some(clip) = self.clipboard_get() {
                    let target = match self.file_find.focus_field {
                        FindField::Find => &mut self.file_find.query,
                        FindField::Replace => &mut self.file_find.replace_query,
                    };
                    for ch in clip.chars().filter(|c| !c.is_control()) {
                        target.push(ch);
                    }
                    if self.file_find.focus_field == FindField::Find {
                        self.recompute_file_find(true);
                    }
                    self.window.request_redraw();
                }
                return;
            }
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.file_find.open = false;
                    self.file_find.focused = false;
                    self.file_find.matches.clear();
                    self.relayout(config);
                    self.window.request_redraw();
                    return;
                }
                Key::Named(NamedKey::Tab) if self.file_find.replace_open => {
                    self.file_find.focus_field = match self.file_find.focus_field {
                        FindField::Find => FindField::Replace,
                        FindField::Replace => FindField::Find,
                    };
                    self.window.request_redraw();
                    return;
                }
                Key::Named(NamedKey::Enter) => {
                    if self.file_find.focus_field == FindField::Replace {
                        self.replace_current_match(config);
                    } else {
                        self.step_file_find(!shift);
                    }
                    return;
                }
                Key::Named(NamedKey::Backspace) => {
                    match self.file_find.focus_field {
                        FindField::Find => {
                            self.file_find.query.pop();
                            self.recompute_file_find(true);
                        }
                        FindField::Replace => {
                            self.file_find.replace_query.pop();
                        }
                    }
                    self.window.request_redraw();
                    return;
                }
                _ => {
                    if !(cmd || (ctrl && !alt))
                        && let Some(t) = &event.text
                    {
                        let target = match self.file_find.focus_field {
                            FindField::Find => &mut self.file_find.query,
                            FindField::Replace => &mut self.file_find.replace_query,
                        };
                        for ch in t.chars().filter(|c| !c.is_control()) {
                            target.push(ch);
                        }
                        if self.file_find.focus_field == FindField::Find {
                            self.recompute_file_find(true);
                        }
                        self.window.request_redraw();
                        return;
                    }
                }
            }
        }

        // 6. Focused Project Search / Glob / Replace inputs in right panel
        if self.project_search_focused
            && self.ide.right_panel_open
            && self.ide.right_tab == IdeRightTab::Search
        {
            if cmd && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)) {
                if let Some(clip) = self.clipboard_get() {
                    let target = match self.project_search_field {
                        ProjectSearchField::Query => &mut self.project_search_query,
                        ProjectSearchField::Glob => &mut self.project_search_glob,
                        ProjectSearchField::Replace => &mut self.project_search_replace,
                    };
                    for ch in clip.chars().filter(|c| !c.is_control()) {
                        target.push(ch);
                    }
                    self.window.request_redraw();
                }
                return;
            }
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.project_search_focused = false;
                    self.window.request_redraw();
                    return;
                }
                Key::Named(NamedKey::Tab) => {
                    self.project_search_field = match self.project_search_field {
                        ProjectSearchField::Query => ProjectSearchField::Glob,
                        ProjectSearchField::Glob => ProjectSearchField::Replace,
                        ProjectSearchField::Replace => ProjectSearchField::Query,
                    };
                    self.window.request_redraw();
                    return;
                }
                Key::Named(NamedKey::Enter) => {
                    if self.project_search_field == ProjectSearchField::Replace {
                        self.run_project_replace();
                    } else {
                        self.run_project_search();
                    }
                    self.window.request_redraw();
                    return;
                }
                Key::Named(NamedKey::Backspace) => {
                    let target = match self.project_search_field {
                        ProjectSearchField::Query => &mut self.project_search_query,
                        ProjectSearchField::Glob => &mut self.project_search_glob,
                        ProjectSearchField::Replace => &mut self.project_search_replace,
                    };
                    target.pop();
                    self.window.request_redraw();
                    return;
                }
                _ => {
                    if !(cmd || (ctrl && !alt))
                        && let Some(t) = &event.text
                    {
                        let target = match self.project_search_field {
                            ProjectSearchField::Query => &mut self.project_search_query,
                            ProjectSearchField::Glob => &mut self.project_search_glob,
                            ProjectSearchField::Replace => &mut self.project_search_replace,
                        };
                        for ch in t.chars().filter(|c| !c.is_control()) {
                            target.push(ch);
                        }
                        self.window.request_redraw();
                        return;
                    }
                }
            }
        }

        let focused_editor_idx = self.focused_editor_tab_index();
        let editor_focused = focused_editor_idx.is_some();

        // Find & Replace: Cmd+Alt+F (macOS) / Ctrl+H (Win/Linux)
        if is_replace_shortcut && editor_focused {
            self.file_find.open = true;
            self.file_find.replace_open = true;
            self.file_find.focused = true;
            self.project_search_focused = false;
            if let Some(idx) = focused_editor_idx
                && let Some(IdeTab::Editor { editor, .. }) = self.tabs.get(idx)
                && let Some(sel) = editor.selected_text()
                && !sel.contains('\n')
                && sel.len() <= 80
            {
                self.file_find.query = sel;
            }
            self.file_find.focus_field = if self.file_find.query.is_empty() {
                FindField::Find
            } else {
                FindField::Replace
            };
            self.recompute_file_find(true);
            self.relayout(config);
            self.window.request_redraw();
            return;
        }

        // Cross-platform editor & LSP shortcuts
        if editor_focused {
            // Alt+Z: Toggle soft word wrap
            if alt
                && !cmd
                && !ctrl
                && !shift
                && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyZ))
            {
                self.toggle_word_wrap(config);
                return;
            }
            // Shift+Alt+F: Format active file
            if alt
                && shift
                && !cmd
                && !ctrl
                && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyF))
            {
                self.request_format_active(false, config);
                return;
            }
            // Alt+H: LSP Hover popover
            if alt
                && !cmd
                && !ctrl
                && !shift
                && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyH))
            {
                self.request_lsp_hover();
                return;
            }
            // Alt+[ / Alt+]: Fold / Unfold at cursor; Alt+Shift+[ / ]: Fold / Unfold All
            if alt && !cmd && !ctrl {
                match event.physical_key {
                    PhysicalKey::Code(KeyCode::BracketLeft) => {
                        if let Some(idx) = focused_editor_idx
                            && let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(idx)
                        {
                            if shift {
                                editor.fold_all();
                            } else {
                                editor.fold_at_cursor();
                            }
                            self.editor_cache = None;
                            self.split_editor_cache = None;
                            self.window.request_redraw();
                        }
                        return;
                    }
                    PhysicalKey::Code(KeyCode::BracketRight) => {
                        if let Some(idx) = focused_editor_idx
                            && let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(idx)
                        {
                            if shift {
                                editor.unfold_all();
                            } else {
                                editor.unfold_at_cursor();
                            }
                            self.editor_cache = None;
                            self.split_editor_cache = None;
                            self.window.request_redraw();
                        }
                        return;
                    }
                    PhysicalKey::Code(KeyCode::KeyR) if shift => {
                        if let Some(idx) = focused_editor_idx {
                            let path_row = match self.tabs.get(idx) {
                                Some(IdeTab::Editor { path, editor, .. }) => {
                                    Some((path.clone(), editor.cursor_row))
                                }
                                _ => None,
                            };
                            if let Some((p, row)) = path_row
                                && let Some(diff) = self.git_gutters.get(&p).cloned()
                                && let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(idx)
                                && git_gutter::revert_hunk_at_row(editor, &diff, row)
                            {
                                self.ide.set_notice("Reverted Git hunk", false);
                                self.after_editor_edit(config);
                            }
                        }
                        return;
                    }
                    _ => {}
                }
            }
            // Ctrl+Space: LSP Completion
            if ctrl
                && !alt
                && !super_key
                && matches!(event.physical_key, PhysicalKey::Code(KeyCode::Space))
            {
                self.request_lsp_completion();
                return;
            }
            // F2: LSP Rename Symbol
            if !cmd
                && !ctrl
                && !alt
                && !shift
                && matches!(event.logical_key, Key::Named(NamedKey::F2))
            {
                self.open_rename_symbol_modal(config);
                return;
            }
            // Shift+F12: Find References via LSP
            if !cmd
                && !ctrl
                && !alt
                && shift
                && matches!(event.logical_key, Key::Named(NamedKey::F12))
            {
                self.request_lsp_references();
                return;
            }
            // F12: Go to Definition for symbol under cursor (LSP + 10-language built-in).
            if !cmd
                && !ctrl
                && !alt
                && !shift
                && matches!(event.logical_key, Key::Named(NamedKey::F12))
            {
                if let Some(idx) = focused_editor_idx
                    && let Some(IdeTab::Editor { editor, .. }) = self.tabs.get(idx)
                {
                    let row = editor.cursor_row;
                    let col = editor.cursor_col;
                    self.request_goto_definition(row, col, true);
                }
                return;
            }
        }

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
                KeyCode::KeyP if !shift => {
                    self.quick_open.open = true;
                    self.quick_open.query.clear();
                    self.quick_open.selected = 0;
                    self.file_find.focused = false;
                    self.project_search_focused = false;
                    let cwd = self.active_cwd();
                    if self.workspace_files_root != cwd || self.workspace_files.is_empty() {
                        self.request_workspace_index(cwd);
                    }
                    self.relayout(config);
                    self.window.request_redraw();
                    return;
                }
                KeyCode::KeyF if shift => {
                    self.ide.right_panel_open = true;
                    self.ide.right_tab = IdeRightTab::Search;
                    self.project_search_focused = true;
                    self.file_find.focused = false;
                    self.relayout(config);
                    self.window.request_redraw();
                    return;
                }
                KeyCode::KeyF if !shift && !alt && editor_focused => {
                    self.file_find.open = true;
                    self.file_find.focused = true;
                    self.file_find.focus_field = FindField::Find;
                    self.project_search_focused = false;
                    if let Some(IdeTab::Editor { editor, .. }) = self.tabs.get(self.active_tab)
                        && let Some(sel) = editor.selected_text()
                        && !sel.contains('\n')
                        && sel.len() <= 80
                    {
                        self.file_find.query = sel;
                    }
                    self.recompute_file_find(true);
                    self.relayout(config);
                    self.window.request_redraw();
                    return;
                }
                KeyCode::KeyJ if shift => {
                    if self.active_agent_pane().is_some() {
                        if !self.split_agent {
                            self.split_agent = true;
                            self.focus_split_agent = true;
                        } else {
                            self.focus_split_agent = !self.focus_split_agent;
                        }
                        self.relayout(config);
                        self.sync_terminal_focus();
                        self.window.request_redraw();
                    }
                    return;
                }
                KeyCode::KeyO if shift && !alt => {
                    self.open_outline_modal(config);
                    return;
                }
                KeyCode::Backslash if !shift && !alt => {
                    self.toggle_split_editor(config);
                    return;
                }
                KeyCode::KeyL if shift && !alt && editor_focused => {
                    self.open_send_selection_to_agent(config);
                    return;
                }
                KeyCode::Slash if !shift && editor_focused => {
                    if let Some(idx) = focused_editor_idx
                        && let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get_mut(idx)
                    {
                        let style = ide_search::comment_style(path);
                        editor.toggle_comment(style);
                    }
                    self.after_editor_edit(config);
                    return;
                }
                KeyCode::KeyD if !shift && !alt && editor_focused => {
                    if let Some(idx) = focused_editor_idx
                        && let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(idx)
                        && editor.select_next_occurrence()
                    {
                        self.ensure_editor_cursor_visible();
                        self.window.request_redraw();
                    }
                    return;
                }
                KeyCode::KeyD if shift && editor_focused => {
                    if let Some(idx) = focused_editor_idx
                        && let Some(IdeTab::Editor { editor, .. }) = self.tabs.get_mut(idx)
                    {
                        editor.duplicate_line();
                    }
                    self.after_editor_edit(config);
                    return;
                }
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
                KeyCode::BracketLeft if !shift && !alt && editor_focused => {
                    self.navigate_back(config);
                    return;
                }
                KeyCode::BracketRight if !shift && !alt && editor_focused => {
                    self.navigate_forward(config);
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

        let target_tab = if self.focus_split_editor && self.layout.center_split_editor.is_some() {
            self.split_editor_tab.unwrap_or(self.active_tab)
        } else {
            self.active_tab
        };

        match self.tabs.get_mut(target_tab) {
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
                    Key::Named(NamedKey::Escape) => {
                        if self.hover_popover.take().is_some() {
                            self.window.request_redraw();
                            return;
                        }
                        if self.file_find.open {
                            self.file_find.open = false;
                            self.file_find.focused = false;
                            self.file_find.matches.clear();
                            self.relayout(config);
                            self.window.request_redraw();
                            return;
                        }
                        if editor.has_extra_cursors() {
                            editor.clear_extra_cursors();
                        } else {
                            editor.clear_selection();
                        }
                    }
                    Key::Named(NamedKey::ArrowUp) if alt && !cmd && !ctrl => {
                        editor.move_lines_up();
                        mutated = true;
                    }
                    Key::Named(NamedKey::ArrowDown) if alt && !cmd && !ctrl => {
                        editor.move_lines_down();
                        mutated = true;
                    }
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
                        editor.backspace_smart();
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
                            if clean.chars().count() == 1 {
                                if let Some(ch) = clean.chars().next() {
                                    editor.insert_char_smart(ch);
                                    mutated = true;
                                }
                            } else if !clean.is_empty() {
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
            Some(IdeTab::Image { viewer, .. }) => match &event.logical_key {
                Key::Character(c) if c == "+" || c == "=" => {
                    viewer.zoom_by(1.25);
                    self.window.request_redraw();
                }
                Key::Character(c) if c == "-" => {
                    viewer.zoom_by(1.0 / 1.25);
                    self.window.request_redraw();
                }
                Key::Character(c) if c == "0" => {
                    viewer.reset_zoom();
                    self.window.request_redraw();
                }
                _ => {}
            },
            Some(IdeTab::LargeFile { viewer, .. }) => {
                let metrics = self.renderer.cell_metrics();
                let scale = self.renderer.scale_factor() as f32;
                let pad = ui::px(10.0, scale);
                let vis_rows = ((self.layout.center_body.height - pad * 2.0) / metrics.height)
                    .floor()
                    .max(1.0) as usize;
                let max_s = viewer
                    .line_count()
                    .saturating_sub(vis_rows.min(viewer.line_count()));
                let prev = (viewer.scroll_row, viewer.scroll_col);
                match &event.logical_key {
                    Key::Named(NamedKey::ArrowDown) => {
                        viewer.scroll_row = (viewer.scroll_row + 1).min(max_s);
                    }
                    Key::Named(NamedKey::ArrowUp) => {
                        viewer.scroll_row = viewer.scroll_row.saturating_sub(1);
                    }
                    Key::Named(NamedKey::PageDown) => {
                        viewer.scroll_row = (viewer.scroll_row + vis_rows).min(max_s);
                    }
                    Key::Named(NamedKey::PageUp) => {
                        viewer.scroll_row = viewer.scroll_row.saturating_sub(vis_rows);
                    }
                    Key::Named(NamedKey::Home) => {
                        viewer.scroll_row = 0;
                        viewer.scroll_col = 0;
                    }
                    Key::Named(NamedKey::End) => {
                        viewer.scroll_row = max_s;
                    }
                    Key::Named(NamedKey::ArrowLeft) => {
                        viewer.scroll_col = viewer.scroll_col.saturating_sub(4);
                    }
                    Key::Named(NamedKey::ArrowRight) => {
                        viewer.scroll_col += 4;
                    }
                    _ => {}
                }
                if (viewer.scroll_row, viewer.scroll_col) != prev {
                    self.window.request_redraw();
                }
            }
            Some(IdeTab::Hex { viewer, .. }) => {
                let metrics = self.renderer.cell_metrics();
                let scale = self.renderer.scale_factor() as f32;
                let pad = ui::px(10.0, scale);
                let vis_rows = ((self.layout.center_body.height - pad * 2.0) / metrics.height)
                    .floor()
                    .max(1.0) as usize;
                let max_s = viewer
                    .total_rows()
                    .saturating_sub(vis_rows.min(viewer.total_rows()));
                let next = match &event.logical_key {
                    Key::Named(NamedKey::ArrowDown) => (viewer.scroll_row + 1).min(max_s),
                    Key::Named(NamedKey::ArrowUp) => viewer.scroll_row.saturating_sub(1),
                    Key::Named(NamedKey::PageDown) => (viewer.scroll_row + vis_rows).min(max_s),
                    Key::Named(NamedKey::PageUp) => viewer.scroll_row.saturating_sub(vis_rows),
                    Key::Named(NamedKey::Home) => 0,
                    Key::Named(NamedKey::End) => max_s,
                    _ => viewer.scroll_row,
                };
                if next != viewer.scroll_row {
                    viewer.scroll_row = next;
                    self.window.request_redraw();
                }
            }
            Some(IdeTab::Diff) => {
                let metrics = self.renderer.cell_metrics();
                let scale = self.renderer.scale_factor() as f32;
                let pad = ui::px(10.0, scale);
                let vis_rows = ((self.layout.center_body.height - pad * 2.0) / metrics.height)
                    .floor()
                    .max(1.0) as usize;
                let total = self
                    .diff_detail
                    .as_ref()
                    .and_then(|d| d.files.get(self.diff_file_index))
                    .map(|f| diff_view::total_rows(f, self.diff_mode))
                    .unwrap_or(0);
                let max_s = total.saturating_sub(vis_rows.min(total));
                let next = match &event.logical_key {
                    Key::Named(NamedKey::ArrowDown) => (self.diff_scroll_row + 1).min(max_s),
                    Key::Named(NamedKey::ArrowUp) => self.diff_scroll_row.saturating_sub(1),
                    Key::Named(NamedKey::PageDown) => (self.diff_scroll_row + vis_rows).min(max_s),
                    Key::Named(NamedKey::PageUp) => self.diff_scroll_row.saturating_sub(vis_rows),
                    Key::Named(NamedKey::Home) => 0,
                    Key::Named(NamedKey::End) => max_s,
                    Key::Character(c) if c == "j" => (self.diff_scroll_row + 1).min(max_s),
                    Key::Character(c) if c == "k" => self.diff_scroll_row.saturating_sub(1),
                    _ => self.diff_scroll_row,
                };
                if next != self.diff_scroll_row {
                    self.diff_scroll_row = next;
                    self.window.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn after_editor_edit(&mut self, config: &Config) {
        self.hovered_symbol = None;
        self.hover_popover = None;
        self.split_editor_cache = None;
        self.md_preview_cache = None;
        self.csv_preview_cache = None;
        self.json_preview_cache = None;
        self.recompute_file_find(false);
        let had_save = self.layout.breadcrumb_save.width > 1.0;
        self.ensure_editor_cursor_visible();
        let target_idx = self.focused_editor_tab_index().unwrap_or(self.active_tab);
        let (now_dirty, needs_hl, lsp_info) = match self.tabs.get(target_idx) {
            Some(IdeTab::Editor { path, editor, .. }) => (
                editor.dirty,
                editor.highlight_dirty && editor_byte_len(editor) <= IDE_HIGHLIGHT_LIMIT,
                Some((path.clone(), editor.lines.join("\n"))),
            ),
            _ => (false, false, None),
        };
        if needs_hl {
            self.pending_highlight_at = Some(Instant::now() + IDE_HIGHLIGHT_DEBOUNCE);
        }
        self.pending_gutter_at = Some(Instant::now() + Duration::from_millis(450));
        if let Some((path, text)) = lsp_info
            && config.ide.lsp.enabled
        {
            let root = self.active_cwd();
            self.lsp.did_change(&root, &path, &text, &config.ide.lsp);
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
                self.project_search_focused = tab == IdeRightTab::Search;
                if tab == IdeRightTab::Changes {
                    let cwd = self.active_cwd();
                    self.request_diff(cwd);
                }
                self.relayout(config);
            }
            IdeAction::NewFilePrompt => {
                self.create_path = Some(CreatePathModal {
                    parent_dir: self.active_cwd(),
                    is_dir: false,
                    input: String::new(),
                });
                self.relayout(config);
            }
            IdeAction::NewFolderPrompt => {
                self.create_path = Some(CreatePathModal {
                    parent_dir: self.active_cwd(),
                    is_dir: true,
                    input: String::new(),
                });
                self.relayout(config);
            }
            IdeAction::RefreshFiles => {
                self.refresh_explorer_preserving_expanded();
                self.ide.set_notice("Refreshed workspace files", false);
                self.relayout(config);
            }
            IdeAction::FocusProjectSearch => {
                self.project_search_focused = true;
                self.project_search_field = ProjectSearchField::Query;
                self.file_find.focused = false;
            }
            IdeAction::FocusProjectSearchGlob => {
                self.project_search_focused = true;
                self.project_search_field = ProjectSearchField::Glob;
                self.file_find.focused = false;
            }
            IdeAction::FocusProjectSearchReplace => {
                self.project_search_focused = true;
                self.project_search_field = ProjectSearchField::Replace;
                self.file_find.focused = false;
            }
            IdeAction::ToggleProjectSearchCase => {
                self.project_search_case = !self.project_search_case;
                if !self.project_search_query.trim().is_empty() {
                    self.run_project_search();
                }
            }
            IdeAction::ToggleProjectSearchWholeWord => {
                self.project_search_whole_word = !self.project_search_whole_word;
                if !self.project_search_query.trim().is_empty() {
                    self.run_project_search();
                }
            }
            IdeAction::ToggleProjectSearchRegex => {
                self.project_search_regex = !self.project_search_regex;
                if !self.project_search_query.trim().is_empty() {
                    self.run_project_search();
                }
            }
            IdeAction::RunProjectReplace => {
                self.run_project_replace();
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
                    end_line: None,
                    snippet: None,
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
        let mut images: Vec<ImageLayer> = Vec::new();
        let mut overlay_quads: Vec<Quad> = Vec::new();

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
        let has_editor = matches!(self.tabs.get(self.active_tab), Some(IdeTab::Editor { .. }));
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
            (
                self.layout.btn_split_editor,
                if self.split_editor_tab.is_some() {
                    "2x Ed ✓"
                } else {
                    "2x Ed"
                },
                if self.split_editor_tab.is_some() {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                },
                has_editor || self.split_editor_tab.is_some(),
            ),
            (
                self.layout.btn_follow,
                if self.follow_agent {
                    "Follow ✓"
                } else {
                    "Follow"
                },
                if self.follow_agent {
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
            &self.file_statuses,
            active_ed_path.as_deref(),
            theme,
            ui_font,
            scale,
            (cx, cy),
        );

        // Highlight files recently edited by the active agent in the Explorer tree
        if self.ide.right_panel_open
            && self.ide.right_tab == IdeRightTab::Files
            && !self.agent_touched_files.is_empty()
        {
            for hit in &self.ide.last_layout.right_file_rows {
                if let Some(row) = self.explorer.rows.get(hit.index)
                    && self.agent_touched_files.contains(&row.path)
                {
                    quads.push(Quad::new(
                        hit.rect.x,
                        hit.rect.y + ui::px(3.0, scale),
                        ui::px(2.5, scale),
                        (hit.rect.height - ui::px(6.0, scale)).max(2.0),
                        to_linear(theme.accent, 0.95),
                    ));
                }
            }
        }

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

        // Project Search panel inside right inspector
        if self.ide.right_panel_open && self.ide.right_tab == IdeRightTab::Search {
            let il = &self.ide.last_layout;
            let draw_search_input = |quads: &mut Vec<Quad>,
                                     labels: &mut Vec<Label>,
                                     rect: Rect,
                                     value: &str,
                                     placeholder: &str,
                                     focused: bool| {
                if rect.width <= 1.0 {
                    return;
                }
                quads.push(Quad::rounded(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    ui::px(4.0, scale),
                    to_linear(theme.background, 1.0),
                ));
                quads.push(Quad::new(
                    rect.x,
                    rect.bottom() - ui::px(1.5, scale),
                    rect.width,
                    ui::px(1.5, scale),
                    to_linear(if focused { theme.accent } else { theme.border }, 1.0),
                ));
                let display = if value.is_empty() {
                    if focused {
                        "|".to_owned()
                    } else {
                        placeholder.to_owned()
                    }
                } else if focused {
                    format!("{value}|")
                } else {
                    value.to_owned()
                };
                labels.push(Label {
                    text: display,
                    x: rect.x + ui::px(7.0, scale),
                    y: rect.y + ((rect.height - tokens.small) / 2.0).max(0.0),
                    width: (rect.width - ui::px(14.0, scale)).max(1.0),
                    font_size: tokens.small,
                    color: if value.is_empty() && !focused {
                        theme.sidebar_text_dim
                    } else {
                        theme.foreground
                    },
                    bold: false,
                });
            };

            draw_search_input(
                &mut quads,
                &mut labels,
                il.right_search_input,
                &self.project_search_query,
                "Search workspace (Enter)…",
                self.project_search_focused
                    && self.project_search_field == ProjectSearchField::Query,
            );
            for (rect, label, active) in [
                (il.right_search_case, "Aa", self.project_search_case),
                (
                    il.right_search_whole_word,
                    "ab",
                    self.project_search_whole_word,
                ),
                (il.right_search_regex, ".*", self.project_search_regex),
            ] {
                if rect.width > 1.0 {
                    ui::button(
                        &mut quads,
                        &mut labels,
                        ButtonSpec {
                            rect,
                            label,
                            kind: if active {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Secondary
                            },
                            enabled: true,
                            hovered: rect.contains(cx, cy),
                            focused: false,
                        },
                        theme,
                        tokens,
                    );
                }
            }
            draw_search_input(
                &mut quads,
                &mut labels,
                il.right_search_glob_input,
                &self.project_search_glob,
                "Files: *.rs, !tests/*",
                self.project_search_focused
                    && self.project_search_field == ProjectSearchField::Glob,
            );
            draw_search_input(
                &mut quads,
                &mut labels,
                il.right_search_replace_input,
                &self.project_search_replace,
                "Replace in project…",
                self.project_search_focused
                    && self.project_search_field == ProjectSearchField::Replace,
            );
            if il.right_search_replace_btn.width > 1.0 {
                let can_replace = !self.project_search_query.trim().is_empty();
                ui::button(
                    &mut quads,
                    &mut labels,
                    ButtonSpec {
                        rect: il.right_search_replace_btn,
                        label: "Replace All",
                        kind: ButtonKind::Secondary,
                        enabled: can_replace,
                        hovered: can_replace && il.right_search_replace_btn.contains(cx, cy),
                        focused: false,
                    },
                    theme,
                    tokens,
                );
            }
            let body = il.right_body;
            let rpad = ui::px(10.0, scale);
            if let Some(err) = &self.project_search_error {
                labels.push(Label {
                    text: format!("Invalid regex: {err}"),
                    x: body.x + rpad,
                    y: body.y + ui::px(14.0, scale),
                    width: (body.width - rpad * 2.0).max(1.0),
                    font_size: tokens.caption,
                    color: theme.ansi[1],
                    bold: false,
                });
            } else if self.project_search_loading {
                labels.push(Label {
                    text: "Searching workspace…".to_owned(),
                    x: body.x + rpad,
                    y: body.y + ui::px(14.0, scale),
                    width: (body.width - rpad * 2.0).max(1.0),
                    font_size: tokens.small,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            } else if self.project_search_results.is_empty() {
                let msg = if self.project_search_query.trim().is_empty() {
                    "Press Cmd/Ctrl+Shift+F or type above and hit Enter."
                } else {
                    "No matches found."
                };
                labels.push(Label {
                    text: msg.to_owned(),
                    x: body.x + rpad,
                    y: body.y + ui::px(14.0, scale),
                    width: (body.width - rpad * 2.0).max(1.0),
                    font_size: tokens.small,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            } else {
                for hit in &self.layout.search_result_hits {
                    let Some(m) = self.project_search_results.get(hit.index) else {
                        continue;
                    };
                    if hit.rect.contains(cx, cy) {
                        quads.push(Quad::rounded(
                            hit.rect.x,
                            hit.rect.y,
                            hit.rect.width,
                            hit.rect.height,
                            ui::px(4.0, scale),
                            to_linear(theme.sidebar_hover, 1.0),
                        ));
                    }
                    labels.push(Label {
                        text: format!("{}:{}", m.rel_path, m.line),
                        x: hit.rect.x + ui::px(6.0, scale),
                        y: hit.rect.y + ui::px(4.0, scale),
                        width: (hit.rect.width - ui::px(12.0, scale)).max(1.0),
                        font_size: tokens.caption,
                        color: theme.accent,
                        bold: true,
                    });
                    labels.push(Label {
                        text: m.preview.clone(),
                        x: hit.rect.x + ui::px(6.0, scale),
                        y: hit.rect.y + ui::px(20.0, scale),
                        width: (hit.rect.width - ui::px(12.0, scale)).max(1.0),
                        font_size: tokens.caption,
                        color: theme.sidebar_text,
                        bold: false,
                    });
                }
                if self.project_search_results.len() > self.layout.search_result_hits.len() {
                    let track = Rect::new(
                        body.right() - ui::px(6.0, scale),
                        body.y + ui::px(6.0, scale),
                        ui::px(4.0, scale),
                        (body.height - ui::px(12.0, scale)).max(1.0),
                    );
                    ui::scrollbar(
                        &mut quads,
                        track,
                        self.project_search_scroll,
                        self.project_search_results.len(),
                        self.layout.search_result_hits.len(),
                        theme,
                        scale,
                    );
                }
            }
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
                    if detail.files.len() > self.layout.change_rows.len() {
                        let track = Rect::new(
                            body.right() - ui::px(6.0, scale),
                            body.y + ui::px(6.0, scale),
                            ui::px(4.0, scale),
                            (body.height - ui::px(12.0, scale)).max(1.0),
                        );
                        ui::scrollbar(
                            &mut quads,
                            track,
                            self.changes_scroll,
                            detail.files.len(),
                            self.layout.change_rows.len(),
                            theme,
                            scale,
                        );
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
                Some(IdeTab::Editor {
                    path,
                    editor,
                    external_conflict,
                    ..
                }) => {
                    let rel = path
                        .strip_prefix(&root)
                        .unwrap_or(path)
                        .display()
                        .to_string();
                    let status = match (editor.dirty, *external_conflict) {
                        (true, true) => " · Modified · Changed on disk",
                        (true, false) => " · Modified",
                        (false, true) => " · Changed on disk",
                        (false, false) => "",
                    };
                    let mc = if editor.has_extra_cursors() {
                        format!(" · {} cursors", editor.extra_cursors.len() + 1)
                    } else {
                        String::new()
                    };
                    format!(
                        "{rel}   ·   Ln {}, Col {}{mc}{status}",
                        editor.cursor_row + 1,
                        editor.cursor_col + 1
                    )
                }
                Some(IdeTab::Image { path, viewer }) => {
                    let rel = path
                        .strip_prefix(&root)
                        .unwrap_or(path)
                        .display()
                        .to_string();
                    format!("{rel}   ·   {}", viewer.summary())
                }
                Some(IdeTab::LargeFile { path, viewer }) => {
                    let rel = path
                        .strip_prefix(&root)
                        .unwrap_or(path)
                        .display()
                        .to_string();
                    format!("{rel}   ·   {}", viewer.summary())
                }
                Some(IdeTab::Hex { path, viewer }) => {
                    let rel = path
                        .strip_prefix(&root)
                        .unwrap_or(path)
                        .display()
                        .to_string();
                    format!("{rel}   ·   {}", viewer.summary())
                }
                Some(IdeTab::Diff) => self
                    .diff_detail
                    .as_ref()
                    .and_then(|d| d.files.get(self.diff_file_index))
                    .map(|f| {
                        format!(
                            "Diff: {}   (+{} -{})   ·   Click any line to comment to Agent",
                            f.path, f.additions, f.deletions
                        )
                    })
                    .unwrap_or_else(|| "Working Tree Diff".to_owned()),
                _ => String::new(),
            };
            let bc_right = [
                self.layout.breadcrumb_wrap,
                self.layout.breadcrumb_format,
                self.layout.breadcrumb_ask_agent,
                self.layout.breadcrumb_view_mode,
                self.layout.breadcrumb_save,
                self.layout.breadcrumb_diff_mode,
                self.layout.breadcrumb_open_file,
            ]
            .into_iter()
            .filter(|r| r.width > 1.0)
            .map(|r| r.x - ui::px(8.0, scale))
            .fold(bc.right() - ui::px(10.0, scale), f32::min);
            labels.push(Label {
                text: bc_text,
                x: bc.x + ui::px(12.0, scale),
                y: bc.y + ((bc.height - tokens.caption) / 2.0).max(0.0),
                width: (bc_right - bc.x - ui::px(12.0, scale)).max(1.0),
                font_size: tokens.caption,
                color: theme.sidebar_text_dim,
                bold: false,
            });
            if self.layout.breadcrumb_wrap.width > 1.0 {
                ui::button(
                    &mut quads,
                    &mut labels,
                    ButtonSpec {
                        rect: self.layout.breadcrumb_wrap,
                        label: "Wrap",
                        kind: if self.word_wrap {
                            ButtonKind::Primary
                        } else {
                            ButtonKind::Secondary
                        },
                        enabled: true,
                        hovered: self.layout.breadcrumb_wrap.contains(cx, cy),
                        focused: false,
                    },
                    theme,
                    tokens,
                );
            }
            if self.layout.breadcrumb_format.width > 1.0 {
                ui::button(
                    &mut quads,
                    &mut labels,
                    ButtonSpec {
                        rect: self.layout.breadcrumb_format,
                        label: "Format",
                        kind: ButtonKind::Secondary,
                        enabled: true,
                        hovered: self.layout.breadcrumb_format.contains(cx, cy),
                        focused: false,
                    },
                    theme,
                    tokens,
                );
            }
            if self.layout.breadcrumb_ask_agent.width > 1.0 {
                ui::button(
                    &mut quads,
                    &mut labels,
                    ButtonSpec {
                        rect: self.layout.breadcrumb_ask_agent,
                        label: "Ask Agent",
                        kind: ButtonKind::Secondary,
                        enabled: true,
                        hovered: self.layout.breadcrumb_ask_agent.contains(cx, cy),
                        focused: false,
                    },
                    theme,
                    tokens,
                );
            }
            if self.layout.breadcrumb_view_mode.width > 1.0 {
                let vm = match self.tabs.get(self.active_tab) {
                    Some(IdeTab::Editor { view_mode, .. }) => *view_mode,
                    _ => EditorViewMode::Source,
                };
                ui::button(
                    &mut quads,
                    &mut labels,
                    ButtonSpec {
                        rect: self.layout.breadcrumb_view_mode,
                        label: vm.label(),
                        kind: if vm != EditorViewMode::Source {
                            ButtonKind::Primary
                        } else {
                            ButtonKind::Secondary
                        },
                        enabled: true,
                        hovered: self.layout.breadcrumb_view_mode.contains(cx, cy),
                        focused: false,
                    },
                    theme,
                    tokens,
                );
            }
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
            if self.layout.breadcrumb_diff_mode.width > 1.0 {
                ui::button(
                    &mut quads,
                    &mut labels,
                    ButtonSpec {
                        rect: self.layout.breadcrumb_diff_mode,
                        label: self.diff_mode.label(),
                        kind: if self.diff_mode == DiffViewMode::SideBySide {
                            ButtonKind::Primary
                        } else {
                            ButtonKind::Secondary
                        },
                        enabled: true,
                        hovered: self.layout.breadcrumb_diff_mode.contains(cx, cy),
                        focused: false,
                    },
                    theme,
                    tokens,
                );
            }
            if self.layout.breadcrumb_open_file.width > 1.0 {
                ui::button(
                    &mut quads,
                    &mut labels,
                    ButtonSpec {
                        rect: self.layout.breadcrumb_open_file,
                        label: "Open File",
                        kind: ButtonKind::Secondary,
                        enabled: true,
                        hovered: self.layout.breadcrumb_open_file.contains(cx, cy),
                        focused: false,
                    },
                    theme,
                    tokens,
                );
            }
        }

        // 3b. In-File Find Bar (Cmd/Ctrl+F)
        if let Some(fb) = self.layout.find_bar {
            quads.push(Quad::new(
                fb.x,
                fb.y,
                fb.width,
                fb.height,
                to_linear(
                    ui::mix(theme.sidebar_background, theme.background, 0.35),
                    1.0,
                ),
            ));
            quads.push(Quad::new(
                fb.x,
                fb.bottom() - 1.0,
                fb.width,
                1.0,
                to_linear(theme.border, 0.8),
            ));
            ui::button(
                &mut quads,
                &mut labels,
                ButtonSpec {
                    rect: self.layout.find_replace_toggle,
                    label: if self.file_find.replace_open {
                        "▾"
                    } else {
                        "▸"
                    },
                    kind: ButtonKind::Ghost,
                    enabled: true,
                    hovered: self.layout.find_replace_toggle.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
            let fin = self.layout.find_input;
            let find_focused =
                self.file_find.focused && self.file_find.focus_field == FindField::Find;
            quads.push(Quad::rounded(
                fin.x,
                fin.y,
                fin.width,
                fin.height,
                ui::px(4.0, scale),
                to_linear(theme.background, 1.0),
            ));
            quads.push(Quad::new(
                fin.x,
                fin.bottom() - ui::px(1.5, scale),
                fin.width,
                ui::px(1.5, scale),
                to_linear(
                    if find_focused {
                        theme.accent
                    } else {
                        theme.border
                    },
                    1.0,
                ),
            ));
            let q_disp = if self.file_find.query.is_empty() {
                "Find in file…".to_owned()
            } else if find_focused {
                format!("{}|", self.file_find.query)
            } else {
                self.file_find.query.clone()
            };
            labels.push(Label {
                text: q_disp,
                x: fin.x + ui::px(7.0, scale),
                y: fin.y + ((fin.height - tokens.small) / 2.0).max(0.0),
                width: (fin.width - ui::px(14.0, scale)).max(1.0),
                font_size: tokens.small,
                color: if self.file_find.query.is_empty() {
                    theme.sidebar_text_dim
                } else {
                    theme.foreground
                },
                bold: false,
            });
            let count_text = if self.file_find.regex_error.is_some() {
                "Regex!".to_owned()
            } else if self.file_find.query.is_empty() {
                String::new()
            } else if self.file_find.matches.is_empty() {
                "0/0".to_owned()
            } else {
                format!(
                    "{}/{}",
                    self.file_find.current + 1,
                    self.file_find.matches.len()
                )
            };
            if !count_text.is_empty() {
                labels.push(Label {
                    text: count_text,
                    x: fin.right() + ui::px(8.0, scale),
                    y: fin.y + ((fin.height - tokens.caption) / 2.0).max(0.0),
                    width: ui::px(56.0, scale),
                    font_size: tokens.caption,
                    color: if self.file_find.matches.is_empty()
                        || self.file_find.regex_error.is_some()
                    {
                        theme.ansi[1]
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: false,
                });
            }
            for (rect, lbl, kind) in [
                (
                    self.layout.find_case,
                    "Aa",
                    if self.file_find.case_sensitive {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Secondary
                    },
                ),
                (
                    self.layout.find_whole_word,
                    "ab",
                    if self.file_find.whole_word {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Secondary
                    },
                ),
                (
                    self.layout.find_regex,
                    ".*",
                    if self.file_find.regex {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Secondary
                    },
                ),
                (self.layout.find_prev, "‹", ButtonKind::Secondary),
                (self.layout.find_next, "›", ButtonKind::Secondary),
                (self.layout.find_close, "×", ButtonKind::Ghost),
            ] {
                ui::button(
                    &mut quads,
                    &mut labels,
                    ButtonSpec {
                        rect,
                        label: lbl,
                        kind,
                        enabled: true,
                        hovered: rect.contains(cx, cy),
                        focused: false,
                    },
                    theme,
                    tokens,
                );
            }
            if self.file_find.replace_open && self.layout.replace_input.width > 1.0 {
                let rin = self.layout.replace_input;
                let repl_focused =
                    self.file_find.focused && self.file_find.focus_field == FindField::Replace;
                quads.push(Quad::rounded(
                    rin.x,
                    rin.y,
                    rin.width,
                    rin.height,
                    ui::px(4.0, scale),
                    to_linear(theme.background, 1.0),
                ));
                quads.push(Quad::new(
                    rin.x,
                    rin.bottom() - ui::px(1.5, scale),
                    rin.width,
                    ui::px(1.5, scale),
                    to_linear(
                        if repl_focused {
                            theme.accent
                        } else {
                            theme.border
                        },
                        1.0,
                    ),
                ));
                let r_disp = if self.file_find.replace_query.is_empty() {
                    if repl_focused {
                        "|".to_owned()
                    } else {
                        "Replace with…".to_owned()
                    }
                } else if repl_focused {
                    format!("{}|", self.file_find.replace_query)
                } else {
                    self.file_find.replace_query.clone()
                };
                labels.push(Label {
                    text: r_disp,
                    x: rin.x + ui::px(7.0, scale),
                    y: rin.y + ((rin.height - tokens.small) / 2.0).max(0.0),
                    width: (rin.width - ui::px(14.0, scale)).max(1.0),
                    font_size: tokens.small,
                    color: if self.file_find.replace_query.is_empty() && !repl_focused {
                        theme.sidebar_text_dim
                    } else {
                        theme.foreground
                    },
                    bold: false,
                });
                let has_matches = !self.file_find.matches.is_empty();
                for (rect, lbl) in [
                    (self.layout.btn_replace, "Replace"),
                    (self.layout.btn_replace_all, "All"),
                ] {
                    ui::button(
                        &mut quads,
                        &mut labels,
                        ButtonSpec {
                            rect,
                            label: lbl,
                            kind: ButtonKind::Secondary,
                            enabled: has_matches,
                            hovered: has_matches && rect.contains(cx, cy),
                            focused: false,
                        },
                        theme,
                        tokens,
                    );
                }
            }
        }

        // 3c. External modification conflict banner (when active dirty buffer changed on disk)
        self.layout.conflict_banner = ConflictBannerLayout::default();
        if matches!(
            self.tabs.get(self.active_tab),
            Some(IdeTab::Editor {
                external_conflict: true,
                ..
            })
        ) {
            let bh = ui::px(28.0, scale);
            let banner_area = Rect::new(
                self.layout.center_body.x,
                (self.layout.center_body.y - bh).max(0.0),
                self.layout.center_body.width,
                bh,
            );
            self.layout.conflict_banner = render_extra::draw_conflict_banner(
                banner_area,
                &mut quads,
                &mut labels,
                theme,
                tokens,
                scale,
                (cx, cy),
            );
        }

        // 4. Center Workspace
        let modal_occlusion = if self.quick_open.open
            || self.outline_modal.is_some()
            || self.rename_symbol.is_some()
            || self.definition_picker.is_some()
            || self.close_confirm.is_some()
            || self.create_path.is_some()
            || self.rename_path.is_some()
            || self.delete_confirm.is_some()
        {
            Some(self.layout.overlay_card)
        } else if let Some(menu_layout) = self.file_menu_layout() {
            Some(menu_layout.rect)
        } else if self.ide.has_modal_open() {
            Some(self.ide.last_layout.modal_card)
        } else {
            None
        };

        self.layout.image_toolbar = ImageToolbarLayout::default();
        self.layout.json_bar = JsonBarLayout::default();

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
                        if let Some(link) = &self.hovered_term_link
                            && link.pane == pid
                        {
                            push_term_link_underline(
                                &mut quads,
                                content,
                                term,
                                &link.range,
                                metrics,
                                theme.accent,
                                scale,
                            );
                        }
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
                Some(IdeTab::Editor { .. }) => {
                    let preview_kind = self
                        .tabs
                        .get(self.active_tab)
                        .and_then(IdeTab::file_path)
                        .and_then(viewers::structured_preview_for);
                    let (ed_path, view_mode, preview_scroll, preview_scroll_col, ed_rev) =
                        match self.tabs.get(self.active_tab) {
                            Some(IdeTab::Editor {
                                path,
                                editor,
                                view_mode,
                                preview_scroll,
                                preview_scroll_col,
                                ..
                            }) => (
                                path.clone(),
                                if preview_kind.is_some() {
                                    *view_mode
                                } else {
                                    EditorViewMode::Source
                                },
                                *preview_scroll,
                                *preview_scroll_col,
                                editor.revision,
                            ),
                            _ => unreachable!(),
                        };

                    // Left / Full Source Editor
                    if view_mode != EditorViewMode::Preview
                        && let Some(IdeTab::Editor { editor, .. }) = self.tabs.get(self.active_tab)
                    {
                        let ed_area = self.active_editor_area();
                        let pad = ui::px(10.0, scale);
                        let digits = editor.gutter_digits();
                        let gutter_w = (digits as f32 * metrics.width).ceil();
                        let gutter_gap = ui::px(12.0, scale);
                        let gutter_rect = Rect::new(
                            ed_area.x + pad,
                            ed_area.y + pad,
                            gutter_w,
                            (ed_area.height - pad * 2.0).max(1.0),
                        );
                        let body_rect = Rect::new(
                            gutter_rect.right() + gutter_gap,
                            ed_area.y + pad,
                            (ed_area.right() - pad - gutter_rect.right() - gutter_gap).max(1.0),
                            (ed_area.height - pad * 2.0).max(1.0),
                        );
                        let text_cols = (body_rect.width / metrics.width).floor().max(1.0) as usize;
                        let fold_count = editor.folded_regions.len();
                        let body_key = EditorBodyCacheKey {
                            tab_index: self.active_tab,
                            revision: editor.revision,
                            scroll_row: editor.scroll_row,
                            scroll_col: editor.scroll_col,
                            highlight_lines: editor.highlight.len(),
                            highlight_dirty: editor.highlight_dirty,
                            word_wrap: editor.word_wrap,
                            fold_count,
                            width_px: body_rect.width.round() as i32,
                            height_px: body_rect.height.round() as i32,
                        };
                        let gutter_key = EditorGutterCacheKey {
                            tab_index: self.active_tab,
                            scroll_row: editor.scroll_row,
                            cursor_row: editor.cursor_row,
                            line_count: editor.lines.len(),
                            word_wrap: editor.word_wrap,
                            fold_count,
                            width_px: gutter_rect.width.round() as i32,
                            height_px: gutter_rect.height.round() as i32,
                        };
                        let show_cursor = !self.focus_split_agent && !self.focus_split_editor;
                        let (gutter_frame, gutter_dirty, body_frame, body_dirty) =
                            match &mut self.editor_cache {
                                Some(cached) if cached.body_key == body_key => {
                                    let (g_frame, g_dirty) = if cached.gutter_key == gutter_key {
                                        (cached.gutter.clone(), false)
                                    } else {
                                        let g = Arc::new(editor.build_gutter_frame_for_cols(
                                            gutter_rect,
                                            digits,
                                            text_cols,
                                            metrics,
                                            theme,
                                        ));
                                        cached.gutter_key = gutter_key;
                                        cached.gutter = g.clone();
                                        (g, true)
                                    };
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
                                    let gutter = Arc::new(editor.build_gutter_frame_for_cols(
                                        gutter_rect,
                                        digits,
                                        text_cols,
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
                            Rect::new(ed_area.x, body_rect.y, ed_area.width, body_rect.height),
                            body_frame.as_ref(),
                            metrics,
                            theme,
                            &mut quads,
                        );
                        if self.file_find.open && !self.file_find.matches.is_empty() {
                            editor.push_search_match_quads(
                                body_rect,
                                body_frame.as_ref(),
                                metrics,
                                theme,
                                &self.file_find.matches,
                                self.file_find.current,
                                &mut quads,
                            );
                        }
                        let git_diff = self.git_gutters.get(&ed_path);
                        if let Some(diff) = git_diff {
                            render_extra::push_git_gutter_quads(
                                editor,
                                diff,
                                gutter_rect,
                                body_frame.as_ref(),
                                metrics,
                                theme,
                                scale,
                                &mut quads,
                            );
                        }
                        let diags = self
                            .lsp_diagnostics
                            .get(&ed_path)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        if !diags.is_empty() {
                            render_extra::push_lsp_diagnostic_quads(
                                editor,
                                diags,
                                gutter_rect,
                                body_rect,
                                body_frame.as_ref(),
                                metrics,
                                theme,
                                scale,
                                &mut quads,
                            );
                        }
                        if let Some(sym) = &self.hovered_symbol {
                            let vis_rows =
                                editor.visible_visual_rows(body_frame.rows.len(), body_frame.cols);
                            let start_vcol = editor.line_col_to_visual(sym.row, sym.col_start);
                            let end_vcol = editor.line_col_to_visual(sym.row, sym.col_end);
                            for (row_idx, vr) in vis_rows.iter().enumerate() {
                                if vr.logical_row != sym.row {
                                    continue;
                                }
                                let seg_start = if editor.word_wrap {
                                    vr.vcol_start
                                } else {
                                    editor.scroll_col
                                };
                                let seg_end = if editor.word_wrap {
                                    vr.vcol_end
                                } else {
                                    seg_start + body_frame.cols
                                };
                                if end_vcol <= seg_start || start_vcol >= seg_end {
                                    continue;
                                }
                                let vis_start = start_vcol.saturating_sub(seg_start);
                                let vis_end = end_vcol
                                    .min(seg_end)
                                    .saturating_sub(seg_start)
                                    .min(body_frame.cols);
                                if vis_end > vis_start {
                                    let sx = body_rect.x + vis_start as f32 * metrics.width;
                                    let sy = body_rect.y + row_idx as f32 * metrics.height;
                                    let sw = (vis_end - vis_start) as f32 * metrics.width;
                                    quads.push(Quad::rounded(
                                        sx,
                                        sy,
                                        sw,
                                        metrics.height,
                                        ui::px(2.0, scale),
                                        to_linear(theme.accent, 0.14),
                                    ));
                                    let ul_h = ui::px(1.5, scale).max(1.0);
                                    quads.push(Quad::new(
                                        sx,
                                        sy + metrics.height - ul_h,
                                        sw,
                                        ul_h,
                                        to_linear(theme.accent, 0.95),
                                    ));
                                }
                            }
                        }
                        push_frame_quads(
                            &mut quads,
                            body_rect,
                            body_frame.as_ref(),
                            metrics,
                            theme,
                            scale,
                        );
                        let track = Rect::new(
                            ed_area.right() - ui::px(7.0, scale),
                            body_rect.y,
                            ui::px(5.0, scale),
                            body_rect.height,
                        );
                        if editor.lines.len() > body_frame.rows.len() {
                            ui::scrollbar(
                                &mut quads,
                                track,
                                editor.scroll_row,
                                editor.lines.len(),
                                body_frame.rows.len(),
                                theme,
                                scale,
                            );
                        }
                        render_extra::push_overview_ruler_marks(
                            track,
                            editor.lines.len(),
                            editor.cursor_row,
                            if self.file_find.open {
                                &self.file_find.matches
                            } else {
                                &[]
                            },
                            git_diff,
                            diags,
                            theme,
                            &mut quads,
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

                    // Right / Full Structured Preview (Markdown / CSV / JSON)
                    if view_mode != EditorViewMode::Source
                        && let Some(pk) = preview_kind
                    {
                        let preview_area = if view_mode == EditorViewMode::SplitPreview {
                            let half = (body.width * 0.5).round();
                            quads.push(Quad::new(
                                body.x + half,
                                body.y,
                                1.0,
                                body.height,
                                to_linear(theme.border, 1.0),
                            ));
                            Rect::new(
                                body.x + half + 1.0,
                                body.y,
                                (body.width - half - 1.0).max(1.0),
                                body.height,
                            )
                        } else {
                            body
                        };
                        match pk {
                            StructuredPreviewKind::Markdown => {
                                let cache_hit =
                                    self.md_preview_cache.as_ref().is_some_and(|(p, r, t, _)| {
                                        p == &ed_path && *r == ed_rev && t == &config.theme_name
                                    });
                                if !cache_hit
                                    && let Some(IdeTab::Editor { editor, .. }) =
                                        self.tabs.get(self.active_tab)
                                {
                                    let blocks = viewers::parse_markdown(&editor.lines, theme);
                                    self.md_preview_cache = Some((
                                        ed_path.clone(),
                                        ed_rev,
                                        config.theme_name.clone(),
                                        blocks,
                                    ));
                                }
                                if let Some((_, _, _, blocks)) = &self.md_preview_cache {
                                    let max_scroll = render_extra::draw_markdown_preview(
                                        blocks,
                                        preview_area,
                                        preview_scroll,
                                        &mut quads,
                                        &mut labels,
                                        theme,
                                        tokens,
                                        scale,
                                    );
                                    if let Some(IdeTab::Editor { preview_scroll, .. }) =
                                        self.tabs.get_mut(self.active_tab)
                                    {
                                        *preview_scroll = preview_scroll.clamp(0.0, max_scroll);
                                    }
                                }
                            }
                            StructuredPreviewKind::CsvTable => {
                                let cache_hit = self
                                    .csv_preview_cache
                                    .as_ref()
                                    .is_some_and(|(p, r, _)| p == &ed_path && *r == ed_rev);
                                if !cache_hit
                                    && let Some(IdeTab::Editor { editor, .. }) =
                                        self.tabs.get(self.active_tab)
                                {
                                    let table = viewers::CsvTable::parse(&ed_path, &editor.lines);
                                    self.csv_preview_cache = Some((ed_path.clone(), ed_rev, table));
                                }
                                if let Some((_, _, table)) = &self.csv_preview_cache {
                                    let max_r = table.rows.len().saturating_sub(1);
                                    let srow = (preview_scroll as usize).min(max_r);
                                    let scol = preview_scroll_col
                                        .min(table.col_widths.len().saturating_sub(1));
                                    render_extra::draw_csv_table(
                                        table,
                                        preview_area,
                                        srow,
                                        scol,
                                        &mut quads,
                                        &mut labels,
                                        theme,
                                        tokens,
                                        scale,
                                    );
                                }
                            }
                            StructuredPreviewKind::Json => {
                                let cache_hit = self
                                    .json_preview_cache
                                    .as_ref()
                                    .is_some_and(|(p, r, _)| p == &ed_path && *r == ed_rev);
                                if !cache_hit
                                    && let Some(IdeTab::Editor { editor, .. }) =
                                        self.tabs.get(self.active_tab)
                                {
                                    let info = viewers::JsonInspection::analyze(&editor.lines);
                                    self.json_preview_cache = Some((ed_path.clone(), ed_rev, info));
                                }
                                if let Some((_, _, info)) = &self.json_preview_cache {
                                    let max_r = info.pretty_lines.len().saturating_sub(1);
                                    let srow = (preview_scroll as usize).min(max_r);
                                    self.layout.json_bar = render_extra::draw_json_preview(
                                        info,
                                        preview_area,
                                        srow,
                                        &mut quads,
                                        &mut labels,
                                        theme,
                                        tokens,
                                        scale,
                                        (cx, cy),
                                    );
                                }
                            }
                        }
                    }
                }
                Some(IdeTab::Image { .. }) => {
                    if let Some(IdeTab::Image { path, viewer }) = self.tabs.get_mut(self.active_tab)
                    {
                        let allow_source = path
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
                        self.layout.image_toolbar = render_extra::draw_image_viewer(
                            viewer,
                            body,
                            &mut quads,
                            &mut labels,
                            &mut images,
                            theme,
                            tokens,
                            scale,
                            (cx, cy),
                            allow_source,
                        );
                    }
                }
                Some(IdeTab::LargeFile { .. }) => {
                    if let Some(IdeTab::LargeFile { viewer, .. }) =
                        self.tabs.get_mut(self.active_tab)
                    {
                        let pad = ui::px(10.0, scale);
                        let body_rect = Rect::new(
                            body.x + pad,
                            body.y + pad,
                            (body.width - pad * 2.0 - ui::px(8.0, scale)).max(1.0),
                            (body.height - pad * 2.0).max(1.0),
                        );
                        let frame = Arc::new(render_extra::build_large_file_frame(
                            viewer, body_rect, metrics, theme,
                        ));
                        let total = viewer.line_count();
                        if total > frame.rows.len() {
                            let track = Rect::new(
                                body.right() - ui::px(7.0, scale),
                                body_rect.y,
                                ui::px(5.0, scale),
                                body_rect.height,
                            );
                            ui::scrollbar(
                                &mut quads,
                                track,
                                viewer.scroll_row,
                                total,
                                frame.rows.len(),
                                theme,
                                scale,
                            );
                        }
                        owned_frames.push(OwnedPaneLayer {
                            id: VIEWER_TEXT_LAYER_ID,
                            content: body_rect,
                            frame,
                            dirty: true,
                            dirty_rows: None,
                        });
                    }
                }
                Some(IdeTab::Hex { .. }) => {
                    if let Some(IdeTab::Hex { viewer, .. }) = self.tabs.get(self.active_tab) {
                        let pad = ui::px(10.0, scale);
                        let body_rect = Rect::new(
                            body.x + pad,
                            body.y + pad,
                            (body.width - pad * 2.0 - ui::px(8.0, scale)).max(1.0),
                            (body.height - pad * 2.0).max(1.0),
                        );
                        let frame = Arc::new(render_extra::build_hex_viewer_frame(
                            viewer, body_rect, metrics, theme,
                        ));
                        let total = viewer.total_rows();
                        if total > frame.rows.len() {
                            let track = Rect::new(
                                body.right() - ui::px(7.0, scale),
                                body_rect.y,
                                ui::px(5.0, scale),
                                body_rect.height,
                            );
                            ui::scrollbar(
                                &mut quads,
                                track,
                                viewer.scroll_row,
                                total,
                                frame.rows.len(),
                                theme,
                                scale,
                            );
                        }
                        owned_frames.push(OwnedPaneLayer {
                            id: VIEWER_TEXT_LAYER_ID,
                            content: body_rect,
                            frame,
                            dirty: true,
                            dirty_rows: None,
                        });
                    }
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
                            mode: self.diff_mode,
                            scroll_row: self.diff_scroll_row,
                            scroll_col: self.diff_scroll_col,
                            width_px: body_rect.width.round() as i32,
                            height_px: body_rect.height.round() as i32,
                        };
                        let reserve_hunk = self.diff_mode == DiffViewMode::SideBySide;
                        let (panes, total_rows, hunk_overlays, dirty) = match &self.diff_cache {
                            Some(cached) if cached.key == key => {
                                quads.extend_from_slice(&cached.bg_quads);
                                (
                                    cached.panes.clone(),
                                    cached.total_rows,
                                    cached.hunk_overlays.clone(),
                                    false,
                                )
                            }
                            _ => {
                                let mut bg_quads = Vec::new();
                                let output = diff_view::build_file_diff(
                                    file,
                                    self.diff_mode,
                                    body_rect,
                                    metrics,
                                    theme,
                                    self.diff_scroll_row,
                                    self.diff_scroll_col,
                                    reserve_hunk,
                                    &mut bg_quads,
                                    scale,
                                );
                                let panes: Vec<(Rect, Arc<Frame>)> = output
                                    .panes
                                    .into_iter()
                                    .map(|(r, f)| (r, Arc::new(f)))
                                    .collect();
                                quads.extend_from_slice(&bg_quads);
                                self.diff_cache = Some(DiffFrameCache {
                                    key,
                                    panes: panes.clone(),
                                    total_rows: output.total_rows,
                                    hunk_overlays: output.hunk_overlays.clone(),
                                    bg_quads,
                                });
                                (panes, output.total_rows, output.hunk_overlays, true)
                            }
                        };
                        if reserve_hunk {
                            for overlay in &hunk_overlays {
                                labels.push(Label {
                                    text: overlay.header.clone(),
                                    x: overlay.rect.x + ui::px(6.0, scale),
                                    y: overlay.rect.y
                                        + (overlay.rect.height - tokens.caption * 1.35) * 0.5,
                                    width: (overlay.rect.width - ui::px(12.0, scale)).max(1.0),
                                    font_size: tokens.caption,
                                    color: theme.diff_hunk_text,
                                    bold: false,
                                });
                            }
                        }
                        let visible_rows = panes.first().map(|(_, f)| f.rows.len()).unwrap_or(0);
                        if total_rows > visible_rows {
                            let track = Rect::new(
                                body.right() - ui::px(7.0, scale),
                                body_rect.y,
                                ui::px(5.0, scale),
                                body_rect.height,
                            );
                            ui::scrollbar(
                                &mut quads,
                                track,
                                self.diff_scroll_row,
                                total_rows,
                                visible_rows,
                                theme,
                                scale,
                            );
                        }
                        for (idx, (pane_rect, frame)) in panes.into_iter().enumerate() {
                            owned_frames.push(OwnedPaneLayer {
                                id: if idx == 0 {
                                    DIFF_BODY_LAYER_ID
                                } else {
                                    DIFF_RIGHT_LAYER_ID
                                },
                                content: pane_rect,
                                frame,
                                dirty,
                                dirty_rows: None,
                            });
                        }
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

            // Side-by-side Split Editor Pane
            if let Some(split_rect) = self.layout.center_split_editor
                && let Some(split_idx) = self.split_editor_tab
                && let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(split_idx)
            {
                let split_path = path.clone();
                quads.push(Quad::new(
                    split_rect.x - ui::px(2.0, scale),
                    split_rect.y,
                    ui::px(2.0, scale),
                    split_rect.height,
                    to_linear(
                        if self.focus_split_editor {
                            theme.accent
                        } else {
                            theme.border
                        },
                        1.0,
                    ),
                ));
                let hdr_h = ui::px(BREADCRUMB_HEIGHT, scale);
                let hdr = Rect::new(split_rect.x, split_rect.y, split_rect.width, hdr_h);
                quads.push(Quad::new(
                    hdr.x,
                    hdr.y,
                    hdr.width,
                    hdr.height,
                    to_linear(
                        ui::mix(theme.background, theme.sidebar_background, 0.45),
                        1.0,
                    ),
                ));
                quads.push(Quad::new(
                    hdr.x,
                    hdr.bottom() - 1.0,
                    hdr.width,
                    1.0,
                    to_linear(theme.border, 0.7),
                ));
                let root = self.active_cwd();
                let rel = split_path
                    .strip_prefix(&root)
                    .unwrap_or(&split_path)
                    .display()
                    .to_string();
                let dirty_mark = if editor.dirty { " · Modified" } else { "" };
                labels.push(Label {
                    text: format!(
                        "{rel}   ·   Ln {}, Col {}{dirty_mark}",
                        editor.cursor_row + 1,
                        editor.cursor_col + 1
                    ),
                    x: hdr.x + ui::px(12.0, scale),
                    y: hdr.y + ((hdr.height - tokens.caption) * 0.5).max(0.0),
                    width: (hdr.width - ui::px(24.0, scale)).max(1.0),
                    font_size: tokens.caption,
                    color: if self.focus_split_editor {
                        theme.foreground
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: self.focus_split_editor,
                });

                let ed_area = Rect::new(
                    split_rect.x,
                    hdr.bottom(),
                    split_rect.width,
                    (split_rect.height - hdr_h).max(1.0),
                );
                let pad = ui::px(10.0, scale);
                let digits = editor.gutter_digits();
                let gutter_w = (digits as f32 * metrics.width).ceil();
                let gutter_gap = ui::px(12.0, scale);
                let gutter_rect = Rect::new(
                    ed_area.x + pad,
                    ed_area.y + pad,
                    gutter_w,
                    (ed_area.height - pad * 2.0).max(1.0),
                );
                let body_rect = Rect::new(
                    gutter_rect.right() + gutter_gap,
                    ed_area.y + pad,
                    (ed_area.right() - pad - gutter_rect.right() - gutter_gap).max(1.0),
                    (ed_area.height - pad * 2.0).max(1.0),
                );
                let text_cols = (body_rect.width / metrics.width).floor().max(1.0) as usize;
                let fold_count = editor.folded_regions.len();
                let body_key = EditorBodyCacheKey {
                    tab_index: split_idx,
                    revision: editor.revision,
                    scroll_row: editor.scroll_row,
                    scroll_col: editor.scroll_col,
                    highlight_lines: editor.highlight.len(),
                    highlight_dirty: editor.highlight_dirty,
                    word_wrap: editor.word_wrap,
                    fold_count,
                    width_px: body_rect.width.round() as i32,
                    height_px: body_rect.height.round() as i32,
                };
                let gutter_key = EditorGutterCacheKey {
                    tab_index: split_idx,
                    scroll_row: editor.scroll_row,
                    cursor_row: editor.cursor_row,
                    line_count: editor.lines.len(),
                    word_wrap: editor.word_wrap,
                    fold_count,
                    width_px: gutter_rect.width.round() as i32,
                    height_px: gutter_rect.height.round() as i32,
                };
                let show_cursor = !self.focus_split_agent && self.focus_split_editor;
                let (gutter_frame, gutter_dirty, body_frame, body_dirty) = match &mut self
                    .split_editor_cache
                {
                    Some(cached) if cached.body_key == body_key => {
                        let (g_frame, g_dirty) = if cached.gutter_key == gutter_key {
                            (cached.gutter.clone(), false)
                        } else {
                            let g = Arc::new(editor.build_gutter_frame_for_cols(
                                gutter_rect,
                                digits,
                                text_cols,
                                metrics,
                                theme,
                            ));
                            cached.gutter_key = gutter_key;
                            cached.gutter = g.clone();
                            (g, true)
                        };
                        let rows = cached.body.rows.len();
                        let cols = cached.body.cols;
                        Arc::make_mut(&mut cached.body).cursor = if show_cursor {
                            editor.cursor_in_viewport(rows, cols)
                        } else {
                            None
                        };
                        (g_frame, g_dirty, cached.body.clone(), false)
                    }
                    _ => {
                        let gutter = Arc::new(editor.build_gutter_frame_for_cols(
                            gutter_rect,
                            digits,
                            text_cols,
                            metrics,
                            theme,
                        ));
                        let body_f =
                            Arc::new(editor.build_frame(body_rect, metrics, theme, show_cursor));
                        self.split_editor_cache = Some(EditorFrameCache {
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
                    Rect::new(ed_area.x, body_rect.y, ed_area.width, body_rect.height),
                    body_frame.as_ref(),
                    metrics,
                    theme,
                    &mut quads,
                );
                let git_diff = self.git_gutters.get(&split_path);
                if let Some(diff) = git_diff {
                    render_extra::push_git_gutter_quads(
                        editor,
                        diff,
                        gutter_rect,
                        body_frame.as_ref(),
                        metrics,
                        theme,
                        scale,
                        &mut quads,
                    );
                }
                let diags = self
                    .lsp_diagnostics
                    .get(&split_path)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if !diags.is_empty() {
                    render_extra::push_lsp_diagnostic_quads(
                        editor,
                        diags,
                        gutter_rect,
                        body_rect,
                        body_frame.as_ref(),
                        metrics,
                        theme,
                        scale,
                        &mut quads,
                    );
                }
                push_frame_quads(
                    &mut quads,
                    body_rect,
                    body_frame.as_ref(),
                    metrics,
                    theme,
                    scale,
                );
                let track = Rect::new(
                    ed_area.right() - ui::px(7.0, scale),
                    body_rect.y,
                    ui::px(5.0, scale),
                    body_rect.height,
                );
                if editor.lines.len() > body_frame.rows.len() {
                    ui::scrollbar(
                        &mut quads,
                        track,
                        editor.scroll_row,
                        editor.lines.len(),
                        body_frame.rows.len(),
                        theme,
                        scale,
                    );
                }
                render_extra::push_overview_ruler_marks(
                    track,
                    editor.lines.len(),
                    editor.cursor_row,
                    &[],
                    git_diff,
                    diags,
                    theme,
                    &mut quads,
                );
                owned_frames.push(OwnedPaneLayer {
                    id: SPLIT_EDITOR_GUTTER_LAYER_ID,
                    content: gutter_rect,
                    frame: gutter_frame,
                    dirty: gutter_dirty,
                    dirty_rows: None,
                });
                owned_frames.push(OwnedPaneLayer {
                    id: SPLIT_EDITOR_BODY_LAYER_ID,
                    content: body_rect,
                    frame: body_frame,
                    dirty: body_dirty,
                    dirty_rows: None,
                });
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
                    if let Some(link) = &self.hovered_term_link
                        && link.pane == agent_pane
                    {
                        push_term_link_underline(
                            &mut quads,
                            content,
                            term,
                            &link.range,
                            metrics,
                            theme.accent,
                            scale,
                        );
                    }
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
        if self.file_drop_hover {
            let rect = self.layout.center_body;
            if rect.width > 1.0 && rect.height > 1.0 {
                quads.push(Quad::new(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    to_linear(theme.accent, 0.08),
                ));
                let border_w = ui::px(2.0, scale).max(2.0);
                quads.push(Quad::new(
                    rect.x,
                    rect.y,
                    rect.width,
                    border_w,
                    to_linear(theme.accent, 0.85),
                ));
                quads.push(Quad::new(
                    rect.x,
                    rect.bottom() - border_w,
                    rect.width,
                    border_w,
                    to_linear(theme.accent, 0.85),
                ));
                quads.push(Quad::new(
                    rect.x,
                    rect.y,
                    border_w,
                    rect.height,
                    to_linear(theme.accent, 0.85),
                ));
                quads.push(Quad::new(
                    rect.right() - border_w,
                    rect.y,
                    border_w,
                    rect.height,
                    to_linear(theme.accent, 0.85),
                ));
            }
        }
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
        } else if let Some(idx) = self.focused_editor_tab_index()
            && let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(idx)
        {
            let lang = highlight::language_name(path);
            let enc = editor.encoding.label();
            let indent = editor.indent_style.label(editor.tab_width);
            let folds = if editor.folded_regions.is_empty() {
                String::new()
            } else {
                format!("  ·  {} folded", editor.folded_regions.len())
            };
            (
                format!(
                    "{lang}  ·  {enc}  ·  {indent}{folds}  ·  Cmd/Ctrl+Shift+O Outline · Shift+Alt+F Format · Alt+Z Wrap"
                ),
                theme.sidebar_text_dim,
            )
        } else if let Some(task) = self.ide.active_task() {
            let status = self
                .task_agent_state(task)
                .map(|s| s.label())
                .unwrap_or_else(|| task.status.label());
            (
                format!(
                    "{}  ·  {}  ·  {status}  ·  Cmd/Ctrl+P Files · Cmd/Ctrl+F Find · Cmd/Ctrl+Shift+F Search · Ctrl+G Line",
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
                    "{}  ·  Agent IDE  ·  Cmd/Ctrl+P Quick Open · Cmd/Ctrl+Shift+F Search · Cmd/Ctrl+Shift+N New Agent",
                    self.default_cwd.display()
                ),
                theme.sidebar_text_dim,
            )
        };
        let footer_text_right = if self.layout.footer_lsp_chip.width > 1.0 {
            self.layout.footer_lsp_chip.x - ui::px(10.0, scale)
        } else {
            ft.right() - ui::px(12.0, scale)
        };
        labels.push(Label {
            text: footer_text.0,
            x: ft.x + ui::px(12.0, scale),
            y: ft.y + ((ft.height - tokens.caption) / 2.0).max(0.0),
            width: (footer_text_right - ft.x - ui::px(12.0, scale)).max(1.0),
            font_size: tokens.caption,
            color: footer_text.1,
            bold: false,
        });
        if self.layout.footer_eol_chip.width > 1.0
            && let Some(idx) = self.focused_editor_tab_index()
            && let Some(IdeTab::Editor { path, editor, .. }) = self.tabs.get(idx)
        {
            let root = self.active_cwd();
            let diags = self
                .lsp_diagnostics
                .get(path)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let errs = diags
                .iter()
                .filter(|d| d.severity == lsp::DiagnosticSeverity::Error)
                .count();
            let warns = diags
                .iter()
                .filter(|d| d.severity == lsp::DiagnosticSeverity::Warning)
                .count();
            let lsp_lbl = match self.lsp.active_server_label(&root, path) {
                Some(srv) if errs > 0 || warns > 0 => format!("{srv} E:{errs} W:{warns}"),
                Some(srv) => format!("LSP: {srv}"),
                None if config.ide.lsp.enabled => "LSP: idle".to_owned(),
                None => "LSP: off".to_owned(),
            };
            ui::button(
                &mut quads,
                &mut labels,
                ButtonSpec {
                    rect: self.layout.footer_lsp_chip,
                    label: &lsp_lbl,
                    kind: if errs > 0 {
                        ButtonKind::Danger
                    } else if self.lsp.has_client_for(&root, path) {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Ghost
                    },
                    enabled: true,
                    hovered: self.layout.footer_lsp_chip.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
            ui::button(
                &mut quads,
                &mut labels,
                ButtonSpec {
                    rect: self.layout.footer_wrap_chip,
                    label: if self.word_wrap { "Wrap" } else { "NoWrap" },
                    kind: if self.word_wrap {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Ghost
                    },
                    enabled: true,
                    hovered: self.layout.footer_wrap_chip.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
            ui::button(
                &mut quads,
                &mut labels,
                ButtonSpec {
                    rect: self.layout.footer_eol_chip,
                    label: editor.line_ending.label(),
                    kind: ButtonKind::Ghost,
                    enabled: true,
                    hovered: self.layout.footer_eol_chip.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
        }

        // 6. Opaque modal overlay & floating LSP popovers (rendered into overlay_quads above images)
        let size = self.window.inner_size();
        let window_rect = Rect::new(0.0, 0.0, size.width as f32, size.height as f32);
        self.layout.completion_card = Rect::default();
        self.layout.completion_rows.clear();

        if let Some(card) = modal_occlusion {
            labels.retain(|label| {
                let lh = label.font_size * 1.35;
                label.x + label.width <= card.x
                    || label.x >= card.right()
                    || label.y + lh <= card.y
                    || label.y >= card.bottom()
            });
            if self.quick_open.open {
                self.draw_quick_open_modal(
                    &mut overlay_quads,
                    &mut labels,
                    window_rect,
                    card,
                    theme,
                    tokens,
                    scale,
                    (cx, cy),
                );
            } else if let Some(modal) = &self.outline_modal {
                let filtered = modal.filtered_indices();
                render_extra::draw_outline_modal(
                    &modal.query,
                    &modal.symbols,
                    &filtered,
                    modal.selected,
                    window_rect,
                    card,
                    &self.layout.overlay_rows,
                    &mut overlay_quads,
                    &mut labels,
                    theme,
                    tokens,
                    scale,
                    (cx, cy),
                );
            } else if let Some(modal) = &self.rename_symbol {
                render_extra::draw_rename_symbol_modal(
                    &modal.old_name,
                    &modal.input,
                    window_rect,
                    card,
                    self.layout.overlay_btn_primary,
                    self.layout.overlay_btn_cancel,
                    &mut overlay_quads,
                    &mut labels,
                    theme,
                    tokens,
                    scale,
                    (cx, cy),
                );
            } else if let Some(picker) = self.definition_picker.clone() {
                self.draw_definition_picker_modal(
                    &mut overlay_quads,
                    &mut labels,
                    window_rect,
                    card,
                    &picker,
                    theme,
                    tokens,
                    scale,
                    (cx, cy),
                );
            } else if let Some(confirm) = self.close_confirm.clone() {
                self.draw_close_confirm_modal(
                    &mut overlay_quads,
                    &mut labels,
                    window_rect,
                    card,
                    &confirm,
                    theme,
                    tokens,
                    scale,
                    (cx, cy),
                );
            } else if let Some(create) = self.create_path.clone() {
                self.draw_create_path_modal(
                    &mut overlay_quads,
                    &mut labels,
                    window_rect,
                    card,
                    &create,
                    theme,
                    tokens,
                    scale,
                    (cx, cy),
                );
            } else if let Some(rename) = self.rename_path.clone() {
                self.draw_rename_path_modal(
                    &mut overlay_quads,
                    &mut labels,
                    window_rect,
                    card,
                    &rename,
                    theme,
                    tokens,
                    scale,
                    (cx, cy),
                );
            } else if let Some(confirm) = self.delete_confirm.clone() {
                self.draw_delete_confirm_modal(
                    &mut overlay_quads,
                    &mut labels,
                    window_rect,
                    card,
                    &confirm,
                    theme,
                    tokens,
                    scale,
                    (cx, cy),
                );
            } else if self.ide.has_modal_open() {
                ide_mode::draw_modals(
                    &mut overlay_quads,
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
        } else if let Some(menu_layout) = self.file_menu_layout() {
            self.draw_file_menu(
                &mut overlay_quads,
                &mut labels,
                &menu_layout,
                theme,
                tokens,
                scale,
                (cx, cy),
            );
        } else {
            if let Some(hp) = &self.hover_popover {
                let _ = render_extra::draw_hover_popover(
                    &hp.text,
                    hp.anchor,
                    window_rect,
                    &mut overlay_quads,
                    &mut labels,
                    theme,
                    tokens,
                    scale,
                );
            }
            if let Some(cp) = &self.completion_popup {
                let (card, rows) = render_extra::draw_completion_popup(
                    &cp.items,
                    cp.selected,
                    cp.anchor,
                    window_rect,
                    &mut overlay_quads,
                    &mut labels,
                    theme,
                    tokens,
                    scale,
                );
                self.layout.completion_card = card;
                self.layout.completion_rows = rows;
            }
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
                dimmed: false,
            })
            .collect();

        let scene = Scene {
            panes: scene_panes,
            labels,
            quads,
            images,
            overlay_quads,
        };
        if let Err(error) = self.renderer.render(&scene, theme) {
            log::error!("ide window render failed: {error:#}");
        }
        let Scene {
            panes: _,
            mut labels,
            mut quads,
            ..
        } = scene;
        if labels.capacity() > 2048 {
            labels.clear();
            labels.shrink_to(512);
        }
        if quads.capacity() > 8192 {
            quads.clear();
            quads.shrink_to(2048);
        }
        self.label_scratch = labels;
        self.quad_scratch = quads;
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_quick_open_modal(
        &self,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
        window_rect: Rect,
        card: Rect,
        theme: &crate::term::color::Theme,
        tokens: Tokens,
        scale: f32,
        cursor: (f32, f32),
    ) {
        let (cx, cy) = cursor;
        draw_modal_shell(quads, window_rect, card, theme, scale);

        let pad = ui::px(12.0, scale);
        let input_rect = Rect::new(
            card.x + pad,
            card.y + pad,
            (card.width - pad * 2.0).max(1.0),
            ui::px(32.0, scale),
        );
        quads.push(Quad::rounded(
            input_rect.x,
            input_rect.y,
            input_rect.width,
            input_rect.height,
            ui::px(5.0, scale),
            to_linear(theme.background, 1.0),
        ));
        quads.push(Quad::new(
            input_rect.x,
            input_rect.bottom() - ui::px(1.5, scale),
            input_rect.width,
            ui::px(1.5, scale),
            to_linear(theme.accent, 1.0),
        ));
        let query_disp = if self.quick_open.query.is_empty() {
            "Quick Open: type filename or :line to jump…".to_owned()
        } else {
            format!("{}|", self.quick_open.query)
        };
        labels.push(Label {
            text: query_disp,
            x: input_rect.x + ui::px(10.0, scale),
            y: input_rect.y + ((input_rect.height - tokens.body) / 2.0).max(0.0),
            width: (input_rect.width - ui::px(20.0, scale)).max(1.0),
            font_size: tokens.body,
            color: if self.quick_open.query.is_empty() {
                theme.sidebar_text_dim
            } else {
                theme.foreground
            },
            bold: false,
        });

        let trimmed = self.quick_open.query.trim();
        if let Some(rest) = trimmed.strip_prefix(':') {
            let msg = match rest.trim().parse::<usize>() {
                Ok(n) if n > 0 => format!("Press Enter to jump to line {n}"),
                _ => "Type a line number (e.g. :42) and press Enter".to_owned(),
            };
            if let Some(row_rect) = self.layout.overlay_rows.first() {
                quads.push(Quad::rounded(
                    row_rect.x,
                    row_rect.y,
                    row_rect.width,
                    row_rect.height,
                    ui::px(4.0, scale),
                    to_linear(theme.sidebar_active, 1.0),
                ));
                labels.push(Label {
                    text: msg,
                    x: row_rect.x + ui::px(10.0, scale),
                    y: row_rect.y + ((row_rect.height - tokens.small) / 2.0).max(0.0),
                    width: (row_rect.width - ui::px(20.0, scale)).max(1.0),
                    font_size: tokens.small,
                    color: theme.accent,
                    bold: true,
                });
            }
            return;
        }

        let ranked = ide_search::rank_files(
            &self.workspace_files,
            trimmed,
            self.layout.overlay_rows.len(),
        );
        if ranked.is_empty() {
            if let Some(row_rect) = self.layout.overlay_rows.first() {
                labels.push(Label {
                    text: if self.workspace_files.is_empty() {
                        "Indexing workspace files…".to_owned()
                    } else {
                        "No matching files.".to_owned()
                    },
                    x: row_rect.x + ui::px(10.0, scale),
                    y: row_rect.y + ((row_rect.height - tokens.small) / 2.0).max(0.0),
                    width: (row_rect.width - ui::px(20.0, scale)).max(1.0),
                    font_size: tokens.small,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            }
            return;
        }

        for (idx, rel) in ranked.into_iter().enumerate() {
            let Some(&row_rect) = self.layout.overlay_rows.get(idx) else {
                break;
            };
            let selected = idx == self.quick_open.selected;
            let hovered = row_rect.contains(cx, cy);
            if selected || hovered {
                quads.push(Quad::rounded(
                    row_rect.x,
                    row_rect.y,
                    row_rect.width,
                    row_rect.height,
                    ui::px(4.0, scale),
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
                    row_rect.x,
                    row_rect.y + ui::px(4.0, scale),
                    ui::px(2.5, scale),
                    row_rect.height - ui::px(8.0, scale),
                    to_linear(theme.accent, 1.0),
                ));
            }
            let (file_name, parent) = match rel.rsplit_once('/') {
                Some((dir, name)) => (name, Some(dir)),
                None => (rel, None),
            };
            let name_w = (row_rect.width * 0.45).max(ui::px(110.0, scale));
            labels.push(Label {
                text: file_name.to_owned(),
                x: row_rect.x + ui::px(10.0, scale),
                y: row_rect.y + ((row_rect.height - tokens.small) / 2.0).max(0.0),
                width: name_w,
                font_size: tokens.small,
                color: if selected {
                    theme.foreground
                } else {
                    theme.sidebar_text
                },
                bold: selected,
            });
            if let Some(dir) = parent {
                labels.push(Label {
                    text: dir.to_owned(),
                    x: row_rect.x + ui::px(14.0, scale) + name_w,
                    y: row_rect.y + ((row_rect.height - tokens.caption) / 2.0).max(0.0),
                    width: (row_rect.width - name_w - ui::px(24.0, scale)).max(1.0),
                    font_size: tokens.caption,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_close_confirm_modal(
        &self,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
        window_rect: Rect,
        card: Rect,
        confirm: &CloseConfirmModal,
        theme: &crate::term::color::Theme,
        tokens: Tokens,
        scale: f32,
        cursor: (f32, f32),
    ) {
        let (cx, cy) = cursor;
        draw_modal_shell(quads, window_rect, card, theme, scale);
        let pad = ui::px(18.0, scale);
        labels.push(Label {
            text: format!("Save changes to {}?", confirm.filename),
            x: card.x + pad,
            y: card.y + pad,
            width: (card.width - pad * 2.0).max(1.0),
            font_size: tokens.section,
            color: theme.foreground,
            bold: true,
        });
        labels.push(Label {
            text: "Your unsaved edits will be lost if you discard them. (Enter: Save · D: Discard · Esc: Cancel)".to_owned(),
            x: card.x + pad,
            y: card.y + pad + ui::px(30.0, scale),
            width: (card.width - pad * 2.0).max(1.0),
            font_size: tokens.small,
            color: theme.sidebar_text_dim,
            bold: false,
        });
        for (rect, label, kind) in [
            (self.layout.overlay_btn_cancel, "Cancel", ButtonKind::Ghost),
            (
                self.layout.overlay_btn_secondary,
                "Discard",
                ButtonKind::Danger,
            ),
            (
                self.layout.overlay_btn_primary,
                "Save & Close",
                ButtonKind::Primary,
            ),
        ] {
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect,
                    label,
                    kind,
                    enabled: true,
                    hovered: rect.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_create_path_modal(
        &self,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
        window_rect: Rect,
        card: Rect,
        create: &CreatePathModal,
        theme: &crate::term::color::Theme,
        tokens: Tokens,
        scale: f32,
        cursor: (f32, f32),
    ) {
        let (cx, cy) = cursor;
        draw_modal_shell(quads, window_rect, card, theme, scale);
        let pad = ui::px(18.0, scale);
        labels.push(Label {
            text: if create.is_dir {
                "New Folder (relative path)".to_owned()
            } else {
                "New File (relative path)".to_owned()
            },
            x: card.x + pad,
            y: card.y + pad,
            width: (card.width - pad * 2.0).max(1.0),
            font_size: tokens.section,
            color: theme.foreground,
            bold: true,
        });
        let input_rect = Rect::new(
            card.x + pad,
            card.y + pad + ui::px(34.0, scale),
            (card.width - pad * 2.0).max(1.0),
            ui::px(32.0, scale),
        );
        quads.push(Quad::rounded(
            input_rect.x,
            input_rect.y,
            input_rect.width,
            input_rect.height,
            ui::px(5.0, scale),
            to_linear(theme.background, 1.0),
        ));
        quads.push(Quad::new(
            input_rect.x,
            input_rect.bottom() - ui::px(1.5, scale),
            input_rect.width,
            ui::px(1.5, scale),
            to_linear(theme.accent, 1.0),
        ));
        let disp = if create.input.is_empty() {
            if create.is_dir {
                "e.g. src/components".to_owned()
            } else {
                "e.g. src/utils.rs".to_owned()
            }
        } else {
            format!("{}|", create.input)
        };
        labels.push(Label {
            text: disp,
            x: input_rect.x + ui::px(10.0, scale),
            y: input_rect.y + ((input_rect.height - tokens.small) / 2.0).max(0.0),
            width: (input_rect.width - ui::px(20.0, scale)).max(1.0),
            font_size: tokens.small,
            color: if create.input.is_empty() {
                theme.sidebar_text_dim
            } else {
                theme.foreground
            },
            bold: false,
        });
        for (rect, label, kind) in [
            (self.layout.overlay_btn_cancel, "Cancel", ButtonKind::Ghost),
            (
                self.layout.overlay_btn_primary,
                "Create",
                ButtonKind::Primary,
            ),
        ] {
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect,
                    label,
                    kind,
                    enabled: true,
                    hovered: rect.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_rename_path_modal(
        &self,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
        window_rect: Rect,
        card: Rect,
        rename: &RenamePathModal,
        theme: &crate::term::color::Theme,
        tokens: Tokens,
        scale: f32,
        cursor: (f32, f32),
    ) {
        let (cx, cy) = cursor;
        draw_modal_shell(quads, window_rect, card, theme, scale);
        let pad = ui::px(18.0, scale);
        labels.push(Label {
            text: if rename.is_dir {
                "Rename Folder".to_owned()
            } else {
                "Rename File".to_owned()
            },
            x: card.x + pad,
            y: card.y + pad,
            width: (card.width - pad * 2.0).max(1.0),
            font_size: tokens.section,
            color: theme.foreground,
            bold: true,
        });
        let input_rect = Rect::new(
            card.x + pad,
            card.y + pad + ui::px(34.0, scale),
            (card.width - pad * 2.0).max(1.0),
            ui::px(32.0, scale),
        );
        quads.push(Quad::rounded(
            input_rect.x,
            input_rect.y,
            input_rect.width,
            input_rect.height,
            ui::px(5.0, scale),
            to_linear(theme.background, 1.0),
        ));
        quads.push(Quad::new(
            input_rect.x,
            input_rect.bottom() - ui::px(1.5, scale),
            input_rect.width,
            ui::px(1.5, scale),
            to_linear(theme.accent, 1.0),
        ));
        labels.push(Label {
            text: format!("{}|", rename.input),
            x: input_rect.x + ui::px(10.0, scale),
            y: input_rect.y + ((input_rect.height - tokens.small) / 2.0).max(0.0),
            width: (input_rect.width - ui::px(20.0, scale)).max(1.0),
            font_size: tokens.small,
            color: theme.foreground,
            bold: false,
        });
        for (rect, label, kind) in [
            (self.layout.overlay_btn_cancel, "Cancel", ButtonKind::Ghost),
            (
                self.layout.overlay_btn_primary,
                "Rename",
                ButtonKind::Primary,
            ),
        ] {
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect,
                    label,
                    kind,
                    enabled: true,
                    hovered: rect.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_delete_confirm_modal(
        &self,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
        window_rect: Rect,
        card: Rect,
        confirm: &DeletePathConfirmModal,
        theme: &crate::term::color::Theme,
        tokens: Tokens,
        scale: f32,
        cursor: (f32, f32),
    ) {
        let (cx, cy) = cursor;
        draw_modal_shell(quads, window_rect, card, theme, scale);
        let pad = ui::px(18.0, scale);
        labels.push(Label {
            text: format!(
                "Delete {} {}?",
                if confirm.is_dir { "folder" } else { "file" },
                confirm.display_name
            ),
            x: card.x + pad,
            y: card.y + pad,
            width: (card.width - pad * 2.0).max(1.0),
            font_size: tokens.section,
            color: theme.foreground,
            bold: true,
        });
        labels.push(Label {
            text: "This removes the item permanently from disk. (Enter: Delete · Esc: Cancel)"
                .to_owned(),
            x: card.x + pad,
            y: card.y + pad + ui::px(30.0, scale),
            width: (card.width - pad * 2.0).max(1.0),
            font_size: tokens.small,
            color: theme.sidebar_text_dim,
            bold: false,
        });
        for (rect, label, kind) in [
            (self.layout.overlay_btn_cancel, "Cancel", ButtonKind::Ghost),
            (
                self.layout.overlay_btn_primary,
                "Delete",
                ButtonKind::Danger,
            ),
        ] {
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect,
                    label,
                    kind,
                    enabled: true,
                    hovered: rect.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_file_menu(
        &self,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
        menu_layout: &IdeFileMenuLayout,
        theme: &crate::term::color::Theme,
        tokens: Tokens,
        scale: f32,
        cursor: (f32, f32),
    ) {
        let (cx, cy) = cursor;
        let r = menu_layout.rect;
        quads.push(Quad::rounded(
            r.x + ui::px(2.0, scale),
            r.y + ui::px(4.0, scale),
            r.width,
            r.height,
            ui::px(6.0, scale),
            [0.0, 0.0, 0.0, 0.35],
        ));
        quads.push(Quad::rounded(
            r.x,
            r.y,
            r.width,
            r.height,
            ui::px(6.0, scale),
            to_linear(theme.sidebar_background, 0.98),
        ));
        quads.push(Quad::new(
            r.x,
            r.y,
            r.width,
            1.0,
            to_linear(theme.border, 0.9),
        ));
        quads.push(Quad::new(
            r.x,
            r.bottom() - 1.0,
            r.width,
            1.0,
            to_linear(theme.border, 0.9),
        ));
        quads.push(Quad::new(
            r.x,
            r.y,
            1.0,
            r.height,
            to_linear(theme.border, 0.9),
        ));
        quads.push(Quad::new(
            r.right() - 1.0,
            r.y,
            1.0,
            r.height,
            to_linear(theme.border, 0.9),
        ));
        for &(_, label, item_rect, danger) in &menu_layout.items {
            let hovered = item_rect.contains(cx, cy);
            if hovered {
                quads.push(Quad::rounded(
                    item_rect.x,
                    item_rect.y,
                    item_rect.width,
                    item_rect.height,
                    ui::px(4.0, scale),
                    to_linear(
                        if danger {
                            theme.ansi[1]
                        } else {
                            theme.sidebar_hover
                        },
                        if danger { 0.22 } else { 0.9 },
                    ),
                ));
            }
            labels.push(Label {
                text: label.to_owned(),
                x: item_rect.x + ui::px(8.0, scale),
                y: item_rect.y + ((item_rect.height - tokens.small) / 2.0).max(0.0),
                width: (item_rect.width - ui::px(16.0, scale)).max(1.0),
                font_size: tokens.small,
                color: if danger {
                    theme.ansi[1]
                } else {
                    theme.foreground
                },
                bold: false,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_definition_picker_modal(
        &self,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
        window_rect: Rect,
        card: Rect,
        picker: &DefinitionPickerModal,
        theme: &crate::term::color::Theme,
        tokens: Tokens,
        scale: f32,
        cursor: (f32, f32),
    ) {
        let (cx, cy) = cursor;
        draw_modal_shell(quads, window_rect, card, theme, scale);

        let pad = ui::px(14.0, scale);
        let header_h = ui::px(40.0, scale);
        let hint_w = ui::px(120.0, scale);
        labels.push(Label {
            text: format!(
                "Definitions for {} ({})",
                picker.symbol,
                picker.candidates.len()
            ),
            x: card.x + pad,
            y: card.y + ((header_h - tokens.body) / 2.0).max(0.0),
            width: (card.width - pad * 2.0 - hint_w).max(1.0),
            font_size: tokens.body,
            color: theme.foreground,
            bold: true,
        });
        labels.push(Label {
            text: "↑↓ Enter · Esc".to_owned(),
            x: card.right() - pad - hint_w,
            y: card.y + ((header_h - tokens.caption) / 2.0).max(0.0),
            width: hint_w,
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });
        quads.push(Quad::new(
            card.x + ui::px(8.0, scale),
            card.y + header_h,
            (card.width - ui::px(16.0, scale)).max(1.0),
            1.0,
            to_linear(theme.border, 1.0),
        ));

        let visible = self.layout.overlay_rows.len();
        for (vis_idx, &row_rect) in self.layout.overlay_rows.iter().enumerate() {
            let idx = picker.scroll + vis_idx;
            let Some(def) = picker.candidates.get(idx) else {
                break;
            };
            let selected = idx == picker.selected;
            let hovered = row_rect.contains(cx, cy);
            if selected || hovered {
                quads.push(Quad::rounded(
                    row_rect.x,
                    row_rect.y,
                    row_rect.width,
                    row_rect.height,
                    ui::px(5.0, scale),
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
                    row_rect.x,
                    row_rect.y + ui::px(5.0, scale),
                    ui::px(2.5, scale),
                    row_rect.height - ui::px(10.0, scale),
                    to_linear(theme.accent, 1.0),
                ));
            }

            let badge_w = ui::px(50.0, scale);
            let badge_h = ui::px(16.0, scale);
            let badge_x = row_rect.x + ui::px(8.0, scale);
            let badge_y = row_rect.y + ui::px(4.0, scale);
            let badge_color = match def.kind {
                DefinitionKind::Class | DefinitionKind::Record => theme.ansi[3],
                DefinitionKind::Interface | DefinitionKind::TypeAlias => theme.ansi[6],
                DefinitionKind::Enum => theme.ansi[5],
                DefinitionKind::Method | DefinitionKind::Function => theme.accent,
                DefinitionKind::Field | DefinitionKind::Variable => theme.ansi[2],
                DefinitionKind::Module => theme.sidebar_text_dim,
            };
            quads.push(Quad::rounded(
                badge_x,
                badge_y,
                badge_w,
                badge_h,
                ui::px(3.0, scale),
                to_linear(badge_color, 0.18),
            ));
            labels.push(Label {
                text: def.kind.badge().to_owned(),
                x: badge_x + ui::px(5.0, scale),
                y: badge_y + ((badge_h - tokens.caption) / 2.0).max(0.0),
                width: (badge_w - ui::px(8.0, scale)).max(1.0),
                font_size: tokens.caption,
                color: badge_color,
                bold: true,
            });

            let loc = match &def.container {
                Some(container) => format!("{container}  ·  {}:{}", def.rel_path, def.row + 1),
                None => format!("{}:{}", def.rel_path, def.row + 1),
            };
            let text_x = badge_x + badge_w + ui::px(8.0, scale);
            let text_w = (row_rect.right() - text_x - ui::px(10.0, scale)).max(1.0);
            labels.push(Label {
                text: loc,
                x: text_x,
                y: row_rect.y + ui::px(4.0, scale),
                width: text_w,
                font_size: tokens.small,
                color: if selected {
                    theme.foreground
                } else {
                    theme.sidebar_text
                },
                bold: selected,
            });
            labels.push(Label {
                text: def.preview.clone(),
                x: row_rect.x + ui::px(10.0, scale),
                y: row_rect.y + ui::px(22.0, scale),
                width: (row_rect.width - ui::px(20.0, scale)).max(1.0),
                font_size: tokens.caption,
                color: theme.sidebar_text_dim,
                bold: false,
            });
        }

        if picker.candidates.len() > visible {
            let track = Rect::new(
                card.right() - ui::px(7.0, scale),
                card.y + header_h + ui::px(6.0, scale),
                ui::px(4.0, scale),
                (card.height - header_h - ui::px(14.0, scale)).max(1.0),
            );
            ui::scrollbar(
                quads,
                track,
                picker.scroll,
                picker.candidates.len(),
                visible,
                theme,
                scale,
            );
        }
    }
}

fn keep_picker_selection_visible(picker: &mut DefinitionPickerModal, visible: usize) {
    let vis = visible.max(1);
    if picker.selected < picker.scroll {
        picker.scroll = picker.selected;
    } else if picker.selected >= picker.scroll + vis {
        picker.scroll = picker.selected + 1 - vis;
    }
}

fn draw_modal_shell(
    quads: &mut Vec<Quad>,
    window_rect: Rect,
    card: Rect,
    theme: &crate::term::color::Theme,
    scale: f32,
) {
    quads.push(Quad::new(
        window_rect.x,
        window_rect.y,
        window_rect.width,
        window_rect.height,
        [0.0, 0.0, 0.0, 0.48],
    ));
    let radius = ui::px(10.0, scale);
    // Soft elevated shadow rings (zero extra GPU textures).
    for (spread, alpha) in [(ui::px(10.0, scale), 0.12), (ui::px(5.0, scale), 0.22)] {
        quads.push(Quad::rounded(
            card.x - spread,
            card.y - spread * 0.4,
            card.width + spread * 2.0,
            card.height + spread * 1.8,
            radius + spread * 0.5,
            [0.0, 0.0, 0.0, alpha],
        ));
    }
    let surface = ui::mix(theme.sidebar_background, theme.background, 0.18);
    quads.push(Quad::rounded(
        card.x - 1.0,
        card.y - 1.0,
        card.width + 2.0,
        card.height + 2.0,
        radius + 1.0,
        to_linear(theme.border, 1.0),
    ));
    quads.push(Quad::rounded(
        card.x,
        card.y,
        card.width,
        card.height,
        radius,
        to_linear(surface, 1.0),
    ));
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

fn push_term_link_underline(
    quads: &mut Vec<Quad>,
    content: Rect,
    term: &IdeTerminal,
    range: &std::ops::RangeInclusive<Point>,
    metrics: CellMetrics,
    accent: crate::term::color::Rgb,
    scale: f32,
) {
    let offset = term.terminal.display_offset() as i32;
    let start = range.start();
    let end = range.end();
    for line in start.line.0..=end.line.0 {
        let row = line + offset;
        if row < 0 || row >= term.grid.lines as i32 {
            continue;
        }
        let start_col = if line == start.line.0 {
            start.column.0
        } else {
            0
        };
        let end_col = if line == end.line.0 {
            end.column.0
        } else {
            term.grid.cols.saturating_sub(1)
        };
        if start_col > end_col {
            continue;
        }
        quads.push(Quad::new(
            content.x + start_col as f32 * metrics.width,
            content.y + (row as f32 + 1.0) * metrics.height - scale,
            (end_col - start_col + 1) as f32 * metrics.width,
            scale.max(1.0),
            to_linear(accent, 1.0),
        ));
    }
}

impl Drop for IdeWindow {
    fn drop(&mut self) {
        self.save_ide_session();
        self.lsp.shutdown_all();
    }
}

fn word_under_cursor(line: &str, col: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut idx = col.min(chars.len());
    if idx == chars.len() || !is_word(chars[idx]) {
        if idx > 0 && is_word(chars[idx - 1]) {
            idx -= 1;
        } else {
            return None;
        }
    }
    let mut start = idx;
    while start > 0 && is_word(chars[start - 1]) {
        start -= 1;
    }
    let mut end = idx + 1;
    while end < chars.len() && is_word(chars[end]) {
        end += 1;
    }
    Some(chars[start..end].iter().collect())
}

#[cfg(test)]
#[path = "tests/ide_window.rs"]
mod tests;
