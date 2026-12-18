use std::cmp::Reverse;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::agents::{AgentId, AgentKind, AgentRow, AgentSnapshot, AgentState};
use crate::config::{Config, normalize_harness_key};
use crate::event::UserEvent;
use crate::harness_usage::{
    HarnessUsage, HarnessUsageReport, QuotaWindow, format_reset_countdown, format_tokens,
    now_unix_secs,
};
use crate::layout::Rect;
use crate::render::Renderer;
use crate::render::quads::Quad;
use crate::render::scene::{Label, Scene};
use crate::term::color::{Rgb, Theme, to_linear};
use crate::ui::{self, ButtonKind, ButtonSpec, IconButtonSpec, Tokens};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgentView {
    Agents,
    Subscriptions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HoverTarget {
    None,
    ViewAgents,
    ViewSubscriptions,
    Refresh,
    MarkAll,
    LaunchToggle,
    LauncherPreset(usize),
    SearchClear,
    OriginChip,
    SortChip,
    FilterTab(usize),
    InspectorTab(usize),
    PromptSend,
    QuickYes,
    QuickEnter,
    QuickCtrlC,
    FocusAction,
    GitAction,
    ReviewAction,
    CopyAction,
    SeenAction,
    KillAction,
    AgentRow(AgentId),
    HarnessRow(String),
    UsageLaunch,
    UsageRescan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    All,
    Attention,
    Running,
    Finished,
}

impl Filter {
    const ALL: [Self; 4] = [Self::All, Self::Attention, Self::Running, Self::Finished];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Attention => "Attention",
            Self::Running => "Running",
            Self::Finished => "Finished",
        }
    }

    fn matches(self, row: &AgentRow) -> bool {
        match self {
            Self::All => true,
            Self::Attention => row.state.needs_attention() && (!row.seen || row.is_blocked()),
            Self::Running => !row.state.is_finished(),
            Self::Finished => row.state.is_finished(),
        }
    }

    fn next(self) -> Self {
        match self {
            Self::All => Self::Attention,
            Self::Attention => Self::Running,
            Self::Running => Self::Finished,
            Self::Finished => Self::All,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::All => Self::Finished,
            Self::Attention => Self::All,
            Self::Running => Self::Attention,
            Self::Finished => Self::Running,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OriginFilter {
    All,
    Internal,
    External,
}

impl OriginFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "Origin: All",
            Self::Internal => "Origin: Internal",
            Self::External => "Origin: External",
        }
    }

    fn matches(self, row: &AgentRow) -> bool {
        match self {
            Self::All => true,
            Self::Internal => !row.is_external(),
            Self::External => row.is_external(),
        }
    }

    fn next(self) -> Self {
        match self {
            Self::All => Self::Internal,
            Self::Internal => Self::External,
            Self::External => Self::All,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortBy {
    Priority,
    Cpu,
    Memory,
    Uptime,
    Name,
}

impl SortBy {
    fn label(self) -> &'static str {
        match self {
            Self::Priority => "Sort: Priority",
            Self::Cpu => "Sort: CPU",
            Self::Memory => "Sort: RAM",
            Self::Uptime => "Sort: Uptime",
            Self::Name => "Sort: Name",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Priority => Self::Cpu,
            Self::Cpu => Self::Memory,
            Self::Memory => Self::Uptime,
            Self::Uptime => Self::Name,
            Self::Name => Self::Priority,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InspectorTab {
    Overview,
    Console,
    Subagents,
}

impl InspectorTab {
    const ALL: [Self; 3] = [Self::Overview, Self::Console, Self::Subagents];

    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Console => "Console",
            Self::Subagents => "Subagents",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Overview => Self::Console,
            Self::Console => Self::Subagents,
            Self::Subagents => Self::Overview,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::Overview => Self::Subagents,
            Self::Console => Self::Overview,
            Self::Subagents => Self::Console,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputFocus {
    None,
    Search,
    Prompt,
}

trait AgentRowExt {
    fn is_blocked(&self) -> bool;
}

impl AgentRowExt for AgentRow {
    fn is_blocked(&self) -> bool {
        matches!(self.state, AgentState::Blocked(_) | AgentState::Attention)
    }
}

struct Layout {
    header: Rect,
    view_agents: Rect,
    view_subs: Rect,
    launcher_bar: Option<Rect>,
    launcher_presets: [Rect; 4],
    kpi_bar: Rect,
    kpi_cards: [Rect; 4],
    footer: Rect,
    list: Rect,
    detail: Rect,
    refresh: Rect,
    mark_all: Rect,
    launch_toggle: Rect,
    search_box: Rect,
    search_clear: Rect,
    origin_chip: Rect,
    sort_chip: Rect,
    tabs: [Rect; 4],
    list_rows: Rect,
    usage_list_rows: Rect,
    usage_row_height: f32,
    usage_launch_action: Rect,
    usage_rescan_action: Rect,
    inspector_tabs: [Rect; 3],
    detail_content: Rect,
    prompt_box: Rect,
    prompt_send: Rect,
    quick_yes: Rect,
    quick_enter: Rect,
    quick_ctrl_c: Rect,
    focus_action: Rect,
    git_action: Rect,
    review_action: Rect,
    copy_action: Rect,
    seen_action: Rect,
    kill: Rect,
    padding: f32,
    row_height: f32,
}

struct Notice {
    text: String,
    at: Instant,
    error: bool,
}

pub struct AgentWindow {
    window: Arc<Window>,
    renderer: Renderer,
    proxy: EventLoopProxy<UserEvent>,
    modifiers: ModifiersState,
    focused: bool,
    cursor: PhysicalPosition<f64>,
    view: AgentView,
    snapshot: Arc<AgentSnapshot>,
    filter: Filter,
    origin: OriginFilter,
    sort: SortBy,
    inspector: InspectorTab,
    input_focus: InputFocus,
    search: String,
    prompt: String,
    launcher_open: bool,
    selected: Option<AgentId>,
    hovered: Option<AgentId>,
    hover_target: HoverTarget,
    scroll: usize,
    console_scroll: usize,
    usage: Option<Arc<HarnessUsageReport>>,
    usage_loading: bool,
    usage_selected: Option<String>,
    usage_scroll: usize,
    usage_last_refresh: Option<Instant>,
    last_click: Option<(Instant, AgentId)>,
    close_requested: bool,
    last_tick: Instant,
    refreshing_until: Option<Instant>,
    kill_armed: Option<(AgentId, Instant)>,
    notice: Option<Notice>,
    clipboard: Option<arboard::Clipboard>,
    quad_scratch: Vec<Quad>,
    label_scratch: Vec<Label>,
}

impl AgentWindow {
    pub fn new(window: Arc<Window>, renderer: Renderer, proxy: EventLoopProxy<UserEvent>) -> Self {
        window.set_ime_allowed(true);
        Self {
            window,
            renderer,
            proxy,
            modifiers: ModifiersState::empty(),
            focused: true,
            cursor: PhysicalPosition::new(0.0, 0.0),
            view: AgentView::Agents,
            snapshot: Arc::new(AgentSnapshot::default()),
            filter: Filter::All,
            origin: OriginFilter::All,
            sort: SortBy::Priority,
            inspector: InspectorTab::Overview,
            input_focus: InputFocus::None,
            search: String::new(),
            prompt: String::new(),
            launcher_open: false,
            selected: None,
            hovered: None,
            hover_target: HoverTarget::None,
            scroll: 0,
            console_scroll: 0,
            usage: None,
            usage_loading: false,
            usage_selected: None,
            usage_scroll: 0,
            usage_last_refresh: None,
            last_click: None,
            close_requested: false,
            last_tick: Instant::now(),
            refreshing_until: None,
            kill_armed: None,
            notice: None,
            clipboard: None,
            quad_scratch: Vec::new(),
            label_scratch: Vec::new(),
        }
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    pub fn is_subscriptions_view(&self) -> bool {
        self.view == AgentView::Subscriptions
    }

    pub fn open_subscriptions(&mut self) {
        self.view = AgentView::Subscriptions;
        self.input_focus = InputFocus::None;
        self.launcher_open = false;
        self.hover_target = HoverTarget::None;
        self.update_window_title();
        self.window.request_redraw();
    }

    fn switch_view(&mut self, view: AgentView) {
        if self.view == view {
            return;
        }
        self.view = view;
        self.input_focus = InputFocus::None;
        self.hover_target = HoverTarget::None;
        if view == AgentView::Subscriptions {
            self.launcher_open = false;
            let stale = self
                .usage_last_refresh
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
            if !self.usage_loading && (self.usage.is_none() || stale) {
                self.request_usage_refresh();
            }
        }
        self.update_window_title();
        self.window.request_redraw();
    }

    fn request_usage_refresh(&mut self) {
        self.usage_loading = true;
        let _ = self.proxy.send_event(UserEvent::RefreshHarnessUsage);
        self.window.request_redraw();
    }

    pub fn set_usage_loading(&mut self, loading: bool) {
        if self.usage_loading != loading {
            self.usage_loading = loading;
            self.window.request_redraw();
        }
    }

    pub fn apply_usage_report(&mut self, report: Arc<HarnessUsageReport>) {
        self.usage_loading = false;
        self.usage_last_refresh = Some(Instant::now());
        let selected_valid = self
            .usage_selected
            .as_ref()
            .is_some_and(|id| report.harnesses.iter().any(|h| &h.id == id));
        if !selected_valid {
            self.usage_selected = report.harnesses.first().map(|h| h.id.clone());
        }
        let max_scroll = report.harnesses.len().saturating_sub(1);
        self.usage_scroll = self.usage_scroll.min(max_scroll);
        self.usage = Some(report);
        self.update_window_title();
        self.window.request_redraw();
    }

    fn update_window_title(&self) {
        match self.view {
            AgentView::Agents => {
                self.window.set_title(&format!(
                    "Agent Center — {} active · {} attention · {}",
                    self.snapshot.active_count(),
                    self.snapshot.attention_count(),
                    format_memory(self.snapshot.total_memory_bytes()),
                ));
            }
            AgentView::Subscriptions => {
                if let Some(report) = &self.usage {
                    let tracked = report.harnesses.iter().filter(|h| h.has_usage()).count();
                    self.window.set_title(&format!(
                        "Agent Center — Subscriptions · {} tracked · 7d {}",
                        tracked,
                        format_tokens(report.total_7d_tokens()),
                    ));
                } else {
                    self.window.set_title("Agent Center — Subscriptions");
                }
            }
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

    pub fn request_redraw(&self) {
        self.window.request_redraw();
    }

    pub fn apply_config(&mut self, config: &Config) {
        self.renderer.refresh_font_metrics(config);
        self.window.request_redraw();
    }

    /// Paint once while the window is hidden, then show it. This mirrors the
    /// main window and avoids the white flash Windows shows before the first
    /// GPU frame.
    pub fn reveal(&mut self, config: &Config) {
        self.draw(config);
        self.window.set_visible(true);
        self.draw(config);
        self.focus();
        self.window.request_redraw();
    }

    pub fn apply_snapshot(&mut self, snapshot: Arc<AgentSnapshot>) {
        if Arc::ptr_eq(&self.snapshot, &snapshot) {
            return;
        }
        let selected = self.selected.clone();
        let changed = self.snapshot.rows != snapshot.rows;
        self.snapshot = snapshot;
        self.update_window_title();
        let filtered = self.filtered();
        let next = selected
            .as_ref()
            .filter(|id| filtered.iter().any(|row| &row.id == *id))
            .cloned()
            .or_else(|| filtered.first().map(|row| row.id.clone()));
        self.set_selected(next);
        if self
            .kill_armed
            .as_ref()
            .is_some_and(|(id, _)| !self.snapshot.rows.iter().any(|row| &row.id == id))
        {
            self.kill_armed = None;
        }
        self.clamp_selection();
        if changed {
            self.window.request_redraw();
        }
    }

    fn set_selected(&mut self, next: Option<AgentId>) {
        if self.selected != next {
            self.prompt.clear();
            self.console_scroll = 0;
        }
        self.selected = next;
    }

    pub fn tick(&mut self) {
        if self.window.is_minimized().unwrap_or(false) {
            return;
        }
        if self.last_tick.elapsed() >= Duration::from_secs(1) {
            self.last_tick = Instant::now();
            let mut needs_redraw = false;
            if self
                .refreshing_until
                .is_some_and(|until| Instant::now() >= until)
            {
                self.refreshing_until = None;
                needs_redraw = true;
            }
            if self
                .kill_armed
                .as_ref()
                .is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(4))
            {
                self.kill_armed = None;
                needs_redraw = true;
            }
            if self
                .notice
                .as_ref()
                .is_some_and(|notice| notice.at.elapsed() > Duration::from_secs(6))
            {
                self.notice = None;
                needs_redraw = true;
            }
            // Only repaint on the 1s tick when live counters or timers are visible.
            let live_uptime = self.view == AgentView::Agents
                && (self.snapshot.active_count() > 0 || self.refreshing_until.is_some());
            let live_sub_countdown = self.view == AgentView::Subscriptions
                && (self.usage_loading
                    || (self.usage.as_ref().is_some_and(|u| {
                        u.harnesses
                            .iter()
                            .any(|h| h.quotas.iter().any(|q| q.resets_at_unix.is_some()))
                    }) && now_unix_secs().is_multiple_of(30)));
            if needs_redraw || live_uptime || live_sub_countdown {
                self.window.request_redraw();
            }
        }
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
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                if focused {
                    self.window.request_user_attention(None);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => self.on_key(event, config),
            WindowEvent::Ime(Ime::Commit(text)) => self.on_ime(&text),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = position;
                let next_hover = self.hover_target_at(position, config);
                let next_row = match &next_hover {
                    HoverTarget::AgentRow(id) => Some(id.clone()),
                    _ => None,
                };
                if next_hover != self.hover_target || next_row != self.hovered {
                    self.hover_target = next_hover;
                    self.hovered = next_row;
                    self.window.request_redraw();
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.on_mouse(state, button, config);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(position) => position.y as f32 / 40.0,
                };
                let layout = self.layout(config);
                if self.view == AgentView::Subscriptions {
                    let max = self.max_usage_scroll(&layout);
                    let before = self.usage_scroll;
                    if lines > 0.0 {
                        self.usage_scroll = self
                            .usage_scroll
                            .saturating_sub(lines.abs().ceil() as usize);
                    } else {
                        self.usage_scroll =
                            (self.usage_scroll + lines.abs().ceil() as usize).min(max);
                    }
                    if self.usage_scroll != before {
                        self.window.request_redraw();
                    }
                    return;
                }
                let over_detail = layout
                    .detail
                    .contains(self.cursor.x as f32, self.cursor.y as f32);
                if over_detail {
                    if self.inspector == InspectorTab::Console {
                        let total = self
                            .selected_row()
                            .map(|row| row.preview_lines.len())
                            .unwrap_or(0);
                        let capacity = self.console_capacity(config);
                        let max = total.saturating_sub(capacity);
                        if lines > 0.0 {
                            self.console_scroll =
                                (self.console_scroll + lines.abs().ceil() as usize).min(max);
                        } else {
                            self.console_scroll = self
                                .console_scroll
                                .saturating_sub(lines.abs().ceil() as usize);
                        }
                    }
                } else {
                    let max = self.max_scroll(config);
                    if lines > 0.0 {
                        self.scroll = self.scroll.saturating_sub(lines.abs().ceil() as usize);
                    } else {
                        self.scroll = (self.scroll + lines.abs().ceil() as usize).min(max);
                    }
                }
                self.window.request_redraw();
            }
            _ => {}
        }
    }

    fn on_ime(&mut self, text: &str) {
        if text.is_empty() || text.chars().any(char::is_control) {
            return;
        }
        match self.input_focus {
            InputFocus::Search => {
                let room = 256usize.saturating_sub(self.search.chars().count());
                if room > 0 {
                    self.search.extend(text.chars().take(room));
                    self.after_filter_change();
                }
            }
            InputFocus::Prompt => {
                let room = 4096usize.saturating_sub(self.prompt.chars().count());
                if room > 0 {
                    self.prompt.extend(text.chars().take(room));
                    self.window.request_redraw();
                }
            }
            InputFocus::None => {}
        }
    }

    fn on_key(&mut self, event: KeyEvent, _config: &Config) {
        if event.state != ElementState::Pressed {
            return;
        }
        let ctrl = self.modifiers.control_key();
        let alt = self.modifiers.alt_key();
        let shift = self.modifiers.shift_key();
        let super_key = self.modifiers.super_key();
        let command = if cfg!(target_os = "macos") {
            super_key && !ctrl
        } else {
            ctrl
        };
        let app_mod = if cfg!(target_os = "macos") {
            super_key && !ctrl
        } else {
            ctrl
        };
        if app_mod
            && !alt
            && matches!(&event.logical_key, Key::Character(ch) if ch.eq_ignore_ascii_case("w"))
        {
            self.close_requested = true;
            return;
        }

        if self.view == AgentView::Subscriptions {
            match event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.close_requested = true;
                }
                Key::Named(NamedKey::ArrowUp) => self.move_usage_selection(-1),
                Key::Named(NamedKey::ArrowDown) => self.move_usage_selection(1),
                Key::Named(NamedKey::PageUp) => self.move_usage_selection(-5),
                Key::Named(NamedKey::PageDown) => self.move_usage_selection(5),
                Key::Named(NamedKey::Home) => self.select_first_harness(),
                Key::Named(NamedKey::End) => self.select_last_harness(),
                Key::Named(NamedKey::F5) => self.request_usage_refresh(),
                Key::Named(NamedKey::Enter) => self.launch_selected_harness(),
                Key::Character(character) if !ctrl && !alt => match character.as_str() {
                    "u" | "U" => self.switch_view(AgentView::Agents),
                    "j" | "J" => self.move_usage_selection(1),
                    "k" | "K" => self.move_usage_selection(-1),
                    "r" | "R" => self.request_usage_refresh(),
                    "n" | "N" => self.launch_selected_harness(),
                    _ => {}
                },
                _ => {}
            }
            self.window.request_redraw();
            return;
        }

        if command && !alt && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyF)) {
            self.input_focus = InputFocus::Search;
            self.window.request_redraw();
            return;
        }

        if self.input_focus != InputFocus::None {
            self.on_text_input_key(&event, command, alt);
            self.window.request_redraw();
            return;
        }

        if self.launcher_open {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.launcher_open = false;
                    self.window.request_redraw();
                    return;
                }
                Key::Character(ch) if !ctrl && !alt => {
                    let presets = AgentKind::launch_presets();
                    let idx = match ch.as_str() {
                        "1" => Some(0),
                        "2" => Some(1),
                        "3" => Some(2),
                        "4" => Some(3),
                        _ => None,
                    };
                    if let Some(index) = idx {
                        self.launch_preset(presets[index].clone());
                        self.window.request_redraw();
                        return;
                    }
                }
                _ => {}
            }
        }

        match event.logical_key {
            Key::Named(NamedKey::Escape) => {
                if !self.search.is_empty() {
                    self.search.clear();
                    self.after_filter_change();
                } else {
                    self.close_requested = true;
                }
            }
            Key::Named(NamedKey::ArrowUp) => self.move_selection(-1),
            Key::Named(NamedKey::ArrowDown) => self.move_selection(1),
            Key::Named(NamedKey::PageUp) => self.move_selection(-6),
            Key::Named(NamedKey::PageDown) => self.move_selection(6),
            Key::Named(NamedKey::Home) => self.select_first(),
            Key::Named(NamedKey::End) => self.select_last(),
            Key::Named(NamedKey::Enter) => self.focus_selected(),
            Key::Named(NamedKey::F5) => self.refresh(),
            Key::Named(NamedKey::Delete | NamedKey::Backspace) => self.kill_selected(),
            Key::Named(NamedKey::Tab) => {
                self.filter = if shift {
                    self.filter.prev()
                } else {
                    self.filter.next()
                };
                self.after_filter_change();
            }
            Key::Character(character) if !ctrl && !alt => match character.as_str() {
                "/" => self.input_focus = InputFocus::Search,
                "i" | "I" => self.focus_prompt(),
                "y" | "Y" => self.approve_selected(),
                "f" | "F" => {
                    self.filter = self.filter.next();
                    self.after_filter_change();
                }
                "s" | "S" => {
                    self.sort = self.sort.next();
                    self.after_filter_change();
                }
                "e" | "E" => {
                    self.origin = self.origin.next();
                    self.after_filter_change();
                }
                "[" => self.inspector = self.inspector.prev(),
                "]" => self.inspector = self.inspector.next(),
                "n" | "N" => self.launcher_open = !self.launcher_open,
                "g" | "G" => self.open_git_for_selected(),
                "v" | "V" => self.open_review_for_selected(),
                "c" | "C" => self.copy_selected_cwd(),
                "m" | "M" => self.mark_selected_seen(),
                "a" | "A" => self.mark_all_seen(),
                "j" | "J" => self.move_selection(1),
                "k" | "K" => self.move_selection(-1),
                "r" | "R" => self.refresh(),
                "u" | "U" => self.switch_view(AgentView::Subscriptions),
                "x" | "X" => self.kill_selected(),
                "1" => self.set_filter(Filter::All),
                "2" => self.set_filter(Filter::Attention),
                "3" => self.set_filter(Filter::Running),
                "4" => self.set_filter(Filter::Finished),
                _ => {}
            },
            _ => {}
        }
        self.window.request_redraw();
    }

    fn on_text_input_key(&mut self, event: &KeyEvent, command: bool, alt: bool) {
        let paste = match event.physical_key {
            PhysicalKey::Code(KeyCode::KeyV) if command && !alt => true,
            PhysicalKey::Code(KeyCode::Insert) if self.modifiers.shift_key() => true,
            _ => false,
        };
        if paste {
            self.paste_input();
            return;
        }

        match (&self.input_focus, &event.logical_key) {
            (InputFocus::Search, Key::Named(NamedKey::Escape)) => {
                self.search.clear();
                self.input_focus = InputFocus::None;
                self.after_filter_change();
            }
            (InputFocus::Prompt, Key::Named(NamedKey::Escape)) => {
                self.prompt.clear();
                self.input_focus = InputFocus::None;
            }
            (InputFocus::Search, Key::Named(NamedKey::Backspace)) => {
                self.search.pop();
                self.after_filter_change();
            }
            (InputFocus::Search, Key::Named(NamedKey::Enter)) => {
                self.input_focus = InputFocus::None;
            }
            (InputFocus::Search, Key::Named(NamedKey::ArrowUp)) => self.move_selection(-1),
            (InputFocus::Search, Key::Named(NamedKey::ArrowDown)) => self.move_selection(1),
            (InputFocus::Search, Key::Named(NamedKey::Space)) => {
                if self.search.chars().count() < 256 {
                    self.search.push(' ');
                    self.after_filter_change();
                }
            }
            (InputFocus::Search, Key::Character(ch)) if !command && !alt => {
                let text = ch.as_str();
                if !text.is_empty()
                    && text.chars().all(|c| !c.is_control())
                    && self.search.chars().count() < 256
                {
                    self.search.push_str(text);
                    self.after_filter_change();
                }
            }
            (InputFocus::Prompt, Key::Named(NamedKey::Backspace)) => {
                self.prompt.pop();
            }
            (InputFocus::Prompt, Key::Named(NamedKey::Enter)) => {
                self.send_prompt();
            }
            (InputFocus::Prompt, Key::Named(NamedKey::Space)) => {
                if self.prompt.chars().count() < 4096 {
                    self.prompt.push(' ');
                }
            }
            (InputFocus::Prompt, Key::Character(ch)) if !command && !alt => {
                let text = ch.as_str();
                if !text.is_empty()
                    && text.chars().all(|c| !c.is_control())
                    && self.prompt.chars().count() < 4096
                {
                    self.prompt.push_str(text);
                }
            }
            _ => {}
        }
    }

    fn on_mouse(&mut self, state: ElementState, button: MouseButton, config: &Config) {
        if state != ElementState::Pressed || button != MouseButton::Left {
            return;
        }
        let (mx, my) = (self.cursor.x as f32, self.cursor.y as f32);
        let layout = self.layout(config);
        self.input_focus = InputFocus::None;

        if layout.view_agents.contains(mx, my) {
            self.switch_view(AgentView::Agents);
            return;
        }
        if layout.view_subs.contains(mx, my) {
            self.switch_view(AgentView::Subscriptions);
            return;
        }
        if layout.refresh.contains(mx, my) {
            if self.view == AgentView::Subscriptions {
                self.request_usage_refresh();
            } else {
                self.refresh();
            }
            return;
        }
        if self.view == AgentView::Subscriptions {
            if layout.usage_launch_action.contains(mx, my) {
                self.launch_selected_harness();
                return;
            }
            if layout.usage_rescan_action.contains(mx, my) {
                self.request_usage_refresh();
                return;
            }
            if let Some(id) = self.harness_at(self.cursor, &layout) {
                self.usage_selected = Some(id);
                self.window.request_redraw();
            }
            return;
        }
        if layout.mark_all.contains(mx, my) {
            self.mark_all_seen();
            return;
        }
        if layout.launch_toggle.contains(mx, my) {
            self.launcher_open = !self.launcher_open;
            self.input_focus = InputFocus::None;
            self.window.request_redraw();
            return;
        }

        if self.launcher_open {
            for (preset, rect) in AgentKind::launch_presets()
                .into_iter()
                .zip(layout.launcher_presets.iter())
            {
                if rect.contains(mx, my) {
                    self.launch_preset(preset);
                    return;
                }
            }
        }

        if layout.search_clear.contains(mx, my) && !self.search.is_empty() {
            self.search.clear();
            self.input_focus = InputFocus::Search;
            self.after_filter_change();
            return;
        }
        if layout.search_box.contains(mx, my) {
            self.input_focus = InputFocus::Search;
            self.window.request_redraw();
            return;
        }
        if layout.origin_chip.contains(mx, my) {
            self.origin = self.origin.next();
            self.after_filter_change();
            return;
        }
        if layout.sort_chip.contains(mx, my) {
            self.sort = self.sort.next();
            self.after_filter_change();
            return;
        }

        for (filter, rect) in Filter::ALL.iter().zip(layout.tabs.iter()) {
            if rect.contains(mx, my) {
                self.input_focus = InputFocus::None;
                self.set_filter(*filter);
                return;
            }
        }

        for (tab, rect) in InspectorTab::ALL.iter().zip(layout.inspector_tabs.iter()) {
            if rect.contains(mx, my) {
                self.input_focus = InputFocus::None;
                self.inspector = *tab;
                self.window.request_redraw();
                return;
            }
        }

        if self.selected_row().and_then(|row| row.pane).is_some() {
            if layout.prompt_box.contains(mx, my) {
                self.input_focus = InputFocus::Prompt;
                self.window.request_redraw();
                return;
            }
            if layout.prompt_send.contains(mx, my) {
                self.send_prompt();
                return;
            }
            if layout.quick_yes.contains(mx, my) {
                self.approve_selected();
                return;
            }
            if layout.quick_enter.contains(mx, my) {
                self.send_quick_bytes(b"\r".to_vec(), "Enter");
                return;
            }
            if layout.quick_ctrl_c.contains(mx, my) {
                self.send_quick_bytes(vec![0x03], "Ctrl+C");
                return;
            }
        }

        if layout.focus_action.contains(mx, my) {
            self.focus_selected();
            return;
        }
        if layout.git_action.contains(mx, my) {
            self.open_git_for_selected();
            return;
        }
        if layout.review_action.contains(mx, my) {
            self.open_review_for_selected();
            return;
        }
        if layout.copy_action.contains(mx, my) {
            self.copy_selected_cwd();
            return;
        }
        if layout.seen_action.contains(mx, my) {
            self.mark_selected_seen();
            return;
        }
        if self.selected_row().is_some_and(|row| row.pid.is_some()) && layout.kill.contains(mx, my)
        {
            self.kill_selected();
            return;
        }

        self.input_focus = InputFocus::None;

        let Some(id) = self.row_at(self.cursor, config) else {
            self.window.request_redraw();
            return;
        };
        let now = Instant::now();
        let double_click = self.last_click.as_ref().is_some_and(|(at, last)| {
            *last == id && now.duration_since(*at) < Duration::from_millis(400)
        });
        self.set_selected(Some(id.clone()));
        self.last_click = Some((now, id));
        if double_click {
            self.focus_selected();
        }
        self.window.request_redraw();
    }

    fn move_selection(&mut self, delta: isize) {
        let rows = self.filtered();
        if rows.is_empty() {
            self.selected = None;
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|id| rows.iter().position(|row| &row.id == id))
            .unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, rows.len() as isize - 1) as usize;
        let id = rows[next].id.clone();
        self.set_selected(Some(id));
        self.clamp_selection();
    }

    fn select_first(&mut self) {
        let id = self.filtered().first().map(|row| row.id.clone());
        self.set_selected(id);
        self.scroll = 0;
    }

    fn select_last(&mut self) {
        let id = self.filtered().last().map(|row| row.id.clone());
        self.set_selected(id);
        self.clamp_selection();
    }

    fn set_filter(&mut self, filter: Filter) {
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        self.after_filter_change();
    }

    fn after_filter_change(&mut self) {
        if self
            .selected
            .as_ref()
            .is_some_and(|id| self.filtered().iter().any(|row| &row.id == id))
        {
            self.clamp_selection();
        } else {
            self.select_first();
        }
        self.window.request_redraw();
    }

    fn filtered(&self) -> Vec<&AgentRow> {
        self.filtered_indices()
            .into_iter()
            .map(|index| &self.snapshot.rows[index])
            .collect()
    }

    fn filtered_indices(&self) -> Vec<usize> {
        let query = self.search.trim().to_lowercase();
        let mut indices: Vec<usize> = self
            .snapshot
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                self.filter.matches(row) && self.origin.matches(row) && matches_search(row, &query)
            })
            .map(|(index, _)| index)
            .collect();

        let rows = &self.snapshot.rows;
        sort_indices(&mut indices, rows, self.sort);
        indices
    }

    fn selected_row(&self) -> Option<&AgentRow> {
        let id = self.selected.as_ref()?;
        self.snapshot.rows.iter().find(|row| &row.id == id)
    }

    fn focus_selected(&self) {
        if let Some(pane) = self.selected_row().and_then(|row| row.pane) {
            let _ = self.proxy.send_event(UserEvent::FocusAgentPane { pane });
        }
    }

    fn open_git_for_selected(&mut self) {
        let Some(cwd) = self.selected_row().and_then(|row| row.cwd.clone()) else {
            self.set_notice("This agent has no known directory".into(), true);
            return;
        };
        let _ = self.proxy.send_event(UserEvent::OpenGitManager { cwd });
        self.set_notice("Opening Git manager…".into(), false);
    }

    fn open_review_for_selected(&mut self) {
        let Some(cwd) = self.selected_row().and_then(|row| row.cwd.clone()) else {
            self.set_notice("This agent has no known directory".into(), true);
            return;
        };
        let _ = self.proxy.send_event(UserEvent::OpenCodeReview { cwd });
        self.set_notice("Opening Code Review…".into(), false);
    }

    fn copy_selected_cwd(&mut self) {
        let Some(row) = self.selected_row() else {
            return;
        };
        let (value, kind) = if let Some(cwd) = &row.cwd {
            (cwd.display().to_string(), "ruta")
        } else if let Some(pid) = row.pid {
            (pid.to_string(), "PID")
        } else {
            self.set_notice("No path or PID to copy".into(), true);
            return;
        };
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        if let Some(clipboard) = self.clipboard.as_mut()
            && clipboard.set_text(value.clone()).is_ok()
        {
            self.set_notice(format!("Copied ({kind}): {value}"), false);
        } else {
            self.set_notice("Could not access the clipboard".into(), true);
        }
    }

    fn send_prompt(&mut self) {
        let Some(pane) = self.selected_row().and_then(|row| row.pane) else {
            self.set_notice("Text can only be sent to internal agents".into(), true);
            return;
        };
        let text = self.prompt.trim().to_owned();
        if text.is_empty() {
            self.send_quick_bytes(b"\r".to_vec(), "Enter");
            return;
        }
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(b'\r');
        self.prompt.clear();
        self.input_focus = InputFocus::None;
        let _ = self.proxy.send_event(UserEvent::SendAgentInput {
            pane,
            bytes,
            label: text,
        });
        self.window.request_redraw();
    }

    fn focus_prompt(&mut self) {
        if self.selected_row().and_then(|row| row.pane).is_none() {
            self.set_notice("Only internal agents can be answered".into(), true);
            return;
        }
        self.input_focus = InputFocus::Prompt;
        self.window.request_redraw();
    }

    fn paste_input(&mut self) {
        if self.input_focus == InputFocus::None {
            return;
        }
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        let text = self
            .clipboard
            .as_mut()
            .and_then(|clipboard| clipboard.get_text().ok());
        let Some(text) = text else {
            self.set_notice("Could not read the clipboard".into(), true);
            return;
        };
        let text: String = text
            .chars()
            .map(|character| {
                if character.is_control() {
                    ' '
                } else {
                    character
                }
            })
            .collect();
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return;
        }

        match self.input_focus {
            InputFocus::Search => {
                let room = 256usize.saturating_sub(self.search.chars().count());
                if room > 0 {
                    self.search.extend(text.chars().take(room));
                    self.after_filter_change();
                }
            }
            InputFocus::Prompt => {
                let room = 4096usize.saturating_sub(self.prompt.chars().count());
                if room > 0 {
                    self.prompt.extend(text.chars().take(room));
                }
            }
            InputFocus::None => {}
        }
        self.window.request_redraw();
    }

    fn approve_selected(&mut self) {
        let (internal, blocked) = match self.selected_row() {
            Some(row) => (row.pane.is_some(), row.is_blocked()),
            None => (false, false),
        };
        if !internal {
            self.set_notice("Only internal agents can be approved".into(), true);
            return;
        }
        if !blocked {
            self.set_notice(
                "The agent is not blocked; press I to send a response".into(),
                false,
            );
            return;
        }
        self.send_quick_bytes(b"y\r".to_vec(), "Approve (y)");
    }

    fn send_quick_bytes(&mut self, bytes: Vec<u8>, label: &str) {
        let Some(pane) = self.selected_row().and_then(|row| row.pane) else {
            self.set_notice("Only internal agents can be controlled".into(), true);
            return;
        };
        let _ = self.proxy.send_event(UserEvent::SendAgentInput {
            pane,
            bytes,
            label: label.to_owned(),
        });
        self.window.request_redraw();
    }

    fn launch_preset(&mut self, kind: AgentKind) {
        let cwd = self.selected_row().and_then(|row| row.cwd.clone());
        self.launcher_open = false;
        let _ = self.proxy.send_event(UserEvent::LaunchAgent { kind, cwd });
        self.window.request_redraw();
    }

    fn mark_selected_seen(&mut self) {
        let Some(row) = self.selected_row() else {
            return;
        };
        if !row.state.is_finished() || row.seen {
            self.set_notice("This agent has no pending notification".into(), false);
            return;
        }
        let id = row.id.clone();
        let _ = self.proxy.send_event(UserEvent::MarkAgentSeen { id });
    }

    fn mark_all_seen(&mut self) {
        let _ = self.proxy.send_event(UserEvent::MarkAllAgentsSeen);
    }

    fn refresh(&mut self) {
        let _ = self.proxy.send_event(UserEvent::RefreshAgents);
        self.refreshing_until = Some(Instant::now() + Duration::from_secs(2));
        self.window.request_redraw();
    }

    /// First activation arms the action, the second one within four seconds
    /// actually terminates the process.
    fn kill_selected(&mut self) {
        let Some((id, pid)) = self
            .selected_row()
            .and_then(|row| Some((row.id.clone(), row.pid?)))
        else {
            self.set_notice("This agent has no process to kill".into(), true);
            self.kill_armed = None;
            return;
        };

        let now = Instant::now();
        let armed = self.kill_armed.as_ref().is_some_and(|(armed, at)| {
            *armed == id && now.duration_since(*at) <= Duration::from_secs(4)
        });
        if armed {
            self.kill_armed = None;
            let _ = self.proxy.send_event(UserEvent::KillAgent { pid });
        } else {
            self.kill_armed = Some((id, now));
        }
        self.window.request_redraw();
    }

    pub fn on_kill_requested(&mut self, pid: u32) {
        self.set_notice(format!("Stopping PID {pid}…"), false);
    }

    pub fn on_agent_killed(&mut self, pid: u32, result: &Result<String, String>) {
        let (text, error) = match result {
            Ok(message) => {
                let message = message.as_str();
                (format!("PID {pid}: {message}"), false)
            }
            Err(message) => (format!("PID {pid}: {message}"), true),
        };
        self.set_notice(text, error);
    }

    pub fn on_action_notice(&mut self, text: String, error: bool) {
        self.set_notice(text, error);
    }

    fn set_notice(&mut self, text: String, error: bool) {
        self.notice = Some(Notice {
            text,
            at: Instant::now(),
            error,
        });
        self.window.request_redraw();
    }

    fn max_scroll(&self, config: &Config) -> usize {
        let layout = self.layout(config);
        let rows = self.filtered().len();
        let visible = (layout.list_rows.height / layout.row_height)
            .floor()
            .max(1.0) as usize;
        rows.saturating_sub(visible)
    }

    fn console_capacity(&self, config: &Config) -> usize {
        let layout = self.layout(config);
        let scale = self.renderer.scale_factor() as f32;
        let font = self.renderer.physical(config.ui_font_size);
        let tokens = Tokens::new(font, scale);
        preview_capacity(layout.detail_content, tokens)
    }

    fn clamp_selection(&mut self) {
        let rows = self.filtered();
        if rows.is_empty() {
            self.set_selected(None);
            self.scroll = 0;
            return;
        }
        let index = self
            .selected
            .as_ref()
            .and_then(|id| rows.iter().position(|row| &row.id == id))
            .unwrap_or(0);
        let id = rows[index].id.clone();
        self.set_selected(Some(id));

        let page = 10;
        if index < self.scroll {
            self.scroll = index;
        } else if index >= self.scroll + page {
            self.scroll = index + 1 - page;
        }
    }

    fn row_at(&self, position: PhysicalPosition<f64>, config: &Config) -> Option<AgentId> {
        let layout = self.layout(config);
        if !layout
            .list_rows
            .contains(position.x as f32, position.y as f32)
        {
            return None;
        }
        let offset = (position.y as f32 - layout.list_rows.y) / layout.row_height;
        let index = self.scroll + offset.floor().max(0.0) as usize;
        self.filtered().get(index).map(|row| row.id.clone())
    }

    fn harness_at(&self, position: PhysicalPosition<f64>, layout: &Layout) -> Option<String> {
        let report = self.usage.as_ref()?;
        if !layout
            .usage_list_rows
            .contains(position.x as f32, position.y as f32)
        {
            return None;
        }
        let offset = (position.y as f32 - layout.usage_list_rows.y) / layout.usage_row_height;
        let index = self.usage_scroll + offset.floor().max(0.0) as usize;
        report.harnesses.get(index).map(|h| h.id.clone())
    }

    fn max_usage_scroll(&self, layout: &Layout) -> usize {
        let total = self.usage.as_ref().map_or(0, |u| u.harnesses.len());
        let visible = (layout.usage_list_rows.height / layout.usage_row_height)
            .floor()
            .max(1.0) as usize;
        total.saturating_sub(visible)
    }

    fn selected_harness(&self) -> Option<&HarnessUsage> {
        let report = self.usage.as_ref()?;
        if let Some(id) = self.usage_selected.as_deref()
            && let Some(found) = report.harnesses.iter().find(|h| h.id == id)
        {
            return Some(found);
        }
        report.harnesses.first()
    }

    fn move_usage_selection(&mut self, delta: isize) {
        let Some(report) = &self.usage else {
            return;
        };
        if report.harnesses.is_empty() {
            self.usage_selected = None;
            return;
        }
        let current = self
            .usage_selected
            .as_deref()
            .and_then(|id| report.harnesses.iter().position(|h| h.id == id))
            .unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, report.harnesses.len() as isize - 1) as usize;
        self.usage_selected = Some(report.harnesses[next].id.clone());
        if next < self.usage_scroll {
            self.usage_scroll = next;
        } else if next >= self.usage_scroll + 6 {
            self.usage_scroll = next.saturating_sub(5);
        }
    }

    fn select_first_harness(&mut self) {
        self.usage_selected = self
            .usage
            .as_ref()
            .and_then(|u| u.harnesses.first())
            .map(|h| h.id.clone());
        self.usage_scroll = 0;
    }

    fn select_last_harness(&mut self) {
        if let Some(report) = &self.usage {
            self.usage_selected = report.harnesses.last().map(|h| h.id.clone());
            self.usage_scroll = report.harnesses.len().saturating_sub(6);
        }
    }

    fn launch_selected_harness(&mut self) {
        let Some(harness) = self.selected_harness() else {
            return;
        };
        let kind = AgentKind::from_app(&harness.id);
        let name = harness.name.clone();
        let _ = self
            .proxy
            .send_event(UserEvent::LaunchAgent { kind, cwd: None });
        self.set_notice(format!("Launching {name}…"), false);
    }

    fn running_stats_for_harness(&self, harness_id: &str) -> (usize, u32, u64) {
        let target = normalize_harness_key(harness_id);
        let mut count = 0usize;
        let mut cpu_tenths = 0u32;
        let mut mem_bytes = 0u64;
        for row in &self.snapshot.rows {
            if row.state.is_finished() {
                continue;
            }
            let row_key = row
                .kind
                .command_name()
                .map(normalize_harness_key)
                .unwrap_or_default();
            if row_key == target {
                count += 1;
                cpu_tenths = cpu_tenths.saturating_add(u32::from(row.cpu_tenths.unwrap_or(0)));
                mem_bytes = mem_bytes.saturating_add(row.memory_bytes.unwrap_or(0));
            }
        }
        (count, cpu_tenths, mem_bytes)
    }

    fn hover_target_at(&self, position: PhysicalPosition<f64>, config: &Config) -> HoverTarget {
        let (mx, my) = (position.x as f32, position.y as f32);
        let layout = self.layout(config);
        if layout.view_agents.contains(mx, my) {
            return HoverTarget::ViewAgents;
        }
        if layout.view_subs.contains(mx, my) {
            return HoverTarget::ViewSubscriptions;
        }
        if layout.refresh.contains(mx, my) {
            return HoverTarget::Refresh;
        }
        if self.view == AgentView::Subscriptions {
            if layout.usage_launch_action.contains(mx, my) {
                return HoverTarget::UsageLaunch;
            }
            if layout.usage_rescan_action.contains(mx, my) {
                return HoverTarget::UsageRescan;
            }
            if let Some(id) = self.harness_at(position, &layout) {
                return HoverTarget::HarnessRow(id);
            }
            return HoverTarget::None;
        }
        if layout.mark_all.contains(mx, my) {
            return HoverTarget::MarkAll;
        }
        if layout.launch_toggle.contains(mx, my) {
            return HoverTarget::LaunchToggle;
        }
        if self.launcher_open {
            for (idx, rect) in layout.launcher_presets.iter().enumerate() {
                if rect.contains(mx, my) {
                    return HoverTarget::LauncherPreset(idx);
                }
            }
        }
        if !self.search.is_empty() && layout.search_clear.contains(mx, my) {
            return HoverTarget::SearchClear;
        }
        if layout.origin_chip.contains(mx, my) {
            return HoverTarget::OriginChip;
        }
        if layout.sort_chip.contains(mx, my) {
            return HoverTarget::SortChip;
        }
        for (idx, rect) in layout.tabs.iter().enumerate() {
            if rect.contains(mx, my) {
                return HoverTarget::FilterTab(idx);
            }
        }
        for (idx, rect) in layout.inspector_tabs.iter().enumerate() {
            if rect.contains(mx, my) {
                return HoverTarget::InspectorTab(idx);
            }
        }
        if layout.prompt_send.contains(mx, my) {
            return HoverTarget::PromptSend;
        }
        if layout.quick_yes.contains(mx, my) {
            return HoverTarget::QuickYes;
        }
        if layout.quick_enter.contains(mx, my) {
            return HoverTarget::QuickEnter;
        }
        if layout.quick_ctrl_c.contains(mx, my) {
            return HoverTarget::QuickCtrlC;
        }
        if layout.focus_action.contains(mx, my) {
            return HoverTarget::FocusAction;
        }
        if layout.git_action.contains(mx, my) {
            return HoverTarget::GitAction;
        }
        if layout.review_action.contains(mx, my) {
            return HoverTarget::ReviewAction;
        }
        if layout.copy_action.contains(mx, my) {
            return HoverTarget::CopyAction;
        }
        if layout.seen_action.contains(mx, my) {
            return HoverTarget::SeenAction;
        }
        if layout.kill.contains(mx, my) {
            return HoverTarget::KillAction;
        }
        if let Some(id) = self.row_at(position, config) {
            return HoverTarget::AgentRow(id);
        }
        HoverTarget::None
    }

    fn layout(&self, _config: &Config) -> Layout {
        let size = self.window.inner_size();
        let width = size.width.max(1) as f32;
        let height = size.height.max(1) as f32;
        let scale = self.renderer.scale_factor() as f32;
        let padding = ui::px(ui::GUTTER, scale);
        let gap = ui::px(8.0, scale);
        let header_height = ui::px(ui::HEADER_HEIGHT, scale);
        let footer_height = ui::px(ui::FOOTER_HEIGHT, scale);
        let button_size = ui::px(ui::CLOSE_SIZE, scale);
        let button_y = ((header_height - button_size) / 2.0).max(0.0);
        let refresh_w = ui::px(98.0, scale);
        let refresh = Rect::new(
            (width - padding - refresh_w).max(padding),
            button_y,
            refresh_w,
            button_size,
        );
        let mark_w = ui::px(68.0, scale);
        let mark_all = Rect::new(
            (refresh.x - mark_w - gap).max(padding),
            button_y,
            mark_w,
            button_size,
        );
        let launch_w = ui::px(92.0, scale);
        let launch_toggle = Rect::new(
            (mark_all.x - launch_w - gap).max(padding),
            button_y,
            launch_w,
            button_size,
        );
        let view_right = if self.view == AgentView::Subscriptions {
            (refresh.x - gap * 1.5).max(padding)
        } else {
            (launch_toggle.x - gap * 1.5).max(padding)
        };
        let subs_w = ui::px(116.0, scale);
        let agents_w = ui::px(76.0, scale);
        let view_subs = Rect::new(
            (view_right - subs_w).max(padding),
            button_y,
            subs_w,
            button_size,
        );
        let view_agents = Rect::new(
            (view_subs.x - agents_w - ui::px(2.0, scale)).max(padding),
            button_y,
            agents_w,
            button_size,
        );

        let mut cursor_y = header_height;
        let (launcher_bar, launcher_presets) =
            if self.view == AgentView::Agents && self.launcher_open {
                let bar_h = ui::px(42.0, scale);
                let bar = Rect::new(0.0, cursor_y, width, bar_h);
                cursor_y += bar_h;
                let btn_h = ui::px(28.0, scale);
                let btn_y = bar.y + (bar_h - btn_h) / 2.0;
                let start_x = padding + ui::px(208.0, scale);
                let btn_w = ((width - start_x - padding - gap * 3.0) / 4.0)
                    .clamp(ui::px(88.0, scale), ui::px(150.0, scale));
                let presets = std::array::from_fn(|i| {
                    Rect::new(start_x + i as f32 * (btn_w + gap), btn_y, btn_w, btn_h)
                });
                (Some(bar), presets)
            } else {
                (None, [Rect::default(); 4])
            };

        let kpi_h = ui::px(58.0, scale);
        let kpi_bar = Rect::new(0.0, cursor_y, width, kpi_h);
        let card_w = ((width - padding * 2.0 - gap * 3.0) / 4.0).max(1.0);
        let kpi_cards = std::array::from_fn(|i| {
            Rect::new(
                padding + i as f32 * (card_w + gap),
                kpi_bar.y + ui::px(8.0, scale),
                card_w,
                kpi_h - ui::px(16.0, scale),
            )
        });
        cursor_y += kpi_h;

        let body_top = cursor_y;
        let body_bottom = (height - footer_height).max(body_top + 1.0);
        let list_width = (width * 0.46).clamp(ui::px(300.0, scale).min(width), width * 0.56);
        let list = Rect::new(0.0, body_top, list_width, body_bottom - body_top);
        let detail = Rect::new(
            list_width,
            body_top,
            (width - list_width).max(1.0),
            body_bottom - body_top,
        );

        let search_h = ui::px(30.0, scale);
        let search_box = Rect::new(
            padding,
            body_top + ui::px(10.0, scale),
            (list_width - padding * 2.0).max(1.0),
            search_h,
        );
        let clear_size = ui::px(22.0, scale);
        let search_clear = Rect::new(
            (search_box.right() - clear_size - ui::px(4.0, scale)).max(search_box.x),
            search_box.y + (search_h - clear_size) / 2.0,
            clear_size,
            clear_size,
        );

        let chip_h = ui::px(24.0, scale);
        let chip_y = search_box.bottom() + ui::px(6.0, scale);
        let chip_w = ((list_width - padding * 2.0 - gap) / 2.0).max(1.0);
        let origin_chip = Rect::new(padding, chip_y, chip_w, chip_h);
        let sort_chip = Rect::new(padding + chip_w + gap, chip_y, chip_w, chip_h);

        let tab_height = ui::px(28.0, scale);
        let tab_y = origin_chip.bottom() + ui::px(8.0, scale);
        let tab_width = ((list_width - padding * 2.0) / 4.0).max(1.0);
        let tabs = std::array::from_fn(|index| {
            Rect::new(
                padding + index as f32 * tab_width,
                tab_y,
                tab_width,
                tab_height,
            )
        });

        let list_rows = Rect::new(
            list.x,
            tabs[0].bottom() + ui::px(8.0, scale),
            list.width,
            (body_bottom - tabs[0].bottom() - ui::px(8.0, scale)).max(1.0),
        );

        let usage_header_h = ui::px(34.0, scale);
        let usage_list_rows = Rect::new(
            list.x,
            list.y + usage_header_h,
            list.width,
            (list.height - usage_header_h).max(1.0),
        );
        let usage_row_height = ui::px(94.0, scale);

        // Inspector sub-tabs
        let insp_tab_h = ui::px(28.0, scale);
        let insp_tab_y = detail.y + ui::px(10.0, scale);
        let insp_tab_w = ((detail.width - padding * 2.0 - gap * 2.0) / 3.0).max(1.0);
        let inspector_tabs = std::array::from_fn(|i| {
            Rect::new(
                detail.x + padding + i as f32 * (insp_tab_w + gap),
                insp_tab_y,
                insp_tab_w,
                insp_tab_h,
            )
        });

        // Bottom actions in inspector (2 compact rows: primary/tools + prompt bar above)
        let action_h = ui::px(ui::BUTTON_HEIGHT, scale);
        let bottom_row_y =
            (body_bottom - action_h - ui::px(10.0, scale)).max(insp_tab_y + insp_tab_h);
        let avail_w = (detail.width - padding * 2.0).max(1.0);
        let kill_w = ui::px(132.0, scale).min(avail_w * 0.36);
        let focus_w = (avail_w - kill_w - gap).max(1.0);
        let focus_action = Rect::new(detail.x + padding, bottom_row_y, focus_w, action_h);
        let kill = Rect::new(
            detail.right() - padding - kill_w,
            bottom_row_y,
            kill_w,
            action_h,
        );

        let rescan_w = ui::px(136.0, scale).min(avail_w * 0.40);
        let usage_launch_action = Rect::new(
            detail.x + padding,
            bottom_row_y,
            (avail_w - rescan_w - gap).max(1.0),
            action_h,
        );
        let usage_rescan_action = Rect::new(
            detail.right() - padding - rescan_w,
            bottom_row_y,
            rescan_w,
            action_h,
        );

        let tool_h = ui::px(26.0, scale);
        let tool_y = (bottom_row_y - tool_h - ui::px(6.0, scale)).max(insp_tab_y + insp_tab_h);
        let tool_w = ((avail_w - gap * 3.0) / 4.0).max(1.0);
        let git_action = Rect::new(detail.x + padding, tool_y, tool_w, tool_h);
        let review_action = Rect::new(git_action.right() + gap, tool_y, tool_w, tool_h);
        let copy_action = Rect::new(review_action.right() + gap, tool_y, tool_w, tool_h);
        let seen_action = Rect::new(copy_action.right() + gap, tool_y, tool_w, tool_h);

        // Quick reply / prompt input row above tools
        let prompt_h = ui::px(28.0, scale);
        let prompt_y = (tool_y - prompt_h - ui::px(6.0, scale)).max(insp_tab_y + insp_tab_h);
        let send_w = ui::px(74.0, scale);
        let prompt_box = Rect::new(
            detail.x + padding,
            prompt_y,
            (avail_w - send_w - gap).max(1.0),
            prompt_h,
        );
        let prompt_send = Rect::new(prompt_box.right() + gap, prompt_y, send_w, prompt_h);

        // Quick action chips above prompt (Yes, Enter, Ctrl+C)
        let quick_h = ui::px(24.0, scale);
        let quick_y = (prompt_y - quick_h - ui::px(6.0, scale)).max(insp_tab_y + insp_tab_h);
        let quick_w = ((avail_w - gap * 2.0) / 3.0).min(ui::px(110.0, scale));
        let quick_yes = Rect::new(detail.x + padding, quick_y, quick_w, quick_h);
        let quick_enter = Rect::new(quick_yes.right() + gap, quick_y, quick_w, quick_h);
        let quick_ctrl_c = Rect::new(quick_enter.right() + gap, quick_y, quick_w, quick_h);

        let content_top = inspector_tabs[0].bottom() + ui::px(10.0, scale);
        let detail_content = Rect::new(
            detail.x + padding,
            content_top,
            avail_w,
            (quick_y - content_top - ui::px(8.0, scale)).max(1.0),
        );

        Layout {
            header: Rect::new(0.0, 0.0, width, header_height),
            view_agents,
            view_subs,
            launcher_bar,
            launcher_presets,
            kpi_bar,
            kpi_cards,
            footer: Rect::new(0.0, body_bottom, width, footer_height),
            list,
            detail,
            refresh,
            mark_all,
            launch_toggle,
            search_box,
            search_clear,
            origin_chip,
            sort_chip,
            tabs,
            list_rows,
            usage_list_rows,
            usage_row_height,
            usage_launch_action,
            usage_rescan_action,
            inspector_tabs,
            detail_content,
            prompt_box,
            prompt_send,
            quick_yes,
            quick_enter,
            quick_ctrl_c,
            focus_action,
            git_action,
            review_action,
            copy_action,
            seen_action,
            kill,
            padding,
            row_height: ui::px(76.0, scale),
        }
    }

    fn draw(&mut self, config: &Config) {
        if self.window.is_minimized().unwrap_or(false) {
            return;
        }
        let theme = &config.theme;
        let scale = self.renderer.scale_factor() as f32;
        let ui_font = self.renderer.physical(config.ui_font_size);
        let tokens = Tokens::new(ui_font, scale);
        let layout = self.layout(config);
        let width = self.window.inner_size().width.max(1) as f32;
        let height = self.window.inner_size().height.max(1) as f32;
        let cursor = (self.cursor.x as f32, self.cursor.y as f32);

        let mut quads = std::mem::take(&mut self.quad_scratch);
        quads.clear();
        let mut labels = std::mem::take(&mut self.label_scratch);
        labels.clear();

        // Main background & shell dividers
        quads.push(Quad::new(
            0.0,
            0.0,
            width,
            height,
            to_linear(theme.background, 1.0),
        ));
        quads.push(Quad::new(
            0.0,
            0.0,
            width,
            layout.header.height,
            to_linear(theme.sidebar_background, 1.0),
        ));
        quads.push(Quad::new(
            0.0,
            layout.header.bottom() - 1.0,
            width,
            1.0,
            to_linear(theme.border, 1.0),
        ));
        quads.push(Quad::new(
            0.0,
            layout.footer.y,
            width,
            1.0,
            to_linear(theme.border, 1.0),
        ));

        self.draw_header(&layout, theme, tokens, cursor, &mut quads, &mut labels);

        match self.view {
            AgentView::Agents => {
                self.draw_launcher_bar(&layout, theme, tokens, cursor, &mut quads, &mut labels);
                self.draw_kpi_bar(&layout, theme, tokens, &mut quads, &mut labels);

                // Master/Detail pane surfaces
                quads.push(Quad::new(
                    layout.list.x,
                    layout.list.y,
                    layout.list.width,
                    layout.list.height,
                    to_linear(theme.sidebar_background, 0.72),
                ));
                quads.push(Quad::new(
                    layout.detail.x,
                    layout.detail.y,
                    1.0,
                    layout.detail.height,
                    to_linear(theme.border, 1.0),
                ));

                self.draw_list_controls(&layout, theme, tokens, cursor, &mut quads, &mut labels);
                self.draw_filters(&layout, theme, tokens, cursor, &mut quads, &mut labels);
                self.draw_list(&layout, theme, tokens, cursor, &mut quads, &mut labels);
                self.draw_detail(&layout, theme, tokens, cursor, &mut quads, &mut labels);
            }
            AgentView::Subscriptions => {
                self.draw_subscriptions_kpi_bar(&layout, theme, tokens, &mut quads, &mut labels);

                quads.push(Quad::new(
                    layout.list.x,
                    layout.list.y,
                    layout.list.width,
                    layout.list.height,
                    to_linear(theme.sidebar_background, 0.72),
                ));
                quads.push(Quad::new(
                    layout.detail.x,
                    layout.detail.y,
                    1.0,
                    layout.detail.height,
                    to_linear(theme.border, 1.0),
                ));

                self.draw_subscriptions_list(
                    &layout,
                    theme,
                    tokens,
                    cursor,
                    &mut quads,
                    &mut labels,
                );
                self.draw_subscriptions_detail(
                    &layout,
                    theme,
                    tokens,
                    cursor,
                    &mut quads,
                    &mut labels,
                );
            }
        }
        self.draw_footer(&layout, width, theme, tokens, &mut labels);

        let scene = Scene {
            panes: Vec::new(),
            labels,
            quads,
            images: Vec::new(),
            overlay_quads: Vec::new(),
        };
        if let Err(error) = self.renderer.render(&scene, theme) {
            log::error!("agent window render failed: {error:#}");
        }
        let Scene {
            mut labels,
            mut quads,
            ..
        } = scene;
        if labels.capacity() > 1024 {
            labels.clear();
            labels.shrink_to(256);
        }
        if quads.capacity() > 4096 {
            quads.clear();
            quads.shrink_to(1024);
        }
        self.label_scratch = labels;
        self.quad_scratch = quads;
    }

    fn draw_header(
        &self,
        layout: &Layout,
        theme: &Theme,
        tokens: Tokens,
        cursor: (f32, f32),
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        let title_width = (layout.view_agents.x - layout.padding * 2.0).max(1.0);
        labels.push(Label {
            text: "Agent Center".into(),
            x: layout.padding,
            y: ui::px(9.0, scale),
            width: title_width,
            font_size: tokens.title,
            color: theme.sidebar_text,
            bold: true,
        });

        let (subtitle, subtitle_color) = match self.view {
            AgentView::Agents => {
                let attention = self.snapshot.attention_count();
                let active = self.snapshot.active_count();
                let text = if self.snapshot.rows.is_empty() {
                    "No agents detected · click + Launch or open one in the terminal".to_owned()
                } else {
                    format!(
                        "{} active · {} attention · {} detected · {} subagents",
                        active,
                        attention,
                        self.snapshot.rows.len(),
                        self.snapshot.total_subagents()
                    )
                };
                let color = if attention > 0 {
                    status_color(theme, &AgentState::Attention)
                } else {
                    theme.sidebar_text_dim
                };
                (text, color)
            }
            AgentView::Subscriptions => {
                let text = if self.usage_loading {
                    "Scanning local harness logs & live rate-limit snapshots…".to_owned()
                } else if let Some(report) = &self.usage {
                    let tracked = report.harnesses.iter().filter(|h| h.has_usage()).count();
                    format!(
                        "{} harnesses · {} with usage data · scanned in {} ms",
                        report.harnesses.len(),
                        tracked,
                        report.scan_duration_ms
                    )
                } else {
                    "Local usage & subscription quotas across coding agent harnesses".to_owned()
                };
                (text, theme.sidebar_text_dim)
            }
        };
        labels.push(Label {
            text: truncate(&subtitle, title_width, tokens.small),
            x: layout.padding,
            y: ui::px(34.0, scale),
            width: title_width,
            font_size: tokens.small,
            color: subtitle_color,
            bold: false,
        });

        // Segmented view switcher pill: [ Agents | Subscriptions ]
        let seg_pad = ui::px(3.0, scale);
        let seg_rect = Rect::new(
            layout.view_agents.x - seg_pad,
            layout.view_agents.y - seg_pad,
            (layout.view_subs.right() - layout.view_agents.x) + seg_pad * 2.0,
            layout.view_agents.height + seg_pad * 2.0,
        );
        quads.push(Quad::rounded(
            seg_rect.x,
            seg_rect.y,
            seg_rect.width,
            seg_rect.height,
            (ui::RADIUS + 2.0) * scale,
            to_linear(theme.background, 1.0),
        ));
        for (view, rect, label_text) in [
            (AgentView::Agents, layout.view_agents, "Agents"),
            (AgentView::Subscriptions, layout.view_subs, "Subscriptions"),
        ] {
            let active = self.view == view;
            let hovered = rect.contains(cursor.0, cursor.1);
            if active || hovered {
                quads.push(Quad::rounded(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    ui::RADIUS * scale,
                    to_linear(
                        if active {
                            ui::mix(theme.sidebar_active, theme.accent, 0.24)
                        } else {
                            theme.sidebar_hover
                        },
                        1.0,
                    ),
                ));
            }
            if active {
                quads.push(Quad::new(
                    rect.x + ui::px(8.0, scale),
                    rect.bottom() - 2.0 * scale,
                    (rect.width - ui::px(16.0, scale)).max(1.0),
                    2.0 * scale,
                    to_linear(theme.accent, 1.0),
                ));
            }
            labels.push(Label {
                text: label_text.into(),
                x: rect.x + ui::px(10.0, scale),
                y: rect.y + (rect.height - tokens.small * 1.35) / 2.0,
                width: (rect.width - ui::px(14.0, scale)).max(1.0),
                font_size: tokens.small,
                color: if active {
                    theme.sidebar_text
                } else {
                    theme.sidebar_text_dim
                },
                bold: active,
            });
        }

        if self.view == AgentView::Agents {
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: layout.launch_toggle,
                    label: if self.launcher_open {
                        "Close +"
                    } else {
                        "+ Launch"
                    },
                    kind: if self.launcher_open {
                        ButtonKind::Secondary
                    } else {
                        ButtonKind::Primary
                    },
                    enabled: true,
                    hovered: layout.launch_toggle.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );

            let has_unseen = self
                .snapshot
                .rows
                .iter()
                .any(|row| row.state.is_finished() && !row.seen);
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: layout.mark_all,
                    label: "Seen",
                    kind: ButtonKind::Ghost,
                    enabled: has_unseen,
                    hovered: layout.mark_all.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );
        }

        let refreshing = match self.view {
            AgentView::Agents => self
                .refreshing_until
                .is_some_and(|until| Instant::now() < until),
            AgentView::Subscriptions => self.usage_loading,
        };
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect: layout.refresh,
                label: if refreshing { "Scanning…" } else { "Refresh" },
                kind: ButtonKind::Ghost,
                enabled: !refreshing,
                hovered: layout.refresh.contains(cursor.0, cursor.1),
                focused: false,
            },
            theme,
            tokens,
        );
    }

    fn draw_launcher_bar(
        &self,
        layout: &Layout,
        theme: &Theme,
        tokens: Tokens,
        cursor: (f32, f32),
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let Some(bar) = layout.launcher_bar else {
            return;
        };
        let scale = tokens.scale;
        quads.push(Quad::new(
            bar.x,
            bar.y,
            bar.width,
            bar.height,
            to_linear(ui::mix(theme.sidebar_background, theme.accent, 0.08), 1.0),
        ));
        quads.push(Quad::new(
            bar.x,
            bar.bottom() - 1.0,
            bar.width,
            1.0,
            to_linear(theme.border, 1.0),
        ));
        let target_dir = self
            .selected_row()
            .and_then(|row| row.cwd.as_deref())
            .map(short_path)
            .unwrap_or_else(|| "the current directory".into());
        labels.push(Label {
            text: truncate(
                &format!("Launch in {target_dir}:"),
                ui::px(200.0, scale),
                tokens.caption,
            ),
            x: layout.padding,
            y: bar.y + (bar.height - tokens.caption * 1.35) / 2.0,
            width: ui::px(200.0, scale),
            font_size: tokens.caption,
            color: theme.sidebar_text,
            bold: true,
        });
        for (index, (preset, rect)) in AgentKind::launch_presets()
            .into_iter()
            .zip(layout.launcher_presets.iter())
            .enumerate()
        {
            let label = format!("{} · {}", index + 1, preset.label());
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: *rect,
                    label: &label,
                    kind: ButtonKind::Secondary,
                    enabled: true,
                    hovered: rect.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );
        }
    }

    fn draw_kpi_bar(
        &self,
        layout: &Layout,
        theme: &Theme,
        tokens: Tokens,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        quads.push(Quad::new(
            layout.kpi_bar.x,
            layout.kpi_bar.y,
            layout.kpi_bar.width,
            layout.kpi_bar.height,
            to_linear(theme.background, 1.0),
        ));
        quads.push(Quad::new(
            layout.kpi_bar.x,
            layout.kpi_bar.bottom() - 1.0,
            layout.kpi_bar.width,
            1.0,
            to_linear(theme.border, 1.0),
        ));

        let active = self.snapshot.active_count();
        let blocked = self.snapshot.blocked_count();
        let attention = self.snapshot.attention_count();
        let mem = format_memory(self.snapshot.total_memory_bytes());
        let cpu = format_cpu(self.snapshot.total_cpu_tenths());
        let (add, del) = self.snapshot.total_git_diff();
        let git_value = if add == 0 && del == 0 {
            "Clean".into()
        } else {
            format!("+{add} -{del}")
        };
        let active_value = if blocked > 0 {
            format!("{active} · {blocked} blocked")
        } else {
            active.to_string()
        };

        let cards: [(&str, String, Rgb); 4] = [
            (
                "ACTIVE",
                active_value,
                if active > 0 {
                    theme.ansi[6]
                } else {
                    theme.sidebar_text_dim
                },
            ),
            (
                "ATTENTION",
                if attention == 0 {
                    "All caught up".into()
                } else {
                    format!("{attention} pending")
                },
                if attention > 0 {
                    theme.ansi[3]
                } else {
                    theme.ansi[2]
                },
            ),
            ("RESOURCES", format!("{cpu} · {mem}"), theme.sidebar_text),
            (
                "GIT DIFF",
                git_value,
                if add > 0 || del > 0 {
                    theme.accent
                } else {
                    theme.sidebar_text_dim
                },
            ),
        ];

        for ((title, value, value_color), rect) in cards.into_iter().zip(layout.kpi_cards.iter()) {
            quads.push(Quad::rounded(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                6.0 * scale,
                to_linear(theme.sidebar_background, 0.9),
            ));
            quads.push(Quad::rounded(
                rect.x,
                rect.y,
                (3.0 * scale).max(2.0),
                rect.height,
                1.5 * scale,
                to_linear(value_color, 0.85),
            ));
            let tx = rect.x + ui::px(10.0, scale);
            let tw = (rect.width - ui::px(14.0, scale)).max(1.0);
            labels.push(Label {
                text: title.into(),
                x: tx,
                y: rect.y + ui::px(5.0, scale),
                width: tw,
                font_size: tokens.caption * 0.88,
                color: theme.sidebar_text_dim,
                bold: true,
            });
            labels.push(Label {
                text: truncate(&value, tw, tokens.small),
                x: tx,
                y: rect.y + ui::px(20.0, scale),
                width: tw,
                font_size: tokens.small,
                color: value_color,
                bold: true,
            });
        }
    }

    fn draw_list_controls(
        &self,
        layout: &Layout,
        theme: &Theme,
        tokens: Tokens,
        cursor: (f32, f32),
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        let search_focused = self.input_focus == InputFocus::Search;
        quads.push(Quad::rounded(
            layout.search_box.x,
            layout.search_box.y,
            layout.search_box.width,
            layout.search_box.height,
            ui::RADIUS * scale,
            to_linear(theme.background, 1.0),
        ));
        if search_focused {
            ui::focus_ring(quads, layout.search_box, theme, scale);
        }
        let search_text = if self.search.is_empty() {
            if search_focused {
                "Type to filter…".to_owned()
            } else {
                "/ Search by name, branch, path, PID…".to_owned()
            }
        } else if search_focused {
            format!("{}|", self.search)
        } else {
            self.search.clone()
        };
        let text_w = (layout.search_box.width - ui::px(36.0, scale)).max(1.0);
        labels.push(Label {
            text: truncate(&search_text, text_w, tokens.small),
            x: layout.search_box.x + ui::px(10.0, scale),
            y: layout.search_box.y + (layout.search_box.height - tokens.small * 1.35) / 2.0,
            width: text_w,
            font_size: tokens.small,
            color: if self.search.is_empty() {
                theme.sidebar_text_dim
            } else {
                theme.sidebar_text
            },
            bold: false,
        });
        if !self.search.is_empty() {
            ui::icon_button(
                quads,
                labels,
                IconButtonSpec {
                    rect: layout.search_clear,
                    glyph: "×",
                    enabled: true,
                    hovered: layout.search_clear.contains(cursor.0, cursor.1),
                    focused: false,
                    danger: false,
                },
                theme,
                tokens,
            );
        }

        draw_chip(
            quads,
            labels,
            layout.origin_chip,
            self.origin.label(),
            self.origin != OriginFilter::All,
            layout.origin_chip.contains(cursor.0, cursor.1),
            theme,
            tokens,
        );
        draw_chip(
            quads,
            labels,
            layout.sort_chip,
            self.sort.label(),
            self.sort != SortBy::Priority,
            layout.sort_chip.contains(cursor.0, cursor.1),
            theme,
            tokens,
        );
    }

    fn draw_filters(
        &self,
        layout: &Layout,
        theme: &Theme,
        tokens: Tokens,
        cursor: (f32, f32),
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        let query = self.search.trim().to_lowercase();
        let mut counts = [0usize; 4];
        for row in &self.snapshot.rows {
            if !self.origin.matches(row) || !matches_search(row, &query) {
                continue;
            }
            counts[0] += 1;
            if Filter::Attention.matches(row) {
                counts[1] += 1;
            }
            if Filter::Running.matches(row) {
                counts[2] += 1;
            }
            if Filter::Finished.matches(row) {
                counts[3] += 1;
            }
        }

        for (index, (filter, rect)) in Filter::ALL.iter().zip(layout.tabs.iter()).enumerate() {
            let active = *filter == self.filter;
            let hovered = rect.contains(cursor.0, cursor.1);
            quads.push(Quad::rounded(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                4.0 * scale,
                to_linear(
                    if active {
                        theme.sidebar_active
                    } else if hovered {
                        theme.sidebar_hover
                    } else {
                        theme.background
                    },
                    1.0,
                ),
            ));
            if active {
                quads.push(Quad::new(
                    rect.x,
                    rect.bottom() - 2.0 * scale,
                    rect.width,
                    2.0 * scale,
                    to_linear(theme.accent, 1.0),
                ));
            }
            let compact = rect.width < ui::px(92.0, scale);
            labels.push(Label {
                text: if compact {
                    filter.label().to_owned()
                } else {
                    format!("{} {}", filter.label(), counts[index])
                },
                x: rect.x + 7.0 * scale,
                y: rect.y + (rect.height - tokens.caption * 1.35) / 2.0,
                width: (rect.width - 10.0 * scale).max(1.0),
                font_size: tokens.caption,
                color: if active {
                    theme.sidebar_text
                } else {
                    theme.sidebar_text_dim
                },
                bold: active,
            });
        }
    }

    fn draw_list(
        &mut self,
        layout: &Layout,
        theme: &Theme,
        tokens: Tokens,
        cursor: (f32, f32),
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        let rows = self.filtered_indices();
        if rows.is_empty() {
            if self.snapshot.rows.is_empty()
                && self
                    .refreshing_until
                    .is_some_and(|until| Instant::now() < until)
            {
                ui::skeleton_rows(quads, layout.list_rows, 4, theme, scale);
                return;
            }
            let (title, body) = if self.snapshot.rows.is_empty() {
                (
                    "No active agents",
                    "Press '+ Launch' (N) to start Claude, Codex, OpenCode, or Junie.",
                )
            } else {
                (
                    "No matches",
                    "Adjust the search, status filter, or origin filter.",
                )
            };
            ui::empty_state(quads, labels, layout.list_rows, title, body, theme, tokens);
            return;
        }

        let visible = (layout.list_rows.height / layout.row_height)
            .floor()
            .max(1.0) as usize;
        self.scroll = self.scroll.min(rows.len().saturating_sub(visible));
        let selected_index = self.selected.as_ref().and_then(|id| {
            rows.iter()
                .position(|index| &self.snapshot.rows[*index].id == id)
        });
        if let Some(index) = selected_index {
            if index < self.scroll {
                self.scroll = index;
            } else if index >= self.scroll + visible {
                self.scroll = index + 1 - visible;
            }
        }

        for (offset, index) in rows.iter().enumerate().skip(self.scroll).take(visible) {
            let row = &self.snapshot.rows[*index];
            let y = layout.list_rows.y + (offset - self.scroll) as f32 * layout.row_height;
            let rect = Rect::new(
                layout.list.x + 8.0 * scale,
                y,
                (layout.list.width - 18.0 * scale).max(1.0),
                layout.row_height - 6.0 * scale,
            );
            let selected = self.selected.as_ref() == Some(&row.id);
            let hovered =
                self.hovered.as_ref() == Some(&row.id) || rect.contains(cursor.0, cursor.1);
            quads.push(Quad::rounded(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                6.0 * scale,
                to_linear(
                    if selected {
                        theme.sidebar_active
                    } else if hovered {
                        theme.sidebar_hover
                    } else {
                        ui::mix(theme.sidebar_background, theme.background, 0.35)
                    },
                    1.0,
                ),
            ));
            let color = status_color(theme, &row.state);
            if selected {
                quads.push(Quad::rounded(
                    rect.x,
                    rect.y,
                    (3.0 * scale).max(2.0),
                    rect.height,
                    1.5 * scale,
                    to_linear(theme.accent, 1.0),
                ));
            } else if row.is_blocked() {
                quads.push(Quad::rounded(
                    rect.x,
                    rect.y,
                    (2.0 * scale).max(2.0),
                    rect.height,
                    1.0 * scale,
                    to_linear(color, 0.9),
                ));
            }

            let dot = (8.0 * scale).max(6.0);
            ui::status_dot(
                quads,
                rect.x + 14.0 * scale,
                rect.y + 18.0 * scale,
                dot,
                color,
                matches!(
                    row.state,
                    AgentState::Working | AgentState::Blocked(_) | AgentState::Attention
                ),
            );
            quads.push(Quad::rounded(
                rect.x + 28.0 * scale,
                rect.y + 10.0 * scale,
                (22.0 * scale).max(18.0),
                (22.0 * scale).max(18.0),
                5.0 * scale,
                to_linear(theme.background, 1.0),
            ));
            labels.push(Label {
                text: row.kind.badge().into(),
                x: rect.x + 34.0 * scale,
                y: rect.y + 12.0 * scale,
                width: 18.0 * scale,
                font_size: tokens.caption,
                color,
                bold: true,
            });

            let text_x = rect.x + 58.0 * scale;
            let meta_width = 112.0 * scale;
            let text_width = (rect.right() - text_x - meta_width - 8.0 * scale).max(1.0);

            // Line 1: Agent Name · State
            let headline = format!("{} · {}", row.display_name(), row.state.label());
            labels.push(Label {
                text: truncate(&headline, text_width, tokens.body),
                x: text_x,
                y: rect.y + 8.0 * scale,
                width: text_width,
                font_size: tokens.small,
                color: theme.sidebar_text,
                bold: true,
            });

            // Line 2: Message / Title / Latest preview line
            let summary = row
                .message
                .as_deref()
                .or(row.title.as_deref())
                .or_else(|| row.preview_lines.last().map(String::as_str))
                .unwrap_or("Running without a message");
            labels.push(Label {
                text: truncate(summary, text_width + meta_width * 0.4, tokens.caption),
                x: text_x,
                y: rect.y + 27.0 * scale,
                width: text_width + meta_width * 0.4,
                font_size: tokens.caption,
                color: if row.is_blocked() {
                    color
                } else {
                    theme.sidebar_text_dim
                },
                bold: false,
            });

            // Line 3: Repo/Dir · Branch · Subagents · Uptime
            let mut footer_parts = Vec::new();
            if let Some(dir) = row
                .cwd
                .as_deref()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().to_string())
            {
                footer_parts.push(dir);
            }
            if let Some(branch) = &row.git_branch {
                let diff_suffix = row
                    .git_diff
                    .filter(|(a, d)| *a > 0 || *d > 0)
                    .map(|(a, d)| format!(" (+{a} -{d})"))
                    .unwrap_or_default();
                footer_parts.push(format!("⎇ {branch}{diff_suffix}"));
            }
            if !row.subagents.is_empty() {
                footer_parts.push(format!("{} sub", row.subagents.len()));
            } else if row.child_processes > 0 {
                footer_parts.push(format!("+{} proc", row.child_processes));
            }
            if row.started > 0 {
                footer_parts.push(duration_since(row.started));
            }
            let meta_line = if footer_parts.is_empty() {
                row.source.label().to_owned()
            } else {
                footer_parts.join(" · ")
            };
            labels.push(Label {
                text: truncate(
                    &meta_line,
                    rect.right() - text_x - 10.0 * scale,
                    tokens.caption,
                ),
                x: text_x,
                y: rect.y + 46.0 * scale,
                width: (rect.right() - text_x - 10.0 * scale).max(1.0),
                font_size: tokens.caption * 0.92,
                color: theme.sidebar_text_dim,
                bold: false,
            });

            // Right column: telemetry or pane badge
            let right_top = match (row.cpu_tenths, row.memory_bytes) {
                (Some(cpu), Some(mem)) if mem > 0 => {
                    format!("{} · {}", format_cpu(u32::from(cpu)), format_memory(mem))
                }
                (_, Some(mem)) if mem > 0 => format_memory(mem),
                _ if row.is_external() => "externo".into(),
                _ => row
                    .pane
                    .map(|pane| format!("pane {}", pane.0))
                    .unwrap_or_default(),
            };
            labels.push(Label {
                text: truncate(&right_top, meta_width - 8.0 * scale, tokens.caption),
                x: rect.right() - meta_width,
                y: rect.y + 8.0 * scale,
                width: meta_width - 8.0 * scale,
                font_size: tokens.caption * 0.92,
                color: theme.sidebar_text_dim,
                bold: false,
            });

            let right_mid = if let Some(progress) = row.progress {
                format!("{progress}%")
            } else if row.is_external() {
                String::new()
            } else {
                row.pane
                    .map(|pane| format!("pane {}", pane.0))
                    .unwrap_or_default()
            };
            labels.push(Label {
                text: right_mid,
                x: rect.right() - meta_width,
                y: rect.y + 26.0 * scale,
                width: meta_width - 8.0 * scale,
                font_size: tokens.caption * 0.92,
                color: if row.progress.is_some() {
                    theme.accent
                } else {
                    theme.sidebar_text_dim
                },
                bold: row.progress.is_some(),
            });

            // Optional micro progress bar along card bottom
            if let Some(progress) = row.progress {
                let bar_y = rect.bottom() - 3.0 * scale;
                let bar_w = rect.width - 12.0 * scale;
                quads.push(Quad::rounded(
                    rect.x + 6.0 * scale,
                    bar_y,
                    bar_w,
                    2.5 * scale,
                    1.25 * scale,
                    to_linear(theme.border, 0.8),
                ));
                quads.push(Quad::rounded(
                    rect.x + 6.0 * scale,
                    bar_y,
                    bar_w * (f32::from(progress.min(100)) / 100.0),
                    2.5 * scale,
                    1.25 * scale,
                    to_linear(theme.ansi[6], 1.0),
                ));
            }
        }

        ui::scrollbar(
            quads,
            layout.list_rows,
            self.scroll,
            rows.len(),
            visible,
            theme,
            scale,
        );
    }

    fn draw_detail(
        &mut self,
        layout: &Layout,
        theme: &Theme,
        tokens: Tokens,
        cursor: (f32, f32),
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        let Some(row) = self.selected_row().cloned() else {
            ui::empty_state(
                quads,
                labels,
                layout.detail,
                "Agent Inspector",
                "Select an agent to inspect telemetry, live console, subagents, and send commands.",
                theme,
                tokens,
            );
            return;
        };

        // Inspector tabs
        for (tab, rect) in InspectorTab::ALL.iter().zip(layout.inspector_tabs.iter()) {
            let active = *tab == self.inspector;
            let hovered = rect.contains(cursor.0, cursor.1);
            quads.push(Quad::rounded(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                5.0 * scale,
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
                    rect.bottom() - 2.0 * scale,
                    rect.width,
                    2.0 * scale,
                    to_linear(theme.accent, 1.0),
                ));
            }
            let text = if *tab == InspectorTab::Subagents && !row.subagents.is_empty() {
                format!("{} ({})", tab.label(), row.subagents.len())
            } else {
                tab.label().to_owned()
            };
            labels.push(Label {
                text: truncate(&text, rect.width - 12.0 * scale, tokens.caption),
                x: rect.x + ui::px(10.0, scale),
                y: rect.y + (rect.height - tokens.caption * 1.35) / 2.0,
                width: (rect.width - 12.0 * scale).max(1.0),
                font_size: tokens.caption,
                color: if active {
                    theme.sidebar_text
                } else {
                    theme.sidebar_text_dim
                },
                bold: active,
            });
        }

        // Main inspector content area by tab
        match self.inspector {
            InspectorTab::Overview => {
                self.draw_inspector_overview(layout, &row, theme, tokens, quads, labels);
            }
            InspectorTab::Console => {
                self.draw_inspector_console(layout, &row, theme, tokens, quads, labels);
            }
            InspectorTab::Subagents => {
                self.draw_inspector_subagents(layout, &row, theme, tokens, quads, labels);
            }
        }

        // Quick-reply & command controls for internal agents
        let internal = row.pane.is_some();
        if internal {
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: layout.quick_yes,
                    label: "Approve (y)",
                    kind: ButtonKind::Secondary,
                    enabled: row.is_blocked(),
                    hovered: layout.quick_yes.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: layout.quick_enter,
                    label: "Send Enter",
                    kind: ButtonKind::Secondary,
                    enabled: true,
                    hovered: layout.quick_enter.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: layout.quick_ctrl_c,
                    label: "Ctrl+C",
                    kind: ButtonKind::Danger,
                    enabled: true,
                    hovered: layout.quick_ctrl_c.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );

            let prompt_focused = self.input_focus == InputFocus::Prompt;
            quads.push(Quad::rounded(
                layout.prompt_box.x,
                layout.prompt_box.y,
                layout.prompt_box.width,
                layout.prompt_box.height,
                ui::RADIUS * scale,
                to_linear(theme.sidebar_background, 1.0),
            ));
            if prompt_focused {
                ui::focus_ring(quads, layout.prompt_box, theme, scale);
            }
            let prompt_label = if self.prompt.is_empty() {
                if prompt_focused {
                    "Type a command or response and press Enter…".to_owned()
                } else {
                    "I · Send a quick message to the agent…".to_owned()
                }
            } else if prompt_focused {
                format!("{}|", self.prompt)
            } else {
                self.prompt.clone()
            };
            labels.push(Label {
                text: truncate(
                    &prompt_label,
                    layout.prompt_box.width - ui::px(16.0, scale),
                    tokens.caption,
                ),
                x: layout.prompt_box.x + ui::px(9.0, scale),
                y: layout.prompt_box.y + (layout.prompt_box.height - tokens.caption * 1.35) / 2.0,
                width: (layout.prompt_box.width - ui::px(16.0, scale)).max(1.0),
                font_size: tokens.caption,
                color: if self.prompt.is_empty() {
                    theme.sidebar_text_dim
                } else {
                    theme.sidebar_text
                },
                bold: false,
            });
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: layout.prompt_send,
                    label: "Send",
                    kind: ButtonKind::Primary,
                    enabled: true,
                    hovered: layout.prompt_send.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );
        }

        // Secondary tools row: Git, Review, Copiar, Visto
        let has_cwd = row.cwd.is_some();
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect: layout.git_action,
                label: "G · Git",
                kind: ButtonKind::Secondary,
                enabled: has_cwd,
                hovered: layout.git_action.contains(cursor.0, cursor.1),
                focused: false,
            },
            theme,
            tokens,
        );
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect: layout.review_action,
                label: "V · Review",
                kind: ButtonKind::Secondary,
                enabled: has_cwd,
                hovered: layout.review_action.contains(cursor.0, cursor.1),
                focused: false,
            },
            theme,
            tokens,
        );
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect: layout.copy_action,
                label: "C · Copy",
                kind: ButtonKind::Secondary,
                enabled: has_cwd || row.pid.is_some(),
                hovered: layout.copy_action.contains(cursor.0, cursor.1),
                focused: false,
            },
            theme,
            tokens,
        );
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect: layout.seen_action,
                label: "M · Seen",
                kind: ButtonKind::Secondary,
                enabled: row.state.is_finished() && !row.seen,
                hovered: layout.seen_action.contains(cursor.0, cursor.1),
                focused: false,
            },
            theme,
            tokens,
        );

        // Primary focus & Danger kill row
        if let Some(pane) = row.pane {
            let label = format!("Enter · Focus pane {}", pane.0);
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: layout.focus_action,
                    label: &label,
                    kind: ButtonKind::Primary,
                    enabled: true,
                    hovered: layout.focus_action.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );
        } else {
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: layout.focus_action,
                    label: "External process (no pane)",
                    kind: ButtonKind::Secondary,
                    enabled: false,
                    hovered: false,
                    focused: false,
                },
                theme,
                tokens,
            );
        }

        if let Some(pid) = row.pid {
            let armed = self
                .kill_armed
                .as_ref()
                .is_some_and(|(id, at)| id == &row.id && at.elapsed() <= Duration::from_secs(4));
            let label = if armed {
                format!("Confirm · {pid}")
            } else {
                format!("X · Kill {pid}")
            };
            ui::button(
                quads,
                labels,
                ButtonSpec {
                    rect: layout.kill,
                    label: &label,
                    kind: ButtonKind::Danger,
                    enabled: true,
                    hovered: layout.kill.contains(cursor.0, cursor.1),
                    focused: false,
                },
                theme,
                tokens,
            );
        }
    }

    fn draw_inspector_overview(
        &self,
        layout: &Layout,
        row: &AgentRow,
        theme: &Theme,
        tokens: Tokens,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        let area = layout.detail_content;
        let x = area.x;
        let width = area.width;
        let mut y = area.y;

        // Title + State line
        let color = status_color(theme, &row.state);
        labels.push(Label {
            text: row.display_name(),
            x,
            y,
            width: width * 0.62,
            font_size: tokens.section,
            color: theme.sidebar_text,
            bold: true,
        });
        let source_badge = format!("[{}]", row.source.label());
        labels.push(Label {
            text: source_badge,
            x: x + width * 0.65,
            y: y + ui::px(3.0, scale),
            width: width * 0.35,
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });
        y += tokens.section * 1.45;

        ui::status_dot(
            quads,
            x,
            y + ui::px(4.0, scale),
            (8.0 * scale).max(6.0),
            color,
            matches!(
                row.state,
                AgentState::Working | AgentState::Blocked(_) | AgentState::Attention
            ),
        );
        let state_text = if let Some(progress) = row.progress {
            format!("{} ({progress}%)", row.state.label())
        } else {
            row.state.label().to_owned()
        };
        labels.push(Label {
            text: state_text,
            x: x + ui::px(14.0, scale),
            y,
            width: (width - ui::px(14.0, scale)).max(1.0),
            font_size: tokens.body,
            color,
            bold: true,
        });
        y += tokens.body * 1.45;

        let message = row
            .message
            .as_deref()
            .or(row.title.as_deref())
            .unwrap_or("No status message");
        labels.push(Label {
            text: truncate(message, width, tokens.small),
            x,
            y,
            width,
            font_size: tokens.small,
            color: theme.sidebar_text,
            bold: false,
        });
        y += tokens.small * 1.6;

        if let Some(progress) = row.progress {
            quads.push(Quad::rounded(
                x,
                y,
                width,
                ui::px(5.0, scale),
                ui::px(2.5, scale),
                to_linear(theme.border, 1.0),
            ));
            quads.push(Quad::rounded(
                x,
                y,
                width * (f32::from(progress.min(100)) / 100.0),
                ui::px(5.0, scale),
                ui::px(2.5, scale),
                to_linear(theme.ansi[6], 1.0),
            ));
            y += ui::px(12.0, scale);
        }

        // 4 telemetry tiles
        let tile_gap = ui::px(6.0, scale);
        let tile_w = ((width - tile_gap * 3.0) / 4.0).max(1.0);
        let tile_h = ui::px(42.0, scale);
        if y + tile_h <= area.bottom() {
            let tiles: [(&str, String); 4] = [
                (
                    "CPU",
                    row.cpu_tenths
                        .map(|c| format_cpu(u32::from(c)))
                        .unwrap_or_else(|| "—".into()),
                ),
                (
                    "RAM",
                    row.memory_bytes
                        .filter(|m| *m > 0)
                        .map(format_memory)
                        .unwrap_or_else(|| "—".into()),
                ),
                (
                    "ACTIVITY",
                    row.last_output
                        .map(|t| elapsed_label(t.elapsed()))
                        .or_else(|| (row.started > 0).then(|| duration_since(row.started)))
                        .unwrap_or_else(|| "—".into()),
                ),
                (
                    "CHILDREN / SUB",
                    format!("{} / {}", row.child_processes, row.subagents.len()),
                ),
            ];
            for (i, (label, val)) in tiles.into_iter().enumerate() {
                let tx = x + i as f32 * (tile_w + tile_gap);
                quads.push(Quad::rounded(
                    tx,
                    y,
                    tile_w,
                    tile_h,
                    5.0 * scale,
                    to_linear(theme.sidebar_background, 0.9),
                ));
                labels.push(Label {
                    text: label.into(),
                    x: tx + ui::px(8.0, scale),
                    y: y + ui::px(5.0, scale),
                    width: (tile_w - ui::px(12.0, scale)).max(1.0),
                    font_size: tokens.caption * 0.84,
                    color: theme.sidebar_text_dim,
                    bold: true,
                });
                labels.push(Label {
                    text: truncate(&val, tile_w - ui::px(12.0, scale), tokens.caption),
                    x: tx + ui::px(8.0, scale),
                    y: y + ui::px(20.0, scale),
                    width: (tile_w - ui::px(12.0, scale)).max(1.0),
                    font_size: tokens.caption,
                    color: theme.sidebar_text,
                    bold: true,
                });
            }
            y += tile_h + ui::px(10.0, scale);
        }

        // Metadata table
        let mut meta = Vec::new();
        if let Some(pid) = row.pid {
            meta.push(("PID", pid.to_string()));
        }
        if let Some(pane) = row.pane {
            let tab = row.tab_title.as_deref().unwrap_or("—");
            meta.push(("Pane / Tab", format!("pane {} · {tab}", pane.0)));
        }
        if let Some(branch) = &row.git_branch {
            let diff = row
                .git_diff
                .filter(|(a, d)| *a > 0 || *d > 0)
                .map(|(a, d)| format!(" (+{a} -{d})"))
                .unwrap_or_default();
            meta.push(("Git", format!("{branch}{diff}")));
        }
        if row.started > 0 {
            meta.push(("Duration", duration_since(row.started)));
        }
        if let Some(cwd) = &row.cwd {
            meta.push(("Directory", cwd.display().to_string()));
        }
        if let Some(cmd) = &row.command {
            meta.push(("Command", cmd.clone()));
        }

        let preview_reserve = if !row.preview_lines.is_empty() {
            ui::px(86.0, scale)
        } else {
            0.0
        };
        let meta_limit = (area.bottom() - preview_reserve).max(y);
        for (key, value) in meta {
            if y + tokens.caption * 1.55 > meta_limit {
                break;
            }
            labels.push(Label {
                text: key.into(),
                x,
                y,
                width: (width * 0.26).max(1.0),
                font_size: tokens.caption,
                color: theme.sidebar_text_dim,
                bold: false,
            });
            labels.push(Label {
                text: truncate(&value, width * 0.72, tokens.caption),
                x: x + width * 0.28,
                y,
                width: (width * 0.72).max(1.0),
                font_size: tokens.caption,
                color: theme.sidebar_text,
                bold: false,
            });
            y += tokens.caption * 1.55;
        }

        // Mini live terminal preview at bottom of Overview
        let remaining_h = area.bottom() - y - ui::px(6.0, scale);
        if !row.preview_lines.is_empty() && remaining_h >= ui::px(52.0, scale) {
            y += ui::px(6.0, scale);
            let box_rect = Rect::new(x, y, width, (area.bottom() - y).max(1.0));
            draw_preview_box(
                quads,
                labels,
                box_rect,
                "RECENT OUTPUT",
                &row.preview_lines,
                0,
                theme,
                tokens,
            );
        }
    }

    fn draw_inspector_console(
        &self,
        layout: &Layout,
        row: &AgentRow,
        theme: &Theme,
        tokens: Tokens,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let area = layout.detail_content;
        if row.pane.is_none() {
            ui::empty_state(
                quads,
                labels,
                area,
                "Console unavailable",
                "External processes do not belong to an F-Terminal pane; only system telemetry is available.",
                theme,
                tokens,
            );
            return;
        }
        if row.preview_lines.is_empty() {
            ui::empty_state(
                quads,
                labels,
                area,
                "No visible output yet",
                "When the agent writes to the terminal, the latest lines will appear here live.",
                theme,
                tokens,
            );
            return;
        }
        let header = row
            .last_output
            .map(|at| format!("CONSOLE · last output {}", elapsed_label(at.elapsed())))
            .unwrap_or_else(|| "LIVE CONSOLE".into());
        draw_preview_box(
            quads,
            labels,
            area,
            &header,
            &row.preview_lines,
            self.console_scroll,
            theme,
            tokens,
        );
    }

    fn draw_inspector_subagents(
        &self,
        layout: &Layout,
        row: &AgentRow,
        theme: &Theme,
        tokens: Tokens,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        let area = layout.detail_content;
        let mut y = area.y;

        labels.push(Label {
            text: format!(
                "Process tree: {} descendant(s) · {} registered subagent(s)",
                row.child_processes,
                row.subagents.len()
            ),
            x: area.x,
            y,
            width: area.width,
            font_size: tokens.small,
            color: theme.sidebar_text,
            bold: true,
        });
        y += tokens.small * 1.7;

        if let Some(cmd) = &row.command {
            labels.push(Label {
                text: truncate(&format!("CMD: {cmd}"), area.width, tokens.caption),
                x: area.x,
                y,
                width: area.width,
                font_size: tokens.caption,
                color: theme.sidebar_text_dim,
                bold: false,
            });
            y += tokens.caption * 1.7;
        }

        if row.subagents.is_empty() {
            let empty_rect = Rect::new(area.x, y, area.width, (area.bottom() - y).max(1.0));
            let (title, body) = if row.child_processes > 0 {
                (
                    format!("{} active child processes", row.child_processes),
                    "The agent does not publish subagents over OSC. You can inspect the root process with its PID and command; individual child details are not available.".to_owned(),
                )
            } else {
                (
                    "No subagents reported".to_owned(),
                    "When the agent publishes subagents over the protocol (OSC), they will appear here with their individual progress.".to_owned(),
                )
            };
            ui::empty_state(quads, labels, empty_rect, &title, &body, theme, tokens);
            return;
        }

        let card_h = ui::px(48.0, scale);
        let gap = ui::px(6.0, scale);
        for child in &row.subagents {
            if y + card_h > area.bottom() {
                break;
            }
            quads.push(Quad::rounded(
                area.x,
                y,
                area.width,
                card_h,
                6.0 * scale,
                to_linear(theme.sidebar_background, 0.9),
            ));
            let color = status_color(theme, &child.state);
            ui::status_dot(
                quads,
                area.x + ui::px(10.0, scale),
                y + ui::px(14.0, scale),
                (7.0 * scale).max(5.0),
                color,
                matches!(child.state, AgentState::Working | AgentState::Blocked(_)),
            );
            let title = format!("{} · {}", child.kind.label(), child.state.label());
            labels.push(Label {
                text: truncate(&title, area.width - ui::px(90.0, scale), tokens.small),
                x: area.x + ui::px(24.0, scale),
                y: y + ui::px(7.0, scale),
                width: (area.width - ui::px(90.0, scale)).max(1.0),
                font_size: tokens.small,
                color: theme.sidebar_text,
                bold: true,
            });
            let detail = child.message.as_deref().unwrap_or(&child.id);
            labels.push(Label {
                text: truncate(detail, area.width - ui::px(34.0, scale), tokens.caption),
                x: area.x + ui::px(24.0, scale),
                y: y + ui::px(26.0, scale),
                width: (area.width - ui::px(34.0, scale)).max(1.0),
                font_size: tokens.caption,
                color: theme.sidebar_text_dim,
                bold: false,
            });
            if let Some(progress) = child.progress {
                labels.push(Label {
                    text: format!("{progress}%"),
                    x: area.right() - ui::px(52.0, scale),
                    y: y + ui::px(8.0, scale),
                    width: ui::px(44.0, scale),
                    font_size: tokens.caption,
                    color: theme.accent,
                    bold: true,
                });
            }
            y += card_h + gap;
        }
    }

    fn draw_subscriptions_kpi_bar(
        &self,
        layout: &Layout,
        theme: &Theme,
        tokens: Tokens,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        quads.push(Quad::new(
            layout.kpi_bar.x,
            layout.kpi_bar.y,
            layout.kpi_bar.width,
            layout.kpi_bar.height,
            to_linear(theme.background, 1.0),
        ));
        quads.push(Quad::new(
            layout.kpi_bar.x,
            layout.kpi_bar.bottom() - 1.0,
            layout.kpi_bar.width,
            1.0,
            to_linear(theme.border, 1.0),
        ));

        let cards: [(&str, String, Rgb); 4] = if let Some(report) = &self.usage {
            let tracked = report.harnesses.iter().filter(|h| h.has_usage()).count();
            let live_count = report
                .harnesses
                .iter()
                .filter(|h| h.has_live_quota())
                .count();
            let harnesses_val = if live_count > 0 {
                format!("{tracked}/{} · {live_count} live", report.harnesses.len())
            } else {
                format!("{tracked} active / {} total", report.harnesses.len())
            };

            let peak = report.peak_quota();
            let burn_5h_val = match peak {
                Some((name, pct)) => format!(
                    "{pct:.0}% ({name}) · {}",
                    format_tokens(report.total_5h_tokens())
                ),
                None => format!("{} tok", format_tokens(report.total_5h_tokens())),
            };
            let burn_5h_color = match peak {
                Some((_, pct)) => quota_color(theme, pct),
                None if report.total_5h_tokens() > 0 => theme.ansi[6],
                None => theme.sidebar_text_dim,
            };

            let turns_7d: u64 = report.harnesses.iter().map(|h| h.window_7d.messages).sum();
            let val_7d = if turns_7d > 0 {
                format!(
                    "{} tok · {} turns",
                    format_tokens(report.total_7d_tokens()),
                    turns_7d
                )
            } else {
                format!("{} tok", format_tokens(report.total_7d_tokens()))
            };

            let cost_30d = report.total_30d_cost_usd();
            let sub_monthly = report.total_monthly_sub_usd();
            let cost_val = if sub_monthly > 0.0 {
                format!("${cost_30d:.2} / ${sub_monthly:.0} sub")
            } else {
                format!("${cost_30d:.2}")
            };

            [
                (
                    "HARNESSES",
                    harnesses_val,
                    if tracked > 0 {
                        theme.ansi[6]
                    } else {
                        theme.sidebar_text_dim
                    },
                ),
                ("5H BURN / PEAK QUOTA", burn_5h_val, burn_5h_color),
                ("7D TOKENS", val_7d, theme.sidebar_text),
                (
                    "30D EST. API VALUE",
                    cost_val,
                    if cost_30d > 0.0 {
                        theme.accent
                    } else {
                        theme.sidebar_text_dim
                    },
                ),
            ]
        } else {
            let status = if self.usage_loading {
                "Scanning…".to_owned()
            } else {
                "—".to_owned()
            };
            [
                ("HARNESSES", status.clone(), theme.sidebar_text_dim),
                (
                    "5H BURN / PEAK QUOTA",
                    status.clone(),
                    theme.sidebar_text_dim,
                ),
                ("7D TOKENS", status.clone(), theme.sidebar_text_dim),
                ("30D EST. API VALUE", status, theme.sidebar_text_dim),
            ]
        };

        for ((title, value, value_color), rect) in cards.into_iter().zip(layout.kpi_cards.iter()) {
            quads.push(Quad::rounded(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                6.0 * scale,
                to_linear(theme.sidebar_background, 0.9),
            ));
            quads.push(Quad::rounded(
                rect.x,
                rect.y,
                (3.0 * scale).max(2.0),
                rect.height,
                1.5 * scale,
                to_linear(value_color, 0.85),
            ));
            let tx = rect.x + ui::px(10.0, scale);
            let tw = (rect.width - ui::px(14.0, scale)).max(1.0);
            labels.push(Label {
                text: title.into(),
                x: tx,
                y: rect.y + ui::px(5.0, scale),
                width: tw,
                font_size: tokens.caption * 0.88,
                color: theme.sidebar_text_dim,
                bold: true,
            });
            labels.push(Label {
                text: truncate(&value, tw, tokens.small),
                x: tx,
                y: rect.y + ui::px(20.0, scale),
                width: tw,
                font_size: tokens.small,
                color: value_color,
                bold: true,
            });
        }
    }

    fn draw_subscriptions_list(
        &mut self,
        layout: &Layout,
        theme: &Theme,
        tokens: Tokens,
        cursor: (f32, f32),
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        let now_secs = now_unix_secs();

        // Section header strip above harness cards
        labels.push(Label {
            text: "HARNESSES & SUBSCRIPTIONS".into(),
            x: layout.padding,
            y: layout.list.y + ui::px(10.0, scale),
            width: (layout.list.width - layout.padding * 2.0).max(1.0),
            font_size: tokens.caption * 0.9,
            color: theme.sidebar_text_dim,
            bold: true,
        });

        let Some(report) = self.usage.clone() else {
            if self.usage_loading {
                ui::skeleton_rows(quads, layout.usage_list_rows, 4, theme, scale);
            } else {
                ui::empty_state(
                    quads,
                    labels,
                    layout.usage_list_rows,
                    "No usage data loaded",
                    "Press R or Refresh to scan local coding-agent harness logs.",
                    theme,
                    tokens,
                );
            }
            return;
        };

        if report.harnesses.is_empty() {
            ui::empty_state(
                quads,
                labels,
                layout.usage_list_rows,
                "No harnesses detected",
                "Install Antigravity, Claude Code, Codex, OpenCode, Junie, Gemini CLI, or GitHub Copilot — quotas are detected automatically.",
                theme,
                tokens,
            );
            return;
        }

        let visible = (layout.usage_list_rows.height / layout.usage_row_height)
            .floor()
            .max(1.0) as usize;
        self.usage_scroll = self
            .usage_scroll
            .min(report.harnesses.len().saturating_sub(visible));
        if let Some(sel) = self.usage_selected.as_deref()
            && let Some(idx) = report.harnesses.iter().position(|h| h.id == sel)
        {
            if idx < self.usage_scroll {
                self.usage_scroll = idx;
            } else if idx >= self.usage_scroll + visible {
                self.usage_scroll = idx + 1 - visible;
            }
        }

        let selected_id = self
            .usage_selected
            .clone()
            .or_else(|| report.harnesses.first().map(|h| h.id.clone()));

        for (offset, harness) in report
            .harnesses
            .iter()
            .enumerate()
            .skip(self.usage_scroll)
            .take(visible)
        {
            let y = layout.usage_list_rows.y
                + (offset - self.usage_scroll) as f32 * layout.usage_row_height;
            let rect = Rect::new(
                layout.list.x + ui::px(10.0, scale),
                y,
                (layout.list.width - ui::px(22.0, scale)).max(1.0),
                layout.usage_row_height - ui::px(8.0, scale),
            );
            let selected = selected_id.as_deref() == Some(harness.id.as_str());
            let hovered = rect.contains(cursor.0, cursor.1);
            let peak = harness.peak_quota_percent();
            let accent_rail = if selected {
                Some(theme.accent)
            } else {
                peak.filter(|&p| p >= 80.0).map(|p| quota_color(theme, p))
            };

            quads.push(Quad::rounded(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                6.0 * scale,
                to_linear(
                    if selected {
                        theme.sidebar_active
                    } else if hovered {
                        theme.sidebar_hover
                    } else {
                        ui::mix(theme.sidebar_background, theme.background, 0.35)
                    },
                    1.0,
                ),
            ));
            if let Some(rail) = accent_rail {
                quads.push(Quad::rounded(
                    rect.x,
                    rect.y,
                    (3.0 * scale).max(2.0),
                    rect.height,
                    1.5 * scale,
                    to_linear(rail, 1.0),
                ));
            }

            // Badge
            let badge_size = ui::px(22.0, scale);
            let badge_color = peak.map(|p| quota_color(theme, p)).unwrap_or_else(|| {
                if harness.has_usage() {
                    theme.accent
                } else {
                    theme.sidebar_text_dim
                }
            });
            quads.push(Quad::rounded(
                rect.x + ui::px(12.0, scale),
                rect.y + ui::px(10.0, scale),
                badge_size,
                badge_size,
                5.0 * scale,
                to_linear(theme.background, 1.0),
            ));
            labels.push(Label {
                text: harness.badge.into(),
                x: rect.x + ui::px(18.0, scale),
                y: rect.y + ui::px(12.0, scale),
                width: badge_size,
                font_size: tokens.caption,
                color: badge_color,
                bold: true,
            });

            // Header row: Name + Plan + Right-side live/cost pill
            let text_x = rect.x + ui::px(42.0, scale);
            let right_w = ui::px(110.0, scale);
            let title_w = (rect.right() - text_x - right_w - ui::px(8.0, scale)).max(1.0);
            let title = match &harness.plan {
                Some(plan) => format!("{} · {plan}", harness.name),
                None => harness.name.clone(),
            };
            labels.push(Label {
                text: truncate(&title, title_w, tokens.small),
                x: text_x,
                y: rect.y + ui::px(9.0, scale),
                width: title_w,
                font_size: tokens.small,
                color: theme.sidebar_text,
                bold: true,
            });

            let (running_count, _, _) = self.running_stats_for_harness(&harness.id);
            let (right_text, right_color) = if running_count > 0 {
                (format!("● {running_count} running"), theme.ansi[2])
            } else if let Some(cost) = harness.monthly_cost_usd {
                (format!("${cost:.0}/mo"), theme.sidebar_text_dim)
            } else {
                (harness.source.label().to_owned(), theme.sidebar_text_dim)
            };
            labels.push(Label {
                text: truncate(&right_text, right_w - ui::px(6.0, scale), tokens.caption),
                x: rect.right() - right_w,
                y: rect.y + ui::px(10.0, scale),
                width: (right_w - ui::px(6.0, scale)).max(1.0),
                font_size: tokens.caption * 0.92,
                color: right_color,
                bold: running_count > 0,
            });

            // Middle rows: Live/Target quota progress bars or token burn summary
            let inner_w = (rect.right() - text_x - ui::px(10.0, scale)).max(1.0);
            let mut row_y = rect.y + ui::px(30.0, scale);

            if !harness.quotas.is_empty() {
                for quota in top_card_quotas(&harness.quotas) {
                    let q_color = quota_color(theme, quota.used_percent);
                    let reset_suffix = quota
                        .resets_at_unix
                        .map(|r| format!(" · ↻ {}", format_reset_countdown(r, now_secs)))
                        .unwrap_or_default();
                    let label_line = format!(
                        "{}: {:.0}%{reset_suffix}",
                        quota.label,
                        quota.used_percent.max(0.0)
                    );
                    labels.push(Label {
                        text: truncate(&label_line, inner_w, tokens.caption * 0.88),
                        x: text_x,
                        y: row_y,
                        width: inner_w,
                        font_size: tokens.caption * 0.88,
                        color: if quota.used_percent >= 80.0 {
                            q_color
                        } else {
                            theme.sidebar_text_dim
                        },
                        bold: quota.used_percent >= 80.0,
                    });
                    let bar_y = row_y + ui::px(13.0, scale);
                    let bar_h = ui::px(4.0, scale);
                    quads.push(Quad::rounded(
                        text_x,
                        bar_y,
                        inner_w,
                        bar_h,
                        bar_h * 0.5,
                        to_linear(theme.border, 0.85),
                    ));
                    let fill_frac = (quota.used_percent / 100.0).clamp(0.0, 1.0);
                    if fill_frac > 0.0 {
                        quads.push(Quad::rounded(
                            text_x,
                            bar_y,
                            (inner_w * fill_frac).max(bar_h),
                            bar_h,
                            bar_h * 0.5,
                            to_linear(q_color, 1.0),
                        ));
                    }
                    row_y += ui::px(20.0, scale);
                }
                if harness.quotas.len() == 1 {
                    let detail_line = if !harness.window_30d.is_empty() {
                        format!(
                            "{} · 30d: {} tok",
                            harness.quotas[0].detail,
                            format_tokens(harness.window_30d.total_tokens())
                        )
                    } else {
                        harness.quotas[0].detail.clone()
                    };
                    labels.push(Label {
                        text: truncate(&detail_line, inner_w, tokens.caption * 0.88),
                        x: text_x,
                        y: row_y + ui::px(2.0, scale),
                        width: inner_w,
                        font_size: tokens.caption * 0.88,
                        color: theme.sidebar_text_dim,
                        bold: false,
                    });
                }
            } else if harness.has_usage() {
                let burn_line = format!(
                    "5h: {}  ·  7d: {}  ·  30d: ${:.2}",
                    format_tokens(harness.window_5h.total_tokens()),
                    format_tokens(harness.window_7d.total_tokens()),
                    harness.window_30d.estimated_cost_usd
                );
                labels.push(Label {
                    text: truncate(&burn_line, inner_w, tokens.caption),
                    x: text_x,
                    y: row_y + ui::px(2.0, scale),
                    width: inner_w,
                    font_size: tokens.caption,
                    color: theme.sidebar_text,
                    bold: false,
                });
                let cache_str = harness
                    .window_30d
                    .cache_hit_ratio()
                    .map(|r| format!(" · {:.0}% cache hit", r * 100.0))
                    .unwrap_or_default();
                let meta_line = format!(
                    "{} turns (30d) · {} sessions{cache_str}",
                    harness.window_30d.messages, harness.sessions_30d
                );
                labels.push(Label {
                    text: truncate(&meta_line, inner_w, tokens.caption * 0.9),
                    x: text_x,
                    y: row_y + ui::px(20.0, scale),
                    width: inner_w,
                    font_size: tokens.caption * 0.9,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            } else {
                labels.push(Label {
                    text: truncate(
                        "No recent local usage logs in the last 30 days",
                        inner_w,
                        tokens.caption,
                    ),
                    x: text_x,
                    y: row_y + ui::px(4.0, scale),
                    width: inner_w,
                    font_size: tokens.caption,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            }

            // Footer micro-line inside card
            let last_seen = harness
                .last_activity_unix
                .map(|ts| {
                    let ago = now_secs.saturating_sub(ts);
                    elapsed_label(Duration::from_secs(ago))
                })
                .unwrap_or_else(|| "no recent activity".to_owned());
            let card_foot = if harness.has_usage() {
                let extra = if harness.quotas.len() > 2 {
                    format!("+{} more · ", harness.quotas.len() - 2)
                } else {
                    String::new()
                };
                format!(
                    "{extra}{} · last active {last_seen}",
                    harness.source.label()
                )
            } else if harness.installed {
                "Installed locally · no active quota/logs detected".to_owned()
            } else {
                "Configured in config.toml".to_owned()
            };
            labels.push(Label {
                text: truncate(&card_foot, inner_w, tokens.caption * 0.86),
                x: text_x,
                y: rect.bottom() - ui::px(16.0, scale),
                width: inner_w,
                font_size: tokens.caption * 0.86,
                color: theme.sidebar_text_dim,
                bold: false,
            });
        }

        ui::scrollbar(
            quads,
            layout.usage_list_rows,
            self.usage_scroll,
            report.harnesses.len(),
            visible,
            theme,
            scale,
        );
    }

    fn draw_subscriptions_detail(
        &self,
        layout: &Layout,
        theme: &Theme,
        tokens: Tokens,
        cursor: (f32, f32),
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        let Some(harness) = self.selected_harness() else {
            ui::empty_state(
                quads,
                labels,
                layout.detail,
                "Harness Subscriptions",
                "Select a coding agent harness to inspect 5h/7d quotas, token burn, prompt cache efficiency, and model usage.",
                theme,
                tokens,
            );
            return;
        };

        let now_secs = now_unix_secs();
        let x = layout.detail.x + layout.padding;
        let width = (layout.detail.width - layout.padding * 2.0).max(1.0);
        let content_bottom = layout.usage_launch_action.y - ui::px(10.0, scale);
        let mut y = layout.detail.y + ui::px(12.0, scale);

        // Header: Harness Name + Plan + Live Process Telemetry
        let (running_count, cpu_tenths, mem_bytes) = self.running_stats_for_harness(&harness.id);
        let header_title = match &harness.plan {
            Some(plan) => format!("{} — {plan}", harness.name),
            None => harness.name.clone(),
        };
        labels.push(Label {
            text: truncate(&header_title, width * 0.68, tokens.section),
            x,
            y,
            width: width * 0.68,
            font_size: tokens.section,
            color: theme.sidebar_text,
            bold: true,
        });

        let proc_label = if running_count > 0 {
            format!(
                "● {running_count} active · {} · {}",
                format_cpu(cpu_tenths),
                format_memory(mem_bytes)
            )
        } else {
            format!("[{}]", harness.source.label())
        };
        labels.push(Label {
            text: truncate(&proc_label, width * 0.34, tokens.caption),
            x: x + width * 0.66,
            y: y + ui::px(3.0, scale),
            width: width * 0.34,
            font_size: tokens.caption,
            color: if running_count > 0 {
                theme.ansi[2]
            } else {
                theme.sidebar_text_dim
            },
            bold: running_count > 0,
        });
        y += tokens.section * 1.45;

        // Value-vs-subscription banner when monthly_cost_usd is configured
        if let Some(sub_cost) = harness.monthly_cost_usd {
            let api_val = harness.window_30d.estimated_cost_usd;
            let ratio_str = if sub_cost > 0.0 && api_val > 0.0 {
                format!(" ({:.1}× API value)", api_val / sub_cost)
            } else {
                String::new()
            };
            let sub_line = format!(
                "Subscription: ${sub_cost:.2}/mo  ·  30d Est. API value: ${api_val:.2}{ratio_str}"
            );
            labels.push(Label {
                text: truncate(&sub_line, width, tokens.small),
                x,
                y,
                width,
                font_size: tokens.small,
                color: theme.accent,
                bold: false,
            });
            y += tokens.small * 1.65;
        }

        // Section 1: Quota Progress Cards (2-column grid when 3+ windows exist)
        let gap = ui::px(8.0, scale);
        if !harness.quotas.is_empty() {
            let q_card_h = ui::px(52.0, scale);
            let q_gap = ui::px(6.0, scale);
            let two_col = harness.quotas.len() >= 3 && width >= ui::px(420.0, scale);
            if two_col {
                let col_w = ((width - gap) / 2.0).max(1.0);
                let mut i = 0;
                while i < harness.quotas.len() {
                    if y + q_card_h > content_bottom {
                        break;
                    }
                    if i + 1 < harness.quotas.len() {
                        draw_quota_card(
                            quads,
                            labels,
                            Rect::new(x, y, col_w, q_card_h),
                            &harness.quotas[i],
                            now_secs,
                            theme,
                            tokens,
                        );
                        draw_quota_card(
                            quads,
                            labels,
                            Rect::new(x + col_w + gap, y, col_w, q_card_h),
                            &harness.quotas[i + 1],
                            now_secs,
                            theme,
                            tokens,
                        );
                        i += 2;
                    } else {
                        draw_quota_card(
                            quads,
                            labels,
                            Rect::new(x, y, width, q_card_h),
                            &harness.quotas[i],
                            now_secs,
                            theme,
                            tokens,
                        );
                        i += 1;
                    }
                    y += q_card_h + q_gap;
                }
            } else {
                for quota in &harness.quotas {
                    if y + q_card_h > content_bottom {
                        break;
                    }
                    draw_quota_card(
                        quads,
                        labels,
                        Rect::new(x, y, width, q_card_h),
                        quota,
                        now_secs,
                        theme,
                        tokens,
                    );
                    y += q_card_h + q_gap;
                }
            }
            y += ui::px(4.0, scale);
        }

        // Rolling Window Tiles (5h | 7d | 30d) when local token logs exist,
        // or compact Quota & Session summary tiles for quota-only harnesses.
        let tile_w = ((width - gap * 2.0) / 3.0).max(1.0);
        let tile_h = ui::px(56.0, scale);
        if !harness.window_30d.is_empty() && y + tile_h <= content_bottom {
            let windows = [
                ("5 HOURS", &harness.window_5h),
                ("7 DAYS", &harness.window_7d),
                ("30 DAYS", &harness.window_30d),
            ];
            for (i, (title, totals)) in windows.into_iter().enumerate() {
                let tx = x + i as f32 * (tile_w + gap);
                quads.push(Quad::rounded(
                    tx,
                    y,
                    tile_w,
                    tile_h,
                    6.0 * scale,
                    to_linear(theme.sidebar_background, 0.9),
                ));
                let inner_w = (tile_w - ui::px(16.0, scale)).max(1.0);
                labels.push(Label {
                    text: title.into(),
                    x: tx + ui::px(8.0, scale),
                    y: y + ui::px(6.0, scale),
                    width: inner_w,
                    font_size: tokens.caption * 0.84,
                    color: theme.sidebar_text_dim,
                    bold: true,
                });
                labels.push(Label {
                    text: truncate(
                        &format!("{} tok", format_tokens(totals.total_tokens())),
                        inner_w,
                        tokens.small,
                    ),
                    x: tx + ui::px(8.0, scale),
                    y: y + ui::px(20.0, scale),
                    width: inner_w,
                    font_size: tokens.small,
                    color: theme.sidebar_text,
                    bold: true,
                });
                labels.push(Label {
                    text: truncate(
                        &format!(
                            "${:.2} · {} turns",
                            totals.estimated_cost_usd, totals.messages
                        ),
                        inner_w,
                        tokens.caption * 0.88,
                    ),
                    x: tx + ui::px(8.0, scale),
                    y: y + ui::px(37.0, scale),
                    width: inner_w,
                    font_size: tokens.caption * 0.88,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            }
            y += tile_h + ui::px(12.0, scale);
        } else if !harness.quotas.is_empty() && y + tile_h <= content_bottom {
            let peak_str = harness
                .peak_quota_percent()
                .map(|p| format!("{p:.0}% used"))
                .unwrap_or_else(|| "—".to_owned());
            let last_seen = harness
                .last_activity_unix
                .map(|ts| elapsed_label(Duration::from_secs(now_secs.saturating_sub(ts))))
                .unwrap_or_else(|| "—".to_owned());
            let summary_tiles = [
                (
                    "QUOTA WINDOWS",
                    format!("{} live", harness.quotas.len()),
                    format!("Peak: {peak_str}"),
                ),
                (
                    "SESSIONS (30D)",
                    harness.sessions_30d.to_string(),
                    format!("Last active: {last_seen}"),
                ),
                (
                    "SOURCE",
                    harness.source.label().to_owned(),
                    harness
                        .data_path
                        .clone()
                        .unwrap_or_else(|| "CLI telemetry".to_owned()),
                ),
            ];
            for (i, (title, main_val, sub_val)) in summary_tiles.into_iter().enumerate() {
                let tx = x + i as f32 * (tile_w + gap);
                quads.push(Quad::rounded(
                    tx,
                    y,
                    tile_w,
                    tile_h,
                    6.0 * scale,
                    to_linear(theme.sidebar_background, 0.9),
                ));
                let inner_w = (tile_w - ui::px(16.0, scale)).max(1.0);
                labels.push(Label {
                    text: title.into(),
                    x: tx + ui::px(8.0, scale),
                    y: y + ui::px(6.0, scale),
                    width: inner_w,
                    font_size: tokens.caption * 0.84,
                    color: theme.sidebar_text_dim,
                    bold: true,
                });
                labels.push(Label {
                    text: truncate(&main_val, inner_w, tokens.small),
                    x: tx + ui::px(8.0, scale),
                    y: y + ui::px(20.0, scale),
                    width: inner_w,
                    font_size: tokens.small,
                    color: theme.sidebar_text,
                    bold: true,
                });
                labels.push(Label {
                    text: truncate(&sub_val, inner_w, tokens.caption * 0.88),
                    x: tx + ui::px(8.0, scale),
                    y: y + ui::px(37.0, scale),
                    width: inner_w,
                    font_size: tokens.caption * 0.88,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            }
            y += tile_h + ui::px(12.0, scale);
        }

        // Section 2: Token & Prompt Cache Efficiency (30d)
        let breakdown_h = ui::px(76.0, scale);
        if !harness.window_30d.is_empty() && y + breakdown_h <= content_bottom {
            labels.push(Label {
                text: "TOKEN & CACHE BREAKDOWN (30D)".into(),
                x,
                y,
                width,
                font_size: tokens.caption * 0.88,
                color: theme.sidebar_text_dim,
                bold: true,
            });
            y += ui::px(16.0, scale);

            let t = &harness.window_30d;
            let cols: [(&str, u64, Rgb); 4] = [
                ("Input", t.input, theme.sidebar_text),
                (
                    "Output",
                    t.output.saturating_add(t.reasoning),
                    theme.ansi[6],
                ),
                ("Cache Read", t.cache_read, theme.ansi[2]),
                ("Cache Write", t.cache_write, theme.ansi[3]),
            ];
            let col_w = ((width - gap * 3.0) / 4.0).max(1.0);
            let mini_h = ui::px(38.0, scale);
            for (i, (lbl, count, color)) in cols.into_iter().enumerate() {
                let cx = x + i as f32 * (col_w + gap);
                quads.push(Quad::rounded(
                    cx,
                    y,
                    col_w,
                    mini_h,
                    5.0 * scale,
                    to_linear(theme.sidebar_background, 0.72),
                ));
                labels.push(Label {
                    text: lbl.into(),
                    x: cx + ui::px(7.0, scale),
                    y: y + ui::px(4.0, scale),
                    width: (col_w - ui::px(12.0, scale)).max(1.0),
                    font_size: tokens.caption * 0.82,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
                labels.push(Label {
                    text: format_tokens(count),
                    x: cx + ui::px(7.0, scale),
                    y: y + ui::px(18.0, scale),
                    width: (col_w - ui::px(12.0, scale)).max(1.0),
                    font_size: tokens.caption,
                    color,
                    bold: true,
                });
            }
            y += mini_h + ui::px(8.0, scale);

            if let Some(hit_ratio) = t.cache_hit_ratio()
                && y + ui::px(22.0, scale) <= content_bottom
            {
                let pct = hit_ratio * 100.0;
                let extra = if t.reasoning > 0 {
                    format!("  ·  Reasoning: {} tok", format_tokens(t.reasoning))
                } else {
                    String::new()
                };
                labels.push(Label {
                    text: truncate(
                        &format!("Prompt cache hit rate: {pct:.1}%{extra}"),
                        width,
                        tokens.caption * 0.9,
                    ),
                    x,
                    y,
                    width,
                    font_size: tokens.caption * 0.9,
                    color: theme.ansi[2],
                    bold: false,
                });
                let bar_y = y + ui::px(15.0, scale);
                let bar_h = ui::px(4.0, scale);
                quads.push(Quad::rounded(
                    x,
                    bar_y,
                    width,
                    bar_h,
                    bar_h * 0.5,
                    to_linear(theme.border, 0.85),
                ));
                quads.push(Quad::rounded(
                    x,
                    bar_y,
                    (width * hit_ratio).max(bar_h),
                    bar_h,
                    bar_h * 0.5,
                    to_linear(theme.ansi[2], 0.95),
                ));
                y += ui::px(26.0, scale);
            }
        }

        // Section 3: Top Models (30d)
        if !harness.top_models.is_empty() && y + ui::px(42.0, scale) <= content_bottom {
            labels.push(Label {
                text: "TOP MODELS (30D)".into(),
                x,
                y,
                width,
                font_size: tokens.caption * 0.88,
                color: theme.sidebar_text_dim,
                bold: true,
            });
            y += ui::px(16.0, scale);

            let total_30d = harness.window_30d.total_tokens().max(1);
            let row_h = ui::px(26.0, scale);
            for model in &harness.top_models {
                if y + row_h > content_bottom - ui::px(36.0, scale) {
                    break;
                }
                let share = (model.tokens as f64 / total_30d as f64).clamp(0.0, 1.0) as f32;
                let right_meta = format!(
                    "{} ({:.0}%) · ${:.2}",
                    format_tokens(model.tokens),
                    share * 100.0,
                    model.estimated_cost_usd
                );
                let meta_w = ui::px(156.0, scale).min(width * 0.48);
                let name_w = (width - meta_w - ui::px(8.0, scale)).max(1.0);
                labels.push(Label {
                    text: truncate(&model.model, name_w, tokens.caption),
                    x,
                    y,
                    width: name_w,
                    font_size: tokens.caption,
                    color: theme.sidebar_text,
                    bold: false,
                });
                labels.push(Label {
                    text: truncate(&right_meta, meta_w, tokens.caption * 0.9),
                    x: x + width - meta_w,
                    y,
                    width: meta_w,
                    font_size: tokens.caption * 0.9,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
                let bar_y = y + ui::px(15.0, scale);
                let bar_h = ui::px(3.5, scale);
                quads.push(Quad::rounded(
                    x,
                    bar_y,
                    width,
                    bar_h,
                    bar_h * 0.5,
                    to_linear(theme.border, 0.7),
                ));
                quads.push(Quad::rounded(
                    x,
                    bar_y,
                    (width * share).max(bar_h),
                    bar_h,
                    bar_h * 0.5,
                    to_linear(theme.accent, 0.9),
                ));
                y += row_h;
            }
        }

        // Source path & config hint pinned cleanly above bottom actions
        let info_y = (content_bottom - ui::px(34.0, scale)).max(y + ui::px(4.0, scale));
        if info_y + ui::px(14.0, scale) <= content_bottom {
            if let Some(path) = &harness.data_path {
                labels.push(Label {
                    text: truncate(
                        &format!("Local store: {path} · {} session(s)", harness.sessions_30d),
                        width,
                        tokens.caption * 0.88,
                    ),
                    x,
                    y: info_y,
                    width,
                    font_size: tokens.caption * 0.88,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            }
            if let Some(note) = &harness.note {
                let note_y = if harness.data_path.is_some() {
                    info_y + ui::px(15.0, scale)
                } else {
                    info_y
                };
                if note_y + ui::px(14.0, scale) <= content_bottom {
                    labels.push(Label {
                        text: truncate(note, width, tokens.caption * 0.86),
                        x,
                        y: note_y,
                        width,
                        font_size: tokens.caption * 0.86,
                        color: theme.sidebar_text_dim,
                        bold: false,
                    });
                }
            }
        }

        // Bottom action buttons: Launch harness & Rescan
        let launch_label = format!("Enter · Launch {}", harness.name);
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect: layout.usage_launch_action,
                label: &launch_label,
                kind: ButtonKind::Primary,
                enabled: harness.installed,
                hovered: layout.usage_launch_action.contains(cursor.0, cursor.1),
                focused: false,
            },
            theme,
            tokens,
        );
        ui::button(
            quads,
            labels,
            ButtonSpec {
                rect: layout.usage_rescan_action,
                label: if self.usage_loading {
                    "Scanning…"
                } else {
                    "R · Rescan"
                },
                kind: ButtonKind::Secondary,
                enabled: !self.usage_loading,
                hovered: layout.usage_rescan_action.contains(cursor.0, cursor.1),
                focused: false,
            },
            theme,
            tokens,
        );
    }

    fn draw_footer(
        &self,
        layout: &Layout,
        width: f32,
        theme: &Theme,
        tokens: Tokens,
        labels: &mut Vec<Label>,
    ) {
        let scale = tokens.scale;
        let (hint, hint_color) = match &self.notice {
            Some(notice) => (
                notice.text.clone(),
                if notice.error {
                    theme.ansi[1]
                } else {
                    theme.accent
                },
            ),
            None if self.view == AgentView::Subscriptions => {
                let updated = self
                    .usage_last_refresh
                    .map(|at| elapsed_label(at.elapsed()))
                    .unwrap_or_else(|| "never".into());
                (
                    format!(
                        "U agents view · ↑↓/JK select · Enter launch · R rescan · auto-detected · updated {updated}"
                    ),
                    theme.sidebar_text_dim,
                )
            }
            None => {
                let updated = self
                    .snapshot
                    .generated
                    .map(|generated| elapsed_label(generated.elapsed()))
                    .unwrap_or_else(|| "never".into());
                let text = match self.input_focus {
                    InputFocus::Search => {
                        let count = self.filtered().len();
                        format!(
                            "Active search · {count} result(s) · ↑↓ move · Enter confirm · Esc clear"
                        )
                    }
                    InputFocus::Prompt => "Quick message · Enter send to pane · Esc cancel".into(),
                    InputFocus::None if self.launcher_open => {
                        "Launcher: 1 Claude · 2 Codex · 3 OpenCode · 4 Junie · Esc close".into()
                    }
                    InputFocus::None => {
                        let approve = self
                            .selected_row()
                            .is_some_and(|row| row.is_blocked() && row.pane.is_some());
                        let prefix = if approve { "Y approve · " } else { "" };
                        format!(
                            "{prefix}U subscriptions · / search · I respond · N launch · S sort · [ ] tabs · G git · V review · X kill · {updated}"
                        )
                    }
                };
                (text, theme.sidebar_text_dim)
            }
        };
        labels.push(Label {
            text: truncate(&hint, width - layout.padding * 2.0, tokens.caption),
            x: layout.padding,
            y: layout.footer.y + ui::px(6.0, scale),
            width: (width - layout.padding * 2.0).max(1.0),
            font_size: tokens.caption,
            color: hint_color,
            bold: false,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_quota_card(
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    rect: Rect,
    quota: &QuotaWindow,
    now_secs: u64,
    theme: &Theme,
    tokens: Tokens,
) {
    let scale = tokens.scale;
    let color = quota_color(theme, quota.used_percent);
    quads.push(Quad::rounded(
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        6.0 * scale,
        to_linear(theme.sidebar_background, 0.92),
    ));
    quads.push(Quad::rounded(
        rect.x,
        rect.y,
        (3.0 * scale).max(2.0),
        rect.height,
        1.5 * scale,
        to_linear(color, 0.9),
    ));

    let pad_x = ui::px(12.0, scale);
    let inner_w = (rect.width - pad_x * 2.0).max(1.0);
    let compact = rect.width < ui::px(320.0, scale);
    let tag = if quota.live { "LIVE" } else { "TARGET" };
    let left_title = if compact {
        quota.label.clone()
    } else {
        format!("{} · {tag}", quota.label)
    };
    let right_pct = match quota.resets_at_unix {
        Some(ts) if compact => format!(
            "{:.0}% · ↻ {}",
            quota.used_percent.max(0.0),
            format_reset_countdown(ts, now_secs)
        ),
        Some(ts) => format!(
            "{:.0}% · resets in {}",
            quota.used_percent.max(0.0),
            format_reset_countdown(ts, now_secs)
        ),
        None => format!("{:.0}%", quota.used_percent.max(0.0)),
    };
    let right_w = if compact {
        ui::px(112.0, scale).min(inner_w * 0.48)
    } else {
        ui::px(164.0, scale).min(inner_w * 0.52)
    };
    labels.push(Label {
        text: truncate(
            &left_title,
            inner_w - right_w - ui::px(4.0, scale),
            tokens.caption,
        ),
        x: rect.x + pad_x,
        y: rect.y + ui::px(6.0, scale),
        width: (inner_w - right_w - ui::px(4.0, scale)).max(1.0),
        font_size: tokens.caption,
        color: theme.sidebar_text,
        bold: true,
    });
    labels.push(Label {
        text: truncate(&right_pct, right_w, tokens.caption),
        x: rect.right() - pad_x - right_w,
        y: rect.y + ui::px(6.0, scale),
        width: right_w,
        font_size: tokens.caption,
        color,
        bold: true,
    });

    let bar_y = rect.y + ui::px(24.0, scale);
    let bar_h = ui::px(6.0, scale);
    quads.push(Quad::rounded(
        rect.x + pad_x,
        bar_y,
        inner_w,
        bar_h,
        bar_h * 0.5,
        to_linear(theme.border, 0.9),
    ));
    let fill = (quota.used_percent / 100.0).clamp(0.0, 1.0);
    if fill > 0.0 {
        quads.push(Quad::rounded(
            rect.x + pad_x,
            bar_y,
            (inner_w * fill).max(bar_h),
            bar_h,
            bar_h * 0.5,
            to_linear(color, 1.0),
        ));
    }

    labels.push(Label {
        text: truncate(&quota.detail, inner_w, tokens.caption * 0.86),
        x: rect.x + pad_x,
        y: rect.y + ui::px(35.0, scale),
        width: inner_w,
        font_size: tokens.caption * 0.86,
        color: theme.sidebar_text_dim,
        bold: false,
    });
}

fn top_card_quotas(quotas: &[QuotaWindow]) -> Vec<&QuotaWindow> {
    if quotas.len() <= 2 {
        return quotas.iter().collect();
    }
    // Highlight the two highest-utilization windows while preserving their
    // natural order (so e.g. Gemini 5h & Claude/GPT 5h stay cleanly ordered).
    let mut ranked: Vec<usize> = (0..quotas.len()).collect();
    ranked.sort_by(|&a, &b| {
        quotas[b]
            .used_percent
            .total_cmp(&quotas[a].used_percent)
            .then_with(|| a.cmp(&b))
    });
    ranked.truncate(2);
    ranked.sort_unstable();
    ranked.into_iter().map(|i| &quotas[i]).collect()
}

fn quota_color(theme: &Theme, used_percent: f32) -> Rgb {
    if used_percent >= 85.0 {
        theme.ansi[1]
    } else if used_percent >= 65.0 {
        theme.ansi[3]
    } else {
        theme.ansi[2]
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_chip(
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    rect: Rect,
    text: &str,
    active: bool,
    hovered: bool,
    theme: &Theme,
    tokens: Tokens,
) {
    let scale = tokens.scale;
    quads.push(Quad::rounded(
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        4.0 * scale,
        to_linear(
            if active {
                ui::mix(theme.sidebar_active, theme.accent, 0.16)
            } else if hovered {
                theme.sidebar_hover
            } else {
                theme.background
            },
            1.0,
        ),
    ));
    labels.push(Label {
        text: truncate(text, rect.width - ui::px(14.0, scale), tokens.caption),
        x: rect.x + ui::px(8.0, scale),
        y: rect.y + (rect.height - tokens.caption * 1.35) / 2.0,
        width: (rect.width - ui::px(14.0, scale)).max(1.0),
        font_size: tokens.caption * 0.94,
        color: if active {
            theme.accent
        } else {
            theme.sidebar_text_dim
        },
        bold: active,
    });
}

fn short_path(path: &Path) -> String {
    let file = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    let parent = path
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned());
    match (parent, file) {
        (Some(parent), Some(file)) => format!("{parent}{}{file}", std::path::MAIN_SEPARATOR),
        (None, Some(file)) => file,
        _ => path.display().to_string(),
    }
}

fn preview_capacity(rect: Rect, tokens: Tokens) -> usize {
    let line_h = tokens.caption * 1.42;
    let start_y = rect.y + ui::px(22.0, tokens.scale);
    (((rect.bottom() - start_y - ui::px(6.0, tokens.scale)) / line_h)
        .floor()
        .max(0.0)) as usize
}

#[allow(clippy::too_many_arguments)]
fn draw_preview_box(
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
    rect: Rect,
    header: &str,
    lines: &[String],
    scroll: usize,
    theme: &Theme,
    tokens: Tokens,
) {
    let scale = tokens.scale;
    quads.push(Quad::rounded(
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        6.0 * scale,
        to_linear(
            ui::mix(theme.background, Rgb { r: 0, g: 0, b: 0 }, 0.28),
            1.0,
        ),
    ));
    let pad = ui::px(9.0, scale);
    let inner_w = (rect.width - pad * 2.0).max(1.0);

    let line_h = tokens.caption * 1.42;
    let start_y = rect.y + ui::px(22.0, scale);
    let max_lines = (((rect.bottom() - start_y - ui::px(6.0, scale)) / line_h)
        .floor()
        .max(0.0)) as usize;
    if max_lines == 0 {
        return;
    }

    let max_scroll = lines.len().saturating_sub(max_lines);
    let scroll = scroll.min(max_scroll);
    let end = lines.len() - scroll;
    let start = end.saturating_sub(max_lines);
    let header = if lines.len() > max_lines {
        format!("{header} · {}-{} of {}", start + 1, end, lines.len())
    } else {
        header.to_owned()
    };
    labels.push(Label {
        text: truncate(&header, inner_w, tokens.caption * 0.85),
        x: rect.x + pad,
        y: rect.y + ui::px(6.0, scale),
        width: inner_w,
        font_size: tokens.caption * 0.85,
        color: theme.sidebar_text_dim,
        bold: true,
    });

    for (idx, line) in lines[start..end].iter().enumerate() {
        labels.push(Label {
            text: truncate(line, inner_w, tokens.caption * 0.92),
            x: rect.x + pad,
            y: start_y + idx as f32 * line_h,
            width: inner_w,
            font_size: tokens.caption * 0.92,
            color: theme.foreground,
            bold: false,
        });
    }
}

fn matches_search(row: &AgentRow, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let contains = |value: &str| value.to_lowercase().contains(query);
    if contains(&row.display_name()) || contains(row.state.label()) {
        return true;
    }
    if row.message.as_deref().is_some_and(contains)
        || row.title.as_deref().is_some_and(contains)
        || row.tab_title.as_deref().is_some_and(contains)
        || row.git_branch.as_deref().is_some_and(contains)
        || row.command.as_deref().is_some_and(contains)
    {
        return true;
    }
    if let Some(cwd) = &row.cwd
        && contains(&cwd.to_string_lossy())
    {
        return true;
    }
    if let Some(pid) = row.pid
        && pid.to_string().contains(query)
    {
        return true;
    }
    false
}

fn sort_indices(indices: &mut [usize], rows: &[AgentRow], sort: SortBy) {
    match sort {
        SortBy::Priority => indices.sort_by_key(|&i| {
            let row = &rows[i];
            (
                Reverse(row.state.priority(row.seen)),
                row.is_external(),
                row.display_name(),
            )
        }),
        SortBy::Cpu => indices.sort_by_key(|&i| {
            let row = &rows[i];
            (
                Reverse(row.cpu_tenths.unwrap_or(0)),
                Reverse(row.memory_bytes.unwrap_or(0)),
                row.display_name(),
            )
        }),
        SortBy::Memory => indices.sort_by_key(|&i| {
            let row = &rows[i];
            (
                Reverse(row.memory_bytes.unwrap_or(0)),
                Reverse(row.cpu_tenths.unwrap_or(0)),
                row.display_name(),
            )
        }),
        SortBy::Uptime => indices.sort_by_key(|&i| {
            let row = &rows[i];
            let started = if row.started == 0 {
                u64::MAX
            } else {
                row.started
            };
            (started, row.display_name())
        }),
        SortBy::Name => indices.sort_by_key(|&i| {
            let row = &rows[i];
            (row.display_name(), row.pid.unwrap_or(u32::MAX))
        }),
    }
}

fn status_color(theme: &Theme, state: &AgentState) -> Rgb {
    match state {
        AgentState::Working => theme.ansi[6],
        AgentState::Blocked(_) | AgentState::Attention => theme.ansi[3],
        AgentState::Error => theme.ansi[1],
        AgentState::Done => theme.ansi[2],
        AgentState::Idle | AgentState::Detected => theme.sidebar_text_dim,
    }
}

fn format_memory(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes == 0 {
        "0 MB".into()
    } else if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{} MB", (bytes + MB / 2) / MB)
    } else {
        format!("{} KB", (bytes + KB / 2) / KB)
    }
}

fn format_cpu(tenths: u32) -> String {
    format!("{}.{}%", tenths / 10, tenths % 10)
}

fn truncate(text: &str, max_width: f32, font_size: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    let char_width = (font_size * 0.56).max(1.0);
    let max_chars = (max_width / char_width).floor().max(1.0) as usize;
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut result: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    result.push('…');
    result
}

fn elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 1 {
        "now".into()
    } else if seconds < 60 {
        format!("{seconds}s ago")
    } else if seconds < 3600 {
        format!("{}m ago", seconds / 60)
    } else {
        format!("{}h ago", seconds / 3600)
    }
}

fn duration_since(started: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(started);
    let seconds = now.saturating_sub(started);
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h {:02}m", seconds / 3600, (seconds % 3600) / 60)
    }
}

#[cfg(test)]
#[path = "tests/agent_window.rs"]
mod tests;
