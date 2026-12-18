//! Agent IDE state, sidebars, modals, and hit-testing used by `IdeWindow`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

use crate::agents::{AgentKind, AgentState, InstalledAgent};
use crate::explorer::FileRow;
use crate::git::worktree::MergeStrategy;
use crate::layout::Rect;
use crate::render::quads::Quad;
use crate::render::scene::Label;
use crate::tasks::{AgentTask, TaskStatus, TaskStore};
use crate::term::color::{Rgb, Theme, to_linear};
use crate::ui::{self, ButtonKind, ButtonSpec, Tokens};

const NOTICE_TTL: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IdeRightTab {
    #[default]
    Files,
    Search,
    Changes,
    Git,
}

impl IdeRightTab {
    pub const ALL: [Self; 4] = [Self::Files, Self::Search, Self::Changes, Self::Git];

    pub fn label(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Search => "Search",
            Self::Changes => "Diff",
            Self::Git => "Git",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskFilter {
    #[default]
    All,
    Attention,
    Active,
    Done,
}

impl TaskFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Attention, Self::Active, Self::Done];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Attention => "Attn",
            Self::Active => "Active",
            Self::Done => "Done",
        }
    }

    pub fn matches(self, task: &AgentTask, live_state: Option<&AgentState>) -> bool {
        match self {
            Self::All => true,
            Self::Attention => live_state.is_some_and(AgentState::needs_attention),
            Self::Active => task.status == TaskStatus::Active,
            Self::Done => {
                matches!(task.status, TaskStatus::ReadyForReview | TaskStatus::Merged)
                    || live_state.is_some_and(AgentState::is_finished)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewTaskField {
    Title,
    Directory,
    Prompt,
}

#[derive(Clone, Debug)]
pub struct NewTaskModal {
    pub open: bool,
    pub directory: String,
    pub is_git_repo: bool,
    pub base_branch: String,
    pub title: String,
    pub prompt: String,
    pub available_agents: Vec<InstalledAgent>,
    pub agent_index: usize,
    pub agent_dropdown_open: bool,
    pub use_worktree: bool,
    pub active_field: NewTaskField,
}

impl Default for NewTaskModal {
    fn default() -> Self {
        Self {
            open: false,
            directory: String::new(),
            is_git_repo: false,
            base_branch: "main".to_owned(),
            title: String::new(),
            prompt: String::new(),
            available_agents: Vec::new(),
            agent_index: 0,
            agent_dropdown_open: false,
            use_worktree: false,
            active_field: NewTaskField::Title,
        }
    }
}

impl NewTaskModal {
    pub fn selected_agent(&self) -> Option<&InstalledAgent> {
        self.available_agents.get(self.agent_index)
    }

    pub fn agent_kind(&self) -> AgentKind {
        self.selected_agent()
            .map(|agent| agent.kind.clone())
            .unwrap_or(AgentKind::ClaudeCode)
    }

    pub fn open_for(
        &mut self,
        cwd: PathBuf,
        git_branch: Option<String>,
        available_agents: Vec<InstalledAgent>,
        default_agent: &str,
    ) {
        self.open = true;
        self.directory = cwd.to_string_lossy().into_owned();
        if let Some(branch) = git_branch {
            self.is_git_repo = true;
            self.base_branch = branch;
        } else {
            self.is_git_repo = false;
            self.base_branch.clear();
        }
        self.title.clear();
        self.prompt.clear();
        self.use_worktree = false;
        self.active_field = NewTaskField::Title;
        self.agent_dropdown_open = false;
        self.available_agents = available_agents;
        let wanted = AgentKind::from_app(default_agent);
        self.agent_index = self
            .available_agents
            .iter()
            .position(|agent| agent.kind == wanted)
            .unwrap_or(0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitPrModalMode {
    Commit,
    PullRequest,
    Merge,
}

#[derive(Clone, Debug)]
pub struct GitPrModal {
    pub open: bool,
    pub mode: GitPrModalMode,
    pub input: String,
    pub draft: bool,
    pub strategy: MergeStrategy,
}

impl Default for GitPrModal {
    fn default() -> Self {
        Self {
            open: false,
            mode: GitPrModalMode::Commit,
            input: String::new(),
            draft: false,
            strategy: MergeStrategy::Squash,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiffCommentPopover {
    pub file_path: String,
    pub line_number: Option<u32>,
    pub end_line: Option<u32>,
    pub snippet: Option<String>,
    pub draft: String,
}

impl DiffCommentPopover {
    pub fn format_prompt(&self) -> String {
        let comment = self.draft.trim();
        let loc = match (self.line_number, self.end_line) {
            (Some(s), Some(e)) if e > s => format!("{}:{s}-{e}", self.file_path),
            (Some(s), _) => format!("{}:{s}", self.file_path),
            (None, _) => self.file_path.clone(),
        };
        if let Some(snip) = &self.snippet
            && !snip.trim().is_empty()
        {
            if comment.is_empty() {
                return format!("Regarding {loc}:\n```\n{}\n```\n", snip.trim_end());
            }
            return format!(
                "Regarding {loc}: {comment}\n```\n{}\n```\n",
                snip.trim_end()
            );
        }
        format!("Regarding {loc}: {comment}\n")
    }
}

#[derive(Clone, Debug)]
pub struct IdeNotice {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

/// UI state shared by `IdeWindow`'s sidebars and modals.
pub struct AgentIdeState {
    pub store: TaskStore,
    pub filter: TaskFilter,
    pub scroll: usize,
    pub right_panel_open: bool,
    pub right_tab: IdeRightTab,
    pub files_scroll: usize,
    pub new_task: NewTaskModal,
    pub git_pr: GitPrModal,
    pub diff_comment: Option<DiffCommentPopover>,
    pub notice: Option<IdeNotice>,
    pub busy: bool,
    pub delete_armed: Option<(String, Instant)>,
    pub last_layout: IdeLayout,
}

impl AgentIdeState {
    pub fn load() -> Self {
        Self {
            store: TaskStore::load(),
            filter: TaskFilter::All,
            scroll: 0,
            right_panel_open: true,
            right_tab: IdeRightTab::Files,
            files_scroll: 0,
            new_task: NewTaskModal::default(),
            git_pr: GitPrModal::default(),
            diff_comment: None,
            notice: None,
            busy: false,
            delete_armed: None,
            last_layout: IdeLayout::default(),
        }
    }

    pub fn active_task(&self) -> Option<&AgentTask> {
        let id = self.store.active_task_id.as_deref()?;
        self.store.get(id)
    }

    pub fn filtered_tasks<'a>(
        &'a self,
        live_states: &HashMap<String, AgentState>,
    ) -> Vec<&'a AgentTask> {
        self.store
            .tasks
            .iter()
            .filter(|task| self.filter.matches(task, live_states.get(&task.id)))
            .collect()
    }

    pub fn has_modal_open(&self) -> bool {
        self.new_task.open || self.git_pr.open || self.diff_comment.is_some()
    }

    pub fn set_notice(&mut self, text: impl Into<String>, error: bool) {
        self.notice = Some(IdeNotice {
            text: text.into(),
            error,
            at: Instant::now(),
        });
    }

    pub fn active_notice(&self) -> Option<&IdeNotice> {
        self.notice
            .as_ref()
            .filter(|notice| notice.at.elapsed() < NOTICE_TTL)
    }
}

#[derive(Clone, Debug, Default)]
pub struct IdeTaskRowHit {
    pub task_id: String,
    pub rect: Rect,
    pub delete_rect: Rect,
}

#[derive(Clone, Debug, Default)]
pub struct IdeFileRowHit {
    pub index: usize,
    pub rect: Rect,
}

#[derive(Clone, Debug, Default)]
pub struct IdeLayout {
    pub sidebar: Rect,
    pub new_task_btn: Rect,
    pub filter_tabs: [Rect; 4],
    pub task_rows: Vec<IdeTaskRowHit>,
    // Right IDE Inspector Panel
    pub right_panel: Option<Rect>,
    pub right_tab_bar: Rect,
    pub right_tabs: [Rect; 4],
    pub right_subbar: Rect,
    pub right_body: Rect,
    pub right_file_rows: Vec<IdeFileRowHit>,
    pub right_btn_new_file: Rect,
    pub right_btn_new_folder: Rect,
    pub right_btn_refresh_files: Rect,
    pub right_search_input: Rect,
    pub right_search_case: Rect,
    pub right_search_whole_word: Rect,
    pub right_search_regex: Rect,
    pub right_search_glob_input: Rect,
    pub right_search_replace_input: Rect,
    pub right_search_replace_btn: Rect,
    pub right_btn_ask_diff: Rect,
    pub right_btn_refresh_diff: Rect,
    pub right_btn_commit: Rect,
    pub right_btn_pr: Rect,
    pub right_btn_merge: Rect,
    pub right_btn_code_review: Rect,
    pub right_btn_git_window: Rect,
    // Modal rects (populated when open)
    pub modal_card: Rect,
    pub modal_title_input: Rect,
    pub modal_dir_input: Rect,
    pub modal_prompt_input: Rect,
    pub modal_agent_dropdown: Rect,
    pub modal_agent_menu: Rect,
    pub modal_agent_options: Vec<Rect>,
    pub modal_mode_folder: Rect,
    pub modal_mode_worktree: Rect,
    pub modal_submit: Rect,
    pub modal_cancel: Rect,
    pub modal_strategy_chips: [Rect; 3],
    pub modal_draft_toggle: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdeAction {
    None,
    SelectTask(String),
    DeleteTask(String),
    OpenNewTask,
    SubmitNewTask,
    CloseModals,
    SetFilter(TaskFilter),
    SetRightTab(IdeRightTab),
    ClickExplorerRow(usize),
    NewFilePrompt,
    NewFolderPrompt,
    RefreshFiles,
    FocusProjectSearch,
    ToggleProjectSearchCase,
    ToggleProjectSearchWholeWord,
    ToggleProjectSearchRegex,
    FocusProjectSearchGlob,
    FocusProjectSearchReplace,
    RunProjectReplace,
    RefreshDiff,
    OpenDiffComment,
    SubmitDiffComment(String),
    OpenGitPrModal(GitPrModalMode),
    SubmitCommit(String),
    SubmitPullRequest { title: String, draft: bool },
    SubmitMerge(MergeStrategy),
    OpenCodeReviewWindow,
    OpenGitManagerWindow,
}

/// Compute geometry for the left task sidebar, right inspector panel, and active modal.
#[allow(clippy::too_many_arguments)]
pub fn compute_layout(
    sidebar_area: Rect,
    right_panel_area: Option<Rect>,
    window_rect: Rect,
    state: &AgentIdeState,
    live_states: &HashMap<String, AgentState>,
    explorer_rows: &[FileRow],
    scale: f32,
) -> IdeLayout {
    let mut layout = IdeLayout {
        sidebar: sidebar_area,
        right_panel: right_panel_area,
        ..IdeLayout::default()
    };

    let pad = ui::px(10.0, scale);
    let btn_h = ui::px(30.0, scale);
    let mut y = sidebar_area.y + pad;

    // "+ New Agent" button
    layout.new_task_btn = Rect::new(
        sidebar_area.x + pad,
        y,
        (sidebar_area.width - pad * 2.0).max(1.0),
        btn_h,
    );
    y = layout.new_task_btn.bottom() + ui::px(8.0, scale);

    // Filter tabs row (4 chips)
    let tab_gap = ui::px(4.0, scale);
    let tab_w = ((sidebar_area.width - pad * 2.0 - tab_gap * 3.0) / 4.0).max(1.0);
    let tab_h = ui::px(24.0, scale);
    for (idx, slot) in layout.filter_tabs.iter_mut().enumerate() {
        *slot = Rect::new(
            sidebar_area.x + pad + idx as f32 * (tab_w + tab_gap),
            y,
            tab_w,
            tab_h,
        );
    }
    y += tab_h + ui::px(28.0, scale);

    // Task rows
    let row_h = ui::px(58.0, scale);
    let row_gap = ui::px(6.0, scale);
    let del_size = ui::px(20.0, scale);
    let tasks = state.filtered_tasks(live_states);
    for task in tasks.into_iter().skip(state.scroll) {
        if y + row_h > sidebar_area.bottom() - pad {
            break;
        }
        let rect = Rect::new(
            sidebar_area.x + pad,
            y,
            (sidebar_area.width - pad * 2.0).max(1.0),
            row_h,
        );
        let delete_rect = Rect::new(
            rect.right() - del_size - ui::px(6.0, scale),
            rect.y + ui::px(6.0, scale),
            del_size,
            del_size,
        );
        layout.task_rows.push(IdeTaskRowHit {
            task_id: task.id.clone(),
            rect,
            delete_rect,
        });
        y += row_h + row_gap;
    }

    // Right IDE Inspector Panel layout
    if let Some(rp) = right_panel_area {
        let tab_bar_h = ui::px(36.0, scale);
        layout.right_tab_bar = Rect::new(rp.x, rp.y, rp.width, tab_bar_h);
        let rpad = ui::px(8.0, scale);
        let rgap = ui::px(4.0, scale);
        let rtw = ((rp.width - rpad * 2.0 - rgap * 3.0) / 4.0).max(1.0);
        let rth = ui::px(26.0, scale);
        let rty = rp.y + ((tab_bar_h - rth) / 2.0).max(0.0);
        for (i, slot) in layout.right_tabs.iter_mut().enumerate() {
            *slot = Rect::new(rp.x + rpad + i as f32 * (rtw + rgap), rty, rtw, rth);
        }

        let subbar_h = if state.right_tab == IdeRightTab::Search {
            ui::px(92.0, scale)
        } else {
            ui::px(34.0, scale)
        };
        layout.right_subbar = Rect::new(rp.x, layout.right_tab_bar.bottom(), rp.width, subbar_h);
        layout.right_body = Rect::new(
            rp.x,
            layout.right_subbar.bottom(),
            rp.width,
            (rp.bottom() - layout.right_subbar.bottom()).max(1.0),
        );

        let sub_btn_h = ui::px(24.0, scale);
        let sub_btn_y = layout.right_subbar.y
            + if state.right_tab == IdeRightTab::Search {
                ui::px(6.0, scale)
            } else {
                ((subbar_h - sub_btn_h) / 2.0).max(0.0)
            };
        match state.right_tab {
            IdeRightTab::Files => {
                let mut rx = rp.right() - rpad;
                let refresh_w = ui::px(26.0, scale);
                rx -= refresh_w;
                layout.right_btn_refresh_files = Rect::new(rx, sub_btn_y, refresh_w, sub_btn_h);
                rx -= rgap;
                let dir_w = ui::px(48.0, scale);
                rx -= dir_w;
                layout.right_btn_new_folder = Rect::new(rx, sub_btn_y, dir_w, sub_btn_h);
                rx -= rgap;
                let file_w = ui::px(50.0, scale);
                rx -= file_w;
                layout.right_btn_new_file = Rect::new(rx, sub_btn_y, file_w, sub_btn_h);

                let file_row_h = ui::px(24.0, scale);
                let visible_cap = ((layout.right_body.height - ui::px(12.0, scale)) / file_row_h)
                    .floor()
                    .max(1.0) as usize;
                let max_scroll = explorer_rows.len().saturating_sub(visible_cap);
                let start_idx = state.files_scroll.min(max_scroll);
                let mut fy = layout.right_body.y + ui::px(6.0, scale);
                for (idx, _) in explorer_rows.iter().enumerate().skip(start_idx) {
                    if fy + file_row_h > layout.right_body.bottom() - ui::px(6.0, scale) {
                        break;
                    }
                    layout.right_file_rows.push(IdeFileRowHit {
                        index: idx,
                        rect: Rect::new(
                            layout.right_body.x + ui::px(6.0, scale),
                            fy,
                            (layout.right_body.width - ui::px(18.0, scale)).max(1.0),
                            file_row_h,
                        ),
                    });
                    fy += file_row_h;
                }
            }
            IdeRightTab::Search => {
                let opt_w = ui::px(24.0, scale);
                let mut rx = rp.right() - rpad;
                rx -= opt_w;
                layout.right_search_regex = Rect::new(rx, sub_btn_y, opt_w, sub_btn_h);
                rx -= rgap + opt_w;
                layout.right_search_whole_word = Rect::new(rx, sub_btn_y, opt_w, sub_btn_h);
                rx -= rgap + opt_w;
                layout.right_search_case = Rect::new(rx, sub_btn_y, opt_w, sub_btn_h);
                layout.right_search_input = Rect::new(
                    rp.x + rpad,
                    sub_btn_y,
                    (layout.right_search_case.x - rgap - (rp.x + rpad)).max(1.0),
                    sub_btn_h,
                );
                let row2_y = sub_btn_y + sub_btn_h + ui::px(4.0, scale);
                layout.right_search_glob_input = Rect::new(
                    rp.x + rpad,
                    row2_y,
                    (rp.width - rpad * 2.0).max(1.0),
                    sub_btn_h,
                );
                let row3_y = row2_y + sub_btn_h + ui::px(4.0, scale);
                let repl_btn_w = ui::px(58.0, scale);
                layout.right_search_replace_btn = Rect::new(
                    rp.right() - rpad - repl_btn_w,
                    row3_y,
                    repl_btn_w,
                    sub_btn_h,
                );
                layout.right_search_replace_input = Rect::new(
                    rp.x + rpad,
                    row3_y,
                    (layout.right_search_replace_btn.x - rgap - (rp.x + rpad)).max(1.0),
                    sub_btn_h,
                );
            }
            IdeRightTab::Changes => {
                layout.right_btn_refresh_diff =
                    Rect::new(rp.x + rpad, sub_btn_y, ui::px(76.0, scale), sub_btn_h);
                layout.right_btn_ask_diff = Rect::new(
                    layout.right_btn_refresh_diff.right() + rgap,
                    sub_btn_y,
                    ui::px(126.0, scale),
                    sub_btn_h,
                );
            }
            IdeRightTab::Git => {
                let bw = (rp.width - rpad * 2.0).max(1.0);
                let mut gy = layout.right_body.y + ui::px(96.0, scale);
                let step = btn_h + ui::px(8.0, scale);
                layout.right_btn_commit = Rect::new(rp.x + rpad, gy, bw, btn_h);
                gy += step;
                layout.right_btn_pr = Rect::new(rp.x + rpad, gy, bw, btn_h);
                gy += step;
                layout.right_btn_merge = Rect::new(rp.x + rpad, gy, bw, btn_h);
                gy += step + ui::px(10.0, scale);
                layout.right_btn_code_review = Rect::new(rp.x + rpad, gy, bw, btn_h);
                gy += step;
                layout.right_btn_git_window = Rect::new(rp.x + rpad, gy, bw, btn_h);
            }
        }
    }

    // Modal layout if any modal is open
    if state.new_task.open {
        let card_w = ui::px(540.0, scale).min((window_rect.width - ui::px(40.0, scale)).max(260.0));
        let card_h =
            ui::px(430.0, scale).min((window_rect.height - ui::px(40.0, scale)).max(260.0));
        let card = Rect::new(
            window_rect.x + (window_rect.width - card_w) / 2.0,
            window_rect.y + (window_rect.height - card_h) / 2.0,
            card_w,
            card_h,
        );
        layout.modal_card = card;
        let mpad = ui::px(20.0, scale);
        let inner_w = (card.width - mpad * 2.0).max(1.0);
        let mut my = card.y + ui::px(52.0, scale);

        layout.modal_title_input = Rect::new(
            card.x + mpad,
            my + ui::px(18.0, scale),
            inner_w,
            ui::px(32.0, scale),
        );
        my = layout.modal_title_input.bottom() + ui::px(14.0, scale);

        layout.modal_dir_input = Rect::new(
            card.x + mpad,
            my + ui::px(18.0, scale),
            inner_w,
            ui::px(32.0, scale),
        );
        my = layout.modal_dir_input.bottom() + ui::px(14.0, scale);

        layout.modal_prompt_input = Rect::new(
            card.x + mpad,
            my + ui::px(18.0, scale),
            inner_w,
            ui::px(32.0, scale),
        );
        my = layout.modal_prompt_input.bottom() + ui::px(14.0, scale);

        let chip_gap = ui::px(8.0, scale);
        layout.modal_agent_dropdown = Rect::new(
            card.x + mpad,
            my + ui::px(18.0, scale),
            inner_w,
            ui::px(32.0, scale),
        );
        if state.new_task.agent_dropdown_open && !state.new_task.available_agents.is_empty() {
            let opt_h = ui::px(28.0, scale);
            let menu_pad = ui::px(4.0, scale);
            let visible_count = state.new_task.available_agents.len().min(6);
            let menu_h = visible_count as f32 * opt_h + menu_pad * 2.0;
            let menu_y = layout.modal_agent_dropdown.bottom() + ui::px(2.0, scale);
            layout.modal_agent_menu = Rect::new(
                layout.modal_agent_dropdown.x,
                menu_y,
                layout.modal_agent_dropdown.width,
                menu_h,
            );
            for i in 0..visible_count {
                layout.modal_agent_options.push(Rect::new(
                    layout.modal_agent_menu.x + menu_pad,
                    menu_y + menu_pad + i as f32 * opt_h,
                    (layout.modal_agent_menu.width - menu_pad * 2.0).max(1.0),
                    opt_h,
                ));
            }
        }
        my = layout.modal_agent_dropdown.bottom() + ui::px(16.0, scale);

        let mode_w = ((inner_w - chip_gap) / 2.0).max(1.0);
        layout.modal_mode_folder = Rect::new(
            card.x + mpad,
            my + ui::px(18.0, scale),
            mode_w,
            ui::px(30.0, scale),
        );
        layout.modal_mode_worktree = Rect::new(
            layout.modal_mode_folder.right() + chip_gap,
            my + ui::px(18.0, scale),
            mode_w,
            ui::px(30.0, scale),
        );

        let action_w = ui::px(120.0, scale);
        let action_y = card.bottom() - mpad - btn_h;
        layout.modal_submit = Rect::new(card.right() - mpad - action_w, action_y, action_w, btn_h);
        layout.modal_cancel = Rect::new(
            layout.modal_submit.x - ui::px(8.0, scale) - ui::px(84.0, scale),
            action_y,
            ui::px(84.0, scale),
            btn_h,
        );
    } else if state.git_pr.open {
        let card_w = ui::px(480.0, scale).min((window_rect.width - ui::px(40.0, scale)).max(240.0));
        let card_h =
            ui::px(230.0, scale).min((window_rect.height - ui::px(40.0, scale)).max(180.0));
        let card = Rect::new(
            window_rect.x + (window_rect.width - card_w) / 2.0,
            window_rect.y + (window_rect.height - card_h) / 2.0,
            card_w,
            card_h,
        );
        layout.modal_card = card;
        let mpad = ui::px(20.0, scale);
        let inner_w = (card.width - mpad * 2.0).max(1.0);
        let mut my = card.y + ui::px(54.0, scale);

        match state.git_pr.mode {
            GitPrModalMode::Commit => {
                layout.modal_title_input = Rect::new(
                    card.x + mpad,
                    my + ui::px(18.0, scale),
                    inner_w,
                    ui::px(32.0, scale),
                );
            }
            GitPrModalMode::PullRequest => {
                layout.modal_title_input = Rect::new(
                    card.x + mpad,
                    my + ui::px(18.0, scale),
                    inner_w,
                    ui::px(32.0, scale),
                );
                my = layout.modal_title_input.bottom() + ui::px(12.0, scale);
                layout.modal_draft_toggle =
                    Rect::new(card.x + mpad, my, inner_w, ui::px(26.0, scale));
            }
            GitPrModalMode::Merge => {
                let chip_gap = ui::px(8.0, scale);
                let chip_w = ((inner_w - chip_gap * 2.0) / 3.0).max(1.0);
                for (i, chip) in layout.modal_strategy_chips.iter_mut().enumerate() {
                    *chip = Rect::new(
                        card.x + mpad + i as f32 * (chip_w + chip_gap),
                        my + ui::px(18.0, scale),
                        chip_w,
                        ui::px(30.0, scale),
                    );
                }
            }
        }

        let action_w = ui::px(120.0, scale);
        let action_y = card.bottom() - mpad - btn_h;
        layout.modal_submit = Rect::new(card.right() - mpad - action_w, action_y, action_w, btn_h);
        layout.modal_cancel = Rect::new(
            layout.modal_submit.x - ui::px(8.0, scale) - ui::px(84.0, scale),
            action_y,
            ui::px(84.0, scale),
            btn_h,
        );
    } else if state.diff_comment.is_some() {
        let card_w = ui::px(500.0, scale).min((window_rect.width - ui::px(40.0, scale)).max(240.0));
        let card_h = ui::px(185.0, scale);
        let card = Rect::new(
            window_rect.x + (window_rect.width - card_w) / 2.0,
            window_rect.y + (window_rect.height - card_h) / 2.0,
            card_w,
            card_h,
        );
        layout.modal_card = card;
        let mpad = ui::px(20.0, scale);
        let inner_w = (card.width - mpad * 2.0).max(1.0);
        layout.modal_title_input = Rect::new(
            card.x + mpad,
            card.y + ui::px(68.0, scale),
            inner_w,
            ui::px(32.0, scale),
        );
        let action_w = ui::px(126.0, scale);
        let action_y = card.bottom() - mpad - btn_h;
        layout.modal_submit = Rect::new(card.right() - mpad - action_w, action_y, action_w, btn_h);
        layout.modal_cancel = Rect::new(
            layout.modal_submit.x - ui::px(8.0, scale) - ui::px(84.0, scale),
            action_y,
            ui::px(84.0, scale),
            btn_h,
        );
    }

    layout
}

fn quad_solid(rect: Rect, color: [f32; 4]) -> Quad {
    Quad::new(rect.x, rect.y, rect.width, rect.height, color)
}

fn quad_rounded(rect: Rect, color: [f32; 4], radius: f32) -> Quad {
    Quad::rounded(rect.x, rect.y, rect.width, rect.height, radius, color)
}

/// Draw the left task sidebar and right-side IDE inspector panel.
#[allow(clippy::too_many_arguments)]
pub fn draw_sidebars(
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    layout: &IdeLayout,
    state: &AgentIdeState,
    live_states: &HashMap<String, AgentState>,
    explorer_rows: &[FileRow],
    file_statuses: &HashMap<PathBuf, crate::git::status::ChangeKind>,
    active_editor_path: Option<&std::path::Path>,
    theme: &Theme,
    ui_font: f32,
    scale: f32,
    cursor: (f32, f32),
) {
    let tokens = Tokens::new(ui_font, scale);
    let (cx, cy) = cursor;

    // Left sidebar background & right border
    quads.push(quad_solid(
        layout.sidebar,
        to_linear(theme.sidebar_background, 1.0),
    ));
    quads.push(quad_solid(
        Rect::new(
            layout.sidebar.right() - 1.0,
            layout.sidebar.y,
            1.0,
            layout.sidebar.height,
        ),
        to_linear(theme.border, 1.0),
    ));

    // "+ New Agent" button
    ui::button(
        quads,
        labels,
        ButtonSpec {
            rect: layout.new_task_btn,
            label: "+ New Agent",
            kind: ButtonKind::Primary,
            enabled: !state.busy,
            hovered: layout.new_task_btn.contains(cx, cy),
            focused: false,
        },
        theme,
        tokens,
    );

    // Filter tabs
    for (idx, filter) in TaskFilter::ALL.iter().enumerate() {
        let rect = layout.filter_tabs[idx];
        let active = state.filter == *filter;
        let hovered = rect.contains(cx, cy);
        let bg = if active {
            theme.sidebar_active
        } else if hovered {
            theme.sidebar_hover
        } else {
            theme.sidebar_background
        };
        quads.push(quad_rounded(rect, to_linear(bg, 1.0), ui::px(4.0, scale)));
        labels.push(Label {
            text: filter.label().to_owned(),
            x: rect.x + ui::px(6.0, scale),
            y: rect.y + ((rect.height - tokens.caption) / 2.0).max(0.0),
            width: (rect.width - ui::px(8.0, scale)).max(1.0),
            font_size: tokens.caption,
            color: if active {
                theme.foreground
            } else {
                theme.sidebar_text_dim
            },
            bold: active,
        });
    }

    // Section caption
    let total_filtered = state.filtered_tasks(live_states).len();
    let section_y = layout.filter_tabs[0].bottom() + ui::px(8.0, scale);
    labels.push(Label {
        text: format!("SESSIONS ({total_filtered})"),
        x: layout.sidebar.x + ui::px(12.0, scale),
        y: section_y,
        width: (layout.sidebar.width - ui::px(24.0, scale)).max(1.0),
        font_size: tokens.caption,
        color: theme.sidebar_text_dim,
        bold: true,
    });

    // Task rows
    if layout.task_rows.is_empty() {
        let empty_y = section_y + ui::px(22.0, scale);
        labels.push(Label {
            text: "No sessions yet. Click '+ New Agent'.".to_owned(),
            x: layout.sidebar.x + ui::px(12.0, scale),
            y: empty_y,
            width: (layout.sidebar.width - ui::px(24.0, scale)).max(1.0),
            font_size: tokens.small,
            color: theme.sidebar_text_dim,
            bold: false,
        });
    }

    for hit in &layout.task_rows {
        let Some(task) = state.store.get(&hit.task_id) else {
            continue;
        };
        let live_state = live_states.get(&task.id);
        let selected = state.store.active_task_id.as_deref() == Some(task.id.as_str());
        let hovered = hit.rect.contains(cx, cy);
        let bg = if selected {
            theme.sidebar_active
        } else if hovered {
            theme.sidebar_hover
        } else {
            ui::mix(theme.sidebar_background, theme.background, 0.32)
        };
        quads.push(quad_rounded(
            hit.rect,
            to_linear(bg, 1.0),
            ui::px(6.0, scale),
        ));
        if selected {
            quads.push(quad_solid(
                Rect::new(
                    hit.rect.x,
                    hit.rect.y + ui::px(7.0, scale),
                    ui::px(3.0, scale),
                    hit.rect.height - ui::px(14.0, scale),
                ),
                to_linear(theme.accent, 1.0),
            ));
        }

        // Agent badge pill
        let badge_size = ui::px(20.0, scale);
        let badge_rect = Rect::new(
            hit.rect.x + ui::px(10.0, scale),
            hit.rect.y + ui::px(9.0, scale),
            badge_size,
            badge_size,
        );
        let dot_color = state_color(live_state, theme);
        let pill_bg = ui::mix(theme.background, dot_color, 0.24);
        quads.push(quad_rounded(
            badge_rect,
            to_linear(pill_bg, 1.0),
            ui::px(5.0, scale),
        ));
        labels.push(Label {
            text: task.kind().badge().to_owned(),
            x: badge_rect.x + ui::px(6.0, scale),
            y: badge_rect.y + ((badge_rect.height - tokens.caption) / 2.0).max(0.0),
            width: badge_rect.width,
            font_size: tokens.caption,
            color: dot_color,
            bold: true,
        });

        // Task title
        labels.push(Label {
            text: task.title.clone(),
            x: badge_rect.right() + ui::px(8.0, scale),
            y: hit.rect.y + ui::px(10.0, scale),
            width: (hit.rect.width - ui::px(66.0, scale)).max(1.0),
            font_size: tokens.body,
            color: theme.foreground,
            bold: selected,
        });

        // Status dot + location + live state subtitle
        let dot_size = ui::px(6.0, scale);
        quads.push(quad_rounded(
            Rect::new(
                hit.rect.x + ui::px(12.0, scale),
                hit.rect.y + ui::px(38.0, scale),
                dot_size,
                dot_size,
            ),
            to_linear(dot_color, 1.0),
            dot_size / 2.0,
        ));
        let state_label = live_state
            .map(AgentState::label)
            .unwrap_or_else(|| task.status.label());
        let loc_tag = if task.uses_worktree {
            format!("wt:{}", task.branch)
        } else {
            task.repo_name()
        };
        labels.push(Label {
            text: format!("{loc_tag} · {state_label}"),
            x: hit.rect.x + ui::px(24.0, scale),
            y: hit.rect.y + ui::px(34.0, scale),
            width: (hit.rect.width - ui::px(34.0, scale)).max(1.0),
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });

        let del_armed = state
            .delete_armed
            .as_ref()
            .is_some_and(|(id, at)| id == &task.id && at.elapsed() < Duration::from_secs(4));
        let del_hover = hit.delete_rect.contains(cx, cy);
        if hovered || selected || del_armed {
            if del_armed || del_hover {
                quads.push(quad_rounded(
                    hit.delete_rect,
                    to_linear(
                        if del_armed {
                            theme.ansi[1]
                        } else {
                            theme.sidebar_active
                        },
                        1.0,
                    ),
                    ui::px(4.0, scale),
                ));
            }
            labels.push(Label {
                text: if del_armed { "!".into() } else { "×".into() },
                x: hit.delete_rect.x + ui::px(6.0, scale),
                y: hit.delete_rect.y + ui::px(2.0, scale),
                width: hit.delete_rect.width,
                font_size: tokens.small,
                color: if del_armed {
                    theme.background
                } else {
                    theme.sidebar_text_dim
                },
                bold: del_armed,
            });
        }
    }

    // Left sidebar scrollbar when task list overflows
    if total_filtered > layout.task_rows.len() && !layout.task_rows.is_empty() {
        let track_top = section_y + ui::px(20.0, scale);
        let track = Rect::new(
            layout.sidebar.right() - ui::px(6.0, scale),
            track_top,
            ui::px(4.0, scale),
            (layout.sidebar.bottom() - track_top - ui::px(8.0, scale)).max(1.0),
        );
        ui::scrollbar(
            quads,
            track,
            state.scroll,
            layout.task_rows.len(),
            total_filtered,
            theme,
            scale,
        );
    }

    if let Some(rp) = layout.right_panel {
        draw_right_panel(
            quads,
            labels,
            rp,
            layout,
            state,
            explorer_rows,
            file_statuses,
            active_editor_path,
            theme,
            tokens,
            scale,
            cursor,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_right_panel(
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    rp: Rect,
    layout: &IdeLayout,
    state: &AgentIdeState,
    explorer_rows: &[FileRow],
    file_statuses: &HashMap<PathBuf, crate::git::status::ChangeKind>,
    active_editor_path: Option<&std::path::Path>,
    theme: &Theme,
    tokens: Tokens,
    scale: f32,
    cursor: (f32, f32),
) {
    let (cx, cy) = cursor;
    let rpad = ui::px(10.0, scale);

    quads.push(quad_solid(rp, to_linear(theme.sidebar_background, 1.0)));
    quads.push(quad_solid(
        Rect::new(rp.x, rp.y, 1.0, rp.height),
        to_linear(theme.border, 1.0),
    ));

    quads.push(quad_solid(
        Rect::new(
            layout.right_tab_bar.x,
            layout.right_tab_bar.bottom() - 1.0,
            layout.right_tab_bar.width,
            1.0,
        ),
        to_linear(theme.border, 1.0),
    ));
    for (idx, tab) in IdeRightTab::ALL.iter().enumerate() {
        let rect = layout.right_tabs[idx];
        let active = state.right_tab == *tab;
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect,
                label: tab.label(),
                kind: if active {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Ghost
                },
                enabled: true,
                hovered: rect.contains(cx, cy),
                focused: false,
            },
            theme,
            tokens,
        );
    }

    quads.push(quad_solid(
        Rect::new(
            layout.right_subbar.x,
            layout.right_subbar.bottom() - 1.0,
            layout.right_subbar.width,
            1.0,
        ),
        to_linear(theme.border, 1.0),
    ));

    let has_task = state.active_task().is_some();

    match state.right_tab {
        IdeRightTab::Files => {
            let root_name = state
                .active_task()
                .and_then(|t| t.worktree_path.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("Workspace");
            let label_max =
                (layout.right_btn_new_file.x - layout.right_subbar.x - rpad * 1.5).max(1.0);
            labels.push(Label {
                text: root_name.to_owned(),
                x: layout.right_subbar.x + rpad,
                y: layout.right_subbar.y
                    + ((layout.right_subbar.height - tokens.caption) / 2.0).max(0.0),
                width: label_max,
                font_size: tokens.caption,
                color: theme.sidebar_text_dim,
                bold: true,
            });
            for (rect, text) in [
                (layout.right_btn_new_file, "+File"),
                (layout.right_btn_new_folder, "+Dir"),
                (layout.right_btn_refresh_files, "↻"),
            ] {
                if rect.width > 1.0 {
                    ui::button(
                        quads,
                        labels,
                        ButtonSpec {
                            rect,
                            label: text,
                            kind: ButtonKind::Ghost,
                            enabled: true,
                            hovered: rect.contains(cx, cy),
                            focused: false,
                        },
                        theme,
                        tokens,
                    );
                }
            }

            if layout.right_file_rows.is_empty() {
                labels.push(Label {
                    text: "No files loaded for this folder.".to_owned(),
                    x: layout.right_body.x + rpad,
                    y: layout.right_body.y + ui::px(14.0, scale),
                    width: (layout.right_body.width - rpad * 2.0).max(1.0),
                    font_size: tokens.small,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            } else {
                for hit in &layout.right_file_rows {
                    let Some(row) = explorer_rows.get(hit.index) else {
                        continue;
                    };
                    let is_open_file =
                        !row.is_dir && active_editor_path.is_some_and(|p| p == row.path.as_path());
                    if is_open_file || hit.rect.contains(cx, cy) {
                        quads.push(quad_rounded(
                            hit.rect,
                            to_linear(
                                if is_open_file {
                                    theme.sidebar_active
                                } else {
                                    theme.sidebar_hover
                                },
                                1.0,
                            ),
                            ui::px(4.0, scale),
                        ));
                    }
                    if is_open_file {
                        quads.push(quad_solid(
                            Rect::new(
                                hit.rect.x,
                                hit.rect.y + ui::px(4.0, scale),
                                ui::px(2.5, scale),
                                hit.rect.height - ui::px(8.0, scale),
                            ),
                            to_linear(theme.accent, 1.0),
                        ));
                    }
                    let git_badge = (!row.is_dir)
                        .then(|| file_statuses.get(&row.path))
                        .flatten()
                        .map(|st| {
                            let color = match st {
                                crate::git::status::ChangeKind::Modified
                                | crate::git::status::ChangeKind::TypeChanged => theme.ansi[3],
                                crate::git::status::ChangeKind::Added
                                | crate::git::status::ChangeKind::Untracked => theme.ansi[2],
                                crate::git::status::ChangeKind::Deleted
                                | crate::git::status::ChangeKind::Unmerged => theme.ansi[1],
                                crate::git::status::ChangeKind::Renamed
                                | crate::git::status::ChangeKind::Copied => theme.ansi[6],
                            };
                            (st.code(), color)
                        });
                    let badge_reserve = if git_badge.is_some() {
                        ui::px(18.0, scale)
                    } else {
                        0.0
                    };
                    let usable_w = (hit.rect.width - badge_reserve - ui::px(12.0, scale)).max(1.0);
                    let max_indent = (usable_w - ui::px(108.0, scale)).max(0.0);
                    let indent = ((row.depth as f32) * ui::px(12.0, scale)).min(max_indent);
                    let prefix = if row.is_dir {
                        if row.expanded { "▾ " } else { "▸ " }
                    } else {
                        "  "
                    };
                    let name_color = if is_open_file {
                        theme.accent
                    } else if let Some((_, c)) = git_badge {
                        ui::mix(theme.foreground, c, 0.45)
                    } else if row.is_dir {
                        theme.foreground
                    } else {
                        theme.sidebar_text
                    };
                    labels.push(Label {
                        text: format!("{prefix}{}", row.name),
                        x: hit.rect.x + ui::px(6.0, scale) + indent,
                        y: hit.rect.y + ((hit.rect.height - tokens.small) / 2.0).max(0.0),
                        width: (usable_w - indent).max(1.0),
                        font_size: tokens.small,
                        color: name_color,
                        bold: row.is_dir || is_open_file,
                    });
                    if let Some((badge, color)) = git_badge {
                        labels.push(Label {
                            text: badge.to_owned(),
                            x: hit.rect.right() - ui::px(15.0, scale),
                            y: hit.rect.y + ((hit.rect.height - tokens.caption) / 2.0).max(0.0),
                            width: ui::px(14.0, scale),
                            font_size: tokens.caption,
                            color,
                            bold: true,
                        });
                    }
                }
                if explorer_rows.len() > layout.right_file_rows.len() {
                    let track = Rect::new(
                        layout.right_body.right() - ui::px(6.0, scale),
                        layout.right_body.y + ui::px(6.0, scale),
                        ui::px(4.0, scale),
                        (layout.right_body.height - ui::px(12.0, scale)).max(1.0),
                    );
                    let visible = layout.right_file_rows.len();
                    let clamped_scroll = state
                        .files_scroll
                        .min(explorer_rows.len().saturating_sub(visible));
                    ui::scrollbar(
                        quads,
                        track,
                        clamped_scroll,
                        explorer_rows.len(),
                        visible,
                        theme,
                        scale,
                    );
                }
            }
        }
        IdeRightTab::Search => {
            // Search input & results are drawn by IdeWindow so it owns the live query & matches.
        }
        IdeRightTab::Changes => {
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: layout.right_btn_refresh_diff,
                    label: "Refresh",
                    kind: ButtonKind::Secondary,
                    enabled: true,
                    hovered: layout.right_btn_refresh_diff.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: layout.right_btn_ask_diff,
                    label: "Ask Agent…",
                    kind: ButtonKind::Primary,
                    enabled: has_task,
                    hovered: layout.right_btn_ask_diff.contains(cx, cy),
                    focused: false,
                },
                theme,
                tokens,
            );
        }
        IdeRightTab::Git => {
            labels.push(Label {
                text: "Git, Worktree & Forge Actions".to_owned(),
                x: layout.right_subbar.x + rpad,
                y: layout.right_subbar.y
                    + ((layout.right_subbar.height - tokens.small) / 2.0).max(0.0),
                width: (layout.right_subbar.width - rpad * 2.0).max(1.0),
                font_size: tokens.small,
                color: theme.foreground,
                bold: true,
            });

            if let Some(task) = state.active_task() {
                let mut iy = layout.right_body.y + ui::px(12.0, scale);
                let line_h = ui::px(20.0, scale);
                let mode_str = if task.uses_worktree {
                    format!(
                        "Mode: Isolated Git Worktree ({} → {})",
                        task.branch, task.base_branch
                    )
                } else {
                    format!("Mode: Direct Folder ({})", task.repo_name())
                };
                labels.push(Label {
                    text: mode_str,
                    x: layout.right_body.x + rpad,
                    y: iy,
                    width: (layout.right_body.width - rpad * 2.0).max(1.0),
                    font_size: tokens.small,
                    color: theme.foreground,
                    bold: true,
                });
                iy += line_h;
                labels.push(Label {
                    text: format!("Path: {}", task.worktree_path.display()),
                    x: layout.right_body.x + rpad,
                    y: iy,
                    width: (layout.right_body.width - rpad * 2.0).max(1.0),
                    font_size: tokens.caption,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
                iy += line_h;
                if let Some(pr) = &task.pr_url {
                    labels.push(Label {
                        text: format!("PR: {pr}"),
                        x: layout.right_body.x + rpad,
                        y: iy,
                        width: (layout.right_body.width - rpad * 2.0).max(1.0),
                        font_size: tokens.caption,
                        color: theme.accent,
                        bold: false,
                    });
                }

                let git_buttons = [
                    (
                        layout.right_btn_commit,
                        "Stage All & Commit…",
                        ButtonKind::Secondary,
                        !state.busy,
                    ),
                    (
                        layout.right_btn_pr,
                        "Push & Create PR / MR…",
                        ButtonKind::Primary,
                        !state.busy,
                    ),
                    (
                        layout.right_btn_merge,
                        if task.uses_worktree {
                            "Merge Worktree into Base…"
                        } else {
                            "Merge (Worktree mode only)"
                        },
                        ButtonKind::Secondary,
                        task.uses_worktree && !state.busy,
                    ),
                    (
                        layout.right_btn_code_review,
                        "Open Code Review Window",
                        ButtonKind::Ghost,
                        true,
                    ),
                    (
                        layout.right_btn_git_window,
                        "Open Git Manager Window",
                        ButtonKind::Ghost,
                        true,
                    ),
                ];
                for (rect, label, kind, enabled) in git_buttons {
                    ui::button(
                        quads,
                        labels,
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
            } else {
                labels.push(Label {
                    text: "Select or create an agent session to use Git actions.".to_owned(),
                    x: layout.right_body.x + rpad,
                    y: layout.right_body.y + ui::px(16.0, scale),
                    width: (layout.right_body.width - rpad * 2.0).max(1.0),
                    font_size: tokens.small,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            }
        }
    }
}

/// Draw any open modal overlay (`NewTaskModal`, `GitPrModal`, or `DiffCommentPopover`).
#[allow(clippy::too_many_arguments)]
pub fn draw_modals(
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    layout: &IdeLayout,
    state: &AgentIdeState,
    window_rect: Rect,
    theme: &Theme,
    ui_font: f32,
    scale: f32,
    cursor: (f32, f32),
) {
    if !state.has_modal_open() {
        return;
    }

    let tokens = Tokens::new(ui_font, scale);
    let (cx, cy) = cursor;

    quads.push(quad_solid(window_rect, [0.0, 0.0, 0.0, 0.62]));
    let border = ui::px(1.5, scale).max(1.0);
    let outer = Rect::new(
        layout.modal_card.x - border,
        layout.modal_card.y - border,
        layout.modal_card.width + border * 2.0,
        layout.modal_card.height + border * 2.0,
    );
    quads.push(quad_rounded(
        outer,
        to_linear(theme.accent, 0.85),
        ui::px(9.0, scale),
    ));
    quads.push(quad_rounded(
        layout.modal_card,
        to_linear(theme.sidebar_background, 1.0),
        ui::px(8.0, scale),
    ));

    let mpad = ui::px(20.0, scale);

    if state.new_task.open {
        labels.push(Label {
            text: "New Agent Session".to_owned(),
            x: layout.modal_card.x + mpad,
            y: layout.modal_card.y + ui::px(16.0, scale),
            width: layout.modal_card.width - mpad * 2.0,
            font_size: tokens.section,
            color: theme.foreground,
            bold: true,
        });

        draw_input_box(
            quads,
            labels,
            layout.modal_title_input,
            "Session title",
            &state.new_task.title,
            "e.g. Fix OAuth callback",
            state.new_task.active_field == NewTaskField::Title,
            theme,
            tokens,
            scale,
        );
        draw_input_box(
            quads,
            labels,
            layout.modal_dir_input,
            "Folder / repository path (Tab to switch field)",
            &state.new_task.directory,
            "/path/to/project",
            state.new_task.active_field == NewTaskField::Directory,
            theme,
            tokens,
            scale,
        );
        draw_input_box(
            quads,
            labels,
            layout.modal_prompt_input,
            "Initial prompt (optional, sent to the agent)",
            &state.new_task.prompt,
            "Leave empty to start interactive session",
            state.new_task.active_field == NewTaskField::Prompt,
            theme,
            tokens,
            scale,
        );

        labels.push(Label {
            text: format!(
                "Agent CLI ({} detected locally)",
                state
                    .new_task
                    .available_agents
                    .iter()
                    .filter(|a| a.installed)
                    .count()
            ),
            x: layout.modal_agent_dropdown.x,
            y: layout.modal_agent_dropdown.y - ui::px(18.0, scale),
            width: layout.modal_card.width - mpad * 2.0,
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });

        let selected_label = state
            .new_task
            .selected_agent()
            .map(InstalledAgent::display_label)
            .unwrap_or_else(|| "Select agent…".to_owned());
        let dd_rect = layout.modal_agent_dropdown;
        let dd_hover = dd_rect.contains(cx, cy);
        quads.push(quad_rounded(
            dd_rect,
            to_linear(
                if dd_hover || state.new_task.agent_dropdown_open {
                    theme.sidebar_active
                } else {
                    theme.background
                },
                1.0,
            ),
            ui::px(5.0, scale),
        ));
        if state.new_task.agent_dropdown_open {
            quads.push(quad_solid(
                Rect::new(
                    dd_rect.x,
                    dd_rect.bottom() - ui::px(2.0, scale),
                    dd_rect.width,
                    ui::px(2.0, scale),
                ),
                to_linear(theme.accent, 1.0),
            ));
        }
        labels.push(Label {
            text: selected_label,
            x: dd_rect.x + ui::px(10.0, scale),
            y: dd_rect.y + ((dd_rect.height - tokens.body) / 2.0).max(0.0),
            width: (dd_rect.width - ui::px(34.0, scale)).max(1.0),
            font_size: tokens.body,
            color: theme.foreground,
            bold: false,
        });
        labels.push(Label {
            text: if state.new_task.agent_dropdown_open {
                "▴".to_owned()
            } else {
                "▾".to_owned()
            },
            x: dd_rect.right() - ui::px(22.0, scale),
            y: dd_rect.y + ((dd_rect.height - tokens.body) / 2.0).max(0.0),
            width: ui::px(18.0, scale),
            font_size: tokens.body,
            color: theme.sidebar_text_dim,
            bold: false,
        });

        labels.push(Label {
            text: if state.new_task.is_git_repo {
                format!(
                    "Workspace isolation (base: {}) — Git worktree is optional",
                    state.new_task.base_branch
                )
            } else {
                "Workspace isolation — folder is not a Git repo (direct folder mode)".to_owned()
            },
            x: layout.modal_mode_folder.x,
            y: layout.modal_mode_folder.y - ui::px(18.0, scale),
            width: layout.modal_card.width - mpad * 2.0,
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });

        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect: layout.modal_mode_folder,
                label: "Folder (Direct)",
                kind: if !state.new_task.use_worktree {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                },
                enabled: true,
                hovered: layout.modal_mode_folder.contains(cx, cy),
                focused: false,
            },
            theme,
            tokens,
        );
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect: layout.modal_mode_worktree,
                label: "Git Worktree (Isolated)",
                kind: if state.new_task.use_worktree {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                },
                enabled: state.new_task.is_git_repo,
                hovered: layout.modal_mode_worktree.contains(cx, cy),
                focused: false,
            },
            theme,
            tokens,
        );

        draw_modal_actions(quads, labels, layout, "Launch Agent", theme, tokens, cursor);

        if state.new_task.agent_dropdown_open && !layout.modal_agent_options.is_empty() {
            let menu = layout.modal_agent_menu;
            labels.retain(|label| {
                let lh = label.font_size * 1.35;
                label.x + label.width <= menu.x
                    || label.x >= menu.right()
                    || label.y + lh <= menu.y
                    || label.y >= menu.bottom()
            });
            let border = ui::px(1.0, scale).max(1.0);
            quads.push(quad_rounded(
                Rect::new(
                    menu.x - border,
                    menu.y - border,
                    menu.width + border * 2.0,
                    menu.height + border * 2.0,
                ),
                to_linear(theme.accent, 0.85),
                ui::px(6.0, scale),
            ));
            quads.push(quad_rounded(
                menu,
                to_linear(theme.background, 1.0),
                ui::px(5.0, scale),
            ));
            for (i, opt_rect) in layout.modal_agent_options.iter().enumerate() {
                let Some(agent) = state.new_task.available_agents.get(i) else {
                    continue;
                };
                let is_selected = i == state.new_task.agent_index;
                let hovered = opt_rect.contains(cx, cy);
                if is_selected || hovered {
                    quads.push(quad_rounded(
                        *opt_rect,
                        to_linear(
                            if is_selected {
                                theme.sidebar_active
                            } else {
                                theme.sidebar_hover
                            },
                            1.0,
                        ),
                        ui::px(4.0, scale),
                    ));
                }
                let prefix = if is_selected { "● " } else { "  " };
                labels.push(Label {
                    text: format!("{prefix}{}", agent.display_label()),
                    x: opt_rect.x + ui::px(8.0, scale),
                    y: opt_rect.y + ((opt_rect.height - tokens.body) / 2.0).max(0.0),
                    width: (opt_rect.width - ui::px(16.0, scale)).max(1.0),
                    font_size: tokens.body,
                    color: if is_selected {
                        theme.accent
                    } else {
                        theme.foreground
                    },
                    bold: is_selected,
                });
            }
        }
    } else if state.git_pr.open {
        let heading = match state.git_pr.mode {
            GitPrModalMode::Commit => "Stage All & Commit Changes",
            GitPrModalMode::PullRequest => "Push Branch & Create Pull Request",
            GitPrModalMode::Merge => "Merge Worktree Branch into Base",
        };
        labels.push(Label {
            text: heading.to_owned(),
            x: layout.modal_card.x + mpad,
            y: layout.modal_card.y + ui::px(16.0, scale),
            width: layout.modal_card.width - mpad * 2.0,
            font_size: tokens.section,
            color: theme.foreground,
            bold: true,
        });

        match state.git_pr.mode {
            GitPrModalMode::Commit => {
                draw_input_box(
                    quads,
                    labels,
                    layout.modal_title_input,
                    "Commit message",
                    &state.git_pr.input,
                    "feat: describe your change",
                    true,
                    theme,
                    tokens,
                    scale,
                );
                draw_modal_actions(quads, labels, layout, "Commit", theme, tokens, cursor);
            }
            GitPrModalMode::PullRequest => {
                draw_input_box(
                    quads,
                    labels,
                    layout.modal_title_input,
                    "Pull Request / Merge Request title",
                    &state.git_pr.input,
                    "PR title",
                    true,
                    theme,
                    tokens,
                    scale,
                );
                let check = if state.git_pr.draft { "[x]" } else { "[ ]" };
                labels.push(Label {
                    text: format!("{check} Create as Draft"),
                    x: layout.modal_draft_toggle.x,
                    y: layout.modal_draft_toggle.y + ui::px(4.0, scale),
                    width: layout.modal_draft_toggle.width,
                    font_size: tokens.body,
                    color: theme.foreground,
                    bold: false,
                });
                draw_modal_actions(
                    quads,
                    labels,
                    layout,
                    "Push & Create",
                    theme,
                    tokens,
                    cursor,
                );
            }
            GitPrModalMode::Merge => {
                let strategies = [
                    MergeStrategy::Merge,
                    MergeStrategy::Squash,
                    MergeStrategy::Rebase,
                ];
                labels.push(Label {
                    text: "Merge strategy".to_owned(),
                    x: layout.modal_strategy_chips[0].x,
                    y: layout.modal_strategy_chips[0].y - ui::px(18.0, scale),
                    width: layout.modal_card.width - mpad * 2.0,
                    font_size: tokens.caption,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
                for (i, strat) in strategies.iter().enumerate() {
                    let rect = layout.modal_strategy_chips[i];
                    ui::button(
                        quads,
                        labels,
                        ButtonSpec {
                            rect,
                            label: strat.label(),
                            kind: if state.git_pr.strategy == *strat {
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
                draw_modal_actions(quads, labels, layout, "Merge Now", theme, tokens, cursor);
            }
        }
    } else if let Some(comment) = &state.diff_comment {
        let loc = match comment.line_number {
            Some(line) => format!("{}:{line}", comment.file_path),
            None => comment.file_path.clone(),
        };
        labels.push(Label {
            text: format!("Ask Agent about {loc}"),
            x: layout.modal_card.x + mpad,
            y: layout.modal_card.y + ui::px(16.0, scale),
            width: layout.modal_card.width - mpad * 2.0,
            font_size: tokens.section,
            color: theme.foreground,
            bold: true,
        });
        draw_input_box(
            quads,
            labels,
            layout.modal_title_input,
            "Feedback sent straight to the agent PTY",
            &comment.draft,
            "e.g. Handle the empty-string edge case here",
            true,
            theme,
            tokens,
            scale,
        );
        draw_modal_actions(
            quads,
            labels,
            layout,
            "Send to Agent",
            theme,
            tokens,
            cursor,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_input_box(
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    rect: Rect,
    caption: &str,
    value: &str,
    placeholder: &str,
    focused: bool,
    theme: &Theme,
    tokens: Tokens,
    scale: f32,
) {
    labels.push(Label {
        text: caption.to_owned(),
        x: rect.x,
        y: rect.y - ui::px(18.0, scale),
        width: rect.width,
        font_size: tokens.caption,
        color: theme.sidebar_text_dim,
        bold: false,
    });
    quads.push(quad_rounded(
        rect,
        to_linear(theme.background, 1.0),
        ui::px(5.0, scale),
    ));
    if focused {
        quads.push(quad_solid(
            Rect::new(
                rect.x,
                rect.bottom() - ui::px(2.0, scale),
                rect.width,
                ui::px(2.0, scale),
            ),
            to_linear(theme.accent, 1.0),
        ));
    }
    let display = if value.is_empty() {
        placeholder.to_owned()
    } else if focused {
        format!("{value}▏")
    } else {
        value.to_owned()
    };
    labels.push(Label {
        text: display,
        x: rect.x + ui::px(8.0, scale),
        y: rect.y + ((rect.height - tokens.body) / 2.0).max(0.0),
        width: (rect.width - ui::px(16.0, scale)).max(1.0),
        font_size: tokens.body,
        color: if value.is_empty() {
            theme.sidebar_text_dim
        } else {
            theme.foreground
        },
        bold: false,
    });
}

fn draw_modal_actions(
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    layout: &IdeLayout,
    submit_label: &str,
    theme: &Theme,
    tokens: Tokens,
    cursor: (f32, f32),
) {
    let (cx, cy) = cursor;
    ui::button(
        quads,
        labels,
        ButtonSpec {
            rect: layout.modal_cancel,
            label: "Cancel",
            kind: ButtonKind::Ghost,
            enabled: true,
            hovered: layout.modal_cancel.contains(cx, cy),
            focused: false,
        },
        theme,
        tokens,
    );
    ui::button(
        quads,
        labels,
        ButtonSpec {
            rect: layout.modal_submit,
            label: submit_label,
            kind: ButtonKind::Primary,
            enabled: true,
            hovered: layout.modal_submit.contains(cx, cy),
            focused: false,
        },
        theme,
        tokens,
    );
}

fn state_color(state: Option<&AgentState>, theme: &Theme) -> Rgb {
    match state {
        Some(AgentState::Blocked(_)) | Some(AgentState::Attention) => theme.ansi[3],
        Some(AgentState::Error) => theme.ansi[1],
        Some(AgentState::Done) => theme.ansi[2],
        Some(AgentState::Working) => theme.accent,
        _ => theme.sidebar_text_dim,
    }
}

/// Handle a left mouse click inside the sidebars or active modals.
pub fn handle_click(state: &mut AgentIdeState, x: f32, y: f32) -> IdeAction {
    let layout = state.last_layout.clone();

    if state.new_task.open {
        if state.new_task.agent_dropdown_open {
            for (i, opt_rect) in layout.modal_agent_options.iter().enumerate() {
                if opt_rect.contains(x, y) {
                    state.new_task.agent_index = i;
                    state.new_task.agent_dropdown_open = false;
                    return IdeAction::None;
                }
            }
            state.new_task.agent_dropdown_open = false;
            return IdeAction::None;
        }
        if !layout.modal_card.contains(x, y) || layout.modal_cancel.contains(x, y) {
            state.new_task.open = false;
            return IdeAction::CloseModals;
        }
        if layout.modal_submit.contains(x, y) {
            return IdeAction::SubmitNewTask;
        }
        if layout.modal_title_input.contains(x, y) {
            state.new_task.active_field = NewTaskField::Title;
            return IdeAction::None;
        }
        if layout.modal_dir_input.contains(x, y) {
            state.new_task.active_field = NewTaskField::Directory;
            return IdeAction::None;
        }
        if layout.modal_prompt_input.contains(x, y) {
            state.new_task.active_field = NewTaskField::Prompt;
            return IdeAction::None;
        }
        if layout.modal_agent_dropdown.contains(x, y) {
            state.new_task.agent_dropdown_open = !state.new_task.agent_dropdown_open;
            return IdeAction::None;
        }
        if layout.modal_mode_folder.contains(x, y) {
            state.new_task.use_worktree = false;
            return IdeAction::None;
        }
        if layout.modal_mode_worktree.contains(x, y) && state.new_task.is_git_repo {
            state.new_task.use_worktree = true;
            return IdeAction::None;
        }
        return IdeAction::None;
    }

    if state.git_pr.open {
        if !layout.modal_card.contains(x, y) || layout.modal_cancel.contains(x, y) {
            state.git_pr.open = false;
            return IdeAction::CloseModals;
        }
        if layout.modal_submit.contains(x, y) {
            return submit_git_pr(state);
        }
        if state.git_pr.mode == GitPrModalMode::PullRequest
            && layout.modal_draft_toggle.contains(x, y)
        {
            state.git_pr.draft = !state.git_pr.draft;
            return IdeAction::None;
        }
        if state.git_pr.mode == GitPrModalMode::Merge {
            let strategies = [
                MergeStrategy::Merge,
                MergeStrategy::Squash,
                MergeStrategy::Rebase,
            ];
            for (i, chip) in layout.modal_strategy_chips.iter().enumerate() {
                if chip.contains(x, y) {
                    state.git_pr.strategy = strategies[i];
                    return IdeAction::None;
                }
            }
        }
        return IdeAction::None;
    }

    if state.diff_comment.is_some() {
        if !layout.modal_card.contains(x, y) || layout.modal_cancel.contains(x, y) {
            state.diff_comment = None;
            return IdeAction::CloseModals;
        }
        if layout.modal_submit.contains(x, y) {
            return submit_diff_comment(state);
        }
        return IdeAction::None;
    }

    // Left sidebar clicks
    if layout.new_task_btn.contains(x, y) {
        return IdeAction::OpenNewTask;
    }
    for (idx, rect) in layout.filter_tabs.iter().enumerate() {
        if rect.contains(x, y) {
            let filter = TaskFilter::ALL[idx];
            state.filter = filter;
            state.scroll = 0;
            return IdeAction::SetFilter(filter);
        }
    }
    for hit in &layout.task_rows {
        if hit.delete_rect.contains(x, y) {
            let armed = state.delete_armed.as_ref().is_some_and(|(id, at)| {
                id == &hit.task_id && at.elapsed() < Duration::from_secs(4)
            });
            if armed {
                state.delete_armed = None;
                return IdeAction::DeleteTask(hit.task_id.clone());
            }
            state.delete_armed = Some((hit.task_id.clone(), Instant::now()));
            state.set_notice("Click '!' again to remove session", false);
            return IdeAction::None;
        }
        if hit.rect.contains(x, y) {
            state.delete_armed = None;
            return IdeAction::SelectTask(hit.task_id.clone());
        }
    }

    // Right inspector panel clicks
    if let Some(rp) = layout.right_panel
        && rp.contains(x, y)
    {
        for (idx, rect) in layout.right_tabs.iter().enumerate() {
            if rect.contains(x, y) {
                return IdeAction::SetRightTab(IdeRightTab::ALL[idx]);
            }
        }
        match state.right_tab {
            IdeRightTab::Files => {
                if layout.right_btn_new_file.width > 1.0 && layout.right_btn_new_file.contains(x, y)
                {
                    return IdeAction::NewFilePrompt;
                }
                if layout.right_btn_new_folder.width > 1.0
                    && layout.right_btn_new_folder.contains(x, y)
                {
                    return IdeAction::NewFolderPrompt;
                }
                if layout.right_btn_refresh_files.width > 1.0
                    && layout.right_btn_refresh_files.contains(x, y)
                {
                    return IdeAction::RefreshFiles;
                }
                for hit in &layout.right_file_rows {
                    if hit.rect.contains(x, y) {
                        return IdeAction::ClickExplorerRow(hit.index);
                    }
                }
            }
            IdeRightTab::Search => {
                if layout.right_search_input.width > 1.0 && layout.right_search_input.contains(x, y)
                {
                    return IdeAction::FocusProjectSearch;
                }
                if layout.right_search_case.width > 1.0 && layout.right_search_case.contains(x, y) {
                    return IdeAction::ToggleProjectSearchCase;
                }
                if layout.right_search_whole_word.width > 1.0
                    && layout.right_search_whole_word.contains(x, y)
                {
                    return IdeAction::ToggleProjectSearchWholeWord;
                }
                if layout.right_search_regex.width > 1.0 && layout.right_search_regex.contains(x, y)
                {
                    return IdeAction::ToggleProjectSearchRegex;
                }
                if layout.right_search_glob_input.width > 1.0
                    && layout.right_search_glob_input.contains(x, y)
                {
                    return IdeAction::FocusProjectSearchGlob;
                }
                if layout.right_search_replace_input.width > 1.0
                    && layout.right_search_replace_input.contains(x, y)
                {
                    return IdeAction::FocusProjectSearchReplace;
                }
                if layout.right_search_replace_btn.width > 1.0
                    && layout.right_search_replace_btn.contains(x, y)
                {
                    return IdeAction::RunProjectReplace;
                }
            }
            IdeRightTab::Changes => {
                if layout.right_btn_refresh_diff.contains(x, y) {
                    return IdeAction::RefreshDiff;
                }
                if layout.right_btn_ask_diff.contains(x, y) {
                    return IdeAction::OpenDiffComment;
                }
            }
            IdeRightTab::Git => {
                if layout.right_btn_commit.contains(x, y) {
                    return IdeAction::OpenGitPrModal(GitPrModalMode::Commit);
                }
                if layout.right_btn_pr.contains(x, y) {
                    return IdeAction::OpenGitPrModal(GitPrModalMode::PullRequest);
                }
                if layout.right_btn_merge.contains(x, y)
                    && state.active_task().is_some_and(|t| t.uses_worktree)
                {
                    return IdeAction::OpenGitPrModal(GitPrModalMode::Merge);
                }
                if layout.right_btn_code_review.contains(x, y) {
                    return IdeAction::OpenCodeReviewWindow;
                }
                if layout.right_btn_git_window.contains(x, y) {
                    return IdeAction::OpenGitManagerWindow;
                }
            }
        }
    }

    IdeAction::None
}

/// Handle keyboard input when an IDE modal is open. Returns `Some(action)` if consumed.
pub fn handle_modal_key(
    state: &mut AgentIdeState,
    physical_key: PhysicalKey,
    logical_key: &Key,
    text: Option<&str>,
) -> Option<IdeAction> {
    if !state.has_modal_open() {
        return None;
    }

    if matches!(logical_key, Key::Named(NamedKey::Escape)) {
        if state.new_task.open && state.new_task.agent_dropdown_open {
            state.new_task.agent_dropdown_open = false;
            return Some(IdeAction::None);
        }
        state.new_task.open = false;
        state.git_pr.open = false;
        state.diff_comment = None;
        return Some(IdeAction::CloseModals);
    }

    if state.new_task.open && state.new_task.agent_dropdown_open {
        let len = state.new_task.available_agents.len();
        if len > 0 {
            if matches!(logical_key, Key::Named(NamedKey::ArrowDown)) {
                state.new_task.agent_index = (state.new_task.agent_index + 1) % len;
                return Some(IdeAction::None);
            }
            if matches!(logical_key, Key::Named(NamedKey::ArrowUp)) {
                state.new_task.agent_index = (state.new_task.agent_index + len - 1) % len;
                return Some(IdeAction::None);
            }
            if matches!(logical_key, Key::Named(NamedKey::Enter)) {
                state.new_task.agent_dropdown_open = false;
                return Some(IdeAction::None);
            }
        }
    }

    if matches!(logical_key, Key::Named(NamedKey::Enter)) {
        if state.new_task.open {
            return Some(IdeAction::SubmitNewTask);
        }
        if state.git_pr.open {
            return Some(submit_git_pr(state));
        }
        if state.diff_comment.is_some() {
            return Some(submit_diff_comment(state));
        }
    }

    if state.new_task.open && matches!(logical_key, Key::Named(NamedKey::Tab)) {
        state.new_task.active_field = match state.new_task.active_field {
            NewTaskField::Title => NewTaskField::Directory,
            NewTaskField::Directory => NewTaskField::Prompt,
            NewTaskField::Prompt => NewTaskField::Title,
        };
        return Some(IdeAction::None);
    }

    let target_buf: Option<&mut String> = if state.new_task.open {
        Some(match state.new_task.active_field {
            NewTaskField::Title => &mut state.new_task.title,
            NewTaskField::Directory => &mut state.new_task.directory,
            NewTaskField::Prompt => &mut state.new_task.prompt,
        })
    } else if state.git_pr.open && state.git_pr.mode != GitPrModalMode::Merge {
        Some(&mut state.git_pr.input)
    } else if let Some(comment) = &mut state.diff_comment {
        Some(&mut comment.draft)
    } else {
        None
    };

    if let Some(buf) = target_buf {
        if matches!(logical_key, Key::Named(NamedKey::Backspace))
            || matches!(physical_key, PhysicalKey::Code(KeyCode::Backspace))
        {
            buf.pop();
            return Some(IdeAction::None);
        }
        if let Some(t) = text {
            for ch in t.chars() {
                if !ch.is_control() {
                    buf.push(ch);
                }
            }
            return Some(IdeAction::None);
        }
    }

    Some(IdeAction::None)
}

/// Paste plain text into the currently focused IDE modal input field.
pub fn paste_into_modal(state: &mut AgentIdeState, text: &str) -> bool {
    let target: Option<&mut String> = if state.new_task.open {
        Some(match state.new_task.active_field {
            NewTaskField::Title => &mut state.new_task.title,
            NewTaskField::Directory => &mut state.new_task.directory,
            NewTaskField::Prompt => &mut state.new_task.prompt,
        })
    } else if state.git_pr.open && state.git_pr.mode != GitPrModalMode::Merge {
        Some(&mut state.git_pr.input)
    } else if let Some(comment) = &mut state.diff_comment {
        Some(&mut comment.draft)
    } else {
        None
    };
    let Some(buf) = target else {
        return false;
    };
    for ch in text.chars() {
        if !ch.is_control() {
            buf.push(ch);
        }
    }
    true
}

fn submit_git_pr(state: &mut AgentIdeState) -> IdeAction {
    state.git_pr.open = false;
    match state.git_pr.mode {
        GitPrModalMode::Commit => IdeAction::SubmitCommit(state.git_pr.input.trim().to_owned()),
        GitPrModalMode::PullRequest => IdeAction::SubmitPullRequest {
            title: state.git_pr.input.trim().to_owned(),
            draft: state.git_pr.draft,
        },
        GitPrModalMode::Merge => IdeAction::SubmitMerge(state.git_pr.strategy),
    }
}

fn submit_diff_comment(state: &mut AgentIdeState) -> IdeAction {
    let Some(comment) = state.diff_comment.take() else {
        return IdeAction::CloseModals;
    };
    if comment.draft.trim().is_empty() {
        return IdeAction::CloseModals;
    }
    IdeAction::SubmitDiffComment(comment.format_prompt())
}

#[cfg(test)]
#[path = "tests/ide_mode.rs"]
mod tests;
