use std::collections::{HashMap, HashSet, VecDeque};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

use alacritty_terminal::event::{Event, WindowSize};
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::term::TermMode;
use anyhow::Context;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
#[cfg(target_os = "macos")]
use winit::platform::macos::WindowAttributesExtMacOS;
use winit::window::{
    CursorIcon, Icon, ResizeDirection, Theme as WindowTheme, UserAttentionType, Window, WindowId,
};

use crate::agent_window::AgentWindow;
use crate::agents::{
    self, AgentChild, AgentId, AgentKind, AgentRow, AgentSnapshot, AgentSource, AgentState,
    AgentWatchRequest, DetectedAgent, kind_from_protocol_app,
};
use crate::complete;
use crate::complete::history::History;
use crate::config::{Config, RenderMode, config_path, save_font_size, save_theme};
use crate::diff_view::{DiffRow, DiffRowKind, build_diff_rows};
use crate::editor::{Editor, Pos as EditorPos};
use crate::event::UserEvent;
use crate::explorer::{FileExplorer, FileRow};
use crate::explorer_ops;
use crate::git::ops::{self as git_ops, Action as GitOpsAction};
use crate::git::refs::{self as git_refs, BranchInfo};
use crate::git_status::{self, GitStatus};
use crate::git_window::GitWindow;
use crate::highlight::{self, HighlightRequest, StyledSpan};
use crate::ide_window::{IDE_PANE_BASE, IdeWindow};
use crate::input;
use crate::layout::{
    DividerLayout, PANE_TOPBAR_HEIGHT, PaneLayout, Rect, TopbarButton, TopbarLayout,
    compute_layout_with_chrome, topbar_layout,
};
use crate::menu;
use crate::notify::{NotificationEvent, NotifyChannel, NotifyLimiter, NotifyUrgency, OsNotifier};
use crate::palette::{self, PaletteCommand, PaletteMode, PaletteState};
use crate::render::quads::Quad;
use crate::render::scene::{GhostText, Label, PaneLayer, Scene};
use crate::render::{
    CellMetrics, Renderer, SharedRenderResources, grid_size_for, start_font_worker,
};
use crate::review::{self, ReviewDetail, ReviewKind, ReviewSummary};
use crate::review_window::ReviewWindow;
use crate::session::{
    self, SavedDirection, SavedGrid, SavedLayout, SavedPane, SavedTab, SavedWindow,
    ScrollbackSource, SessionState, SessionWriter,
};
use crate::shell::quote::format_dropped_path;
use crate::shell::{ShellCatalog, TerminalProfile};
use crate::sidebar::{
    self, LayoutSpec, Sidebar, SidebarHit, SidebarLayout, SidebarMode, SidebarRow, TabSummary,
};
use crate::term::color::{Rgb, Theme, to_linear};
use crate::term::frame::{Background, CursorShapeKind, Frame, Row, Run};
use crate::term::links::{LinkStatCache, TerminalLink};
use crate::term::program_status::{BlockKind, NotificationSource, ProgramRecord, ProgramState};
use crate::term::{GridSize, SearchOptions, SearchQuery};
use crate::ui;
use crate::updater::{self, ReleaseInfo, UpdateCheckOutcome, UpdateInstallOutcome, UpdateStage};
use crate::workspace::{
    CloseOutcome, LayoutNode, Pane, PaneId, PaneRestore, SplitDirection, Tab, TabId, Workspace,
};

const GIT_STATUS_POLL_INTERVAL: Duration = Duration::from_secs(3);
const LIVE_SEARCH_INTERVAL: Duration = Duration::from_millis(100);
const APP_DEVELOPER: &str = "fiopans1";
const APP_REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const TITLE_BAR_HEIGHT: f32 = 36.0;
/// macOS keeps the native titlebar height so the standard traffic lights sit
/// centred in the bar we draw over the transparent titlebar.
const MACOS_TITLE_BAR_HEIGHT: f32 = 28.0;
/// Space reserved for the native traffic lights before the app identity.
const MACOS_TRAFFIC_LIGHTS_WIDTH: f32 = 72.0;

fn title_bar_height() -> f32 {
    if cfg!(target_os = "macos") {
        MACOS_TITLE_BAR_HEIGHT
    } else {
        TITLE_BAR_HEIGHT
    }
}

/// PTY creation is I/O bound but each shell also starts its own rc scripts.
/// A small cap keeps restored layouts responsive without spawning a process
/// storm or starving the renderer.
const MAX_CONCURRENT_PANE_SPAWNS: usize = 4;
/// Keystrokes typed into a pane that is still starting are held here instead of
/// being lost. The cap protects against a runaway paste into a dead pane.
const MAX_PENDING_INPUT_BYTES: usize = 8 * 1024;
/// If a shell produces no output at all, deliver queued input after this long
/// instead of waiting forever. Interactive shells normally flush on the first
/// prompt well before this.
const PENDING_INPUT_TIMEOUT: Duration = Duration::from_millis(1500);

pub struct App {
    proxy: EventLoopProxy<UserEvent>,
    config: Config,
    window: Option<WindowState>,
    review: Option<ReviewWindow>,
    git: Option<GitWindow>,
    agent: Option<AgentWindow>,
    ide: Option<IdeWindow>,
    shared_render: Option<SharedRenderResources>,
    _menu: Option<menu::MenuState>,
    config_modified: Option<SystemTime>,
    last_config_poll: Instant,
    harness_usage_generation: u64,
    update_check_generation: u64,
    update_install_generation: u64,
    notifier: OsNotifier,
    notify_limiter: NotifyLimiter,
}

impl App {
    pub fn new(proxy: EventLoopProxy<UserEvent>, config: Config) -> Self {
        log::info!(
            "config: render {:?}, scrollback {} active / {} hidden, budget {} MB",
            config.render_mode,
            config.scrollback_lines,
            config.hidden_scrollback_lines,
            config.scrollback_budget_mb
        );

        Self {
            proxy,
            config,
            window: None,
            review: None,
            git: None,
            agent: None,
            ide: None,
            shared_render: None,
            _menu: None,
            config_modified: config_modified_time(),
            last_config_poll: Instant::now(),
            harness_usage_generation: 0,
            update_check_generation: 0,
            update_install_generation: 0,
            notifier: OsNotifier::default(),
            notify_limiter: NotifyLimiter::default(),
        }
    }

    fn any_window_focused(&self) -> bool {
        self.window.as_ref().is_some_and(WindowState::is_focused)
            || self.ide.as_ref().is_some_and(IdeWindow::is_focused)
            || self.agent.as_ref().is_some_and(AgentWindow::is_focused)
            || self.git.as_ref().is_some_and(GitWindow::is_focused)
            || self.review.as_ref().is_some_and(ReviewWindow::is_focused)
    }

    fn dispatch_os_notifications(&mut self) {
        let main_events = self
            .window
            .as_mut()
            .map(WindowState::take_os_notifications)
            .unwrap_or_default();
        let ide_events = self
            .ide
            .as_mut()
            .map(IdeWindow::take_os_notifications)
            .unwrap_or_default();
        if main_events.is_empty() && ide_events.is_empty() {
            return;
        }
        let cfg = &self.config.notifications;
        if !cfg.enabled {
            return;
        }
        let app_focused = self.any_window_focused();
        let now = Instant::now();

        for event in main_events {
            if cfg.only_when_unfocused && app_focused {
                continue;
            }
            if !self.notify_limiter.should_dispatch(&event, cfg, now) {
                continue;
            }
            self.notifier.send(&event, cfg.sound);
            if cfg.request_attention
                && let Some(state) = &self.window
                && !state.is_focused()
            {
                state.request_attention(event.urgency);
            }
        }

        for event in ide_events {
            if cfg.only_when_unfocused && app_focused {
                continue;
            }
            if !self.notify_limiter.should_dispatch(&event, cfg, now) {
                continue;
            }
            self.notifier.send(&event, cfg.sound);
            if cfg.request_attention
                && let Some(ide) = &self.ide
                && !ide.is_focused()
            {
                ide.request_attention(event.urgency);
            }
        }
    }

    fn poll_config_reload(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_config_poll) < Duration::from_secs(1) {
            return;
        }
        self.last_config_poll = now;

        let Some(path) = config_path() else {
            return;
        };
        let Ok(modified) = std::fs::metadata(&path).and_then(|metadata| metadata.modified()) else {
            return;
        };
        if self.config_modified == Some(modified) {
            return;
        }

        let Some(new_config) = Config::try_load() else {
            self.config_modified = Some(modified);
            return;
        };
        let old = std::mem::replace(&mut self.config, new_config);
        self.config_modified = Some(modified);
        log::info!("reloaded config from {}", path.display());
        self.apply_config(&old);
        if let Some(state) = &mut self.window {
            state.show_toast(
                "Configuration reloaded",
                ToastKind::Info,
                Duration::from_millis(1800),
            );
        }
    }

    fn apply_config(&mut self, old: &Config) {
        if let Some(state) = &mut self.window {
            state.apply_config(old, &self.config);
            state.window.request_redraw();
        }
        if let Some(git) = &mut self.git {
            git.apply_config(&self.config);
        }
        if let Some(review) = &mut self.review {
            review.apply_config(&self.config);
        }
        if let Some(agent) = &mut self.agent {
            agent.apply_config(&self.config);
        }
        if self
            .agent
            .as_ref()
            .is_some_and(AgentWindow::is_subscriptions_view)
            && old.agents.subscriptions != self.config.agents.subscriptions
        {
            self.refresh_harness_usage();
        }
        if let Some(ide) = &mut self.ide {
            ide.apply_config(&self.config);
        }
        if !self.config.notifications.enabled || !self.config.notifications.request_attention {
            if let Some(state) = &self.window {
                state.clear_attention();
            }
            if let Some(ide) = &self.ide {
                ide.clear_attention();
            }
        }
    }

    /// Create a renderer for a secondary window, reusing the main window's
    /// GPU device and text atlas when shared rendering is enabled. If shared
    /// initialization fails, fall back to an isolated renderer so the window
    /// still opens.
    fn create_secondary_renderer(
        &self,
        window: &Arc<Window>,
        event_loop: &ActiveEventLoop,
        label: &str,
    ) -> Option<Renderer> {
        let shared = if self.config.render_mode == RenderMode::Shared {
            self.shared_render.clone()
        } else {
            None
        };

        match pollster::block_on(Renderer::new(
            window.clone(),
            event_loop,
            &self.config,
            shared.as_ref(),
        )) {
            Ok(renderer) => Some(renderer),
            Err(error) if shared.is_some() => {
                log::warn!(
                    "shared renderer for the {label} window failed; falling back to isolated: {error:#}"
                );
                match pollster::block_on(Renderer::new(
                    window.clone(),
                    event_loop,
                    &self.config,
                    None,
                )) {
                    Ok(renderer) => Some(renderer),
                    Err(error) => {
                        log::error!("failed to initialize the {label} renderer: {error:#}");
                        None
                    }
                }
            }
            Err(error) => {
                log::error!("failed to initialize the {label} renderer: {error:#}");
                None
            }
        }
    }

    fn open_review_window(&mut self, event_loop: &ActiveEventLoop, cwd: PathBuf) {
        if let Some(review) = &self.review {
            review.focus();
            return;
        }

        let attributes = Window::default_attributes()
            .with_title("Code Review — F-Terminal")
            .with_inner_size(LogicalSize::new(1280.0, 820.0))
            .with_min_inner_size(LogicalSize::new(720.0, 480.0))
            .with_theme(Some(WindowTheme::Dark))
            .with_visible(false);

        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                log::error!("failed to create the code review window: {error}");
                return;
            }
        };

        let Some(renderer) = self.create_secondary_renderer(&window, event_loop, "code review")
        else {
            return;
        };

        let review = ReviewWindow::new(
            window,
            renderer,
            cwd,
            self.proxy.clone(),
            self.config.forge_tokens.clone(),
            self.config.diff_view,
        );
        self.review = Some(review);
        if let Some(review) = &mut self.review {
            review.reveal(&self.config);
        }
        log::info!("opened code review window");
    }

    fn open_git_window(&mut self, event_loop: &ActiveEventLoop, cwd: PathBuf) {
        if let Some(git) = &self.git {
            git.focus();
            return;
        }

        let attributes = Window::default_attributes()
            .with_title("Git — F-Terminal")
            .with_inner_size(LogicalSize::new(1280.0, 820.0))
            .with_min_inner_size(LogicalSize::new(820.0, 520.0))
            .with_theme(Some(WindowTheme::Dark))
            .with_visible(false);

        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                log::error!("failed to create the git window: {error}");
                return;
            }
        };

        let Some(renderer) = self.create_secondary_renderer(&window, event_loop, "git") else {
            return;
        };

        let git = GitWindow::new(
            window,
            renderer,
            cwd,
            self.proxy.clone(),
            self.config.diff_view,
        );
        self.git = Some(git);
        if let Some(git) = &mut self.git {
            git.reveal(&self.config);
        }
        log::info!("opened git manager window");
    }

    fn refresh_harness_usage(&mut self) {
        self.harness_usage_generation = self.harness_usage_generation.wrapping_add(1);
        let generation = self.harness_usage_generation;
        if let Some(agent) = &mut self.agent {
            agent.set_usage_loading(true);
        }
        let agents_cfg = self.config.agents.clone();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("harness-usage".into())
            .spawn(move || {
                let now = crate::harness_usage::now_unix_secs();
                let report = Arc::new(crate::harness_usage::collect_usage_report(&agents_cfg, now));
                let _ = proxy.send_event(UserEvent::HarnessUsageLoaded { generation, report });
            });
        if let Err(error) = spawned {
            log::warn!("could not start harness usage scanner: {error}");
            if let Some(agent) = &mut self.agent {
                agent.set_usage_loading(false);
                agent.on_action_notice(format!("Could not scan harness usage: {error}"), true);
            }
        }
    }

    fn start_update_check(&mut self) {
        self.update_check_generation = self.update_check_generation.wrapping_add(1);
        let generation = self.update_check_generation;
        if let Some(state) = &mut self.window {
            state.on_update_check_started();
        }
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                let result = updater::check_for_updates(APP_VERSION);
                let _ = proxy.send_event(UserEvent::UpdateCheckFinished { generation, result });
            });
        if let Err(error) = spawned
            && let Some(state) = &mut self.window
        {
            state.on_update_check_finished(Err(format!("Could not start update check: {error}")));
        }
    }

    fn start_update_install(&mut self, release: ReleaseInfo) {
        self.update_install_generation = self.update_install_generation.wrapping_add(1);
        let generation = self.update_install_generation;
        if let Some(state) = &mut self.window {
            state.on_update_install_started(&release);
        }
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("update-install".into())
            .spawn(move || {
                let progress_proxy = proxy.clone();
                let result = updater::download_and_install_update(&release, |stage| {
                    let _ = progress_proxy
                        .send_event(UserEvent::UpdateInstallProgress { generation, stage });
                });
                let _ = proxy.send_event(UserEvent::UpdateInstallFinished { generation, result });
            });
        if let Err(error) = spawned
            && let Some(state) = &mut self.window
        {
            state.on_update_install_finished(Err(format!("Could not start updater: {error}")));
        }
    }

    fn open_agent_window(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(agent) = &self.agent {
            agent.focus();
            return;
        }

        let attributes = Window::default_attributes()
            .with_title("Agent Center — F-Terminal")
            .with_inner_size(LogicalSize::new(1140.0, 740.0))
            .with_min_inner_size(LogicalSize::new(760.0, 480.0))
            .with_theme(Some(WindowTheme::Dark))
            .with_visible(false);

        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                log::error!("failed to create the agent window: {error}");
                return;
            }
        };

        let Some(renderer) = self.create_secondary_renderer(&window, event_loop, "agent mode")
        else {
            return;
        };

        let agent = AgentWindow::new(window, renderer, self.proxy.clone());
        log::info!("opened agent mode window");
        self.agent = Some(agent);
        if let Some(state) = &mut self.window {
            state.force_agent_refresh(&self.config);
        }
        self.sync_agent_window();
        if let Some(agent) = &mut self.agent {
            agent.reveal(&self.config);
        }
    }

    fn open_ide_window(&mut self, event_loop: &ActiveEventLoop, cwd: PathBuf) {
        if let Some(ide) = &self.ide {
            ide.focus();
            return;
        }

        let started = Instant::now();
        let attributes = Window::default_attributes()
            .with_title("Agent IDE — F-Terminal")
            .with_inner_size(LogicalSize::new(1340.0, 820.0))
            .with_min_inner_size(LogicalSize::new(860.0, 540.0))
            .with_theme(Some(WindowTheme::Dark))
            .with_visible(false);

        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                log::error!("failed to create the Agent IDE window: {error}");
                return;
            }
        };
        let win_ms = started.elapsed();

        let render_started = Instant::now();
        let Some(renderer) = self.create_secondary_renderer(&window, event_loop, "agent ide")
        else {
            return;
        };
        let render_ms = render_started.elapsed();

        let shell_profile = self
            .window
            .as_ref()
            .map(|state| state.shells.default_profile().clone())
            .unwrap_or_else(|| {
                ShellCatalog::detect(self.config.shell.as_deref())
                    .default_profile()
                    .clone()
            });

        let state_started = Instant::now();
        let ide = IdeWindow::new(
            window,
            renderer,
            cwd,
            shell_profile,
            &self.config,
            self.proxy.clone(),
        );
        let state_ms = state_started.elapsed();

        self.ide = Some(ide);
        let reveal_started = Instant::now();
        if let Some(ide) = &mut self.ide {
            ide.reveal(&self.config);
        }
        log::info!(
            "opened Agent IDE window in {:?} (window {:?}, renderer {:?}, state {:?}, reveal {:?})",
            started.elapsed(),
            win_ms,
            render_ms,
            state_ms,
            reveal_started.elapsed(),
        );
    }

    fn focus_agent_pane(&mut self, pane: PaneId) {
        let Some(state) = &mut self.window else {
            return;
        };
        if state.focus_agent_pane(pane, &self.config) {
            state.window.focus_window();
        }
        self.sync_agent_window();
    }

    fn sync_agent_window(&mut self) {
        let Some(agent_window) = &mut self.agent else {
            return;
        };
        let Some(state) = &mut self.window else {
            return;
        };
        state.rebuild_agent_snapshot();
        let snapshot = state.agent_snapshot.clone();
        agent_window.apply_snapshot(snapshot);
    }

    fn focus_main(&self) {
        if let Some(window) = &self.window {
            window.window.focus_window();
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self._menu.is_none() {
            match menu::MenuState::install(self.proxy.clone()) {
                Ok(menu) => self._menu = Some(menu),
                Err(error) => log::warn!("failed to install the application menu: {error:#}"),
            }
        }

        if self.window.is_some() {
            return;
        }

        match WindowState::new(event_loop, &self.config, self.proxy.clone()) {
            Ok(window) => {
                if self.config.render_mode == RenderMode::Shared {
                    self.shared_render = Some(window.shared_render_resources());
                    log::info!("shared renderer enabled for secondary windows");
                }
                self.window = Some(window);
            }
            Err(error) => {
                log::error!("failed to start the terminal: {error:#}");
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let main_id = self.window.as_ref().map(|window| window.window_id());

        if Some(window_id) == main_id {
            let Some(state) = &mut self.window else {
                return;
            };

            if matches!(event, WindowEvent::CloseRequested) {
                state.request_close(event_loop, &self.config);
                return;
            }

            state.on_window_event(event, event_loop, &self.config);
            state.sync_terminal_focus();
            return;
        }

        if self
            .git
            .as_ref()
            .is_some_and(|git| git.window_id() == window_id)
        {
            if matches!(event, WindowEvent::CloseRequested) {
                self.git = None;
                self.focus_main();
                return;
            }

            let close_requested = {
                let Some(git) = &mut self.git else {
                    return;
                };
                git.on_window_event(event, &self.config);
                git.close_requested()
            };

            if close_requested {
                self.git = None;
                self.focus_main();
            }
            return;
        }

        if self
            .ide
            .as_ref()
            .is_some_and(|ide| ide.window_id() == window_id)
        {
            if matches!(event, WindowEvent::CloseRequested) {
                self.ide = None;
                self.focus_main();
                return;
            }

            let close_requested = {
                let Some(ide) = &mut self.ide else {
                    return;
                };
                ide.handle_event(event, &self.config);
                ide.close_requested()
            };

            if close_requested {
                self.ide = None;
                self.focus_main();
            }
            return;
        }

        if self
            .agent
            .as_ref()
            .is_some_and(|agent| agent.window_id() == window_id)
        {
            if matches!(event, WindowEvent::CloseRequested) {
                self.agent = None;
                self.focus_main();
                return;
            }

            let close_requested = {
                let Some(agent) = &mut self.agent else {
                    return;
                };
                agent.on_window_event(event, &self.config);
                agent.close_requested()
            };

            if close_requested {
                self.agent = None;
                self.focus_main();
            }
            return;
        }

        if !self
            .review
            .as_ref()
            .is_some_and(|review| review.window_id() == window_id)
        {
            return;
        }

        if matches!(event, WindowEvent::CloseRequested) {
            self.review = None;
            self.focus_main();
            return;
        }

        let close_requested = {
            let Some(review) = &mut self.review else {
                return;
            };
            review.on_window_event(event, &self.config);
            review.close_requested()
        };

        if close_requested {
            self.review = None;
            self.focus_main();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::OpenCodeReview { cwd } => {
                self.open_review_window(event_loop, cwd);
                return;
            }
            UserEvent::OpenGitManager { cwd } => {
                self.open_git_window(event_loop, cwd);
                return;
            }
            UserEvent::OpenAgentMode => {
                self.open_agent_window(event_loop);
                return;
            }
            UserEvent::OpenAgentSubscriptions => {
                self.open_agent_window(event_loop);
                if let Some(agent) = &mut self.agent {
                    agent.open_subscriptions();
                }
                self.refresh_harness_usage();
                return;
            }
            UserEvent::RefreshHarnessUsage => {
                self.refresh_harness_usage();
                return;
            }
            UserEvent::HarnessUsageLoaded { generation, report } => {
                if generation == self.harness_usage_generation
                    && let Some(agent) = &mut self.agent
                {
                    agent.apply_usage_report(report);
                }
                return;
            }
            UserEvent::CheckForUpdates => {
                self.start_update_check();
                return;
            }
            UserEvent::UpdateCheckFinished { generation, result } => {
                if generation == self.update_check_generation
                    && let Some(state) = &mut self.window
                {
                    state.on_update_check_finished(result);
                }
                return;
            }
            UserEvent::InstallUpdate { release } => {
                self.start_update_install(*release);
                return;
            }
            UserEvent::UpdateInstallProgress { generation, stage } => {
                if generation == self.update_install_generation
                    && let Some(state) = &mut self.window
                {
                    state.on_update_install_progress(stage);
                }
                return;
            }
            UserEvent::UpdateInstallFinished { generation, result } => {
                if generation == self.update_install_generation {
                    let restarting = matches!(result, Ok(UpdateInstallOutcome::Restarting));
                    if restarting {
                        self.review = None;
                        self.git = None;
                        self.agent = None;
                        self.ide = None;
                    }
                    if let Some(state) = &mut self.window {
                        state.on_update_install_finished(result);
                        if restarting {
                            state.request_close(event_loop, &self.config);
                        }
                    } else if restarting {
                        event_loop.exit();
                    }
                }
                return;
            }
            UserEvent::OpenAgentIde { cwd } => {
                self.open_ide_window(event_loop, cwd);
                return;
            }
            UserEvent::IdePtySpawnReady => {
                if let Some(ide) = &mut self.ide {
                    ide.drain_pty_spawns(&self.config);
                }
                return;
            }
            UserEvent::PtyReady { pane } if pane.0 >= IDE_PANE_BASE => {
                if let Some(ide) = &mut self.ide {
                    ide.on_pty_ready(pane);
                }
                self.dispatch_os_notifications();
                return;
            }
            UserEvent::Term { pane, event } if pane.0 >= IDE_PANE_BASE => {
                if let Some(ide) = &mut self.ide {
                    ide.on_term_event(pane, event);
                }
                self.dispatch_os_notifications();
                return;
            }
            UserEvent::IdeExplorerLoaded {
                root,
                scan_id,
                rows,
                error,
            } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_explorer_loaded(root, scan_id, rows, error, &self.config);
                }
                return;
            }
            UserEvent::IdeDiffLoaded {
                cwd,
                generation,
                result,
            } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_diff_loaded(cwd, generation, result, &self.config);
                }
                return;
            }
            UserEvent::IdeHighlight {
                path,
                revision,
                spans,
            } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_highlight(path, revision, spans);
                }
                return;
            }
            UserEvent::IdeWorkspaceIndexed {
                root,
                generation,
                files,
            } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_workspace_indexed(root, generation, files);
                }
                return;
            }
            UserEvent::IdeProjectSearchLoaded {
                root,
                generation,
                query,
                result,
            } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_project_search_loaded(root, generation, query, result, &self.config);
                }
                return;
            }
            UserEvent::IdeGitStatusLoaded {
                root,
                generation,
                statuses,
            } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_git_status_loaded(root, generation, statuses);
                }
                return;
            }
            UserEvent::IdeDefinitionResolved {
                request_id,
                symbol,
                origin_path,
                origin_row,
                origin_col,
                result,
            } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_definition_resolved(
                        request_id,
                        symbol,
                        origin_path,
                        origin_row,
                        origin_col,
                        result,
                        &self.config,
                    );
                }
                return;
            }
            UserEvent::IdeGitGutterLoaded {
                path,
                revision,
                diff,
            } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_git_gutter_loaded(path, revision, diff);
                }
                return;
            }
            UserEvent::IdeFormatFinished {
                path,
                revision,
                save_after,
                result,
            } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_format_finished(path, revision, save_after, result, &self.config);
                }
                return;
            }
            UserEvent::IdeFilesChanged {
                root,
                modified_files,
                tree_changed,
            } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_files_changed(root, modified_files, tree_changed, &self.config);
                }
                return;
            }
            UserEvent::IdeProjectReplaceFinished { root, result } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_project_replace_finished(root, result, &self.config);
                }
                return;
            }
            UserEvent::IdeLsp(event) => {
                if let Some(ide) = &mut self.ide {
                    ide.on_lsp_event(event, &self.config);
                }
                return;
            }
            UserEvent::AgentTaskCreated { result } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_agent_task_created(result, &self.config);
                }
                return;
            }
            UserEvent::AgentTaskDeleted { task_id, result } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_agent_task_deleted(&task_id, result, &self.config);
                }
                return;
            }
            UserEvent::AgentTaskMerged {
                task_id,
                strategy,
                result,
            } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_agent_task_merged(&task_id, strategy, result);
                }
                return;
            }
            UserEvent::AgentTaskCommitted { task_id, result } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_agent_task_committed(&task_id, result);
                }
                return;
            }
            UserEvent::TaskPullRequestCreated { task_id, result } => {
                if let Some(ide) = &mut self.ide {
                    ide.on_task_pr_created(&task_id, result);
                }
                return;
            }
            UserEvent::FocusAgentPane { pane } => {
                self.focus_agent_pane(pane);
                return;
            }
            UserEvent::RefreshAgents => {
                if let Some(state) = &mut self.window {
                    state.force_agent_refresh(&self.config);
                    state.window.request_redraw();
                }
                self.sync_agent_window();
                if let Some(agent) = &self.agent {
                    agent.request_redraw();
                }
                return;
            }
            UserEvent::SetFontSize(size) => {
                let size = size.clamp(6.0, 48.0);
                if (self.config.font_size - size).abs() < f32::EPSILON {
                    return;
                }
                self.config.font_size = size;
                if let Some(state) = &mut self.window {
                    state.apply_font_size(&self.config);
                }
                if let Some(review) = &mut self.review {
                    review.apply_config(&self.config);
                }
                if let Some(git) = &mut self.git {
                    git.apply_config(&self.config);
                }
                if let Some(agent) = &mut self.agent {
                    agent.apply_config(&self.config);
                }
                if let Some(ide) = &mut self.ide {
                    ide.apply_config(&self.config);
                }
                if let Err(error) = save_font_size(size) {
                    log::warn!("could not save font size: {error}");
                }
                return;
            }
            UserEvent::SetTheme { name, persist } => {
                let Some(canonical) = Theme::canonical_name(&name) else {
                    return;
                };
                let Some(palette) = Theme::from_name(canonical) else {
                    return;
                };
                let changed = self.config.theme_name != canonical;
                if changed {
                    let old = self.config.clone();
                    self.config.theme_name = canonical.to_owned();
                    self.config.theme = palette;
                    self.apply_config(&old);
                }
                if persist {
                    match save_theme(canonical) {
                        Ok(()) => {
                            self.config_modified = config_modified_time();
                            if let Some(state) = &mut self.window {
                                let label = Theme::PRESETS
                                    .iter()
                                    .find(|(id, _)| *id == canonical)
                                    .map(|(_, label)| *label)
                                    .unwrap_or(canonical);
                                state.show_toast(
                                    format!("Theme: {label}"),
                                    ToastKind::Success,
                                    Duration::from_millis(1800),
                                );
                            }
                        }
                        Err(error) => {
                            log::warn!("could not save theme: {error}");
                            if let Some(state) = &mut self.window {
                                state.show_toast(
                                    "Could not save theme to config.toml",
                                    ToastKind::Error,
                                    Duration::from_millis(2600),
                                );
                            }
                        }
                    }
                }
                return;
            }
            UserEvent::KillAgent { pid } => {
                if let Some(agent) = &mut self.agent {
                    agent.on_kill_requested(pid);
                }
                let proxy = self.proxy.clone();
                let spawned =
                    std::thread::Builder::new()
                        .name("agent-kill".into())
                        .spawn(move || {
                            let result = agents::terminate_process(pid);
                            let _ = proxy.send_event(UserEvent::AgentKilled { pid, result });
                        });
                if let Err(error) = spawned
                    && let Some(agent) = &mut self.agent
                {
                    agent.on_agent_killed(
                        pid,
                        &Err(format!("could not start the kill worker: {error}")),
                    );
                }
                return;
            }
            UserEvent::AgentKilled { pid, result } => {
                if let Some(agent) = &mut self.agent {
                    agent.on_agent_killed(pid, &result);
                }
                if result.is_ok() {
                    if let Some(state) = &mut self.window {
                        state.force_agent_refresh(&self.config);
                        state.window.request_redraw();
                    }
                    self.sync_agent_window();
                }
                return;
            }
            UserEvent::SendAgentInput { pane, bytes, label } => {
                let sent = self
                    .window
                    .as_mut()
                    .is_some_and(|state| state.send_agent_input(pane, &bytes));
                if let Some(agent) = &mut self.agent {
                    if sent {
                        agent.on_action_notice(format!("Sent to pane {}: {label}", pane.0), false);
                    } else {
                        agent.on_action_notice(
                            format!("Pane {} is no longer available", pane.0),
                            true,
                        );
                    }
                }
                if sent {
                    if let Some(state) = &mut self.window {
                        state.window.request_redraw();
                    }
                    self.sync_agent_window();
                }
                return;
            }
            UserEvent::LaunchAgent { kind, cwd } => {
                let launched = self
                    .window
                    .as_mut()
                    .and_then(|state| state.launch_agent(&kind, cwd, &self.config));
                if let Some(agent) = &mut self.agent {
                    if let Some(pane) = launched {
                        agent.on_action_notice(
                            format!(
                                "Launching {} in pane {} (Enter to focus)",
                                kind.label(),
                                pane.0
                            ),
                            false,
                        );
                    } else {
                        agent.on_action_notice(format!("Could not launch {}", kind.label()), true);
                    }
                }
                if launched.is_some() {
                    if let Some(state) = &mut self.window {
                        state.force_agent_refresh(&self.config);
                        state.window.request_redraw();
                    }
                    self.sync_agent_window();
                }
                return;
            }
            UserEvent::MarkAgentSeen { id } => {
                if let Some(state) = &mut self.window {
                    state.mark_agent_seen(&id);
                    state.window.request_redraw();
                }
                if let Some(agent) = &mut self.agent {
                    agent.on_action_notice("Marked as seen".into(), false);
                }
                self.sync_agent_window();
                return;
            }
            UserEvent::MarkAllAgentsSeen => {
                let marked = self
                    .window
                    .as_mut()
                    .map(|state| {
                        let count = state.mark_all_agents_seen();
                        state.window.request_redraw();
                        count
                    })
                    .unwrap_or(0);
                if let Some(agent) = &mut self.agent {
                    let text = if marked == 0 {
                        "There were no pending notifications to mark".into()
                    } else {
                        format!("{marked} agent(s) marked as seen")
                    };
                    agent.on_action_notice(text, false);
                }
                self.sync_agent_window();
                return;
            }
            UserEvent::AgentsDetected {
                generation,
                panes,
                external,
            } => {
                let include_previews = self.agent.is_some();
                let changed = if let Some(state) = &mut self.window {
                    state.on_agents_detected(generation, panes, external, include_previews)
                } else {
                    false
                };
                self.sync_agent_window();
                self.dispatch_os_notifications();
                if changed && let Some(state) = &self.window {
                    state.window.request_redraw();
                }
                return;
            }
            UserEvent::ReviewListLoaded {
                window_id,
                request_id,
                result,
            } => {
                if let Some(review) = &mut self.review
                    && review.window_id() == window_id
                {
                    review.apply_list(request_id, result);
                }
                return;
            }
            UserEvent::ReviewLoaded {
                window_id,
                request_id,
                result,
            } => {
                if let Some(review) = &mut self.review
                    && review.window_id() == window_id
                {
                    review.apply_detail(request_id, result);
                }
                return;
            }
            UserEvent::ReviewFileReverted {
                window_id,
                request_id,
                path,
                result,
            } => {
                if let Some(review) = &mut self.review
                    && review.window_id() == window_id
                {
                    review.apply_revert(request_id, path, result);
                }
                return;
            }
            UserEvent::PullRequestsLoaded {
                window_id,
                request_id,
                result,
            } => {
                if let Some(review) = &mut self.review
                    && review.window_id() == window_id
                {
                    review.apply_pull_requests(request_id, result);
                }
                return;
            }
            UserEvent::GitSnapshotLoaded {
                window_id,
                request_id,
                result,
            } => {
                if let Some(git) = &mut self.git
                    && git.window_id() == window_id
                {
                    git.apply_snapshot(request_id, result);
                }
                return;
            }
            UserEvent::GitStatusLoaded {
                window_id,
                request_id,
                result,
            } => {
                if let Some(git) = &mut self.git
                    && git.window_id() == window_id
                {
                    git.apply_status(request_id, result);
                }
                return;
            }
            UserEvent::GitDetailLoaded {
                window_id,
                request_id,
                result,
            } => {
                if let Some(git) = &mut self.git
                    && git.window_id() == window_id
                {
                    git.apply_detail(request_id, result);
                }
                return;
            }
            UserEvent::GitOperationFinished {
                window_id,
                request_id,
                result,
            } => {
                if let Some(git) = &mut self.git
                    && git.window_id() == window_id
                {
                    git.apply_operation(request_id, result);
                }
                return;
            }
            UserEvent::Menu(menu::Action::CodeReview) => {
                let cwd = if let Some(state) = &mut self.window {
                    state.refresh_cwds(&self.config);
                    state.focused_cwd()
                } else {
                    default_directory()
                };
                self.open_review_window(event_loop, cwd);
                return;
            }
            UserEvent::Menu(menu::Action::GitManager) => {
                let cwd = if let Some(state) = &mut self.window {
                    state.refresh_cwds(&self.config);
                    state.focused_cwd()
                } else {
                    default_directory()
                };
                self.open_git_window(event_loop, cwd);
                return;
            }
            UserEvent::Menu(menu::Action::AgentMode) => {
                self.open_agent_window(event_loop);
                return;
            }
            UserEvent::Menu(menu::Action::AgentIdeMode) => {
                let cwd = if let Some(state) = &mut self.window {
                    state.refresh_cwds(&self.config);
                    state.focused_cwd()
                } else {
                    default_directory()
                };
                self.open_ide_window(event_loop, cwd);
                return;
            }
            UserEvent::Menu(menu::Action::Quit) => {
                if let Some(state) = &mut self.window {
                    state.request_close(event_loop, &self.config);
                } else {
                    event_loop.exit();
                }
                return;
            }
            _ => {}
        }

        let Some(state) = &mut self.window else {
            return;
        };

        match event {
            UserEvent::PtyReady { pane } => state.ready_ptys.push_back(pane),
            UserEvent::PaneSpawnReady => {
                state.drain_spawns(&self.config);
            }
            UserEvent::Term { pane, event } => {
                state.on_term_event(pane, event, event_loop, &self.config);
                self.dispatch_os_notifications();
            }
            UserEvent::Menu(action) => state.dispatch_menu(action, &self.config),
            UserEvent::Highlight {
                generation,
                revision,
                spans,
            } => state.on_highlight(generation, revision, spans),
            UserEvent::GitStatus { panes, cwd, status } => {
                state.on_git_status(panes, cwd, status);
            }
            UserEvent::BranchesLoaded { pane, cwd, result } => {
                state.on_branches_loaded(pane, cwd, result);
            }
            UserEvent::BranchCheckedOut {
                pane,
                cwd,
                branch,
                result,
            } => {
                state.on_branch_checked_out(pane, cwd, branch, result);
            }
            UserEvent::WorkingDiffLoaded {
                pane,
                cwd,
                generation,
                result,
            } => {
                state.on_working_diff_loaded(pane, cwd, generation, result);
            }
            UserEvent::WorkingDiffReverted {
                pane,
                cwd,
                path,
                result,
            } => {
                state.on_working_diff_reverted(pane, cwd, path, result);
            }
            UserEvent::CompletionCommands(commands) => {
                state.on_completion_commands(commands, &self.config);
            }
            UserEvent::CompletionHistory(history) => {
                state.on_completion_history(history);
            }
            UserEvent::ShellProfiles(profiles) => {
                state.on_shell_profiles(profiles, &self.config);
            }
            UserEvent::ExplorerLoaded {
                root,
                scan_id,
                rows,
                error,
            } => {
                state.on_explorer_loaded(root, scan_id, rows, error, &self.config);
            }
            UserEvent::OpenCodeReview { .. }
            | UserEvent::OpenGitManager { .. }
            | UserEvent::ReviewListLoaded { .. }
            | UserEvent::ReviewLoaded { .. }
            | UserEvent::ReviewFileReverted { .. }
            | UserEvent::PullRequestsLoaded { .. }
            | UserEvent::GitSnapshotLoaded { .. }
            | UserEvent::GitStatusLoaded { .. }
            | UserEvent::GitDetailLoaded { .. }
            | UserEvent::GitOperationFinished { .. }
            | UserEvent::OpenAgentMode
            | UserEvent::OpenAgentSubscriptions
            | UserEvent::RefreshHarnessUsage
            | UserEvent::HarnessUsageLoaded { .. }
            | UserEvent::OpenAgentIde { .. }
            | UserEvent::IdePtySpawnReady
            | UserEvent::IdeExplorerLoaded { .. }
            | UserEvent::IdeDiffLoaded { .. }
            | UserEvent::IdeHighlight { .. }
            | UserEvent::IdeWorkspaceIndexed { .. }
            | UserEvent::IdeProjectSearchLoaded { .. }
            | UserEvent::IdeGitStatusLoaded { .. }
            | UserEvent::IdeDefinitionResolved { .. }
            | UserEvent::IdeGitGutterLoaded { .. }
            | UserEvent::IdeFormatFinished { .. }
            | UserEvent::IdeFilesChanged { .. }
            | UserEvent::IdeProjectReplaceFinished { .. }
            | UserEvent::IdeLsp(_)
            | UserEvent::AgentTaskCreated { .. }
            | UserEvent::AgentTaskDeleted { .. }
            | UserEvent::AgentTaskMerged { .. }
            | UserEvent::AgentTaskCommitted { .. }
            | UserEvent::TaskPullRequestCreated { .. }
            | UserEvent::FocusAgentPane { .. }
            | UserEvent::AgentsDetected { .. }
            | UserEvent::RefreshAgents
            | UserEvent::KillAgent { .. }
            | UserEvent::AgentKilled { .. }
            | UserEvent::SendAgentInput { .. }
            | UserEvent::LaunchAgent { .. }
            | UserEvent::MarkAgentSeen { .. }
            | UserEvent::MarkAllAgentsSeen
            | UserEvent::SetFontSize(_)
            | UserEvent::SetTheme { .. }
            | UserEvent::CheckForUpdates
            | UserEvent::UpdateCheckFinished { .. }
            | UserEvent::InstallUpdate { .. }
            | UserEvent::UpdateInstallProgress { .. }
            | UserEvent::UpdateInstallFinished { .. } => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let mut wait = Duration::from_millis(750);
        let agent_open = self.agent.is_some();

        if let Some(state) = &mut self.window {
            state.drain_pty_output(event_loop, &self.config);
            state.poll_background(&self.config, agent_open);
            state.poll_agent_watcher(&self.config, agent_open);
            state.drain_spawns(&self.config);
            state.sync_terminal_focus();
            state.flush_stale_pending_input();
            if state
                .toast
                .as_ref()
                .is_some_and(|toast| Instant::now() >= toast.until)
            {
                state.toast = None;
                state.window.request_redraw();
            }
            let now_bell = Instant::now();
            let prev_bells = state.pane_bells.len();
            state.pane_bells.retain(|_, until| now_bell < *until);
            if state.pane_bells.len() != prev_bells {
                state.window.request_redraw();
            }
            state.autosave_session(&self.config);
            if state
                .search
                .as_ref()
                .is_some_and(|search| search.dirty && Instant::now() >= search.refresh_at)
            {
                state.refresh_search();
            }
            if agent_open
                && state.agent_preview_dirty
                && state.last_agent_preview_sync.elapsed() >= Duration::from_millis(800)
            {
                state.agent_preview_dirty = false;
                state.last_agent_preview_sync = Instant::now();
                state.agents_dirty = true;
            }
            if state.agents_dirty && state.rebuild_agent_snapshot_inner(agent_open) {
                state.window.request_redraw();
            }
            wait = state.next_wake();
        }
        self.dispatch_os_notifications();

        if let Some(ide) = &mut self.ide
            && let Some(ide_wait) = ide.tick(&self.config)
        {
            wait = wait.min(ide_wait);
        }

        if let Some(agent) = &mut self.agent {
            agent.tick();
            wait = wait.min(Duration::from_secs(1));
        }
        if agent_open {
            self.sync_agent_window();
        }

        if let Some(git) = &mut self.git {
            git.poll();
            wait = wait.min(git.next_wake());
        }

        self.poll_config_reload();
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + wait.min(Duration::from_secs(1)),
        ));
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(state) = &mut self.window {
            // The event loop can stop before every queued `PtyReady` event was
            // delivered, so pull any buffered output before snapshotting the
            // session. Otherwise the last screen changes are lost on restore.
            state.flush_pending_output();
            state.save_session(&self.config, true);
        }
    }
}

struct ViewLayout {
    sidebar: SidebarLayout,
    title_bar: TitleBarLayout,
    panes: Vec<PaneLayout>,
    dividers: Vec<DividerLayout>,
    /// Right-side panel layout, used by the editor or the working diff.
    editor: Option<EditorLayout>,
}

impl ViewLayout {
    fn empty() -> Self {
        Self {
            sidebar: SidebarLayout::empty(),
            title_bar: TitleBarLayout::default(),
            panes: Vec::new(),
            dividers: Vec::new(),
            editor: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TitleButton {
    Palette,
    Git,
    Review,
    Agents,
    Ide,
    About,
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Copy, Debug, Default)]
struct TitleBarLayout {
    rect: Rect,
    drag: Rect,
    icon: Rect,
    title: Rect,
    palette: Rect,
    git: Rect,
    review: Rect,
    agents: Rect,
    ide: Rect,
    about: Rect,
    minimize: Rect,
    maximize: Rect,
    close: Rect,
}

#[derive(Clone, Copy, Debug)]
struct AboutLayout {
    rect: Rect,
    update: Rect,
    update_detail: Option<Rect>,
    github: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AboutAction {
    Update,
    Github,
}

#[derive(Clone, Debug, Default)]
enum UpdateUiState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        checked_at: Instant,
    },
    Available {
        release: ReleaseInfo,
        checked_at: Instant,
    },
    Installing {
        release: ReleaseInfo,
        stage: UpdateStage,
    },
    OpenedInstaller {
        version: String,
        message: String,
    },
    Failed {
        message: String,
        release: Option<ReleaseInfo>,
    },
}

impl UpdateUiState {
    fn is_busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Installing { .. })
    }

    fn is_clickable(&self) -> bool {
        !self.is_busy()
    }

    fn should_auto_check(&self) -> bool {
        const RECHECK_INTERVAL: Duration = Duration::from_secs(15 * 60);
        match self {
            Self::Idle | Self::Failed { release: None, .. } => true,
            Self::UpToDate { checked_at } | Self::Available { checked_at, .. } => {
                checked_at.elapsed() >= RECHECK_INTERVAL
            }
            Self::Checking
            | Self::Installing { .. }
            | Self::OpenedInstaller { .. }
            | Self::Failed {
                release: Some(_), ..
            } => false,
        }
    }

    fn detail_line(&self) -> Option<&str> {
        match self {
            Self::OpenedInstaller { message, .. } | Self::Failed { message, .. } => {
                Some(message.as_str())
            }
            Self::Available { release, .. } if release.asset.is_none() => {
                Some("No automatic installer for this OS — opens GitHub")
            }
            _ => None,
        }
    }
}

fn title_bar_layout(x: f32, width: f32, height: f32, scale: f32) -> TitleBarLayout {
    if width <= 1.0 || height <= 1.0 {
        return TitleBarLayout::default();
    }

    let scale = scale.max(0.5);
    let custom_controls = !cfg!(target_os = "macos");
    let close_width = (46.0 * scale).round().max(28.0);
    let button_width = (40.0 * scale).round().max(26.0);
    let about_size = (28.0 * scale)
        .round()
        .min((height - 4.0 * scale).max(1.0))
        .max((18.0 * scale).round());
    let padding = (8.0 * scale).round().max(4.0);
    let icon_size = (24.0 * scale)
        .round()
        .min((height - 8.0 * scale).max(1.0))
        .max((12.0 * scale).round());
    let leading = if cfg!(target_os = "macos") {
        (MACOS_TRAFFIC_LIGHTS_WIDTH * scale).round()
    } else {
        padding
    };

    let (close, maximize, minimize, about) = if custom_controls {
        let close = Rect::new(x + width - close_width, 0.0, close_width, height);
        let maximize = Rect::new(close.x - button_width, 0.0, button_width, height);
        let minimize = Rect::new(maximize.x - button_width, 0.0, button_width, height);
        let about = Rect::new(
            minimize.x - about_size - padding,
            ((height - about_size) / 2.0).max(0.0),
            about_size,
            about_size,
        );
        (close, maximize, minimize, about)
    } else {
        let about = Rect::new(
            x + width - about_size - padding,
            ((height - about_size) / 2.0).max(0.0),
            about_size,
            about_size,
        );
        (Rect::default(), Rect::default(), Rect::default(), about)
    };

    let icon = Rect::new(
        x + leading,
        ((height - icon_size) / 2.0).max(0.0),
        icon_size,
        icon_size,
    );
    let title_x = icon.right() + (8.0 * scale).max(4.0);
    let chip_h = (20.0 * scale)
        .round()
        .min((height - 6.0 * scale).max(12.0))
        .max(14.0);
    let chip_y = ((height - chip_h) * 0.5).max(0.0);
    let chip_gap = (5.0 * scale).round().max(3.0);
    let palette_w = (74.0 * scale).round();
    let git_w = (36.0 * scale).round();
    let review_w = (54.0 * scale).round();
    let agents_w = (60.0 * scale).round();
    let ide_w = (40.0 * scale).round();
    let chips_total =
        palette_w + git_w + review_w + agents_w + ide_w + chip_gap * 5.0 + 12.0 * scale;
    let min_title_room = 135.0 * scale;
    let (palette, git, review, agents, ide, right_limit) =
        if about.x - title_x >= chips_total + min_title_room {
            let ide = Rect::new(about.x - chip_gap - ide_w, chip_y, ide_w, chip_h);
            let agents = Rect::new(ide.x - chip_gap - agents_w, chip_y, agents_w, chip_h);
            let review = Rect::new(agents.x - chip_gap - review_w, chip_y, review_w, chip_h);
            let git = Rect::new(review.x - chip_gap - git_w, chip_y, git_w, chip_h);
            let palette = Rect::new(git.x - chip_gap - palette_w, chip_y, palette_w, chip_h);
            (palette, git, review, agents, ide, palette.x)
        } else if about.x - title_x >= palette_w + ide_w + chip_gap * 2.0 + min_title_room {
            let ide = Rect::new(about.x - chip_gap - ide_w, chip_y, ide_w, chip_h);
            let palette = Rect::new(ide.x - chip_gap - palette_w, chip_y, palette_w, chip_h);
            (
                palette,
                Rect::default(),
                Rect::default(),
                Rect::default(),
                ide,
                palette.x,
            )
        } else {
            (
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                Rect::default(),
                about.x,
            )
        };

    let title = Rect::new(
        title_x,
        0.0,
        (right_limit - title_x - (8.0 * scale).max(4.0)).max(1.0),
        height,
    );
    // macOS keeps the native traffic lights in the leading area, so dragging
    // starts after them.
    let drag_start = if custom_controls { x } else { icon.x };
    let drag = Rect::new(drag_start, 0.0, (right_limit - drag_start).max(0.0), height);

    TitleBarLayout {
        rect: Rect::new(x, 0.0, width, height),
        drag,
        icon,
        title,
        palette,
        git,
        review,
        agents,
        ide,
        about,
        minimize,
        maximize,
        close,
    }
}

impl TitleBarLayout {
    fn button_at(&self, x: f32, y: f32) -> Option<TitleButton> {
        if self.close.contains(x, y) {
            Some(TitleButton::Close)
        } else if self.maximize.contains(x, y) {
            Some(TitleButton::Maximize)
        } else if self.minimize.contains(x, y) {
            Some(TitleButton::Minimize)
        } else if self.about.contains(x, y) {
            Some(TitleButton::About)
        } else if self.ide.contains(x, y) {
            Some(TitleButton::Ide)
        } else if self.agents.contains(x, y) {
            Some(TitleButton::Agents)
        } else if self.review.contains(x, y) {
            Some(TitleButton::Review)
        } else if self.git.contains(x, y) {
            Some(TitleButton::Git)
        } else if self.palette.contains(x, y) {
            Some(TitleButton::Palette)
        } else {
            None
        }
    }

    fn is_drag_area(&self, x: f32, y: f32) -> bool {
        self.drag.contains(x, y)
    }
}

/// Reserved `PaneLayer::id` for the editor line-number gutter.
const EDITOR_GUTTER_LAYER_ID: u64 = u64::MAX - 2;

#[derive(Clone, Copy, Debug, Default)]
struct EditorFindLayout {
    bar: Rect,
    toggle_replace: Rect,
    find_input: Rect,
    case_btn: Rect,
    prev_btn: Rect,
    next_btn: Rect,
    close_btn: Rect,
    replace_input: Rect,
    replace_btn: Rect,
    replace_all_btn: Rect,
}

/// Layout shared by the editor and the embedded working-diff panel.
#[derive(Clone, Copy, Debug)]
struct EditorLayout {
    panel: Rect,
    header: Rect,
    find_bar: Option<EditorFindLayout>,
    gutter: Rect,
    gutter_digits: usize,
    text: Rect,
    close: Rect,
    divider: Rect,
    split_area: Rect,
    padding: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Terminal,
    Editor,
    Diff,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImeTarget {
    Terminal(PaneId),
    Search(PaneId),
    Editor,
    EditorFind,
    FilePrompt,
}

struct ImePreedit {
    target: ImeTarget,
    text: String,
    cursor: Option<(usize, usize)>,
}

struct MouseGrab {
    pane: PaneId,
    buttons: Vec<MouseButton>,
    cell: (usize, usize),
}

#[derive(Clone, Copy, Debug)]
enum FocusDirection {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug)]
enum DragState {
    Split(u64),
    Editor,
    EditorSelection,
    Sidebar,
    Pane(PaneDrag),
    PaneScroll(PaneId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug)]
struct Toast {
    message: String,
    kind: ToastKind,
    until: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SearchBarButton {
    Case,
    WholeWord,
    Regex,
    Prev,
    Next,
    Close,
}

#[derive(Clone, Copy, Debug)]
struct SearchBarLayout {
    rect: Rect,
    case: Rect,
    whole_word: Rect,
    regex: Rect,
    prev: Rect,
    next: Rect,
    close: Rect,
}

impl SearchBarLayout {
    fn button_at(&self, x: f32, y: f32) -> Option<SearchBarButton> {
        if self.close.contains(x, y) {
            Some(SearchBarButton::Close)
        } else if self.next.contains(x, y) {
            Some(SearchBarButton::Next)
        } else if self.prev.contains(x, y) {
            Some(SearchBarButton::Prev)
        } else if self.regex.contains(x, y) {
            Some(SearchBarButton::Regex)
        } else if self.whole_word.contains(x, y) {
            Some(SearchBarButton::WholeWord)
        } else if self.case.contains(x, y) {
            Some(SearchBarButton::Case)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FooterPart {
    Cwd,
    Branch,
    Changes,
    Agent,
}

#[derive(Clone, Copy, Debug)]
struct PaneScrollHit {
    track: Rect,
    jump_chip: Option<Rect>,
    history: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarHeaderButton {
    Collapse,
    Mode,
    New,
    Profiles,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EditorSnapshot {
    revision: u64,
    lines: usize,
    scroll_row: usize,
    scroll_col: usize,
    cursor_row: usize,
    cursor_col: usize,
    selection_anchor: Option<EditorPos>,
}

#[derive(Clone, Copy, Debug)]
struct PaneDrag {
    pane: PaneId,
    source_tab: TabId,
    start_cursor: PhysicalPosition<f64>,
    active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneDragTarget {
    /// Dropping on the centre of another pane swaps both terminals.
    Swap { tab: TabId, pane: PaneId },
    /// Dropping on a pane edge moves the pane there.
    MoveSide {
        tab: TabId,
        pane: PaneId,
        direction: SplitDirection,
    },
    /// Dropping on a sidebar session moves the pane to that tab.
    Tab(TabId),
}

#[derive(Clone, Copy, Debug)]
struct SidebarDrag {
    tab: TabId,
    start_y: f32,
    active: bool,
    target: usize,
}

#[derive(Clone, Copy, Debug)]
struct ManualResize {
    direction: ResizeDirection,
    start_cursor: PhysicalPosition<f64>,
    start_position: PhysicalPosition<i32>,
    start_size: PhysicalSize<u32>,
    min_width: f32,
    min_height: f32,
}

#[derive(Clone, Debug)]
struct RenameState {
    tab: TabId,
    text: String,
}

#[derive(Clone, Copy, Debug)]
struct TabMenu {
    tab: TabId,
    anchor: (f32, f32),
    selected: usize,
}

#[derive(Clone, Copy, Debug)]
struct TabMenuLayout {
    rect: Rect,
    rows: [Rect; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarFileAction {
    NewFile,
    NewFolder,
    Rename,
    Duplicate,
    CopyPath,
    CopyRelativePath,
    Delete,
}

impl SidebarFileAction {
    const ALL: [Self; 7] = [
        Self::NewFile,
        Self::NewFolder,
        Self::Rename,
        Self::Duplicate,
        Self::CopyPath,
        Self::CopyRelativePath,
        Self::Delete,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::NewFile => "New File…",
            Self::NewFolder => "New Folder…",
            Self::Rename => "Rename…",
            Self::Duplicate => "Duplicate",
            Self::CopyPath => "Copy Path",
            Self::CopyRelativePath => "Copy Relative Path",
            Self::Delete => "Delete",
        }
    }

    fn is_danger(self) -> bool {
        matches!(self, Self::Delete)
    }
}

#[derive(Clone, Debug)]
struct FileMenu {
    path: PathBuf,
    is_dir: bool,
    anchor: (f32, f32),
    selected: usize,
}

#[derive(Clone, Debug)]
struct FileMenuLayout {
    rect: Rect,
    rows: [Rect; 7],
}

#[derive(Clone, Debug)]
enum FilePromptKind {
    NewFile {
        parent: PathBuf,
    },
    NewFolder {
        parent: PathBuf,
    },
    Rename {
        path: PathBuf,
        is_dir: bool,
    },
    ConfirmDelete {
        path: PathBuf,
        is_dir: bool,
        display_name: String,
    },
}

#[derive(Clone, Debug)]
struct FilePrompt {
    kind: FilePromptKind,
    input: String,
}

#[derive(Clone, Copy, Debug)]
struct FilePromptLayout {
    card: Rect,
    input: Rect,
    btn_cancel: Rect,
    btn_confirm: Rect,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum EditorFindField {
    #[default]
    Find,
    Replace,
}

#[derive(Clone, Debug, Default)]
struct EditorFindState {
    open: bool,
    replace_open: bool,
    focused: bool,
    focus_field: EditorFindField,
    query: String,
    replace_query: String,
    case_sensitive: bool,
    matches: Vec<crate::ide_search::FileMatch>,
    current: usize,
}

struct SearchState {
    pane: PaneId,
    query: String,
    options: SearchOptions,
    compiled: Option<SearchQuery>,
    regex_error: Option<String>,
    matches: Vec<std::ops::RangeInclusive<Point>>,
    current: usize,
    dirty: bool,
    refresh_at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditorSwitchChoice {
    Save,
    Discard,
    Cancel,
}

impl EditorSwitchChoice {
    const ALL: [Self; 3] = [Self::Save, Self::Discard, Self::Cancel];

    fn label(self) -> &'static str {
        match self {
            Self::Save => "Save",
            Self::Discard => "Discard",
            Self::Cancel => "Cancel",
        }
    }
}

struct EditorSwitch {
    path: PathBuf,
    target_line: Option<usize>,
    target_col: Option<usize>,
    selected: usize,
    hovered: Option<EditorSwitchChoice>,
    save_failed: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct LinkHover {
    pane: PaneId,
    link: TerminalLink,
    range: std::ops::RangeInclusive<Point>,
}

struct WindowState {
    window: Arc<Window>,
    renderer: Renderer,
    workspace: Workspace,
    proxy: EventLoopProxy<UserEvent>,
    clipboard: Option<arboard::Clipboard>,
    sidebar: Sidebar,
    sidebar_width: f32,
    sidebar_divider_hovered: bool,
    sidebar_header_hover: Option<SidebarHeaderButton>,
    sidebar_drag: Option<SidebarDrag>,
    manual_resize: Option<ManualResize>,
    last_sidebar_click: Option<(Instant, TabId)>,
    rename: Option<RenameState>,
    tab_menu: Option<TabMenu>,
    file_menu: Option<FileMenu>,
    file_prompt: Option<FilePrompt>,
    editor_find: EditorFindState,
    title_hover: Option<TitleButton>,
    last_title_click: Option<Instant>,
    about_open: bool,
    about_hover: Option<AboutAction>,
    update_state: UpdateUiState,
    palette: Option<PaletteState>,
    search: Option<SearchState>,
    search_bar_hover: Option<SearchBarButton>,
    hovered_divider: Option<u64>,
    hovered_link: Option<LinkHover>,
    link_stat_cache: LinkStatCache,
    file_drop_hover: bool,
    footer_hover: Option<(PaneId, FooterPart)>,
    pane_scroll_hits: HashMap<PaneId, PaneScrollHit>,
    scroll_bottom_hover: Option<PaneId>,
    pane_bells: HashMap<PaneId, Instant>,
    view: ViewLayout,
    modifiers: ModifiersState,
    window_focused: bool,
    cursor_position: PhysicalPosition<f64>,
    cursor_icon: CursorIcon,
    scroll_accumulators: HashMap<PaneId, f32>,
    drag: Option<DragState>,
    pane_drag_target: Option<PaneDragTarget>,
    topbar_hover: Option<(PaneId, Option<TopbarButton>)>,
    topbar_pressed: bool,
    last_topbar_click: Option<(Instant, PaneId)>,
    selecting: Option<PaneId>,
    mouse_grab: Option<MouseGrab>,
    mouse_cell: Option<(PaneId, usize, usize)>,
    last_click: Option<(Instant, Point, PaneId)>,
    processes: Option<System>,
    agent_watch_tx: Option<Sender<AgentWatchRequest>>,
    agent_watch_generation: u64,
    agent_watch_pending: bool,
    last_agent_poll: Instant,
    detected_agents: Vec<DetectedAgent>,
    external_agents: Vec<DetectedAgent>,
    agent_snapshot: Arc<AgentSnapshot>,
    agent_times: HashMap<AgentId, u64>,
    seen_agents: HashSet<AgentId>,
    agent_notifications: HashMap<PaneId, PaneNotification>,
    last_notified_agent_states: HashMap<AgentId, AgentState>,
    pending_os_notifications: Vec<NotificationEvent>,
    hook_log: agents::HookLog,
    hook_states: HashMap<PaneId, HookState>,
    agents_dirty: bool,
    agent_preview_dirty: bool,
    last_agent_preview_sync: Instant,
    explorer: FileExplorer,
    explorer_scan_id: u64,
    explorer_pinned: bool,
    explorer_pane: Option<PaneId>,
    editor: Option<Editor>,
    editor_switch: Option<EditorSwitch>,
    last_editor_click: Option<(Instant, usize, usize, u8)>,
    highlight_tx: Option<Sender<HighlightRequest>>,
    highlight_generation: u64,
    highlight_sent_generation: u64,
    highlight_revision_seen: u64,
    highlight_due: Option<Instant>,
    highlight_in_flight: bool,
    highlight_in_flight_since: Option<Instant>,
    highlight_in_flight_generation: u64,
    dirty_panes: HashSet<PaneId>,
    frame_cache: HashMap<PaneId, Arc<Frame>>,
    frame_dominant: HashMap<PaneId, Rgb>,
    editor_frame_cache: Option<Arc<Frame>>,
    /// Rows that need reshaping for the editor. `None` means all rows.
    editor_dirty_rows: Option<Vec<usize>>,
    /// Vertical scroll shift in rows since the last rendered editor frame.
    editor_scroll_shift: i32,
    editor_gutter_cache: Option<Arc<Frame>>,
    editor_gutter_dirty: bool,
    editor_gutter_dirty_rows: Option<Vec<usize>>,
    editor_gutter_scroll_shift: i32,
    editor_scroll_accum_y: f32,
    editor_scroll_accum_x: f32,
    diff_frame_cache: Option<Arc<Frame>>,
    quad_scratch: Vec<Quad>,
    label_scratch: Vec<Label>,
    editor_dirty: bool,
    last_cwd_poll: Instant,
    last_git_poll: Instant,
    git_in_flight: HashSet<PaneId>,
    footer_hits: HashMap<PaneId, FooterHits>,
    prompt_trims: HashMap<PaneId, Vec<PromptTrim>>,
    branch_menu: Option<BranchMenu>,
    diff_view: Option<DiffView>,
    diff_generation: u64,
    editor_ratio: f32,
    pending_spawns: HashMap<PaneId, PendingSpawn>,
    spawner: PaneSpawner,
    /// Input typed before a pane produces output, flushed once terminal modes
    /// are known.
    pending_input: HashMap<PaneId, Vec<PendingInputChunk>>,
    pending_input_since: HashMap<PaneId, Instant>,
    toast: Option<Toast>,
    ready_ptys: VecDeque<PaneId>,
    pty_output_scratch: Vec<u8>,
    /// Pane currently reported as focused to its terminal application.
    focus_reported: Option<PaneId>,
    /// Spawn failures shown in the pane placeholder until the user retries.
    spawn_errors: HashMap<PaneId, String>,
    shells: ShellCatalog,
    focus: Focus,
    ime_preedit: Option<ImePreedit>,
    ime_enabled: bool,
    completion: complete::Engine,
    completion_view: Option<CompletionView>,
    completion_open: bool,
    completion_selected: usize,
    popup_occlusion: Vec<Occlusion>,
    session_writer: Option<SessionWriter>,
    session_transient: bool,
    next_session_key: u64,
    last_session_save: Instant,
    last_scrollback_save: Instant,
    scrollback_queue: Vec<PaneId>,
    last_saved_session: Option<SessionState>,
    saved_scrollback: HashMap<PaneId, u64>,
}

#[derive(Clone, Debug)]
struct CompletionView {
    pane: PaneId,
    row: usize,
    col: usize,
    /// Command text after the prompt, used to reject stale suggestions.
    line: String,
    cwd: PathBuf,
    options: complete::Options,
    candidates: Vec<complete::Candidate>,
    typed_line: usize,
    typed_token: usize,
    right_limit: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct FooterHits {
    cwd: Option<Rect>,
    branch: Option<Rect>,
    changes: Option<Rect>,
    agent: Option<Rect>,
}

#[derive(Clone, Copy, Debug)]
struct PromptTrim {
    row: usize,
    columns: usize,
}

#[derive(Clone, Debug)]
struct PaneNotification {
    title: Option<String>,
    message: Option<String>,
    at: Instant,
}

#[derive(Clone, Debug)]
struct HookState {
    state: AgentState,
    message: Option<String>,
    at: Instant,
}

#[derive(Clone, Debug)]
struct BranchMenu {
    pane: PaneId,
    cwd: PathBuf,
    branches: Vec<BranchInfo>,
    selected: usize,
    loading: bool,
    error: Option<String>,
    busy: Option<String>,
}

#[derive(Clone, Copy, Debug)]
struct BranchMenuLayout {
    rect: Rect,
    list: Rect,
    row_height: f32,
    visible_rows: usize,
    offset: usize,
    message: Option<Rect>,
}

type FrameEntry = (PaneId, Rect, Arc<Frame>, Rgb, Option<Vec<usize>>);
type BuiltFrame = (PaneId, Arc<Frame>, Rgb, Option<Vec<PromptTrim>>);
type Occlusion = (PaneId, usize, usize, usize, usize);

#[derive(Clone, Debug)]
struct DiffView {
    pane: PaneId,
    cwd: PathBuf,
    /// Repository root resolved when the diff was loaded. Revert commands run
    /// from here so paths are always repository-relative.
    repo: Option<PathBuf>,
    generation: u64,
    loading: bool,
    error: Option<String>,
    detail: Option<ReviewDetail>,
    rows: Vec<DiffRow>,
    max_cols: usize,
    scroll_row: usize,
    scroll_col: usize,
    /// File waiting for a second click/Enter before its changes are reverted.
    pending_revert: Option<usize>,
    reverting: bool,
    status: Option<(String, bool)>,
}

#[derive(Clone, Debug)]
struct PendingSpawn {
    cwd: PathBuf,
    profile_id: String,
    session_key: u64,
    scrollback: Option<PathBuf>,
    initial_command: Option<String>,
    /// Grid saved by the previous session. Used to start the shell before the
    /// renderer is ready; `None` falls back to spawning after layout.
    grid: Option<GridSize>,
}

/// Everything a worker thread needs to build one pane without borrowing the
/// UI state.
struct SpawnRequest {
    pane_id: PaneId,
    grid: GridSize,
    profile: TerminalProfile,
    fallback_profile: TerminalProfile,
    cwd: PathBuf,
    fallback_cwd: PathBuf,
    session_key: u64,
    scrollback: Option<PathBuf>,
    cached_status: Option<GitStatus>,
    scrollback_lines: usize,
    shell_integration: bool,
}

/// Input typed before a pane has produced output. Keys are kept semantic so
/// they can be encoded with the terminal modes the shell enables during its
/// startup, and pastes are wrapped with bracketed-paste markers if supported.
enum PendingInputChunk {
    Bytes(Vec<u8>),
    Key {
        event: winit::event::KeyEvent,
        modifiers: ModifiersState,
        option_as_meta: bool,
    },
    Paste(String),
}

impl PendingInputChunk {
    fn weight(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Key { .. } => 64,
            Self::Paste(text) => text.len(),
        }
    }

    fn fits(&self, queued_bytes: usize) -> bool {
        self.weight() <= MAX_PENDING_INPUT_BYTES.saturating_sub(queued_bytes)
    }
}

type SpawnOutcome = (PaneId, anyhow::Result<Pane>);

/// Bounded background spawner. Workers send finished panes through a channel;
/// a cheap `UserEvent::PaneSpawnReady` wakes the UI so it can drain them.
struct PaneSpawner {
    proxy: EventLoopProxy<UserEvent>,
    tx: Sender<SpawnOutcome>,
    rx: Receiver<SpawnOutcome>,
    queue: VecDeque<SpawnRequest>,
    in_flight: HashSet<PaneId>,
}

impl PaneSpawner {
    fn new(proxy: EventLoopProxy<UserEvent>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            proxy,
            tx,
            rx,
            queue: VecDeque::new(),
            in_flight: HashSet::new(),
        }
    }

    fn is_active(&self, pane: PaneId) -> bool {
        self.in_flight.contains(&pane) || self.queue.iter().any(|request| request.pane_id == pane)
    }

    fn schedule(&mut self, request: SpawnRequest, focused: bool) {
        if self.is_active(request.pane_id) {
            if focused
                && let Some(index) = self
                    .queue
                    .iter()
                    .position(|queued| queued.pane_id == request.pane_id)
            {
                let queued = self.queue.remove(index).expect("index from position");
                self.queue.push_front(queued);
            }
            return;
        }
        if focused {
            self.queue.push_front(request);
        } else {
            self.queue.push_back(request);
        }
    }

    fn pump(&mut self) {
        while self.in_flight.len() < MAX_CONCURRENT_PANE_SPAWNS {
            let Some(request) = self.queue.pop_front() else {
                break;
            };
            let pane_id = request.pane_id;
            self.in_flight.insert(pane_id);
            let tx = self.tx.clone();
            let proxy = self.proxy.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("pane-spawn-{}", pane_id.0))
                .spawn(move || {
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        build_pane(request, proxy.clone())
                    }))
                    .unwrap_or_else(|_| {
                        (
                            pane_id,
                            Err(anyhow::anyhow!("the pane spawn worker panicked")),
                        )
                    });
                    let _ = tx.send(outcome);
                    let _ = proxy.send_event(UserEvent::PaneSpawnReady);
                });
            if let Err(error) = spawned {
                self.in_flight.remove(&pane_id);
                let message = format!("could not start the pane spawn worker: {error}");
                let _ = self.tx.send((pane_id, Err(anyhow::anyhow!(message))));
                let _ = self.proxy.send_event(UserEvent::PaneSpawnReady);
            }
        }
    }

    fn drain(&mut self) -> Vec<SpawnOutcome> {
        let mut outcomes = Vec::new();
        while let Ok(outcome) = self.rx.try_recv() {
            outcomes.push(outcome);
        }
        for (pane, _) in &outcomes {
            self.in_flight.remove(pane);
        }
        outcomes
    }

    fn cancel(&mut self, pane: PaneId) {
        self.queue.retain(|request| request.pane_id != pane);
        // The worker cannot be interrupted, but releasing its slot lets the
        // remaining panes start. Its late outcome is discarded by the layout
        // check in `drain_spawns`.
        self.in_flight.remove(&pane);
    }

    fn retain_queued(&mut self, mut keep: impl FnMut(PaneId) -> bool) {
        self.queue.retain(|request| keep(request.pane_id));
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_request_from_pending(
    pane_id: PaneId,
    grid: GridSize,
    spawn: &PendingSpawn,
    shells: &ShellCatalog,
    fallback_profile: &TerminalProfile,
    fallback_cwd: &Path,
    cached_status: Option<GitStatus>,
    scrollback_lines: usize,
    shell_integration: bool,
) -> SpawnRequest {
    let profile = shells
        .get(&spawn.profile_id)
        .cloned()
        .unwrap_or_else(|| fallback_profile.clone());
    SpawnRequest {
        pane_id,
        grid,
        profile,
        fallback_profile: fallback_profile.clone(),
        cwd: spawn.cwd.clone(),
        fallback_cwd: fallback_cwd.to_path_buf(),
        session_key: spawn.session_key,
        scrollback: spawn.scrollback.clone(),
        cached_status,
        scrollback_lines,
        shell_integration,
    }
}

/// Start shells for the active tab before the renderer exists, using the grid
/// saved by the previous session. Panes without a saved grid are spawned by
/// `sync_layout` once the real layout is known.
fn schedule_early_spawns(
    spawner: &mut PaneSpawner,
    workspace: &Workspace,
    pending: &HashMap<PaneId, PendingSpawn>,
    shells: &ShellCatalog,
    config: &Config,
) -> usize {
    let Some(tab) = workspace.active_tab() else {
        return 0;
    };
    let focused = tab.focused;
    let fallback_profile = shells.default_profile().clone();
    let fallback_cwd = default_directory();
    let mut requests = Vec::new();
    for pane_id in tab.leaves() {
        if workspace.pane(pane_id).is_some() {
            continue;
        }
        let Some(spawn) = pending.get(&pane_id) else {
            continue;
        };
        let Some(grid) = spawn.grid else {
            continue;
        };
        requests.push(spawn_request_from_pending(
            pane_id,
            grid,
            spawn,
            shells,
            &fallback_profile,
            &fallback_cwd,
            None,
            config.scrollback_lines,
            config.shell_integration,
        ));
    }
    let count = requests.len();
    requests.sort_by_key(|request| (request.pane_id != focused, request.pane_id.0));
    for request in requests {
        let is_focused = request.pane_id == focused;
        spawner.schedule(request, is_focused);
    }
    spawner.pump();
    count
}

fn build_pane(request: SpawnRequest, proxy: EventLoopProxy<UserEvent>) -> SpawnOutcome {
    let pane_id = request.pane_id;
    let restore = PaneRestore {
        session_key: request.session_key,
        scrollback: request.scrollback.as_deref(),
    };
    let result = Pane::new(
        pane_id,
        request.grid,
        proxy.clone(),
        &request.profile,
        request.cwd.clone(),
        restore,
        request.scrollback_lines,
        request.shell_integration,
    )
    .or_else(|error| {
        log::warn!(
            "failed to spawn pane {} with {} in {}: {error:#}; retrying with defaults",
            pane_id.0,
            request.profile.name,
            request.cwd.display()
        );
        Pane::new(
            pane_id,
            request.grid,
            proxy,
            &request.fallback_profile,
            request.fallback_cwd,
            restore,
            request.scrollback_lines,
            request.shell_integration,
        )
        .with_context(|| format!("failed to spawn fallback shell for pane {}", pane_id.0))
    });

    match result {
        Ok(mut pane) => {
            if pane.cwd.as_deref() == Some(request.cwd.as_path()) {
                pane.git_status = request.cached_status;
            }
            (pane_id, Ok(pane))
        }
        Err(error) => (pane_id, Err(error)),
    }
}

struct RestoredWorkspace {
    pending: HashMap<PaneId, PendingSpawn>,
    next_key: u64,
    collapsed: HashSet<TabId>,
}

fn restore_workspace(
    workspace: &mut Workspace,
    shells: &mut ShellCatalog,
    session: Option<&SessionState>,
    default_dir: &Path,
    restore_scrollback: bool,
) -> RestoredWorkspace {
    let mut pending = HashMap::new();
    let mut next_key = 1u64;
    let mut collapsed = HashSet::new();

    if let Some(session) = session {
        for tab in &session.tabs {
            if tab.panes.is_empty() {
                continue;
            }
            let layout = convert_saved_layout(&tab.layout);
            let Some((_tab_id, pane_ids)) = workspace.restore_terminal(
                &layout,
                tab.panes.len(),
                tab.focused,
                tab.title.clone(),
                tab.pinned,
                tab.custom_title.clone(),
            ) else {
                continue;
            };

            for (pane_id, saved) in pane_ids.iter().zip(&tab.panes) {
                let profile_id = if shells.restore_profile(&saved.profile_id) {
                    saved.profile_id.clone()
                } else {
                    shells.default_id.clone()
                };
                let cwd = saved
                    .cwd
                    .as_deref()
                    .map(PathBuf::from)
                    .filter(|path| restore_cwd(path))
                    .unwrap_or_else(|| default_dir.to_path_buf());
                let scrollback = restore_scrollback
                    .then(|| session::scrollback_path(saved.key))
                    .flatten()
                    .filter(|path| path.is_file());
                pending.insert(
                    *pane_id,
                    PendingSpawn {
                        cwd,
                        profile_id,
                        session_key: saved.key,
                        scrollback,
                        initial_command: saved.initial_command.clone(),
                        grid: saved
                            .grid
                            .filter(|grid| grid.is_valid())
                            .map(|grid| GridSize {
                                cols: grid.cols,
                                lines: grid.lines,
                            }),
                    },
                );
                next_key = next_key.max(saved.key.saturating_add(1));
            }
        }

        for index in &session.collapsed_tabs {
            if let Some(tab) = workspace.tabs.get(*index) {
                collapsed.insert(tab.id);
            }
        }
        if !workspace.tabs.is_empty() {
            workspace.select_index(session.active_tab.min(workspace.tabs.len() - 1));
        }
    }

    if workspace.tabs.is_empty() {
        let (_tab_id, pane_id) = workspace.create_terminal();
        pending.insert(
            pane_id,
            PendingSpawn {
                cwd: default_dir.to_path_buf(),
                profile_id: shells.default_id.clone(),
                session_key: next_key,
                scrollback: None,
                initial_command: None,
                grid: None,
            },
        );
        next_key += 1;
    }

    RestoredWorkspace {
        pending,
        next_key,
        collapsed,
    }
}

fn convert_saved_layout(layout: &SavedLayout) -> crate::workspace::LayoutSpec {
    use crate::workspace::LayoutSpec;

    match layout {
        SavedLayout::Leaf { index } => LayoutSpec::Leaf(*index),
        SavedLayout::Split {
            direction,
            ratio,
            first,
            second,
        } => LayoutSpec::Split {
            direction: match direction {
                SavedDirection::Left => SplitDirection::Left,
                SavedDirection::Right => SplitDirection::Right,
                SavedDirection::Up => SplitDirection::Up,
                SavedDirection::Down => SplitDirection::Down,
            },
            ratio: *ratio,
            first: Box::new(convert_saved_layout(first)),
            second: Box::new(convert_saved_layout(second)),
        },
    }
}

fn saved_layout(
    layout: &crate::workspace::LayoutNode,
    indices: &HashMap<PaneId, usize>,
) -> Option<SavedLayout> {
    use crate::workspace::LayoutNode;

    match layout {
        LayoutNode::Leaf(pane) => Some(SavedLayout::Leaf {
            index: *indices.get(pane)?,
        }),
        LayoutNode::Split(split) => Some(SavedLayout::Split {
            direction: match split.direction {
                SplitDirection::Left => SavedDirection::Left,
                SplitDirection::Right => SavedDirection::Right,
                SplitDirection::Up => SavedDirection::Up,
                SplitDirection::Down => SavedDirection::Down,
            },
            ratio: split.ratio,
            first: Box::new(saved_layout(&split.first, indices)?),
            second: Box::new(saved_layout(&split.second, indices)?),
        }),
    }
}

fn restore_cwd(path: &Path) -> bool {
    let text = path.to_string_lossy();
    text.starts_with(r"\\wsl$\") || text.starts_with(r"\\wsl.localhost\") || path.is_dir()
}

fn position_is_visible(event_loop: &ActiveEventLoop, x: i32, y: i32) -> bool {
    event_loop.available_monitors().any(|monitor| {
        let position = monitor.position();
        let size = monitor.size();
        let right = position.x.saturating_add(size.width as i32);
        let bottom = position.y.saturating_add(size.height as i32);
        x >= position.x && x < right && y >= position.y && y < bottom
    })
}

impl WindowState {
    pub fn window_id(&self) -> WindowId {
        self.window.id()
    }

    fn shared_render_resources(&self) -> SharedRenderResources {
        self.renderer.shared_resources()
    }

    fn new(
        event_loop: &ActiveEventLoop,
        config: &Config,
        proxy: EventLoopProxy<UserEvent>,
    ) -> anyhow::Result<Self> {
        let startup = Instant::now();
        let session_started = Instant::now();
        let saved_session = config.restore_session.then(session::load).flatten();
        // The lock only decides whether this process may write. A read-only
        // session directory (or another running instance) must not hide an
        // otherwise readable workspace.
        let session_writer = config.restore_session.then(SessionWriter::new).flatten();
        log::debug!("session load took {:?}", session_started.elapsed());
        let saved_window = saved_session
            .as_ref()
            .and_then(|session| session.window.as_ref());

        // The cold font scan is one of the longest startup tasks; start it
        // before creating the window so it overlaps every other early phase.
        let font_worker = match start_font_worker(config.font_family.clone()) {
            Ok(worker) => Some(worker),
            Err(error) => {
                log::warn!("failed to start the font worker: {error}");
                None
            }
        };

        let icon_started = Instant::now();
        let icon = window_icon();
        log::debug!("window icon decoded in {:?}", icon_started.elapsed());
        let mut attributes = Window::default_attributes()
            .with_title("F-Terminal")
            .with_decorations(cfg!(target_os = "macos"))
            .with_window_icon(icon)
            .with_inner_size(LogicalSize::new(1100.0, 700.0))
            .with_min_inner_size(LogicalSize::new(520.0, 260.0))
            .with_theme(Some(WindowTheme::Dark))
            .with_visible(false);
        #[cfg(target_os = "macos")]
        {
            // Keep the native window (traffic lights, resize, shadow and
            // fullscreen) but hand the titlebar band to the app. The standard
            // buttons stay visible; only the background and title are hidden.
            attributes = attributes
                .with_titlebar_transparent(true)
                .with_fullsize_content_view(true)
                .with_title_hidden(true);
        }
        if let Some(saved) = saved_window {
            if saved.width >= 520.0 && saved.height >= 260.0 {
                attributes =
                    attributes.with_inner_size(LogicalSize::new(saved.width, saved.height));
            }
            if let (Some(x), Some(y)) = (saved.x, saved.y)
                && position_is_visible(event_loop, x, y)
            {
                attributes = attributes.with_position(PhysicalPosition::new(x, y));
            }
        }
        let working_directory = default_directory();
        log::info!("working directory: {}", working_directory.display());
        let shells_started = Instant::now();
        let mut shells = ShellCatalog::detect(config.shell.as_deref());
        log::debug!("shell profiles detected in {:?}", shells_started.elapsed());
        log::info!(
            "detected {} shell profile(s), default: {}",
            shells.profiles.len(),
            shells.default_profile().name
        );
        log::debug!(
            "shell profiles: {}",
            shells
                .profiles
                .iter()
                .map(|profile| profile.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );

        let restore_started = Instant::now();
        let mut workspace = Workspace::new();
        let restored = restore_workspace(
            &mut workspace,
            &mut shells,
            saved_session.as_ref(),
            &working_directory,
            config.restore_scrollback,
        );
        log::debug!("workspace restored in {:?}", restore_started.elapsed());
        let pending_spawns = restored.pending;
        let next_session_key = restored.next_key;
        let collapsed_tabs = restored.collapsed;
        let explorer_root = workspace
            .focused_pane()
            .and_then(|id| pending_spawns.get(&id))
            .map(|spawn| spawn.cwd.clone())
            .unwrap_or_else(|| working_directory.clone());

        // Start shells for panes whose previous grid is known while the GPU
        // and font system initialise. They do not block the first frame.
        let mut spawner = PaneSpawner::new(proxy.clone());
        let early_started = Instant::now();
        let early =
            schedule_early_spawns(&mut spawner, &workspace, &pending_spawns, &shells, config);
        log::debug!(
            "scheduled {early} early pane spawn(s) in {:?}",
            early_started.elapsed()
        );

        let window_started = Instant::now();
        let window = Arc::new(event_loop.create_window(attributes)?);
        window.set_ime_allowed(true);
        if saved_window.is_some_and(|saved| saved.maximized) {
            window.set_maximized(true);
        }
        log::debug!("window created in {:?}", window_started.elapsed());

        let render_started = Instant::now();
        let renderer = pollster::block_on(Renderer::new_with_font_worker(
            window.clone(),
            event_loop,
            config,
            None,
            font_worker,
        ))?;
        log::info!(
            "renderer ready in {:?} (init {:?})",
            startup.elapsed(),
            render_started.elapsed()
        );

        let agent_watch_tx = if config.agents.enabled {
            agents::spawn_watcher(proxy.clone())
        } else {
            None
        };
        let completion = complete::Engine::new(false);
        let session_transient = config.restore_session && session_writer.is_none();
        let window_focused = window.has_focus();

        let now = Instant::now();
        let sidebar_width = saved_session
            .as_ref()
            .and_then(|session| session.sidebar_width)
            .filter(|width| width.is_finite() && *width > 0.0)
            .unwrap_or(config.sidebar_width);

        let mut state = Self {
            window,
            renderer,
            workspace,
            proxy,
            clipboard: None,
            sidebar: Sidebar::default(),
            sidebar_width,
            sidebar_divider_hovered: false,
            sidebar_header_hover: None,
            sidebar_drag: None,
            manual_resize: None,
            last_sidebar_click: None,
            rename: None,
            tab_menu: None,
            file_menu: None,
            file_prompt: None,
            editor_find: EditorFindState::default(),
            title_hover: None,
            last_title_click: None,
            about_open: false,
            about_hover: None,
            update_state: UpdateUiState::Idle,
            palette: None,
            search: None,
            search_bar_hover: None,
            hovered_divider: None,
            hovered_link: None,
            link_stat_cache: LinkStatCache::default(),
            file_drop_hover: false,
            footer_hover: None,
            pane_scroll_hits: HashMap::new(),
            scroll_bottom_hover: None,
            pane_bells: HashMap::new(),
            view: ViewLayout::empty(),
            modifiers: ModifiersState::empty(),
            window_focused,
            cursor_position: PhysicalPosition::new(0.0, 0.0),
            cursor_icon: CursorIcon::Default,
            scroll_accumulators: HashMap::new(),
            drag: None,
            pane_drag_target: None,
            topbar_hover: None,
            topbar_pressed: false,
            last_topbar_click: None,
            selecting: None,
            mouse_grab: None,
            mouse_cell: None,
            last_click: None,
            processes: None,
            agent_watch_tx,
            agent_watch_generation: 0,
            agent_watch_pending: false,
            last_agent_poll: Instant::now()
                .checked_sub(Duration::from_millis(config.agents.poll_interval_ms))
                .unwrap_or_else(Instant::now),
            detected_agents: Vec::new(),
            external_agents: Vec::new(),
            agent_snapshot: Arc::new(AgentSnapshot::default()),
            agent_times: HashMap::new(),
            seen_agents: HashSet::new(),
            agent_notifications: HashMap::new(),
            last_notified_agent_states: HashMap::new(),
            pending_os_notifications: Vec::new(),
            hook_log: agents::HookLog::new(),
            hook_states: HashMap::new(),
            agents_dirty: true,
            agent_preview_dirty: false,
            last_agent_preview_sync: Instant::now(),
            explorer: FileExplorer::empty(explorer_root),
            explorer_scan_id: 0,
            explorer_pinned: false,
            explorer_pane: None,
            editor: None,
            editor_switch: None,
            last_editor_click: None,
            highlight_tx: None,
            highlight_generation: 0,
            highlight_sent_generation: 0,
            highlight_revision_seen: 0,
            highlight_due: None,
            highlight_in_flight: false,
            highlight_in_flight_since: None,
            highlight_in_flight_generation: 0,
            dirty_panes: HashSet::new(),
            frame_cache: HashMap::new(),
            frame_dominant: HashMap::new(),
            editor_frame_cache: None,
            editor_dirty_rows: None,
            editor_scroll_shift: 0,
            editor_gutter_cache: None,
            editor_gutter_dirty: false,
            editor_gutter_dirty_rows: None,
            editor_gutter_scroll_shift: 0,
            editor_scroll_accum_y: 0.0,
            editor_scroll_accum_x: 0.0,
            diff_frame_cache: None,
            quad_scratch: Vec::new(),
            label_scratch: Vec::new(),
            editor_dirty: false,
            last_cwd_poll: Instant::now(),
            last_git_poll: Instant::now(),
            git_in_flight: HashSet::new(),
            footer_hits: HashMap::new(),
            prompt_trims: HashMap::new(),
            branch_menu: None,
            diff_view: None,
            diff_generation: 0,
            editor_ratio: 0.42,
            pending_spawns,
            spawner,
            pending_input: HashMap::new(),
            pending_input_since: HashMap::new(),
            toast: None,
            ready_ptys: VecDeque::new(),
            pty_output_scratch: Vec::new(),
            focus_reported: None,
            spawn_errors: HashMap::new(),
            shells,
            focus: Focus::Terminal,
            ime_preedit: None,
            ime_enabled: false,
            completion,
            completion_view: None,
            completion_open: false,
            completion_selected: 0,
            popup_occlusion: Vec::new(),
            session_writer,
            session_transient,
            next_session_key,
            last_session_save: now,
            last_scrollback_save: now,
            scrollback_queue: Vec::new(),
            last_saved_session: None,
            saved_scrollback: HashMap::new(),
        };
        state.sidebar.collapsed_tabs = collapsed_tabs;

        if let Err(error) = state.sync_layout(config) {
            log::warn!("could not restore the previous session: {error:#}; starting fresh");
            state.workspace = Workspace::new();
            state.pending_spawns.clear();
            state.pending_input.clear();
            state.pending_input_since.clear();
            state.focus_reported = None;
            state.spawn_errors.clear();
            // Drop the old spawner so results for the discarded panes cannot
            // be inserted into the fresh workspace (pane ids would collide).
            state.spawner = PaneSpawner::new(state.proxy.clone());
            state.saved_scrollback.clear();
            state.sidebar.collapsed_tabs.clear();
            state.explorer = FileExplorer::empty(working_directory.clone());
            let (_tab_id, pane_id) = state.workspace.create_terminal();
            let session_key = state.alloc_session_key();
            state.pending_spawns.insert(
                pane_id,
                PendingSpawn {
                    cwd: working_directory,
                    profile_id: state.shells.default_id.clone(),
                    session_key,
                    scrollback: None,
                    initial_command: None,
                    grid: None,
                },
            );
            state.sync_layout(config)?;
        }
        state.drain_spawns(config);
        state.update_window_title();

        // Paint once while the window is still hidden so Windows never shows
        // an unpainted white frame. Rendering a second time after showing
        // covers platforms that ignore presents on hidden surfaces.
        let hidden_draw = Instant::now();
        state.on_redraw(config);
        log::debug!("hidden first draw took {:?}", hidden_draw.elapsed());
        state.window.set_visible(true);
        // AppKit can settle the final backing scale only once the window is on
        // screen. Re-read it before the first visible frame; otherwise the
        // compositor may stretch a 1x frame across a Retina window and make the
        // text look soft until the next scale event.
        let live_scale = state.window.scale_factor();
        if (state.renderer.scale_factor() - live_scale).abs() > f64::EPSILON {
            log::debug!(
                "backing scale settled after showing: {} -> {}",
                state.renderer.scale_factor(),
                live_scale
            );
            state.renderer.set_scale_factor(live_scale, config);
            state.renderer.resize(state.window.inner_size());
            state.relayout(config);
        }
        let visible_draw = Instant::now();
        state.on_redraw(config);
        log::debug!("visible first draw took {:?}", visible_draw.elapsed());
        state.window.request_redraw();
        state.start_deferred_workers(config);

        log::info!("first frame in {:?}", startup.elapsed());
        log::info!(
            "started with {}x{} grid, cell {:.2}x{:.2}px, scale {:.1} (renderer {:.1})",
            state
                .workspace
                .focused_pane()
                .and_then(|id| state.workspace.pane(id))
                .map(|pane| pane.grid.cols)
                .unwrap_or(0),
            state
                .workspace
                .focused_pane()
                .and_then(|id| state.workspace.pane(id))
                .map(|pane| pane.grid.lines)
                .unwrap_or(0),
            state.renderer.cell_metrics().width,
            state.renderer.cell_metrics().height,
            state.window.scale_factor(),
            state.renderer.scale_factor()
        );

        Ok(state)
    }

    /// Start work that is not needed for the first frame. These workers only
    /// touch the UI through `UserEvent`s, so startup stays responsive.
    fn start_deferred_workers(&mut self, config: &Config) {
        if config.completions && config.completion_history {
            let proxy = self.proxy.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("completion-history".into())
                .spawn(move || {
                    let history = History::load_standard();
                    let _ = proxy.send_event(UserEvent::CompletionHistory(history));
                })
            {
                log::warn!("failed to start the completion history worker: {error}");
            }
        }

        if config.completions && config.completion_commands {
            let proxy = self.proxy.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("completion-index".into())
                .spawn(move || {
                    let commands = complete::commands::index_path();
                    let _ = proxy.send_event(UserEvent::CompletionCommands(commands));
                })
            {
                log::warn!("failed to start the completion index worker: {error}");
            }
        }

        let root = self.explorer.root.clone();
        let proxy = self.proxy.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("explorer-scan".into())
            .spawn(move || {
                let (rows, error) = FileExplorer::scan(&root, &HashSet::new());
                let _ = proxy.send_event(UserEvent::ExplorerLoaded {
                    root,
                    scan_id: 0,
                    rows,
                    error,
                });
            })
        {
            log::warn!("failed to start the explorer scan worker: {error}");
            self.explorer.rebuild();
        }

        #[cfg(windows)]
        {
            let proxy = self.proxy.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("wsl-profiles".into())
                .spawn(move || {
                    let profiles = crate::shell::detect_extra_profiles();
                    let _ = proxy.send_event(UserEvent::ShellProfiles(profiles));
                })
            {
                log::warn!("failed to start the WSL profile worker: {error}");
            }
        }
    }

    fn on_window_event(
        &mut self,
        event: WindowEvent,
        event_loop: &ActiveEventLoop,
        config: &Config,
    ) {
        match event {
            WindowEvent::Resized(size) => {
                self.renderer.resize(size);
                self.relayout(config);
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.renderer.set_scale_factor(scale_factor, config);
                self.relayout(config);
            }
            WindowEvent::Occluded(true) => self.renderer.release_idle_caches(),
            WindowEvent::Occluded(false) => self.window.request_redraw(),
            WindowEvent::CursorLeft { .. } => {
                self.clear_link_hover();
                self.title_hover = None;
                self.about_hover = None;
                self.topbar_hover = None;
                self.topbar_pressed = false;
                if matches!(self.drag, Some(DragState::Pane(_))) {
                    self.drag = None;
                    self.pane_drag_target = None;
                }
                self.set_cursor(CursorIcon::Default);
                self.window.request_redraw();
            }
            WindowEvent::RedrawRequested => self.on_redraw(config),
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
                self.update_hovered_link(self.cursor_position);
                if self.hovered_link.is_some() {
                    self.set_cursor(CursorIcon::Pointer);
                } else if self.cursor_icon == CursorIcon::Pointer {
                    self.on_cursor_moved(self.cursor_position, config);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.on_key(event, event_loop, config);
            }
            WindowEvent::Ime(Ime::Enabled) => {
                self.ime_enabled = true;
                self.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                self.clear_ime_preedit();
                let target = self.ime_target();
                if matches!(target, Some(ImeTarget::Search(_))) {
                    self.search_push(&text);
                    self.window.request_redraw();
                } else if target == Some(ImeTarget::EditorFind) {
                    self.editor_find_push(&text);
                    self.window.request_redraw();
                } else if target == Some(ImeTarget::FilePrompt) {
                    if let Some(prompt) = &mut self.file_prompt
                        && !matches!(prompt.kind, FilePromptKind::ConfirmDelete { .. })
                    {
                        for ch in text.chars().filter(|c| !c.is_control()) {
                            prompt.input.push(ch);
                        }
                        self.window.request_redraw();
                    }
                } else if target == Some(ImeTarget::Editor) && self.editor.is_some() {
                    let before = self.editor_state();
                    if let Some(editor) = &mut self.editor {
                        editor.insert_str(&text);
                    }
                    self.ensure_editor_visible();
                    self.after_editor_change(before);
                    self.window.request_redraw();
                } else if let Some(ImeTarget::Terminal(pane_id)) = target {
                    self.write_pane_input(pane_id, text.as_bytes());
                    if let Some(pane) = self.workspace.pane_mut(pane_id) {
                        pane.suggestion_armed = true;
                    }
                }
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                self.clear_ime_preedit();
                if !text.is_empty()
                    && let Some(target) = self.ime_target()
                {
                    self.ime_preedit = Some(ImePreedit {
                        target,
                        text,
                        cursor,
                    });
                    self.window.request_redraw();
                }
            }
            WindowEvent::Ime(Ime::Disabled) => {
                self.ime_enabled = false;
                self.clear_ime_preedit();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_position = position;
                self.on_cursor_moved(position, config);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.on_mouse_input(state, button, event_loop, config);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.on_mouse_wheel(delta, config);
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
            WindowEvent::Focused(focused) => {
                self.window_focused = focused;
                if !focused {
                    self.clear_ime_preedit();
                    if let Some(grab) = self.mouse_grab.take() {
                        for button in grab.buttons {
                            self.send_mouse_report(
                                grab.pane,
                                grab.cell,
                                input::MouseReport::Release(button),
                            );
                        }
                    }
                    self.mouse_cell = None;
                }
                if !focused && matches!(self.drag, Some(DragState::Pane(_))) {
                    self.drag = None;
                    self.pane_drag_target = None;
                    self.topbar_pressed = false;
                    self.set_cursor(CursorIcon::Default);
                }
                if focused {
                    self.window.request_user_attention(None);
                    let now = Instant::now();
                    self.last_cwd_poll = now.checked_sub(Duration::from_millis(750)).unwrap_or(now);
                    self.last_git_poll = now.checked_sub(GIT_STATUS_POLL_INTERVAL).unwrap_or(now);
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Layout
    // ------------------------------------------------------------------

    fn sync_layout(&mut self, config: &Config) -> anyhow::Result<()> {
        if self
            .rename
            .as_ref()
            .is_some_and(|rename| !self.workspace.tabs.iter().any(|tab| tab.id == rename.tab))
        {
            self.rename = None;
        }
        if self.tab_menu.as_ref().is_some_and(|menu| {
            !self.sidebar.visible
                || self.sidebar.mode != SidebarMode::Terminals
                || !self.workspace.tabs.iter().any(|tab| tab.id == menu.tab)
        }) {
            self.tab_menu = None;
        }

        let size = self.window.inner_size();
        let width = size.width.max(1) as f32;
        let height = size.height.max(1) as f32;
        let scale = self.renderer.scale_factor() as f32;
        let metrics = self.renderer.cell_metrics();

        let active_id = self.workspace.active_tab_id();
        let summaries: Vec<TabSummary> = self
            .workspace
            .tabs
            .iter()
            .map(|tab| TabSummary {
                id: tab.id,
                focused: tab.focused,
                panes: tab.leaves(),
            })
            .collect();
        self.sidebar
            .collapsed_tabs
            .retain(|id| self.workspace.tabs.iter().any(|tab| tab.id == *id));
        let title_height = (title_bar_height() * scale).round().max(1.0);
        let sidebar_top = if cfg!(target_os = "macos") {
            title_height
        } else {
            0.0
        };
        let sidebar_layout = sidebar::layout(
            &self.sidebar,
            &summaries,
            active_id,
            LayoutSpec {
                window_width: width,
                window_height: height,
                scale,
                width_logical: self.sidebar_width,
                file_count: self.explorer.rows.len(),
                profile_count: self.shells.profiles.len(),
                top_offset: sidebar_top,
            },
        );
        log::debug!(
            "sidebar tree: {} sessions, {} rows",
            summaries.len(),
            sidebar_layout.rows.len()
        );

        let clamped_scroll = self.sidebar.scroll.clamp(0.0, sidebar_layout.max_scroll);
        if (clamped_scroll - self.sidebar.scroll).abs() > 0.01 {
            self.sidebar.scroll = clamped_scroll;
        }

        let full_width_title_bar = cfg!(target_os = "macos");
        let title_bar = title_bar_layout(
            if full_width_title_bar {
                0.0
            } else {
                sidebar_layout.content_x
            },
            if full_width_title_bar {
                width
            } else {
                (width - sidebar_layout.content_x).max(1.0)
            },
            title_height,
            scale,
        );
        let content_area = Rect::new(
            sidebar_layout.content_x,
            title_height,
            (width - sidebar_layout.content_x).max(1.0),
            (height - title_height).max(1.0),
        );

        if let Some(tab) = self.workspace.active_tab_mut()
            && tab.zoomed.is_some_and(|pane| !tab.layout.contains(pane))
        {
            tab.zoomed = None;
        }

        let Some(tab) = self.workspace.active_tab() else {
            self.view = ViewLayout {
                sidebar: sidebar_layout,
                title_bar,
                panes: Vec::new(),
                dividers: Vec::new(),
                editor: None,
            };
            return Ok(());
        };
        let focused = tab.focused;

        let gap = (2.0 * scale).round().max(1.0);
        let padding = self.renderer.physical(config.padding);
        let padding_left = self.renderer.physical(config.padding_left);

        let mut terminal_area = content_area;
        let mut editor_layout = None;

        if self.editor.is_some() || self.diff_view.is_some() {
            // The right-side panel keeps a small inset even when the terminal
            // is edge-to-edge, so text never collides with its frame.
            let editor_padding = padding.max(self.renderer.physical(10.0));
            let minimum_editor_width = (240.0 * scale).min(content_area.width);
            let maximum_editor_width =
                (content_area.width - 240.0 * scale).max(minimum_editor_width);
            let editor_width = (content_area.width * self.editor_ratio)
                .clamp(minimum_editor_width, maximum_editor_width);
            let terminal_width = (content_area.width - editor_width - gap).max(1.0);

            terminal_area = Rect::new(
                content_area.x,
                content_area.y,
                terminal_width,
                content_area.height,
            );

            let divider = Rect::new(
                content_area.x + terminal_width,
                content_area.y,
                gap,
                content_area.height,
            );
            let panel = Rect::new(
                content_area.x + terminal_width + gap,
                content_area.y,
                editor_width,
                content_area.height,
            );
            let header_lines = if self.editor_switch.is_some() {
                2.0
            } else {
                1.0
            };
            let header_height = (28.0 * scale).round() * header_lines;
            let header = Rect::new(panel.x, panel.y, panel.width, header_height);
            let close_size = (18.0 * scale).round();
            let close = Rect::new(
                panel.right() - close_size - editor_padding,
                panel.y + ((header_height - close_size) / 2.0).max(0.0),
                close_size,
                close_size,
            );
            let find_bar =
                if self.diff_view.is_none() && self.editor.is_some() && self.editor_find.open {
                    let row_h = (22.0 * scale).round();
                    let vpad = (5.0 * scale).round();
                    let fpad = (8.0 * scale).round();
                    let fgap = (4.0 * scale).round();
                    let bar_h = if self.editor_find.replace_open {
                        vpad * 2.0 + row_h * 2.0 + (6.0 * scale).round()
                    } else {
                        vpad * 2.0 + row_h
                    };
                    let bar = Rect::new(panel.x, header.bottom(), panel.width, bar_h);
                    let fy = bar.y + vpad;
                    let toggle_w = (20.0 * scale).round();
                    let toggle_replace = Rect::new(bar.x + fpad, fy, toggle_w, row_h);
                    let mut frx = bar.right() - fpad;
                    let btn_w = (22.0 * scale).round();
                    frx -= btn_w;
                    let close_btn = Rect::new(frx, fy, btn_w, row_h);
                    frx -= fgap + btn_w;
                    let next_btn = Rect::new(frx, fy, btn_w, row_h);
                    frx -= fgap + btn_w;
                    let prev_btn = Rect::new(frx, fy, btn_w, row_h);
                    let case_w = (28.0 * scale).round();
                    frx -= fgap + case_w;
                    let case_btn = Rect::new(frx, fy, case_w, row_h);
                    let count_reserve = (54.0 * scale).round();
                    let in_x = toggle_replace.right() + fgap;
                    let in_w = (case_btn.x - count_reserve - fgap - in_x)
                        .clamp((64.0 * scale).round(), (260.0 * scale).round());
                    let find_input = Rect::new(in_x, fy, in_w, row_h);
                    let (replace_input, replace_btn, replace_all_btn) =
                        if self.editor_find.replace_open {
                            let ry = fy + row_h + (6.0 * scale).round();
                            let r_in = Rect::new(in_x, ry, in_w, row_h);
                            let rw = (60.0 * scale).round();
                            let aw = (38.0 * scale).round();
                            let r_btn = Rect::new(r_in.right() + fgap, ry, rw, row_h);
                            let a_btn = Rect::new(r_btn.right() + fgap, ry, aw, row_h);
                            (r_in, r_btn, a_btn)
                        } else {
                            (Rect::default(), Rect::default(), Rect::default())
                        };
                    Some(EditorFindLayout {
                        bar,
                        toggle_replace,
                        find_input,
                        case_btn,
                        prev_btn,
                        next_btn,
                        close_btn,
                        replace_input,
                        replace_btn,
                        replace_all_btn,
                    })
                } else {
                    None
                };
            let top_chrome_bottom = find_bar.map_or(header.bottom(), |fb| fb.bar.bottom());
            let body_y = top_chrome_bottom + editor_padding;
            let body_height = (panel.bottom() - top_chrome_bottom - editor_padding * 2.0).max(1.0);
            let (gutter, gutter_digits, text) = if self.diff_view.is_none()
                && let Some(editor) = &self.editor
            {
                let digits = editor_gutter_digits(editor.lines.len());
                let gutter_width = (digits as f32 * metrics.width).ceil();
                let gutter_gap = (10.0 * scale).round().max(4.0);
                let gutter = Rect::new(panel.x + editor_padding, body_y, gutter_width, body_height);
                let text_x = gutter.right() + gutter_gap;
                let text = Rect::new(
                    text_x,
                    body_y,
                    (panel.right() - editor_padding - text_x).max(1.0),
                    body_height,
                );
                (gutter, digits, text)
            } else {
                let text = Rect::new(
                    panel.x + editor_padding,
                    body_y,
                    (panel.width - editor_padding * 2.0).max(1.0),
                    body_height,
                );
                (Rect::default(), 0, text)
            };

            if let Some(editor) = &mut self.editor {
                let rows = (text.height / metrics.height).floor().max(1.0) as usize;
                let cols = (text.width / metrics.width).floor().max(1.0) as usize;
                editor.ensure_visible(rows, cols);
            }
            self.editor_dirty = true;
            self.editor_dirty_rows = None;
            self.editor_scroll_shift = 0;
            self.editor_gutter_dirty = true;
            self.editor_gutter_dirty_rows = None;
            self.editor_gutter_scroll_shift = 0;

            editor_layout = Some(EditorLayout {
                panel,
                header,
                find_bar,
                gutter,
                gutter_digits,
                text,
                close,
                divider,
                split_area: content_area,
                padding: editor_padding,
            });
        }

        let zoomed_layout;
        let layout_root = if let Some(pane) = tab.zoomed {
            zoomed_layout = LayoutNode::Leaf(pane);
            &zoomed_layout
        } else {
            &tab.layout
        };
        let layout = compute_layout_with_chrome(
            layout_root,
            terminal_area,
            gap,
            padding,
            padding_left,
            // A compact but readable line for the Git bubbles.
            (26.0 * scale).round().max(18.0),
            self.renderer.physical(PANE_TOPBAR_HEIGHT),
        );
        let pane_specs: Vec<(PaneId, Rect)> = layout
            .panes
            .iter()
            .map(|pane| (pane.id, pane.content))
            .collect();

        let fallback_profile = self.shells.default_profile().clone();
        let fallback_cwd = default_directory();
        let mut requests = Vec::new();
        for (pane_id, content) in &pane_specs {
            let grid = grid_size_for(content.width, content.height, metrics);
            if let Some(pane) = self.workspace.pane_mut(*pane_id) {
                if pane.resize(grid) {
                    self.dirty_panes.insert(*pane_id);
                    if self
                        .search
                        .as_ref()
                        .is_some_and(|search| search.pane == *pane_id)
                        && let Some(search) = &mut self.search
                    {
                        search.dirty = true;
                    }
                }
                continue;
            }
            if self.spawner.is_active(*pane_id) || self.spawn_errors.contains_key(pane_id) {
                continue;
            }
            if !self.pending_spawns.contains_key(pane_id) {
                let session_key = self.alloc_session_key();
                self.pending_spawns.insert(
                    *pane_id,
                    PendingSpawn {
                        cwd: fallback_cwd.clone(),
                        profile_id: self.shells.default_id.clone(),
                        session_key,
                        scrollback: None,
                        initial_command: None,
                        grid: None,
                    },
                );
            }
            if let Some(pending) = self.pending_spawns.get_mut(pane_id) {
                pending.grid = Some(grid);
            }
            let spawn = self
                .pending_spawns
                .get(pane_id)
                .expect("pending spawn inserted above");
            // Reuse the status of a sibling in the same directory so the
            // bubbles appear immediately; a fresh request runs on insert.
            let cached_status = self
                .workspace
                .tabs
                .iter()
                .flat_map(|tab| tab.panes.values())
                .find(|pane| pane.cwd.as_deref() == Some(spawn.cwd.as_path()))
                .and_then(|pane| pane.git_status.clone());
            requests.push(spawn_request_from_pending(
                *pane_id,
                grid,
                spawn,
                &self.shells,
                &fallback_profile,
                &fallback_cwd,
                cached_status,
                config.scrollback_lines,
                config.shell_integration,
            ));
        }

        // Pending work belongs to the active tab; spawning panes for a tab the
        // user already left would waste processes. In-flight spawns finish and
        // are inserted when ready.
        let active: HashSet<PaneId> = self
            .workspace
            .active_tab()
            .map(|tab| tab.leaves().into_iter().collect())
            .unwrap_or_default();
        self.spawner
            .retain_queued(|pane_id| active.contains(&pane_id));

        requests.sort_by_key(|request| (request.pane_id != focused, request.pane_id.0));
        for request in requests {
            let is_focused = request.pane_id == focused;
            self.spawner.schedule(request, is_focused);
        }
        self.spawner.pump();

        let live: HashSet<PaneId> = self
            .workspace
            .tabs
            .iter()
            .flat_map(|tab| tab.leaves())
            .collect();
        self.pending_spawns
            .retain(|pane_id, _| live.contains(pane_id));
        self.spawn_errors
            .retain(|pane_id, _| live.contains(pane_id));
        self.pending_input
            .retain(|pane_id, _| live.contains(pane_id));
        self.pending_input_since
            .retain(|pane_id, _| live.contains(pane_id));

        self.view = ViewLayout {
            sidebar: sidebar_layout,
            title_bar,
            panes: layout.panes,
            dividers: layout.dividers,
            editor: editor_layout,
        };

        self.apply_scrollback_policy(config);

        Ok(())
    }

    /// Insert panes whose background spawn finished and start their readers.
    /// Returns true when at least one pane was inserted or failed.
    fn drain_spawns(&mut self, config: &Config) -> bool {
        let outcomes = self.spawner.drain();
        if outcomes.is_empty() {
            return false;
        }
        let mut changed = false;
        let mut spawned = Vec::new();
        for (pane_id, result) in outcomes {
            if !self.workspace.contains_pane(pane_id) {
                self.pending_spawns.remove(&pane_id);
                self.pending_input.remove(&pane_id);
                self.pending_input_since.remove(&pane_id);
                self.spawn_errors.remove(&pane_id);
                changed = true;
                continue;
            }
            if self.workspace.pane(pane_id).is_some() {
                // A duplicate/stale outcome must never replace a live pane;
                // its late PTY readiness events would corrupt it.
                self.pending_spawns.remove(&pane_id);
                self.spawn_errors.remove(&pane_id);
                continue;
            }
            match result {
                Ok(mut pane) => {
                    if let Some(layout) = self.view.panes.iter().find(|layout| layout.id == pane_id)
                    {
                        let grid = grid_size_for(
                            layout.content.width,
                            layout.content.height,
                            self.renderer.cell_metrics(),
                        );
                        pane.resize(grid);
                    }
                    let inserted = self.workspace.insert_pane(pane);
                    if inserted {
                        let mut reader_failed = false;
                        if let Some(pane) = self.workspace.pane_mut(pane_id) {
                            reader_failed = !pane.start_reader();
                            pane.last_output = Instant::now();
                        }
                        if reader_failed {
                            log::warn!("pane {} has no PTY reader", pane_id.0);
                            self.pending_input.remove(&pane_id);
                            self.pending_input_since.remove(&pane_id);
                            self.spawn_errors.insert(
                                pane_id,
                                "the terminal reader could not be started".to_owned(),
                            );
                        }
                        let initial_command = self
                            .pending_spawns
                            .remove(&pane_id)
                            .and_then(|spawn| spawn.initial_command);
                        if !reader_failed {
                            self.spawn_errors.remove(&pane_id);
                            if let Some(command) = initial_command {
                                let payload = format!("{command}\r").into_bytes();
                                if self.pane_accepts_direct_input(pane_id) {
                                    if let Some(pane) = self.workspace.pane_mut(pane_id) {
                                        pane.session.write(&payload);
                                    }
                                } else {
                                    self.queue_pending_input(
                                        pane_id,
                                        PendingInputChunk::Bytes(payload),
                                    );
                                }
                            }
                        }
                        self.dirty_panes.insert(pane_id);
                        self.agents_dirty = true;
                        self.agent_preview_dirty = true;
                        if self
                            .search
                            .as_ref()
                            .is_some_and(|search| search.pane == pane_id)
                            && let Some(search) = &mut self.search
                        {
                            search.dirty = true;
                        }
                        if let Some(pane) = self.workspace.pane(pane_id) {
                            let cwd = pane.cwd.clone().unwrap_or_else(default_directory);
                            spawned.push((pane_id, cwd));
                        }
                        changed = true;
                    } else {
                        self.pending_spawns.remove(&pane_id);
                        self.spawn_errors.remove(&pane_id);
                    }
                }
                Err(error) => {
                    log::warn!("pane {} failed to start: {error:#}", pane_id.0);
                    self.spawn_errors.insert(
                        pane_id,
                        "the shell could not be started; press Enter to retry".to_owned(),
                    );
                    changed = true;
                }
            }
        }
        self.spawner.pump();
        if changed {
            // Splits commonly share a directory; inspect each distinct cwd
            // once and fan the result out to every pane in the group.
            let mut groups: HashMap<PathBuf, Vec<PaneId>> = HashMap::new();
            for (pane, cwd) in spawned {
                groups.entry(cwd).or_default().push(pane);
            }
            self.request_git_status_groups(groups);
            self.sync_explorer_to_focused();
            self.apply_scrollback_policy(config);
            self.window.request_redraw();
        }
        changed
    }

    fn pane_accepts_input(&self, pane_id: PaneId) -> bool {
        // Includes panes whose spawn is queued for a background tab.
        self.workspace.contains_pane(pane_id)
    }

    fn pending_len(&self, pane_id: PaneId) -> usize {
        self.pending_input
            .get(&pane_id)
            .map(|chunks| chunks.iter().map(PendingInputChunk::weight).sum())
            .unwrap_or(0)
    }

    fn queue_pending_input(&mut self, pane_id: PaneId, chunk: PendingInputChunk) {
        if !self.pane_accepts_input(pane_id) {
            return;
        }
        if !chunk.fits(self.pending_len(pane_id)) {
            if matches!(chunk, PendingInputChunk::Paste(_)) {
                self.notify_paste_rejected("Paste too large while the shell is starting");
            } else {
                log::debug!("pending input for pane {} is full", pane_id.0);
            }
            return;
        }
        self.pending_input.entry(pane_id).or_default().push(chunk);
        self.pending_input_since
            .entry(pane_id)
            .or_insert_with(Instant::now);
    }

    fn queue_key_input(
        &mut self,
        pane_id: PaneId,
        event: winit::event::KeyEvent,
        modifiers: ModifiersState,
        option_as_meta: bool,
    ) {
        self.queue_pending_input(
            pane_id,
            PendingInputChunk::Key {
                event,
                modifiers,
                option_as_meta,
            },
        );
    }

    fn queue_paste_input(&mut self, pane_id: PaneId, text: String) {
        self.queue_pending_input(pane_id, PendingInputChunk::Paste(text));
    }

    fn pane_accepts_direct_input(&self, pane_id: PaneId) -> bool {
        !self.pending_input.contains_key(&pane_id)
            && self
                .workspace
                .pane(pane_id)
                .is_some_and(Pane::is_startup_handshake_ready)
    }

    /// Write user input to a pane, or buffer it while the pane starts. Input
    /// continues to queue until the shell has produced output, so the stored
    /// key/paste semantics can use the modes enabled by its startup scripts.
    fn write_pane_input(&mut self, pane_id: PaneId, bytes: &[u8]) {
        if self.pane_accepts_direct_input(pane_id)
            && let Some(pane) = self.workspace.pane_mut(pane_id)
        {
            pane.session.write(bytes);
            return;
        }
        if self.workspace.contains_pane(pane_id) {
            self.queue_pending_input(pane_id, PendingInputChunk::Bytes(bytes.to_vec()));
        }
    }

    fn flush_pending_input(&mut self, pane_id: PaneId) {
        let Some(chunks) = self.pending_input.remove(&pane_id) else {
            return;
        };
        self.pending_input_since.remove(&pane_id);
        let Some(pane) = self.workspace.pane_mut(pane_id) else {
            return;
        };
        let mut wrote = false;
        let mut paste_accepted = false;
        let mut paste_rejected = false;
        for chunk in chunks {
            match chunk {
                PendingInputChunk::Bytes(bytes) => {
                    pane.session.write(&bytes);
                    wrote = true;
                }
                PendingInputChunk::Key {
                    event,
                    modifiers,
                    option_as_meta,
                } => {
                    if let Some(bytes) =
                        input::encode_key(&event, modifiers, pane.terminal.mode(), option_as_meta)
                    {
                        pane.session.write(&bytes);
                        wrote = true;
                    }
                }
                PendingInputChunk::Paste(text) => {
                    let accepted = pane
                        .session
                        .try_write(&input::encode_paste(text, pane.terminal.mode()));
                    wrote |= accepted;
                    paste_accepted |= accepted;
                    paste_rejected |= !accepted;
                }
            }
        }
        if wrote {
            pane.suggestion_armed = true;
            self.window.request_redraw();
        }
        if paste_rejected {
            self.notify_paste_rejected("Paste rejected by the terminal");
        } else if paste_accepted
            && self
                .toast
                .as_ref()
                .is_some_and(|toast| toast.kind == ToastKind::Error)
        {
            self.toast = None;
            self.window.request_redraw();
        }
    }

    /// Fallback for shells that produce no output (or lose it): deliver input
    /// shortly after insertion instead of leaving it queued forever.
    fn flush_stale_pending_input(&mut self) {
        let now = Instant::now();
        let mut resized = Vec::new();
        for tab in &mut self.workspace.tabs {
            for pane in tab.panes.values_mut() {
                if !pane.is_startup_handshake_ready()
                    && now.duration_since(pane.last_output) >= PENDING_INPUT_TIMEOUT
                    && pane.finish_startup_handshake()
                {
                    resized.push(pane.id);
                }
            }
        }
        if !resized.is_empty() {
            for pane_id in resized {
                self.dirty_panes.insert(pane_id);
            }
            self.window.request_redraw();
        }
        let stale: Vec<PaneId> = self
            .pending_input_since
            .iter()
            .filter(|(pane, since)| {
                now.duration_since(**since) >= PENDING_INPUT_TIMEOUT
                    && self.workspace.pane(**pane).is_some()
            })
            .map(|(pane, _)| *pane)
            .collect();
        for pane in stale {
            if let Some(pane_state) = self.workspace.pane_mut(pane)
                && !pane_state.is_startup_handshake_ready()
                && pane_state.finish_startup_handshake()
            {
                self.dirty_panes.insert(pane);
                self.window.request_redraw();
            }
            self.flush_pending_input(pane);
        }
    }

    fn retry_failed_pane(&mut self, pane_id: PaneId, config: &Config) -> bool {
        if self.workspace.pane(pane_id).is_some() || !self.spawn_errors.contains_key(&pane_id) {
            return false;
        }
        self.spawn_errors.remove(&pane_id);
        self.relayout(config);
        true
    }

    fn apply_scrollback_policy(&mut self, config: &Config) {
        let active = self.workspace.active_tab_id();
        let focused = self.workspace.focused_pane();

        let mut panes = Vec::new();
        for tab in &self.workspace.tabs {
            let is_active = Some(tab.id) == active;
            for pane in tab.panes.values() {
                panes.push(ScrollbackPane {
                    id: pane.id,
                    cols: pane.grid.cols,
                    active: is_active,
                    focused: Some(pane.id) == focused,
                });
            }
        }
        panes.sort_by_key(|pane| pane.id.0);

        let limits = plan_scrollback_limits(&panes, config);

        if config.scrollback_budget_mb > 0 {
            let budget = (config.scrollback_budget_mb as usize).saturating_mul(1024 * 1024);
            let estimated = panes.iter().fold(0usize, |total, pane| {
                let limit = limits.get(&pane.id).copied().unwrap_or(0);
                total.saturating_add(estimate_scrollback_bytes(pane.cols, limit))
            });
            log::debug!(
                "scrollback estimated at {:.1} MB with a {} MB budget",
                estimated as f64 / 1_048_576.0,
                config.scrollback_budget_mb
            );

            if estimated > budget {
                log::warn!(
                    "scrollback still above budget after trimming: {:.1} MB > {} MB",
                    estimated as f64 / 1_048_576.0,
                    config.scrollback_budget_mb
                );
            }
        }

        for (pane_id, limit) in limits {
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                pane.apply_scrollback_limit(limit);
            }
        }
    }

    fn apply_font_size(&mut self, config: &Config) {
        self.renderer.refresh_font_metrics(config);
        self.relayout(config);
    }

    fn relayout(&mut self, config: &Config) {
        // Pane frames do not depend on the viewport position; terminal content
        // changes are invalidated through `dirty_panes`/`Term::damage`.
        self.topbar_hover = None;
        self.pane_drag_target = None;
        self.editor_frame_cache = None;
        self.editor_gutter_cache = None;
        self.diff_frame_cache = None;
        if self
            .diff_view
            .as_ref()
            .is_some_and(|diff| self.workspace.pane(diff.pane).is_none())
        {
            self.diff_view = None;
            self.focus = if self.editor.is_some() {
                Focus::Editor
            } else {
                Focus::Terminal
            };
        }
        self.branch_menu = None;
        self.sync_explorer_to_focused();
        if let Err(error) = self.sync_layout(config) {
            log::error!("layout failed: {error:#}");
        }
        self.update_window_title();
        self.window.request_redraw();
    }

    fn update_window_title(&self) {
        let title = self
            .workspace
            .active_tab()
            .map(|tab| tab.title.as_str())
            .unwrap_or("F-Terminal");
        self.window.set_title(&format!("{title} — F-Terminal"));
    }

    fn request_close(&mut self, event_loop: &ActiveEventLoop, config: &Config) {
        self.commit_rename(config);
        self.flush_pending_output();
        self.save_session(config, true);
        event_loop.exit();
    }

    fn toggle_about(&mut self) {
        if self.about_open {
            self.close_about();
        } else {
            self.open_about();
        }
    }

    fn open_about(&mut self) {
        self.about_open = true;
        self.about_hover = None;
        self.tab_menu = None;
        self.sidebar.profile_menu = false;
        if self.update_state.should_auto_check() {
            self.trigger_update_check();
        }
        self.window.request_redraw();
    }

    fn open_about_and_check_updates(&mut self) {
        self.about_open = true;
        self.about_hover = None;
        self.tab_menu = None;
        self.sidebar.profile_menu = false;
        if !self.update_state.is_busy() {
            self.trigger_update_check();
        }
        self.window.request_redraw();
    }

    fn trigger_update_check(&mut self) {
        if self.update_state.is_busy() {
            return;
        }
        self.update_state = UpdateUiState::Checking;
        let _ = self.proxy.send_event(UserEvent::CheckForUpdates);
        self.window.request_redraw();
    }

    fn on_update_check_started(&mut self) {
        self.update_state = UpdateUiState::Checking;
        self.window.request_redraw();
    }

    fn on_update_check_finished(&mut self, result: Result<UpdateCheckOutcome, String>) {
        // Ignore late check results if an installation is already underway.
        if matches!(self.update_state, UpdateUiState::Installing { .. }) {
            return;
        }
        let now = Instant::now();
        self.update_state = match result {
            Ok(UpdateCheckOutcome::UpToDate { .. }) => UpdateUiState::UpToDate { checked_at: now },
            Ok(UpdateCheckOutcome::Available(release)) => UpdateUiState::Available {
                release,
                checked_at: now,
            },
            Err(message) => UpdateUiState::Failed {
                message,
                release: None,
            },
        };
        self.window.request_redraw();
    }

    fn on_update_install_started(&mut self, release: &ReleaseInfo) {
        self.update_state = UpdateUiState::Installing {
            release: release.clone(),
            stage: UpdateStage::Downloading,
        };
        if self.about_hover == Some(AboutAction::Update) {
            self.about_hover = None;
        }
        self.window.request_redraw();
    }

    fn on_update_install_progress(&mut self, stage: UpdateStage) {
        if let UpdateUiState::Installing { stage: cur, .. } = &mut self.update_state {
            *cur = stage;
            self.window.request_redraw();
        }
    }

    fn on_update_install_finished(&mut self, result: Result<UpdateInstallOutcome, String>) {
        let release = match &self.update_state {
            UpdateUiState::Installing { release, .. } => Some(release.clone()),
            _ => None,
        };
        self.update_state = match result {
            Ok(UpdateInstallOutcome::Restarting) => match release {
                Some(release) => UpdateUiState::Installing {
                    release,
                    stage: UpdateStage::Restarting,
                },
                None => UpdateUiState::Idle,
            },
            Ok(UpdateInstallOutcome::InstallerOpened { message }) => {
                UpdateUiState::OpenedInstaller {
                    version: release.map(|r| r.version).unwrap_or_default(),
                    message,
                }
            }
            Err(message) => UpdateUiState::Failed { message, release },
        };
        self.window.request_redraw();
    }

    fn handle_about_update_click(&mut self) {
        match self.update_state.clone() {
            UpdateUiState::Available { release, .. }
            | UpdateUiState::Failed {
                release: Some(release),
                ..
            } => {
                if release.asset.is_some() {
                    self.on_update_install_started(&release);
                    let _ = self.proxy.send_event(UserEvent::InstallUpdate {
                        release: Box::new(release),
                    });
                } else {
                    self.about_open = false;
                    self.about_hover = None;
                    open_url(&release.html_url);
                    self.window.request_redraw();
                }
            }
            UpdateUiState::Idle
            | UpdateUiState::UpToDate { .. }
            | UpdateUiState::OpenedInstaller { .. }
            | UpdateUiState::Failed { release: None, .. } => {
                self.trigger_update_check();
            }
            UpdateUiState::Checking | UpdateUiState::Installing { .. } => {}
        }
    }

    fn close_about(&mut self) {
        if self.about_open {
            self.about_open = false;
            self.about_hover = None;
            self.window.request_redraw();
        }
    }

    fn about_layout(&self) -> Option<AboutLayout> {
        if !self.about_open {
            return None;
        }
        let bar = self.view.title_bar;
        if bar.rect.width <= 1.0 || bar.rect.height <= 1.0 {
            return None;
        }
        let scale = self.renderer.scale_factor() as f32;
        let size = self.window.inner_size();
        let window_width = size.width.max(1) as f32;
        let window_height = size.height.max(1) as f32;
        let padding = (14.0 * scale).max(8.0);
        let header_height = (52.0 * scale).max(32.0);
        let line_height = (18.0 * scale).max(12.0);
        let row_height = (32.0 * scale).max(24.0);
        let detail_height = if self.update_state.detail_line().is_some() {
            (16.0 * scale).max(12.0) + 4.0 * scale
        } else {
            0.0
        };
        let width = (360.0 * scale)
            .max(240.0 * scale)
            .min((window_width - 16.0 * scale).max(1.0));
        let height = padding * 2.0
            + header_height
            + line_height
            + 10.0 * scale
            + 1.0
            + 8.0 * scale
            + row_height * 2.0
            + detail_height
            + 4.0 * scale;
        let x = (bar.about.right() - width)
            .min((window_width - width - 4.0 * scale).max(4.0 * scale))
            .max(4.0 * scale);
        let mut y = bar.rect.bottom() + 6.0 * scale;
        if y + height > window_height - 4.0 * scale {
            y = (bar.rect.bottom() - height - 6.0 * scale).max(4.0 * scale);
        }
        let rect = Rect::new(x, y, width, height);
        let divider_y = y + padding + header_height + line_height + 10.0 * scale;
        let update = Rect::new(
            x + padding,
            divider_y + 1.0 + 8.0 * scale,
            (width - padding * 2.0).max(1.0),
            row_height,
        );
        let update_detail = (detail_height > 0.0).then_some(Rect::new(
            update.x + 8.0 * scale,
            update.bottom() + 2.0 * scale,
            (update.width - 16.0 * scale).max(1.0),
            (16.0 * scale).max(12.0),
        ));
        let github = Rect::new(
            update.x,
            update.bottom() + detail_height + 4.0 * scale,
            update.width,
            row_height,
        );

        Some(AboutLayout {
            rect,
            update,
            update_detail,
            github,
        })
    }

    fn about_action_at(&self, x: f32, y: f32) -> Option<AboutAction> {
        let layout = self.about_layout()?;
        if layout.github.contains(x, y) {
            Some(AboutAction::Github)
        } else if layout.update.contains(x, y) {
            Some(AboutAction::Update)
        } else {
            None
        }
    }

    fn handle_about_click(
        &mut self,
        state: ElementState,
        button: MouseButton,
        x: f32,
        y: f32,
    ) -> bool {
        if !self.about_open {
            return false;
        }
        let Some(layout) = self.about_layout() else {
            self.about_open = false;
            return false;
        };
        if !layout.rect.contains(x, y) {
            if self.view.title_bar.about.contains(x, y) {
                return false;
            }
            if state == ElementState::Pressed {
                self.close_about();
            }
            return false;
        }

        if state == ElementState::Pressed && button == MouseButton::Left {
            if layout.github.contains(x, y) {
                self.about_open = false;
                self.about_hover = None;
                open_url(APP_REPOSITORY);
                self.window.request_redraw();
            } else if layout.update.contains(x, y) {
                self.handle_about_update_click();
            }
        }
        true
    }

    fn on_title_bar_press(
        &mut self,
        x: f32,
        y: f32,
        event_loop: &ActiveEventLoop,
        config: &Config,
    ) -> bool {
        let bar = self.view.title_bar;
        if bar.rect.width <= 1.0 || !bar.rect.contains(x, y) {
            return false;
        }
        if let Some(button) = bar.button_at(x, y) {
            if button == TitleButton::About {
                self.toggle_about();
                return true;
            }
            self.close_about();
            self.tab_menu = None;
            match button {
                TitleButton::Palette => self.open_palette(),
                TitleButton::Git => {
                    self.refresh_cwds(config);
                    let _ = self.proxy.send_event(UserEvent::OpenGitManager {
                        cwd: self.focused_cwd(),
                    });
                }
                TitleButton::Review => {
                    self.refresh_cwds(config);
                    let _ = self.proxy.send_event(UserEvent::OpenCodeReview {
                        cwd: self.focused_cwd(),
                    });
                }
                TitleButton::Agents => {
                    let _ = self.proxy.send_event(UserEvent::OpenAgentMode);
                }
                TitleButton::Ide => {
                    self.refresh_cwds(config);
                    let _ = self.proxy.send_event(UserEvent::OpenAgentIde {
                        cwd: self.focused_cwd(),
                    });
                }
                TitleButton::About => {}
                TitleButton::Minimize => self.window.set_minimized(true),
                TitleButton::Maximize => {
                    let maximized = self.window.is_maximized();
                    self.window.set_maximized(!maximized);
                }
                TitleButton::Close => self.request_close(event_loop, config),
            }
            return true;
        }

        if bar.is_drag_area(x, y) {
            self.close_about();
            self.tab_menu = None;
            let now = Instant::now();
            let double_click = self
                .last_title_click
                .is_some_and(|last| now.duration_since(last) < Duration::from_millis(400));
            self.last_title_click = Some(now);
            if double_click {
                let maximized = self.window.is_maximized();
                self.window.set_maximized(!maximized);
            } else if let Err(error) = self.window.drag_window() {
                log::debug!("window drag failed: {error}");
            }
            return true;
        }
        true
    }

    fn resize_direction_at(&self, x: f32, y: f32) -> Option<ResizeDirection> {
        if cfg!(target_os = "macos") || self.window.is_maximized() {
            return None;
        }
        if self.view.title_bar.button_at(x, y).is_some() {
            return None;
        }
        let scale = self.renderer.scale_factor() as f32;
        let border = (6.0 * scale).max(4.0);
        let size = self.window.inner_size();
        let width = size.width.max(1) as f32;
        let height = size.height.max(1) as f32;
        let left = x <= border;
        let right = x >= width - border;
        let top = y <= border;
        let bottom = y >= height - border;
        if !left && !right && !top && !bottom {
            return None;
        }

        match (top, bottom, left, right) {
            (true, _, true, _) => Some(ResizeDirection::NorthWest),
            (true, _, _, true) => Some(ResizeDirection::NorthEast),
            (_, true, true, _) => Some(ResizeDirection::SouthWest),
            (_, true, _, true) => Some(ResizeDirection::SouthEast),
            (true, _, _, _) => Some(ResizeDirection::North),
            (_, true, _, _) => Some(ResizeDirection::South),
            (_, _, true, _) => Some(ResizeDirection::West),
            (_, _, _, true) => Some(ResizeDirection::East),
            _ => None,
        }
    }

    fn begin_manual_resize(&mut self, direction: ResizeDirection, cursor: PhysicalPosition<f64>) {
        let Ok(position) = self.window.outer_position() else {
            return;
        };
        let size = self.window.inner_size();
        let scale = self.window.scale_factor() as f32;
        self.manual_resize = Some(ManualResize {
            direction,
            start_cursor: cursor,
            start_position: position,
            start_size: size,
            min_width: (520.0 * scale).max(1.0),
            min_height: (260.0 * scale).max(1.0),
        });
    }

    fn update_manual_resize(&mut self, cursor: PhysicalPosition<f64>) {
        let Some(resize) = self.manual_resize else {
            return;
        };
        let dx = (cursor.x - resize.start_cursor.x) as f32;
        let dy = (cursor.y - resize.start_cursor.y) as f32;
        let west = matches!(
            resize.direction,
            ResizeDirection::West | ResizeDirection::NorthWest | ResizeDirection::SouthWest
        );
        let east = matches!(
            resize.direction,
            ResizeDirection::East | ResizeDirection::NorthEast | ResizeDirection::SouthEast
        );
        let north = matches!(
            resize.direction,
            ResizeDirection::North | ResizeDirection::NorthWest | ResizeDirection::NorthEast
        );
        let south = matches!(
            resize.direction,
            ResizeDirection::South | ResizeDirection::SouthWest | ResizeDirection::SouthEast
        );

        let mut width = resize.start_size.width as f32;
        let mut height = resize.start_size.height as f32;
        if east {
            width += dx;
        }
        if west {
            width -= dx;
        }
        if south {
            height += dy;
        }
        if north {
            height -= dy;
        }
        width = width.max(resize.min_width);
        height = height.max(resize.min_height);

        let mut x = resize.start_position.x as f32;
        let mut y = resize.start_position.y as f32;
        if west {
            x += resize.start_size.width as f32 - width;
        }
        if north {
            y += resize.start_size.height as f32 - height;
        }

        self.window
            .set_outer_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
        let _ = self.window.request_inner_size(PhysicalSize::new(
            width.round().max(1.0) as u32,
            height.round().max(1.0) as u32,
        ));
    }

    // ------------------------------------------------------------------
    // Actions
    // ------------------------------------------------------------------

    fn alloc_session_key(&mut self) -> u64 {
        let key = self.next_session_key;
        self.next_session_key = self.next_session_key.wrapping_add(1).max(1);
        key
    }

    fn new_terminal(&mut self, config: &Config) {
        let profile_id = self.shells.default_id.clone();
        self.new_terminal_with(&profile_id, config);
    }

    fn new_terminal_with(&mut self, profile_id: &str, config: &Config) {
        self.close_search();
        self.clear_link_hover();
        let cwd = self.focused_cwd();
        let (tab_id, pane_id) = self.workspace.create_terminal();
        let session_key = self.alloc_session_key();
        self.pending_spawns.insert(
            pane_id,
            PendingSpawn {
                cwd,
                profile_id: profile_id.to_owned(),
                session_key,
                scrollback: None,
                initial_command: None,
                grid: None,
            },
        );
        self.sidebar.profile_menu = false;
        self.sidebar.hovered_profile = None;
        self.focus = Focus::Terminal;
        self.branch_menu = None;
        // New terminals are appended to the sidebar; reveal the newest one.
        self.sidebar.scroll = f32::MAX;

        if let Err(error) = self.sync_layout(config) {
            log::error!("failed to create terminal: {error:#}");
            self.pending_spawns.remove(&pane_id);
            self.workspace.close_tab(tab_id);
            let _ = self.sync_layout(config);
        }
        self.save_session(config, false);

        self.update_window_title();
        self.window.request_redraw();
    }

    fn split_focused(&mut self, direction: SplitDirection, config: &Config) {
        self.close_search();
        self.clear_link_hover();
        let cwd = self.focused_cwd();
        let focused = self.workspace.focused_pane();
        let profile_id = focused
            .and_then(|id| self.workspace.pane(id))
            .map(|pane| pane.profile_id.clone())
            .or_else(|| {
                focused.and_then(|id| {
                    self.pending_spawns
                        .get(&id)
                        .map(|spawn| spawn.profile_id.clone())
                })
            })
            .unwrap_or_else(|| self.shells.default_id.clone());
        let Some(new_pane) = self.workspace.split_focused(direction) else {
            return;
        };
        if let Some(tab) = self.workspace.active_tab_id() {
            self.sidebar.collapsed_tabs.remove(&tab);
        }
        let session_key = self.alloc_session_key();
        self.pending_spawns.insert(
            new_pane,
            PendingSpawn {
                cwd,
                profile_id,
                session_key,
                scrollback: None,
                initial_command: None,
                grid: None,
            },
        );
        self.focus = Focus::Terminal;

        if let Err(error) = self.sync_layout(config) {
            log::error!("failed to split pane: {error:#}");
            self.pending_spawns.remove(&new_pane);
            self.workspace.close_pane(new_pane);
            let _ = self.sync_layout(config);
        }
        self.save_session(config, false);

        self.update_window_title();
        self.window.request_redraw();
    }

    fn close_focused_pane(&mut self, event_loop: &ActiveEventLoop, config: &Config) {
        if let Some(pane) = self.workspace.focused_pane() {
            self.close_pane(pane, event_loop, config);
        }
    }

    fn forget_pane_state(&mut self, pane: PaneId) {
        self.pending_spawns.remove(&pane);
        self.pending_input.remove(&pane);
        self.pending_input_since.remove(&pane);
        self.spawn_errors.remove(&pane);
        self.spawner.cancel(pane);
        self.saved_scrollback.remove(&pane);
        self.scroll_accumulators.remove(&pane);
        self.git_in_flight.remove(&pane);
        self.dirty_panes.remove(&pane);
        self.frame_cache.remove(&pane);
        self.frame_dominant.remove(&pane);
        self.prompt_trims.remove(&pane);
        self.footer_hits.remove(&pane);
        self.pane_scroll_hits.remove(&pane);
        self.pane_bells.remove(&pane);
        if self.footer_hover.is_some_and(|(id, _)| id == pane) {
            self.footer_hover = None;
        }
        if self.scroll_bottom_hover == Some(pane) {
            self.scroll_bottom_hover = None;
        }
        if matches!(self.drag, Some(DragState::PaneScroll(id)) if id == pane) {
            self.drag = None;
        }
        self.scrollback_queue.retain(|queued| *queued != pane);
        if self.selecting == Some(pane) {
            self.selecting = None;
        }
        if self
            .mouse_grab
            .as_ref()
            .is_some_and(|grab| grab.pane == pane)
        {
            self.mouse_grab = None;
        }
        if matches!(self.drag, Some(DragState::Pane(drag)) if drag.pane == pane) {
            self.drag = None;
            self.pane_drag_target = None;
            self.topbar_pressed = false;
        }
        if self
            .last_click
            .is_some_and(|(_, _, clicked)| clicked == pane)
        {
            self.last_click = None;
        }
        if self
            .hovered_link
            .as_ref()
            .is_some_and(|link| link.pane == pane)
        {
            self.clear_link_hover();
        }
        if self
            .completion_view
            .as_ref()
            .is_some_and(|view| view.pane == pane)
        {
            self.clear_completion();
        }
    }

    fn close_pane(&mut self, pane: PaneId, event_loop: &ActiveEventLoop, config: &Config) {
        if self
            .search
            .as_ref()
            .is_some_and(|search| search.pane == pane)
        {
            self.close_search();
        }
        self.clear_link_hover();
        match self.workspace.close_pane(pane) {
            CloseOutcome::NotFound => self.forget_pane_state(pane),
            CloseOutcome::WorkspaceEmpty => {
                self.save_session(config, true);
                event_loop.exit();
            }
            CloseOutcome::PaneClosed | CloseOutcome::TabClosed => {
                self.forget_pane_state(pane);
                self.selecting = None;
                self.sidebar.hovered = None;
                self.agents_dirty = true;
                self.relayout(config);
                self.save_session(config, false);
            }
        }
    }

    fn close_tab(&mut self, tab: TabId, event_loop: &ActiveEventLoop, config: &Config) {
        self.close_search();
        self.clear_link_hover();
        let leaves = self
            .workspace
            .tabs
            .iter()
            .find(|item| item.id == tab)
            .map(Tab::leaves)
            .unwrap_or_default();
        match self.workspace.close_tab(tab) {
            CloseOutcome::NotFound => {}
            CloseOutcome::WorkspaceEmpty => {
                self.save_session(config, true);
                event_loop.exit();
            }
            CloseOutcome::TabClosed | CloseOutcome::PaneClosed => {
                for pane in leaves {
                    self.forget_pane_state(pane);
                }
                self.selecting = None;
                self.sidebar.hovered = None;
                self.agents_dirty = true;
                self.relayout(config);
                self.save_session(config, false);
            }
        }
    }

    fn toggle_workspace(&mut self, tab: TabId, config: &Config) {
        if !self.sidebar.collapsed_tabs.remove(&tab) {
            self.sidebar.collapsed_tabs.insert(tab);
        }
        self.relayout(config);
    }

    fn toggle_tab_pinned(&mut self, tab: TabId, config: &Config) {
        let Some(pinned) = self
            .workspace
            .tabs
            .iter()
            .find(|item| item.id == tab)
            .map(|item| !item.pinned)
        else {
            return;
        };
        if !self.workspace.set_pinned(tab, pinned) {
            return;
        }
        self.sidebar_drag = None;
        self.relayout(config);
        self.save_session(config, false);
        self.window.request_redraw();
    }

    fn open_tab_menu(&mut self, tab: TabId, x: f32, y: f32, config: &Config) {
        if self.rename.is_some() {
            self.commit_rename(config);
        }
        self.select_tab(tab, config);
        self.sidebar_drag = None;
        self.tab_menu = Some(TabMenu {
            tab,
            anchor: (x, y),
            selected: 0,
        });
        self.window.request_redraw();
    }

    fn close_tab_menu(&mut self) {
        if self.tab_menu.take().is_some() {
            self.window.request_redraw();
        }
    }

    fn tab_menu_layout(&self, config: &Config) -> Option<TabMenuLayout> {
        let menu = self.tab_menu.as_ref()?;
        let sidebar = self.view.sidebar.rect;
        if sidebar.width <= 1.0 {
            return None;
        }
        let scale = self.renderer.scale_factor() as f32;
        let ui_font_size = self.renderer.physical(config.ui_font_size);
        let size = self.window.inner_size();
        let window_width = size.width.max(1) as f32;
        let window_height = size.height.max(1) as f32;
        let padding = (6.0 * scale).max(4.0);
        let row_height = (ui_font_size * 1.75).max(24.0 * scale);
        let width = (sidebar.width - 8.0 * scale)
            .max(1.0)
            .min((190.0 * scale).max(140.0));
        let height = padding * 2.0 + row_height * 2.0;

        let x = menu
            .anchor
            .0
            .min(sidebar.right() - width - 4.0 * scale)
            .max(sidebar.x + 4.0 * scale)
            .min((window_width - width).max(0.0));
        let mut y = menu.anchor.1;
        if y + height > window_height - 4.0 * scale {
            y = menu.anchor.1 - height;
        }
        let y = y.clamp(0.0, (window_height - height).max(0.0));
        let row_width = (width - padding * 2.0).max(1.0);
        let rows = [
            Rect::new(x + padding, y + padding, row_width, row_height),
            Rect::new(x + padding, y + padding + row_height, row_width, row_height),
        ];

        Some(TabMenuLayout {
            rect: Rect::new(x, y, width, height),
            rows,
        })
    }

    fn handle_tab_menu_click(
        &mut self,
        state: ElementState,
        button: MouseButton,
        x: f32,
        y: f32,
        config: &Config,
    ) -> bool {
        let Some(layout) = self.tab_menu_layout(config) else {
            self.tab_menu = None;
            return false;
        };
        if !layout.rect.contains(x, y) {
            if state == ElementState::Pressed {
                self.close_tab_menu();
            }
            return false;
        }

        if state == ElementState::Pressed
            && button == MouseButton::Left
            && let Some(index) = layout.rows.iter().position(|row| row.contains(x, y))
        {
            self.activate_tab_menu(index, config);
        }
        true
    }

    fn handle_tab_menu_key(&mut self, event: &winit::event::KeyEvent, config: &Config) -> bool {
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.close_tab_menu();
                return true;
            }
            Key::Named(NamedKey::Enter) => {
                let index = self
                    .tab_menu
                    .as_ref()
                    .map(|menu| menu.selected)
                    .unwrap_or(0);
                self.activate_tab_menu(index, config);
                return true;
            }
            Key::Named(NamedKey::ArrowUp) | Key::Named(NamedKey::Home) => {
                if let Some(menu) = self.tab_menu.as_mut() {
                    menu.selected = 0;
                }
            }
            Key::Named(NamedKey::ArrowDown) | Key::Named(NamedKey::End) => {
                if let Some(menu) = self.tab_menu.as_mut() {
                    menu.selected = 1;
                }
            }
            _ => return true,
        }
        self.window.request_redraw();
        true
    }

    fn activate_tab_menu(&mut self, index: usize, config: &Config) {
        let Some(menu) = self.tab_menu.take() else {
            return;
        };
        match index {
            0 => self.toggle_tab_pinned(menu.tab, config),
            1 => self.start_rename(menu.tab, config),
            _ => {}
        }
        self.window.request_redraw();
    }

    fn open_file_menu(&mut self, row_index: usize, x: f32, y: f32) {
        let Some(row) = self.explorer.rows.get(row_index).cloned() else {
            return;
        };
        self.tab_menu = None;
        self.file_menu = Some(FileMenu {
            path: row.path,
            is_dir: row.is_dir,
            anchor: (x, y),
            selected: 0,
        });
        self.window.request_redraw();
    }

    fn close_file_menu(&mut self) {
        if self.file_menu.take().is_some() {
            self.window.request_redraw();
        }
    }

    fn file_menu_layout(&self, config: &Config) -> Option<FileMenuLayout> {
        let menu = self.file_menu.as_ref()?;
        let sidebar = self.view.sidebar.rect;
        if sidebar.width <= 1.0 {
            return None;
        }
        let scale = self.renderer.scale_factor() as f32;
        let ui_font_size = self.renderer.physical(config.ui_font_size);
        let size = self.window.inner_size();
        let window_width = size.width.max(1) as f32;
        let window_height = size.height.max(1) as f32;
        let padding = (6.0 * scale).max(4.0);
        let row_height = (ui_font_size * 1.72).max(24.0 * scale);
        let width = (196.0 * scale).min((window_width - 16.0 * scale).max(120.0));
        let height = padding * 2.0 + row_height * SidebarFileAction::ALL.len() as f32;
        let x = menu
            .anchor
            .0
            .min((window_width - width - 6.0 * scale).max(6.0 * scale))
            .max(6.0 * scale);
        let mut y = menu.anchor.1;
        if y + height > window_height - 6.0 * scale {
            y = menu.anchor.1 - height;
        }
        let y = y.clamp(
            6.0 * scale,
            (window_height - height - 6.0 * scale).max(6.0 * scale),
        );
        let row_width = (width - padding * 2.0).max(1.0);
        let rows = std::array::from_fn(|index| {
            Rect::new(
                x + padding,
                y + padding + index as f32 * row_height,
                row_width,
                row_height,
            )
        });
        Some(FileMenuLayout {
            rect: Rect::new(x, y, width, height),
            rows,
        })
    }

    fn handle_file_menu_click(
        &mut self,
        state: ElementState,
        button: MouseButton,
        x: f32,
        y: f32,
        config: &Config,
    ) -> bool {
        let Some(layout) = self.file_menu_layout(config) else {
            self.file_menu = None;
            return false;
        };
        if !layout.rect.contains(x, y) {
            if state == ElementState::Pressed {
                self.close_file_menu();
            }
            return false;
        }
        if state == ElementState::Pressed
            && button == MouseButton::Left
            && let Some(index) = layout.rows.iter().position(|row| row.contains(x, y))
        {
            self.activate_file_menu(index, config);
        }
        true
    }

    fn handle_file_menu_key(&mut self, event: &winit::event::KeyEvent, config: &Config) -> bool {
        let count = SidebarFileAction::ALL.len();
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.close_file_menu();
                return true;
            }
            Key::Named(NamedKey::Enter) => {
                let index = self.file_menu.as_ref().map(|m| m.selected).unwrap_or(0);
                self.activate_file_menu(index, config);
                return true;
            }
            Key::Named(NamedKey::ArrowUp) => {
                if let Some(menu) = self.file_menu.as_mut() {
                    menu.selected = (menu.selected + count - 1) % count;
                }
            }
            Key::Named(NamedKey::ArrowDown) => {
                if let Some(menu) = self.file_menu.as_mut() {
                    menu.selected = (menu.selected + 1) % count;
                }
            }
            Key::Named(NamedKey::Home) => {
                if let Some(menu) = self.file_menu.as_mut() {
                    menu.selected = 0;
                }
            }
            Key::Named(NamedKey::End) => {
                if let Some(menu) = self.file_menu.as_mut() {
                    menu.selected = count - 1;
                }
            }
            _ => return true,
        }
        self.window.request_redraw();
        true
    }

    fn activate_file_menu(&mut self, index: usize, config: &Config) {
        let Some(menu) = self.file_menu.take() else {
            return;
        };
        let Some(&action) = SidebarFileAction::ALL.get(index) else {
            return;
        };
        let parent = if menu.is_dir {
            menu.path.clone()
        } else {
            menu.path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.explorer.root.clone())
        };
        match action {
            SidebarFileAction::NewFile => {
                self.file_prompt = Some(FilePrompt {
                    kind: FilePromptKind::NewFile { parent },
                    input: String::new(),
                });
            }
            SidebarFileAction::NewFolder => {
                self.file_prompt = Some(FilePrompt {
                    kind: FilePromptKind::NewFolder { parent },
                    input: String::new(),
                });
            }
            SidebarFileAction::Rename => {
                let current_name = menu
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_owned();
                self.file_prompt = Some(FilePrompt {
                    kind: FilePromptKind::Rename {
                        path: menu.path,
                        is_dir: menu.is_dir,
                    },
                    input: current_name,
                });
            }
            SidebarFileAction::Duplicate => match explorer_ops::duplicate_entry(&menu.path) {
                Ok(created) => {
                    self.request_explorer_scan();
                    let name = created
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("copy");
                    self.show_toast(
                        format!("Duplicated as {name}"),
                        ToastKind::Success,
                        Duration::from_secs(3),
                    );
                }
                Err(error) => {
                    self.show_toast(
                        format!("Duplicate failed: {error}"),
                        ToastKind::Error,
                        Duration::from_secs(4),
                    );
                }
            },
            SidebarFileAction::CopyPath => {
                let text = menu.path.display().to_string();
                if let Some(clipboard) = self.clipboard()
                    && clipboard.set_text(text).is_ok()
                {
                    self.show_toast(
                        "Copied path to clipboard",
                        ToastKind::Info,
                        Duration::from_secs(2),
                    );
                }
            }
            SidebarFileAction::CopyRelativePath => {
                let text = explorer_ops::display_relative_path(&menu.path, &self.explorer.root);
                if let Some(clipboard) = self.clipboard()
                    && clipboard.set_text(text).is_ok()
                {
                    self.show_toast(
                        "Copied relative path to clipboard",
                        ToastKind::Info,
                        Duration::from_secs(2),
                    );
                }
            }
            SidebarFileAction::Delete => {
                let display_name =
                    explorer_ops::display_relative_path(&menu.path, &self.explorer.root);
                self.file_prompt = Some(FilePrompt {
                    kind: FilePromptKind::ConfirmDelete {
                        path: menu.path,
                        is_dir: menu.is_dir,
                        display_name,
                    },
                    input: String::new(),
                });
            }
        }
        let _ = config;
        self.window.request_redraw();
    }

    fn file_prompt_layout(&self) -> Option<FilePromptLayout> {
        self.file_prompt.as_ref()?;
        let scale = self.renderer.scale_factor() as f32;
        let size = self.window.inner_size();
        let win_w = size.width.max(1) as f32;
        let win_h = size.height.max(1) as f32;
        let card_w = (420.0 * scale).min((win_w - 32.0 * scale).max(240.0));
        let card_h = (150.0 * scale).round();
        let card = Rect::new(
            ((win_w - card_w) / 2.0).round(),
            ((win_h - card_h) / 2.0).round(),
            card_w,
            card_h,
        );
        let pad = (16.0 * scale).round();
        let input = Rect::new(
            card.x + pad,
            card.y + (48.0 * scale).round(),
            (card.width - pad * 2.0).max(1.0),
            (30.0 * scale).round(),
        );
        let btn_h = (28.0 * scale).round();
        let btn_y = card.bottom() - pad - btn_h;
        let confirm_w = (92.0 * scale).round();
        let cancel_w = (76.0 * scale).round();
        let gap = (8.0 * scale).round();
        let btn_confirm = Rect::new(card.right() - pad - confirm_w, btn_y, confirm_w, btn_h);
        let btn_cancel = Rect::new(btn_confirm.x - gap - cancel_w, btn_y, cancel_w, btn_h);
        Some(FilePromptLayout {
            card,
            input,
            btn_cancel,
            btn_confirm,
        })
    }

    fn handle_file_prompt_click(
        &mut self,
        state: ElementState,
        button: MouseButton,
        x: f32,
        y: f32,
        config: &Config,
    ) -> bool {
        let Some(layout) = self.file_prompt_layout() else {
            return false;
        };
        if state == ElementState::Pressed && button == MouseButton::Left {
            if !layout.card.contains(x, y) || layout.btn_cancel.contains(x, y) {
                self.file_prompt = None;
                self.window.request_redraw();
                return true;
            }
            if layout.btn_confirm.contains(x, y) {
                self.submit_file_prompt(config);
                return true;
            }
        }
        true
    }

    fn handle_file_prompt_key(&mut self, event: &winit::event::KeyEvent, config: &Config) -> bool {
        let is_delete = matches!(
            self.file_prompt.as_ref().map(|p| &p.kind),
            Some(FilePromptKind::ConfirmDelete { .. })
        );
        let ctrl = self.modifiers.control_key();
        let alt = self.modifiers.alt_key();
        let super_key = self.modifiers.super_key();
        let cmd = if cfg!(target_os = "macos") {
            super_key && !ctrl
        } else {
            ctrl && !super_key
        };
        if !is_delete && cmd && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)) {
            if let Some(clip) = self.clipboard().and_then(|c| c.get_text().ok())
                && let Some(prompt) = &mut self.file_prompt
            {
                for ch in clip.chars().filter(|c| !c.is_control()) {
                    prompt.input.push(ch);
                }
                self.window.request_redraw();
            }
            return true;
        }
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.file_prompt = None;
                self.window.request_redraw();
                return true;
            }
            Key::Named(NamedKey::Enter) => {
                self.submit_file_prompt(config);
                return true;
            }
            Key::Named(NamedKey::Backspace) if !is_delete => {
                if let Some(prompt) = &mut self.file_prompt {
                    prompt.input.pop();
                }
                self.window.request_redraw();
                return true;
            }
            _ => {
                if !is_delete
                    && !(cmd || (ctrl && !alt))
                    && let Some(text) = &event.text
                    && let Some(prompt) = &mut self.file_prompt
                {
                    for ch in text.chars().filter(|c| !c.is_control()) {
                        prompt.input.push(ch);
                    }
                    self.window.request_redraw();
                }
            }
        }
        true
    }

    fn submit_file_prompt(&mut self, config: &Config) {
        let Some(prompt) = self.file_prompt.take() else {
            return;
        };
        let is_dir_create = matches!(prompt.kind, FilePromptKind::NewFolder { .. });
        match prompt.kind {
            FilePromptKind::NewFile { parent } | FilePromptKind::NewFolder { parent } => {
                let is_dir = is_dir_create;
                let raw = prompt.input.trim();
                if raw.is_empty() {
                    self.window.request_redraw();
                    return;
                }
                match explorer_ops::create_entry(&parent, raw, is_dir) {
                    Ok(created) => {
                        if parent != self.explorer.root {
                            self.explorer.expand(&parent);
                        }
                        self.request_explorer_scan();
                        if is_dir {
                            self.show_toast(
                                format!("Created folder {raw}"),
                                ToastKind::Success,
                                Duration::from_secs(3),
                            );
                        } else {
                            self.open_file(created, config);
                        }
                    }
                    Err(error) => {
                        self.show_toast(
                            format!("Create failed: {error}"),
                            ToastKind::Error,
                            Duration::from_secs(4),
                        );
                    }
                }
            }
            FilePromptKind::Rename { path, .. } => {
                let raw = prompt.input.trim();
                if raw.is_empty() {
                    self.window.request_redraw();
                    return;
                }
                match explorer_ops::rename_entry(&path, raw) {
                    Ok(new_path) => {
                        if new_path != path {
                            self.explorer.remap_expanded_prefix(&path, &new_path);
                            if let Some(editor) = &mut self.editor
                                && let Some(mapped) = explorer_ops::remap_path_after_rename(
                                    &editor.path,
                                    &path,
                                    &new_path,
                                )
                            {
                                editor.path = mapped;
                            }
                            if let Some(pending) = &mut self.editor_switch
                                && let Some(mapped) = explorer_ops::remap_path_after_rename(
                                    &pending.path,
                                    &path,
                                    &new_path,
                                )
                            {
                                pending.path = mapped;
                            }
                            self.request_explorer_scan();
                            self.show_toast(
                                format!("Renamed to {raw}"),
                                ToastKind::Success,
                                Duration::from_secs(3),
                            );
                        }
                    }
                    Err(error) => {
                        self.show_toast(
                            format!("Rename failed: {error}"),
                            ToastKind::Error,
                            Duration::from_secs(4),
                        );
                    }
                }
            }
            FilePromptKind::ConfirmDelete {
                path, display_name, ..
            } => {
                let root = self.explorer.root.clone();
                match explorer_ops::delete_entry(&path, &root) {
                    Ok(()) => {
                        self.explorer.remove_expanded_prefix(&path);
                        let is_deleted = |p: &Path| p == path || p.starts_with(&path);
                        if self
                            .editor_switch
                            .as_ref()
                            .is_some_and(|pending| is_deleted(&pending.path))
                        {
                            self.editor_switch = None;
                        }
                        let mut kept_dirty = false;
                        if let Some(editor) = &self.editor
                            && is_deleted(&editor.path)
                        {
                            if editor.dirty {
                                kept_dirty = true;
                            } else {
                                self.close_editor(config);
                            }
                        }
                        self.request_explorer_scan();
                        self.show_toast(
                            if kept_dirty {
                                format!("Deleted {display_name} (unsaved buffer kept open)")
                            } else {
                                format!("Deleted {display_name}")
                            },
                            ToastKind::Info,
                            Duration::from_secs(3),
                        );
                    }
                    Err(error) => {
                        self.show_toast(
                            format!("Delete failed: {error}"),
                            ToastKind::Error,
                            Duration::from_secs(4),
                        );
                    }
                }
            }
        }
        self.window.request_redraw();
    }

    fn open_editor_find(&mut self, replace: bool, config: &Config) {
        if self.editor.is_none() || self.diff_view.is_some() {
            return;
        }
        self.editor_find.open = true;
        if replace {
            self.editor_find.replace_open = true;
        }
        self.editor_find.focused = true;
        if let Some(editor) = &self.editor
            && let Some(sel) = editor.selected_text()
            && !sel.contains('\n')
            && sel.len() <= 80
        {
            self.editor_find.query = sel;
        }
        self.editor_find.focus_field = if replace && !self.editor_find.query.is_empty() {
            EditorFindField::Replace
        } else {
            EditorFindField::Find
        };
        self.recompute_editor_find(true);
        self.relayout(config);
        self.window.request_redraw();
    }

    fn close_editor_find(&mut self, config: &Config) {
        if !self.editor_find.open {
            return;
        }
        self.editor_find.open = false;
        self.editor_find.focused = false;
        self.editor_find.matches.clear();
        self.relayout(config);
        self.window.request_redraw();
    }

    fn recompute_editor_find(&mut self, jump_to_nearest: bool) {
        if !self.editor_find.open || self.editor_find.query.is_empty() {
            self.editor_find.matches.clear();
            self.editor_find.current = 0;
            return;
        }
        let Some(editor) = &self.editor else {
            self.editor_find.matches.clear();
            self.editor_find.current = 0;
            return;
        };
        self.editor_find.matches = crate::ide_search::find_in_lines(
            &editor.lines,
            &self.editor_find.query,
            self.editor_find.case_sensitive,
        );
        if self.editor_find.matches.is_empty() {
            self.editor_find.current = 0;
            return;
        }
        if jump_to_nearest {
            let cur = (editor.cursor_row, editor.cursor_col);
            self.editor_find.current = self
                .editor_find
                .matches
                .iter()
                .position(|m| (m.row, m.col_start) >= cur)
                .unwrap_or(0);
            self.jump_to_editor_find_match();
        } else if self.editor_find.current >= self.editor_find.matches.len() {
            self.editor_find.current = 0;
        }
    }

    fn jump_to_editor_find_match(&mut self) {
        let Some(m) = self
            .editor_find
            .matches
            .get(self.editor_find.current)
            .cloned()
        else {
            return;
        };
        let before = self.editor_state();
        let visible_rows = self.view.editor.map_or(20, |layout| {
            let metrics = self.renderer.cell_metrics();
            (layout.text.height / metrics.height).floor().max(1.0) as usize
        });
        if let Some(editor) = &mut self.editor {
            editor.set_cursor(m.row, m.col_start);
            editor.center_on_row(m.row, visible_rows);
        }
        self.ensure_editor_visible();
        self.after_editor_change(before);
    }

    fn step_editor_find(&mut self, forward: bool) {
        let len = self.editor_find.matches.len();
        if len == 0 {
            return;
        }
        self.editor_find.current = if forward {
            (self.editor_find.current + 1) % len
        } else {
            (self.editor_find.current + len - 1) % len
        };
        self.jump_to_editor_find_match();
        self.window.request_redraw();
    }

    fn editor_find_push(&mut self, text: &str) {
        let target = match self.editor_find.focus_field {
            EditorFindField::Find => &mut self.editor_find.query,
            EditorFindField::Replace => &mut self.editor_find.replace_query,
        };
        for ch in text.chars().filter(|c| !c.is_control()) {
            target.push(ch);
        }
        if self.editor_find.focus_field == EditorFindField::Find {
            self.recompute_editor_find(true);
        }
    }

    fn replace_current_editor_match(&mut self) {
        if !self.editor_find.open || self.editor_find.query.is_empty() {
            return;
        }
        if self.editor_find.matches.is_empty() {
            self.recompute_editor_find(false);
        }
        let Some(m) = self
            .editor_find
            .matches
            .get(self.editor_find.current)
            .cloned()
        else {
            return;
        };
        let replacement = self.editor_find.replace_query.clone();
        let before = self.editor_state();
        let new_end = match &mut self.editor {
            Some(editor) => editor.replace_range(
                EditorPos::new(m.row, m.col_start),
                EditorPos::new(m.row, m.col_end),
                &replacement,
            ),
            None => return,
        };
        self.ensure_editor_visible();
        self.after_editor_change(before);
        if !self.editor_find.matches.is_empty() {
            let after = (new_end.row, new_end.col);
            self.editor_find.current = self
                .editor_find
                .matches
                .iter()
                .position(|hit| (hit.row, hit.col_start) >= after)
                .unwrap_or(0);
            self.jump_to_editor_find_match();
        }
        self.window.request_redraw();
    }

    fn replace_all_editor_matches(&mut self) {
        if !self.editor_find.open || self.editor_find.query.is_empty() {
            return;
        }
        let query = self.editor_find.query.clone();
        let replacement = self.editor_find.replace_query.clone();
        let case_sensitive = self.editor_find.case_sensitive;
        let before = self.editor_state();
        let count = match &mut self.editor {
            Some(editor) => editor.replace_all(&query, &replacement, case_sensitive),
            None => 0,
        };
        if count > 0 {
            self.ensure_editor_visible();
            self.after_editor_change(before);
            self.show_toast(
                format!(
                    "Replaced {count} occurrence{}",
                    if count == 1 { "" } else { "s" }
                ),
                ToastKind::Info,
                Duration::from_secs(2),
            );
            self.window.request_redraw();
        }
    }

    fn handle_editor_find_key(&mut self, event: &winit::event::KeyEvent, config: &Config) -> bool {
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

        if let PhysicalKey::Code(code) = event.physical_key {
            if (macos && cmd && alt && !shift && code == KeyCode::KeyF)
                || (!macos && cmd && !alt && !shift && code == KeyCode::KeyH)
            {
                self.open_editor_find(true, config);
                return true;
            }
            if cmd && !alt && !shift && code == KeyCode::KeyF {
                self.editor_find.focus_field = EditorFindField::Find;
                self.window.request_redraw();
                return true;
            }
            if cmd && code == KeyCode::KeyV {
                if let Some(clip) = self.clipboard().and_then(|c| c.get_text().ok()) {
                    self.editor_find_push(&clip);
                    self.window.request_redraw();
                }
                return true;
            }
        }

        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.close_editor_find(config);
                return true;
            }
            Key::Named(NamedKey::Tab) if self.editor_find.replace_open => {
                self.editor_find.focus_field = match self.editor_find.focus_field {
                    EditorFindField::Find => EditorFindField::Replace,
                    EditorFindField::Replace => EditorFindField::Find,
                };
                self.window.request_redraw();
                return true;
            }
            Key::Named(NamedKey::Enter) => {
                if self.editor_find.focus_field == EditorFindField::Replace {
                    self.replace_current_editor_match();
                } else {
                    self.step_editor_find(!shift);
                }
                return true;
            }
            Key::Named(NamedKey::Backspace) => {
                match self.editor_find.focus_field {
                    EditorFindField::Find => {
                        self.editor_find.query.pop();
                        self.recompute_editor_find(true);
                    }
                    EditorFindField::Replace => {
                        self.editor_find.replace_query.pop();
                    }
                }
                self.window.request_redraw();
                return true;
            }
            _ => {
                if !(cmd || (ctrl && !alt))
                    && let Some(text) = &event.text
                {
                    self.editor_find_push(text);
                    self.window.request_redraw();
                    return true;
                }
            }
        }
        false
    }

    fn start_rename(&mut self, tab: TabId, config: &Config) {
        if self.rename.is_some() {
            self.commit_rename(config);
        }
        let Some(text) = self
            .workspace
            .tabs
            .iter()
            .find(|item| item.id == tab)
            .map(|item| {
                item.custom_title
                    .clone()
                    .unwrap_or_else(|| item.title.clone())
            })
        else {
            return;
        };
        self.select_tab(tab, config);
        self.sidebar_drag = None;
        self.last_sidebar_click = None;
        self.rename = Some(RenameState { tab, text });
        self.window.request_redraw();
    }

    fn commit_rename(&mut self, config: &Config) {
        let Some(state) = self.rename.take() else {
            return;
        };
        let title = (!state.text.trim().is_empty()).then(|| state.text.trim().to_owned());
        if self.workspace.set_tab_custom_title(state.tab, title) {
            self.update_window_title();
            self.save_session(config, false);
        }
        self.window.request_redraw();
    }

    fn handle_rename_key(&mut self, event: &winit::event::KeyEvent, config: &Config) -> bool {
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.rename = None;
                self.window.request_redraw();
                return true;
            }
            Key::Named(NamedKey::Enter) => {
                self.commit_rename(config);
                return true;
            }
            _ => {}
        }

        let mut changed = false;
        if let Some(rename) = self.rename.as_mut() {
            match &event.logical_key {
                Key::Named(NamedKey::Backspace) => {
                    changed = rename.text.pop().is_some();
                }
                _ => {
                    if let Some(text) = &event.text {
                        let clean: String = text
                            .chars()
                            .filter(|character| !character.is_control())
                            .collect();
                        if !clean.is_empty() {
                            let used = rename.text.chars().count();
                            let room = 120usize.saturating_sub(used);
                            if room > 0 {
                                rename.text.extend(clean.chars().take(room));
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        if changed {
            self.window.request_redraw();
        }
        true
    }

    fn select_pane(&mut self, tab: TabId, pane: PaneId, config: &Config) {
        self.close_search();
        self.clear_link_hover();
        self.workspace.select_tab(tab);
        if self.workspace.focus_pane(pane) {
            self.focus = Focus::Terminal;
            self.mark_pane_agents_seen(pane);
            self.agents_dirty = true;
            self.sync_explorer_to_focused();
            self.update_window_title();
            self.relayout(config);
        }
    }

    fn select_tab(&mut self, tab: TabId, config: &Config) {
        self.close_search();
        self.clear_link_hover();
        if self.workspace.select_tab(tab) {
            self.focus = Focus::Terminal;
            self.relayout(config);
        }
    }

    fn select_tab_index(&mut self, index: usize, config: &Config) {
        if self.workspace.select_index(index) {
            self.focus = Focus::Terminal;
            self.relayout(config);
        }
    }

    fn next_terminal(&mut self, delta: i32, config: &Config) {
        if self.workspace.next_terminal(delta) {
            self.focus = Focus::Terminal;
            self.relayout(config);
        }
    }

    fn dispatch_menu(&mut self, action: menu::Action, config: &Config) {
        self.refresh_cwds(config);
        let cwd = self.focused_cwd();
        match action {
            menu::Action::CommandPalette => {
                self.window.focus_window();
                self.open_palette();
            }
            menu::Action::Explorer => menu::open_explorer(&cwd),
            menu::Action::OpenCode => menu::open_in_code(&cwd),
            menu::Action::CodeReview => {
                let _ = self.proxy.send_event(UserEvent::OpenCodeReview { cwd });
            }
            menu::Action::GitManager => {
                let _ = self.proxy.send_event(UserEvent::OpenGitManager { cwd });
            }
            menu::Action::AgentMode => {
                let _ = self.proxy.send_event(UserEvent::OpenAgentMode);
            }
            menu::Action::AgentIdeMode => {
                let _ = self.proxy.send_event(UserEvent::OpenAgentIde {
                    cwd: self.focused_cwd(),
                });
            }
            menu::Action::Settings => self.open_settings(config),
            menu::Action::About => {
                self.window.focus_window();
                self.open_about();
            }
            // Quit needs the event loop to save and close; `App::user_event`
            // handles it before it can reach this method.
            menu::Action::Quit => {}
        }
    }

    pub(crate) fn focused_cwd(&self) -> PathBuf {
        let Some(pane_id) = self.workspace.focused_pane() else {
            return default_directory();
        };
        if let Some(cwd) = self
            .workspace
            .pane(pane_id)
            .and_then(|pane| pane.cwd.clone())
        {
            return cwd;
        }
        self.pending_spawns
            .get(&pane_id)
            .map(|spawn| spawn.cwd.clone())
            .unwrap_or_else(default_directory)
    }

    fn sync_explorer_to_focused(&mut self) {
        let focused = self.workspace.focused_pane();
        if self.explorer_pane != focused {
            self.explorer_pane = focused;
            self.explorer_pinned = false;
        }
        if self.explorer_pinned {
            return;
        }
        let cwd = self.focused_cwd();
        if self.explorer.prepare_root(cwd) {
            self.request_explorer_scan();
        }
    }

    fn explorer_go_up(&mut self, config: &Config) {
        let Some(parent) = self.explorer.root.parent().map(Path::to_path_buf) else {
            return;
        };
        if self.explorer.prepare_root(parent) {
            self.request_explorer_scan();
        }
        self.explorer_pane = self.workspace.focused_pane();
        self.explorer_pinned = true;
        self.relayout(config);
    }

    /// Poll the focused child process cwd so the file explorer and the menu
    /// actions follow `cd`.
    fn refresh_cwds(&mut self, config: &Config) {
        let mut pids = Vec::new();
        for tab in &self.workspace.tabs {
            for pane in tab.panes.values() {
                if pane.cwd_from_shell {
                    continue;
                }
                if let Some(pid) = pane.session.process_id() {
                    pids.push(Pid::from_u32(pid));
                }
            }
        }
        if pids.is_empty() {
            // Every live pane reports its CWD via shell OSC 7/9;9, so we do
            // not need to keep a sysinfo process cache resident.
            self.processes = None;
            return;
        }

        if self.processes.is_none() {
            self.processes = System::new().ok();
        }
        let Some(system) = self.processes.as_mut() else {
            return;
        };
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
        );

        let mut updates = Vec::new();
        for tab in &self.workspace.tabs {
            for pane in tab.panes.values() {
                if pane.cwd_from_shell {
                    continue;
                }
                if let Some(pid) = pane.session.process_id()
                    && let Some(cwd) = system
                        .process(Pid::from_u32(pid))
                        .and_then(|process| process.cwd())
                {
                    updates.push((pane.id, cwd.to_path_buf()));
                }
            }
        }

        let focused = self.workspace.focused_pane();
        let mut focused_cwd = None;
        let mut cwd_changed = Vec::new();
        for (pane_id, cwd) in updates {
            if let Some(pane) = self.workspace.pane_mut(pane_id)
                && pane.cwd.as_ref() != Some(&cwd)
            {
                pane.cwd = Some(cwd.clone());
                cwd_changed.push(pane_id);
                if Some(pane_id) == focused {
                    focused_cwd = Some(cwd);
                }
            }
        }

        if let Some(cwd) = focused_cwd {
            log::debug!("focused cwd: {}", cwd.display());
            self.explorer_pinned = false;
            if self.explorer.prepare_root(cwd) {
                self.request_explorer_scan();
            }
            if self.sidebar.mode == SidebarMode::Files {
                self.relayout(config);
            }
        }

        for pane_id in cwd_changed {
            self.request_git_status(pane_id);
        }
    }

    fn request_git_status(&mut self, pane_id: PaneId) {
        let Some(pane) = self.workspace.pane(pane_id) else {
            return;
        };
        let cwd = pane.cwd.clone().unwrap_or_else(default_directory);
        self.request_git_status_group(vec![pane_id], cwd, Arc::default());
    }

    fn request_git_status_groups(&mut self, groups: HashMap<PathBuf, Vec<PaneId>>) {
        let poll = Arc::new(git_status::Poll::default());
        for (cwd, panes) in groups {
            self.request_git_status_group(panes, cwd, Arc::clone(&poll));
        }
    }

    fn request_git_status_group(
        &mut self,
        panes: Vec<PaneId>,
        cwd: PathBuf,
        poll: Arc<git_status::Poll>,
    ) {
        let pending: Vec<PaneId> = panes
            .into_iter()
            .filter(|pane_id| !self.git_in_flight.contains(pane_id))
            .collect();
        if pending.is_empty() {
            return;
        }
        for pane_id in &pending {
            self.git_in_flight.insert(*pane_id);
        }

        let proxy = self.proxy.clone();
        let event_panes = pending.clone();
        let spawned = std::thread::Builder::new()
            .name("git-status".into())
            .spawn(move || {
                let status = poll.inspect(&cwd);
                let _ = proxy.send_event(UserEvent::GitStatus {
                    panes: event_panes,
                    cwd,
                    status,
                });
            });

        if spawned.is_err() {
            for pane_id in &pending {
                self.git_in_flight.remove(pane_id);
            }
        }
    }

    fn refresh_git_statuses(&mut self) {
        self.git_in_flight
            .retain(|pane_id| self.workspace.pane(*pane_id).is_some());

        // Keep each pane's cwd for stale-result checks. The workers share the
        // status for directories resolving to the same worktree.
        let active_panes = self
            .workspace
            .active_tab()
            .map(Tab::leaves)
            .unwrap_or_default();
        let mut groups: HashMap<PathBuf, Vec<PaneId>> = HashMap::new();
        for pane_id in active_panes {
            let Some(pane) = self.workspace.pane(pane_id) else {
                continue;
            };
            let cwd = pane.cwd.clone().unwrap_or_else(default_directory);
            groups.entry(cwd).or_default().push(pane_id);
        }
        self.request_git_status_groups(groups);
    }

    fn on_git_status(&mut self, panes: Vec<PaneId>, cwd: PathBuf, status: Option<GitStatus>) {
        let mut changed_visible = false;
        let mut retry = Vec::new();

        for pane_id in &panes {
            self.git_in_flight.remove(pane_id);
            let Some(pane) = self.workspace.pane(*pane_id) else {
                continue;
            };
            if pane.cwd.as_ref() != Some(&cwd) {
                // The shell moved while the request was running; try again
                // with the pane's current directory.
                retry.push(*pane_id);
                continue;
            }

            let changed = pane.git_status != status;
            if changed && self.view.panes.iter().any(|view| view.id == *pane_id) {
                changed_visible = true;
            }
            if changed && self.pane_has_agent(*pane_id) {
                self.agents_dirty = true;
            }
            if let Some(pane) = self.workspace.pane_mut(*pane_id) {
                pane.git_status = status.clone();
            }
        }

        if changed_visible {
            self.window.request_redraw();
        }
        for pane_id in retry {
            self.request_git_status(pane_id);
        }
    }

    fn toggle_branch_menu(&mut self, pane_id: PaneId) {
        if self
            .branch_menu
            .as_ref()
            .is_some_and(|menu| menu.pane == pane_id)
        {
            self.branch_menu = None;
            self.window.request_redraw();
            return;
        }

        let Some(cwd) = self
            .workspace
            .pane(pane_id)
            .and_then(|pane| pane.cwd.clone())
        else {
            return;
        };

        self.clear_completion();
        self.branch_menu = Some(BranchMenu {
            pane: pane_id,
            cwd: cwd.clone(),
            branches: Vec::new(),
            selected: 0,
            loading: true,
            error: None,
            busy: None,
        });
        self.request_branches(pane_id, cwd);
        self.window.request_redraw();
    }

    fn request_branches(&mut self, pane_id: PaneId, cwd: PathBuf) {
        let proxy = self.proxy.clone();
        let thread_cwd = cwd.clone();
        let spawned = std::thread::Builder::new()
            .name("git-branches".into())
            .spawn(move || {
                let result = git_refs::load(&thread_cwd)
                    .map(|refs| refs.local_branches)
                    .map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::BranchesLoaded {
                    pane: pane_id,
                    cwd: thread_cwd,
                    result,
                });
            });

        if spawned.is_err()
            && let Some(menu) = self.branch_menu.as_mut()
            && menu.pane == pane_id
        {
            menu.loading = false;
            menu.error = Some("Could not read Git branches".to_owned());
        }
    }

    fn on_branches_loaded(
        &mut self,
        pane_id: PaneId,
        cwd: PathBuf,
        result: Result<Vec<BranchInfo>, String>,
    ) {
        let Some(menu) = self.branch_menu.as_mut() else {
            return;
        };
        if menu.pane != pane_id || menu.cwd != cwd {
            return;
        }

        menu.loading = false;
        match result {
            Ok(branches) => {
                menu.selected = branches
                    .iter()
                    .position(|branch| branch.current)
                    .unwrap_or(0);
                menu.branches = branches;
            }
            Err(error) => menu.error = Some(error),
        }
        self.window.request_redraw();
    }

    fn checkout_selected_branch(&mut self) {
        let Some(menu) = self.branch_menu.as_mut() else {
            return;
        };
        let Some(branch) = menu.branches.get(menu.selected) else {
            return;
        };
        if branch.current {
            self.branch_menu = None;
            self.window.request_redraw();
            return;
        }

        let name = branch.name.clone();
        menu.busy = Some(format!("Switching to {name}…"));
        menu.error = None;
        let pane_id = menu.pane;
        let cwd = menu.cwd.clone();

        let proxy = self.proxy.clone();
        let action = GitOpsAction::Checkout {
            branch: name.clone(),
            track: false,
            local: name.clone(),
        };
        let thread_cwd = cwd.clone();
        let thread_branch = name.clone();
        let spawned = std::thread::Builder::new()
            .name("git-checkout".into())
            .spawn(move || {
                let result =
                    git_ops::apply(&thread_cwd, &action).map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::BranchCheckedOut {
                    pane: pane_id,
                    cwd: thread_cwd,
                    branch: thread_branch,
                    result,
                });
            });

        if spawned.is_err()
            && let Some(menu) = self.branch_menu.as_mut()
            && menu.pane == pane_id
        {
            menu.busy = None;
            menu.error = Some("Could not start the Git checkout".to_owned());
        }
        self.window.request_redraw();
    }

    fn on_branch_checked_out(
        &mut self,
        pane_id: PaneId,
        cwd: PathBuf,
        branch: String,
        result: Result<String, String>,
    ) {
        match result {
            Ok(_) => {
                if self
                    .branch_menu
                    .as_ref()
                    .is_some_and(|menu| menu.pane == pane_id)
                {
                    self.branch_menu = None;
                }
                self.git_in_flight.remove(&pane_id);
                self.request_git_status(pane_id);
                if self
                    .diff_view
                    .as_ref()
                    .is_some_and(|diff| diff.pane == pane_id && diff.cwd == cwd)
                {
                    self.reload_diff_view();
                }
                self.window.request_redraw();
            }
            Err(error) => {
                log::warn!("checkout of {branch} failed: {error}");
                if let Some(menu) = self.branch_menu.as_mut()
                    && menu.pane == pane_id
                    && menu.cwd == cwd
                {
                    menu.busy = None;
                    menu.error = Some(error);
                }
                self.window.request_redraw();
            }
        }
    }

    fn toggle_diff_view(&mut self, pane_id: PaneId, config: &Config) {
        self.close_search();
        self.clear_link_hover();
        let Some(cwd) = self
            .workspace
            .pane(pane_id)
            .and_then(|pane| pane.cwd.clone())
        else {
            return;
        };

        if self
            .diff_view
            .as_ref()
            .is_some_and(|diff| diff.pane == pane_id && diff.cwd == cwd)
        {
            self.close_diff_view(config);
            return;
        }

        self.branch_menu = None;
        self.clear_completion();
        self.diff_generation = self.diff_generation.wrapping_add(1);
        let generation = self.diff_generation;
        log::debug!(
            "opening working diff for pane {} at {}",
            pane_id.0,
            cwd.display()
        );
        self.diff_view = Some(DiffView {
            pane: pane_id,
            cwd: cwd.clone(),
            repo: None,
            generation,
            loading: true,
            error: None,
            detail: None,
            rows: Vec::new(),
            max_cols: 0,
            scroll_row: 0,
            scroll_col: 0,
            pending_revert: None,
            reverting: false,
            status: None,
        });
        self.focus = Focus::Diff;
        self.mark_editor_changed(true, None);
        if self.editor.is_none() {
            self.editor_ratio = 0.5;
        }
        self.relayout(config);
        self.request_working_diff(pane_id, cwd, generation);
    }

    fn request_working_diff(&mut self, pane_id: PaneId, cwd: PathBuf, generation: u64) {
        let proxy = self.proxy.clone();
        let thread_cwd = cwd.clone();
        let summary = ReviewSummary {
            title: "Local changes".to_owned(),
            subtitle: String::new(),
            kind: ReviewKind::Working,
        };
        let spawned = std::thread::Builder::new()
            .name("working-diff".into())
            .spawn(move || {
                let result = crate::git::repository_root(&thread_cwd)
                    .and_then(|root| {
                        review::load_detail(&root, &summary, &Default::default())
                            .map(|detail| (root, detail))
                    })
                    .map(|(repo, detail)| {
                        let rows = build_diff_rows(&detail);
                        let max_cols = rows
                            .iter()
                            .map(|row| row.text.chars().count())
                            .max()
                            .unwrap_or(0);
                        crate::event::WorkingDiffPayload {
                            repo,
                            detail,
                            rows,
                            max_cols,
                        }
                    })
                    .map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::WorkingDiffLoaded {
                    pane: pane_id,
                    cwd: thread_cwd,
                    generation,
                    result,
                });
            });

        if spawned.is_err()
            && let Some(diff) = self.diff_view.as_mut()
            && diff.generation == generation
        {
            diff.loading = false;
            diff.error = Some("Could not start reading the diff".to_owned());
        }
    }

    fn on_working_diff_loaded(
        &mut self,
        pane_id: PaneId,
        cwd: PathBuf,
        generation: u64,
        result: Result<crate::event::WorkingDiffPayload, String>,
    ) {
        let Some(diff) = self.diff_view.as_mut() else {
            return;
        };
        if diff.pane != pane_id || diff.cwd != cwd || diff.generation != generation {
            return;
        }

        diff.loading = false;
        match result {
            Ok(payload) => {
                diff.repo = Some(payload.repo);
                diff.rows = payload.rows;
                diff.max_cols = payload.max_cols;
                diff.scroll_row = 0;
                diff.scroll_col = 0;
                diff.pending_revert = None;
                log::debug!(
                    "working diff loaded: {} file(s), {} row(s)",
                    payload.detail.files.len(),
                    diff.rows.len()
                );
                diff.detail = Some(payload.detail);
                diff.error = None;
            }
            Err(error) => {
                diff.rows.clear();
                diff.max_cols = 0;
                diff.detail = None;
                diff.pending_revert = None;
                log::warn!("failed to load working diff: {error}");
                diff.error = Some(error);
            }
        }
        self.mark_editor_changed(true, None);
        self.window.request_redraw();
    }

    fn on_working_diff_reverted(
        &mut self,
        pane_id: PaneId,
        cwd: PathBuf,
        path: String,
        result: Result<String, String>,
    ) {
        let (ok, message) = {
            let Some(diff) = self.diff_view.as_mut() else {
                return;
            };
            if diff.pane != pane_id || diff.cwd != cwd {
                return;
            }
            diff.reverting = false;
            match result {
                Ok(message) => {
                    diff.status = Some((format!("{message} · {path}"), false));
                    (true, message)
                }
                Err(error) => {
                    diff.status = Some((format!("{error} · {path}"), true));
                    (false, error)
                }
            }
        };
        if ok {
            log::info!("reverted {path}: {message}");
            self.request_git_status(pane_id);
            self.reload_diff_view();
        } else {
            log::warn!("failed to revert {path}: {message}");
            self.window.request_redraw();
        }
    }

    fn diff_file_at(&self, x: f32, y: f32) -> Option<usize> {
        let layout = self.view.editor?;
        if !layout.text.contains(x, y) {
            return None;
        }
        let metrics = self.renderer.cell_metrics();
        let row = ((y - layout.text.y) / metrics.height).floor().max(0.0) as usize;
        let diff = self.diff_view.as_ref()?;
        let row = diff.rows.get(diff.scroll_row + row)?;
        (row.kind == DiffRowKind::File)
            .then_some(row.file)
            .flatten()
    }

    fn revert_diff_file(&mut self, index: usize) {
        let Some(diff) = self.diff_view.as_mut() else {
            return;
        };
        if diff.reverting {
            diff.pending_revert = None;
            return;
        }
        let Some(repo) = diff.repo.clone() else {
            diff.status = Some(("Repository is not ready yet".to_owned(), true));
            return;
        };
        let Some(file) = diff
            .detail
            .as_ref()
            .and_then(|detail| detail.files.get(index))
            .cloned()
        else {
            diff.pending_revert = None;
            return;
        };

        let pane = diff.pane;
        let cwd = diff.cwd.clone();
        let paths = file.revert_paths();
        let untracked = file.untracked;
        let path = file.path.clone();
        diff.pending_revert = None;
        diff.reverting = true;
        let verb = if untracked { "Deleting" } else { "Reverting" };
        diff.status = Some((format!("{verb} {path}…"), false));
        self.diff_frame_cache = None;

        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("git-revert-file".into())
            .spawn(move || {
                let action = git_ops::Action::RevertFile { paths, untracked };
                let result = git_ops::apply(&repo, &action).map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::WorkingDiffReverted {
                    pane,
                    cwd,
                    path,
                    result,
                });
            });

        if spawned.is_err()
            && let Some(diff) = self.diff_view.as_mut()
        {
            diff.reverting = false;
            diff.status = Some(("Could not start the revert".to_owned(), true));
        }
        self.window.request_redraw();
    }

    fn close_diff_view(&mut self, config: &Config) {
        if self.diff_view.take().is_some() {
            self.focus = if self.editor.is_some() {
                Focus::Editor
            } else {
                Focus::Terminal
            };
            self.mark_editor_changed(true, None);
            self.relayout(config);
        }
    }

    fn scroll_diff(&mut self, rows: f32, columns: f32) {
        let Some(diff) = self.diff_view.as_mut() else {
            return;
        };
        let metrics = self.renderer.cell_metrics();
        let visible_rows = self
            .view
            .editor
            .map(|layout| (layout.text.height / metrics.height).floor().max(1.0) as usize)
            .unwrap_or(1);
        let visible_cols = self
            .view
            .editor
            .map(|layout| (layout.text.width / metrics.width).floor().max(1.0) as usize)
            .unwrap_or(1);
        let max_row = diff.rows.len().saturating_sub(visible_rows);
        let max_col = diff.max_cols.saturating_sub(visible_cols);

        if rows != 0.0 {
            let target = (diff.scroll_row as f32 - rows).round();
            diff.scroll_row = target.clamp(0.0, max_row as f32) as usize;
        }
        if columns != 0.0 {
            let target = (diff.scroll_col as f32 - columns).round();
            diff.scroll_col = target.clamp(0.0, max_col as f32) as usize;
        }
        self.mark_editor_changed(true, None);
        self.window.request_redraw();
    }

    fn reload_diff_view(&mut self) {
        let Some(diff) = self.diff_view.as_ref() else {
            return;
        };
        let pane = diff.pane;
        let cwd = diff.cwd.clone();
        self.diff_generation = self.diff_generation.wrapping_add(1);
        let generation = self.diff_generation;
        if let Some(diff) = self.diff_view.as_mut() {
            diff.generation = generation;
            diff.loading = true;
            diff.error = None;
        }
        self.mark_editor_changed(true, None);
        self.request_working_diff(pane, cwd, generation);
        self.window.request_redraw();
    }

    fn handle_diff_key(&mut self, event: &winit::event::KeyEvent, config: &Config) -> bool {
        if event.state != ElementState::Pressed || self.diff_view.is_none() {
            return false;
        }

        let ctrl = self.modifiers.control_key();
        let super_key = self.modifiers.super_key();
        let command = ctrl || super_key;

        if command {
            if let PhysicalKey::Code(KeyCode::KeyW) = event.physical_key {
                self.close_diff_view(config);
                return true;
            }
            if let PhysicalKey::Code(KeyCode::KeyC) | PhysicalKey::Code(KeyCode::KeyA) =
                event.physical_key
            {
                return true;
            }
            return false;
        }

        if let Some(index) = self.diff_view.as_ref().and_then(|diff| diff.pending_revert) {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    if let Some(diff) = self.diff_view.as_mut() {
                        diff.pending_revert = None;
                    }
                    self.diff_frame_cache = None;
                    self.window.request_redraw();
                    return true;
                }
                Key::Named(NamedKey::Enter) => {
                    self.revert_diff_file(index);
                    return true;
                }
                _ => {}
            }
        }

        let page = self
            .view
            .editor
            .map(|layout| {
                let metrics = self.renderer.cell_metrics();
                (layout.text.height / metrics.height).floor().max(1.0)
            })
            .unwrap_or(10.0);

        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.close_diff_view(config);
                return true;
            }
            Key::Named(NamedKey::ArrowUp) => self.scroll_diff(1.0, 0.0),
            Key::Named(NamedKey::ArrowDown) => self.scroll_diff(-1.0, 0.0),
            Key::Named(NamedKey::PageUp) => self.scroll_diff(page, 0.0),
            Key::Named(NamedKey::PageDown) => self.scroll_diff(-page, 0.0),
            Key::Named(NamedKey::Home) => self.scroll_diff(f32::MAX, 0.0),
            Key::Named(NamedKey::End) => self.scroll_diff(f32::MIN, 0.0),
            Key::Named(NamedKey::ArrowLeft) => self.scroll_diff(0.0, 1.0),
            Key::Named(NamedKey::ArrowRight) => self.scroll_diff(0.0, -1.0),
            Key::Character(character) if character.eq_ignore_ascii_case("r") => {
                self.reload_diff_view();
            }
            _ => {}
        }
        true
    }

    fn branch_menu_layout(&self, config: &Config) -> Option<BranchMenuLayout> {
        let menu = self.branch_menu.as_ref()?;
        let anchor = self.footer_hits.get(&menu.pane)?.branch?;
        let outer = self
            .view
            .panes
            .iter()
            .find(|pane| pane.id == menu.pane)?
            .outer;
        let scale = self.renderer.scale_factor() as f32;
        let ui_font_size = self.renderer.physical(config.ui_font_size);
        Some(branch_menu_layout(menu, anchor, outer, scale, ui_font_size))
    }

    fn handle_branch_menu_click(
        &mut self,
        state: ElementState,
        button: MouseButton,
        x: f32,
        y: f32,
        config: &Config,
    ) -> bool {
        let Some(layout) = self.branch_menu_layout(config) else {
            self.branch_menu = None;
            return false;
        };

        if layout.rect.contains(x, y) {
            let mut checkout = false;
            if state == ElementState::Pressed
                && button == MouseButton::Left
                && let Some(menu) = self.branch_menu.as_mut()
                && !menu.loading
                && menu.busy.is_none()
                && layout.list.contains(x, y)
            {
                let row = ((y - layout.list.y) / layout.row_height).floor().max(0.0) as usize;
                if row < layout.visible_rows {
                    let index = layout.offset + row;
                    if index < menu.branches.len() {
                        menu.selected = index;
                        checkout = true;
                    }
                }
            }
            if checkout {
                self.checkout_selected_branch();
            }
            return true;
        }

        // Clicking the branch pill again closes the popup. Release events are
        // consumed but must not close the menu that was just opened.
        let on_anchor = self
            .branch_menu
            .as_ref()
            .and_then(|menu| self.footer_hits.get(&menu.pane))
            .and_then(|hits| hits.branch)
            .is_some_and(|rect| rect.contains(x, y));
        if state == ElementState::Pressed {
            self.branch_menu = None;
            self.window.request_redraw();
        }
        on_anchor
    }

    fn handle_branch_menu_wheel(&mut self, delta: MouseScrollDelta, config: &Config) -> bool {
        let Some(layout) = self.branch_menu_layout(config) else {
            self.branch_menu = None;
            return false;
        };
        let (x, y) = (self.cursor_position.x as f32, self.cursor_position.y as f32);
        if !layout.rect.contains(x, y) {
            self.branch_menu = None;
            self.window.request_redraw();
            return false;
        }

        let rows = match delta {
            MouseScrollDelta::LineDelta(_, y) => y,
            MouseScrollDelta::PixelDelta(position) => position.y as f32 / layout.row_height,
        };
        if rows != 0.0
            && let Some(menu) = self.branch_menu.as_mut()
            && !menu.branches.is_empty()
        {
            let selected = (menu.selected as f32 - rows.round())
                .clamp(0.0, (menu.branches.len().saturating_sub(1)) as f32);
            menu.selected = selected as usize;
            self.window.request_redraw();
        }
        true
    }

    fn toggle_sidebar(&mut self, config: &Config) {
        self.sidebar.visible = !self.sidebar.visible;
        self.sidebar.hovered = None;
        self.sidebar.hovered_file = None;
        self.tab_menu = None;
        self.relayout(config);
    }

    fn toggle_sidebar_mode(&mut self, config: &Config) {
        self.refresh_cwds(config);
        self.tab_menu = None;
        self.file_menu = None;
        self.sidebar.mode = match self.sidebar.mode {
            SidebarMode::Terminals => SidebarMode::Files,
            SidebarMode::Files => SidebarMode::Terminals,
        };
        self.sidebar.scroll = 0.0;
        self.sidebar.hovered = None;
        self.sidebar.hovered_file = None;
        self.sidebar.profile_menu = false;
        self.sidebar.hovered_profile = None;

        if self.sidebar.mode == SidebarMode::Files {
            self.explorer_pinned = false;
            self.explorer.prepare_root(self.focused_cwd());
            self.request_explorer_scan();
        }

        self.relayout(config);
    }

    fn toggle_profile_menu(&mut self, config: &Config) {
        if self.sidebar.mode != SidebarMode::Terminals {
            self.sidebar.mode = SidebarMode::Terminals;
        }
        self.sidebar.profile_menu = !self.sidebar.profile_menu;
        self.sidebar.profile_selected = self.shells.index_of(&self.shells.default_id).unwrap_or(0);
        self.sidebar.hovered = None;
        self.sidebar.hovered_file = None;
        self.sidebar.hovered_profile = None;
        self.sidebar.scroll = 0.0;
        self.relayout(config);
    }

    fn select_profile(&mut self, index: usize, config: &Config) {
        let Some(profile) = self.shells.profiles.get(index) else {
            return;
        };
        let id = profile.id.clone();
        self.sidebar.profile_menu = false;
        self.sidebar.hovered_profile = None;
        self.new_terminal_with(&id, config);
    }

    fn refresh_files(&mut self, config: &Config) {
        self.refresh_cwds(config);
        if !self.explorer_pinned {
            self.explorer.prepare_root(self.focused_cwd());
        }
        self.request_explorer_scan();
        self.relayout(config);
    }

    fn activate_file_row(&mut self, row_index: usize, config: &Config) {
        let Some(row) = self.explorer.rows.get(row_index).cloned() else {
            return;
        };

        if row.is_dir {
            self.explorer.toggle_expanded(&row.path);
            self.request_explorer_scan();
            self.relayout(config);
        } else {
            self.open_file(row.path, config);
        }
    }

    fn open_settings(&mut self, config: &Config) {
        let Some(path) = config_path() else {
            log::warn!("could not resolve the config path");
            return;
        };
        log::info!("opening settings at {}", path.display());
        self.open_file(path, config);
    }

    fn open_file(&mut self, path: PathBuf, config: &Config) {
        self.open_file_at(path, None, None, config);
    }

    fn open_file_at(
        &mut self,
        path: PathBuf,
        line_1based: Option<usize>,
        col_1based: Option<usize>,
        config: &Config,
    ) {
        if self.editor_switch.is_some() {
            return;
        }
        self.close_search();
        self.clear_link_hover();
        if let Some(editor) = &self.editor {
            if editor.path == path {
                if !editor.dirty && editor.disk_changed() {
                    // The file changed outside the editor: reload a clean
                    // buffer so the panel does not keep showing stale text.
                    self.load_editor_file(path);
                } else {
                    self.diff_view = None;
                    self.focus = Focus::Editor;
                }
                self.relayout(config);
                self.jump_editor_to(line_1based, col_1based);
                return;
            }
            if editor.dirty {
                self.editor_switch = Some(EditorSwitch {
                    path,
                    target_line: line_1based,
                    target_col: col_1based,
                    selected: 0,
                    hovered: None,
                    save_failed: false,
                });
                // Keep the current diff visible until the user resolves the
                // prompt; Cancel must not lose it.
                self.focus = Focus::Editor;
                self.relayout(config);
                return;
            }
        }
        self.load_editor_file(path);
        self.relayout(config);
        self.jump_editor_to(line_1based, col_1based);
    }

    fn jump_editor_to(&mut self, line_1based: Option<usize>, col_1based: Option<usize>) {
        let Some(line) = line_1based else {
            return;
        };
        let visible_rows = self
            .view
            .editor
            .map(|layout| {
                let metrics = self.renderer.cell_metrics();
                (layout.text.height / metrics.height).floor().max(1.0) as usize
            })
            .unwrap_or(20);
        if let Some(editor) = &mut self.editor {
            editor.goto_line_col(line, col_1based);
            let row = editor.cursor_row;
            editor.center_on_row(row, visible_rows);
            self.ensure_editor_visible();
            self.mark_editor_changed(true, None);
            self.window.request_redraw();
        }
    }

    fn load_editor_file(&mut self, path: PathBuf) {
        match Editor::open(&path) {
            Ok(editor) => {
                log::info!("editing {}", path.display());
                self.highlight_revision_seen = editor.revision;
                self.highlight_generation = self.highlight_generation.wrapping_add(1);
                self.highlight_due = Some(Instant::now() + Duration::from_millis(120));
                self.highlight_in_flight = false;
                self.highlight_in_flight_since = None;
                self.highlight_in_flight_generation = 0;
                self.mark_editor_changed(true, None);
                self.editor_scroll_accum_y = 0.0;
                self.editor_scroll_accum_x = 0.0;
                self.diff_view = None;
                self.editor = Some(editor);
                self.focus = Focus::Editor;
                if self.editor_find.open {
                    self.recompute_editor_find(false);
                }
            }
            Err(error) => {
                log::warn!("failed to open {}: {error:#}", path.display());
                self.show_toast(
                    format!("Could not open file: {error}"),
                    ToastKind::Error,
                    Duration::from_secs(4),
                );
            }
        }
    }

    fn poll_hook_events(&mut self) {
        for event in self.hook_log.poll() {
            if self.workspace.contains_pane(event.pane) {
                if event.state == AgentState::Detected {
                    self.hook_states.remove(&event.pane);
                } else {
                    self.hook_states.insert(
                        event.pane,
                        HookState {
                            state: event.state,
                            message: event.message,
                            at: Instant::now(),
                        },
                    );
                }
                self.agents_dirty = true;
            }
        }
    }

    fn poll_agent_watcher(&mut self, config: &Config, force: bool) {
        if !config.agents.enabled {
            return;
        }
        self.poll_hook_events();
        if !force && !self.window_focused && self.agent_snapshot.generated.is_some() {
            return;
        }
        if self.window_focused
            && let Some(pane) = self.workspace.focused_pane()
        {
            self.mark_pane_agents_seen(pane);
        }
        if self.agent_watch_pending {
            if self.last_agent_poll.elapsed() <= Duration::from_secs(8) {
                return;
            }
            log::warn!("agent watcher did not answer in time; restarting it");
            self.agent_watch_pending = false;
            self.agent_watch_tx = agents::spawn_watcher(self.proxy.clone());
        }
        if self.agent_watch_tx.is_none() {
            self.agent_watch_tx = agents::spawn_watcher(self.proxy.clone());
        }

        let now = Instant::now();
        let interval = Duration::from_millis(config.agents.poll_interval_ms);
        if now.duration_since(self.last_agent_poll) < interval {
            return;
        }
        let Some(sender) = &self.agent_watch_tx else {
            return;
        };

        let roots = self
            .workspace
            .tabs
            .iter()
            .flat_map(|tab| tab.panes.values())
            .filter_map(|pane| pane.session.process_id().map(|pid| (pane.id, pid)))
            .collect::<Vec<_>>();

        self.agent_watch_generation = self.agent_watch_generation.wrapping_add(1);
        let request = AgentWatchRequest {
            generation: self.agent_watch_generation,
            roots,
            include_external: config.agents.show_external && force,
        };
        match sender.send(request) {
            Ok(()) => {
                self.last_agent_poll = now;
                self.agent_watch_pending = true;
            }
            Err(error) => {
                log::warn!("agent watcher stopped: {error}");
                self.agent_watch_tx = None;
            }
        }
    }

    /// Ignore the scan interval and ask for a fresh process tree right now.
    /// Any request still in flight is abandoned; the generation check drops
    /// its stale response.
    fn force_agent_refresh(&mut self, config: &Config) {
        if !config.agents.enabled {
            return;
        }
        self.poll_hook_events();
        self.agent_watch_pending = false;
        self.last_agent_poll = Instant::now()
            .checked_sub(Duration::from_millis(config.agents.poll_interval_ms))
            .unwrap_or_else(Instant::now);
        // Show the current state immediately even while the new scan runs.
        self.agents_dirty = true;
        self.rebuild_agent_snapshot();
        self.poll_agent_watcher(config, true);
    }

    fn on_agents_detected(
        &mut self,
        generation: u64,
        panes: Vec<DetectedAgent>,
        external: Vec<DetectedAgent>,
        include_previews: bool,
    ) -> bool {
        if generation != self.agent_watch_generation {
            return false;
        }
        self.agent_watch_pending = false;

        let previous: HashSet<PaneId> = self
            .detected_agents
            .iter()
            .filter_map(|agent| agent.pane)
            .collect();
        let current: HashSet<PaneId> = panes.iter().filter_map(|agent| agent.pane).collect();
        self.detected_agents = panes;
        self.external_agents = external;

        // When an agent exits back to the shell, drop its transient state.
        for pane in previous.difference(&current) {
            if let Some(pane) = self.workspace.pane_mut(*pane) {
                pane.terminal.clear_active_program_status();
                pane.program_status_revision = pane.terminal.program_status_revision();
            }
            if self
                .hook_states
                .get(pane)
                .is_some_and(|state| !state.state.is_finished())
            {
                self.hook_states.remove(pane);
            }
        }

        self.agents_dirty = true;
        let visual_changed = self.rebuild_agent_snapshot_inner(include_previews);
        log::debug!(
            "agent watcher: {} pane agent(s), {} external",
            self.detected_agents.len(),
            self.external_agents.len()
        );
        visual_changed
    }

    fn mark_pane_agents_seen(&mut self, pane: PaneId) {
        let mut changed = false;
        for row in &self.agent_snapshot.rows {
            if row.pane == Some(pane) && row.state.is_finished() {
                changed |= self.seen_agents.insert(row.id.clone());
            }
        }
        if changed {
            self.agents_dirty = true;
        }
    }

    fn focus_agent_pane(&mut self, pane: PaneId, config: &Config) -> bool {
        self.close_search();
        self.clear_link_hover();
        if !self.workspace.focus_pane(pane) {
            return false;
        }
        self.focus = Focus::Terminal;
        self.mark_pane_agents_seen(pane);
        self.rebuild_agent_snapshot();
        self.sync_explorer_to_focused();
        self.update_window_title();
        self.relayout(config);
        self.window.request_redraw();
        true
    }

    fn send_agent_input(&mut self, pane_id: PaneId, bytes: &[u8]) -> bool {
        if !self.workspace.contains_pane(pane_id) {
            return false;
        }
        self.write_pane_input(pane_id, bytes);
        self.agents_dirty = true;
        self.agent_preview_dirty = true;
        true
    }

    fn launch_agent(
        &mut self,
        kind: &AgentKind,
        cwd: Option<PathBuf>,
        config: &Config,
    ) -> Option<PaneId> {
        let command = config.agents.launch_command(kind)?;
        let cwd = cwd
            .filter(|path| path.is_dir())
            .unwrap_or_else(|| self.focused_cwd());
        let profile_id = self.shells.default_id.clone();
        let (tab_id, pane_id) = self.workspace.create_terminal();
        let session_key = self.alloc_session_key();
        self.pending_spawns.insert(
            pane_id,
            PendingSpawn {
                cwd,
                profile_id,
                session_key,
                scrollback: None,
                initial_command: Some(command),
                grid: None,
            },
        );
        self.sidebar.profile_menu = false;
        self.sidebar.hovered_profile = None;
        self.focus = Focus::Terminal;
        self.branch_menu = None;
        self.sidebar.scroll = f32::MAX;

        if let Err(error) = self.sync_layout(config) {
            log::error!("failed to launch agent terminal: {error:#}");
            self.pending_spawns.remove(&pane_id);
            self.workspace.close_tab(tab_id);
            let _ = self.sync_layout(config);
            return None;
        }
        self.save_session(config, false);
        self.update_window_title();
        self.window.request_redraw();
        Some(pane_id)
    }

    fn mark_agent_seen(&mut self, id: &AgentId) {
        if self.seen_agents.insert(id.clone()) {
            self.agents_dirty = true;
            self.rebuild_agent_snapshot();
        }
    }

    fn mark_all_agents_seen(&mut self) -> usize {
        let mut count = 0usize;
        for row in &self.agent_snapshot.rows {
            if row.state.is_finished() && self.seen_agents.insert(row.id.clone()) {
                count += 1;
            }
        }
        if count > 0 {
            self.agents_dirty = true;
            self.rebuild_agent_snapshot();
        }
        count
    }

    fn pane_has_agent(&self, pane: PaneId) -> bool {
        self.detected_agents
            .iter()
            .any(|agent| agent.pane == Some(pane))
            || self
                .workspace
                .pane(pane)
                .is_some_and(|pane| pane.terminal.has_program_status())
    }

    fn pane_agent_state(&self, pane: PaneId) -> Option<AgentState> {
        self.agent_snapshot
            .rows
            .iter()
            .filter(|row| row.pane == Some(pane))
            .filter(|row| !(row.seen && row.state.is_finished()))
            .max_by_key(|row| row.state.priority(row.seen))
            .map(|row| row.state.clone())
    }

    fn tab_agent_state(&self, tab: TabId) -> Option<AgentState> {
        let panes = self
            .workspace
            .tabs
            .iter()
            .find(|candidate| candidate.id == tab)?
            .panes
            .values()
            .map(|pane| pane.id)
            .collect::<Vec<_>>();
        panes
            .into_iter()
            .filter_map(|pane| self.pane_agent_state(pane))
            .max_by_key(|state| state.priority(false))
    }

    fn rebuild_agent_snapshot(&mut self) {
        self.rebuild_agent_snapshot_inner(true);
    }

    fn rebuild_agent_snapshot_inner(&mut self, include_previews: bool) -> bool {
        if !self.agents_dirty && self.agent_snapshot.generated.is_some() {
            return false;
        }
        let now = Instant::now();
        let now_epoch = epoch_seconds();
        let mut rows = Vec::new();
        // Keep hook and notification state for panes that are still starting;
        // their ids are already leaves even though the PTY is not inserted.
        let active_panes: HashSet<PaneId> = self
            .workspace
            .tabs
            .iter()
            .flat_map(|tab| tab.leaves())
            .collect();
        self.hook_states
            .retain(|pane, _| active_panes.contains(pane));
        self.agent_notifications
            .retain(|pane, _| active_panes.contains(pane));
        let detected_by_pane: HashMap<PaneId, Vec<DetectedAgent>> = {
            let mut map: HashMap<PaneId, Vec<DetectedAgent>> = HashMap::new();
            for agent in &self.detected_agents {
                if let Some(pane) = agent.pane {
                    map.entry(pane).or_default().push(agent.clone());
                }
            }
            map
        };

        for tab in &self.workspace.tabs {
            for pane in tab.panes.values() {
                let records = pane.terminal.program_status();
                let detected = detected_by_pane.get(&pane.id).cloned().unwrap_or_default();
                let raw_root = records.iter().find(|record| record.id.is_empty());
                let root_kind = raw_root
                    .and_then(|record| record.app.as_deref())
                    .map(kind_from_protocol_app);
                let stale_protocol = root_kind.as_ref().is_some_and(|kind| {
                    !detected.is_empty() && detected.iter().all(|agent| &agent.kind != kind)
                });
                let root = raw_root.filter(|_| !stale_protocol);
                let children: Vec<&ProgramRecord> = records
                    .iter()
                    .filter(|record| !record.id.is_empty())
                    .collect();
                let mut used_detected: HashSet<u32> = HashSet::new();
                let notification = self
                    .agent_notifications
                    .get(&pane.id)
                    .filter(|notification| {
                        now.duration_since(notification.at) < Duration::from_secs(120)
                            && pane
                                .last_output
                                .checked_duration_since(notification.at)
                                .is_none_or(|elapsed| elapsed <= Duration::from_secs(1))
                    });
                let hook = self
                    .hook_states
                    .get(&pane.id)
                    .filter(|hook| now.duration_since(hook.at) < Duration::from_secs(1800));
                let has_agent_in_pane = root.is_some() || hook.is_some() || !detected.is_empty();
                let preview_lines = if has_agent_in_pane && include_previews {
                    pane.terminal.tail_lines(60)
                } else {
                    Vec::new()
                };
                let git_branch = pane.git_status.as_ref().map(|status| status.branch.clone());
                let git_diff = pane
                    .git_status
                    .as_ref()
                    .map(|status| (status.additions, status.deletions));

                if let Some(root) = root {
                    let kind = root
                        .app
                        .as_deref()
                        .map(kind_from_protocol_app)
                        .or_else(|| detected.first().map(|agent| agent.kind.clone()))
                        .unwrap_or_else(|| AgentKind::Other("agent".into()));
                    let row_id = AgentId::Terminal {
                        pane: pane.id,
                        record: root.id.clone(),
                    };
                    let detected_match = detected
                        .iter()
                        .find(|agent| agent.kind == kind)
                        .or_else(|| detected.first());
                    let (pid, started, cwd, memory_bytes, cpu_tenths, child_processes, command) =
                        if let Some(agent) = detected_match {
                            used_detected.insert(agent.pid);
                            (
                                Some(agent.pid),
                                if agent.started > 0 {
                                    agent.started
                                } else {
                                    self.agent_times.get(&row_id).copied().unwrap_or(0)
                                },
                                agent.cwd.clone().or_else(|| pane.cwd.clone()),
                                Some(agent.memory_bytes),
                                Some(agent.cpu_tenths),
                                agent.child_processes,
                                agent.command.clone(),
                            )
                        } else {
                            (
                                None,
                                self.agent_times.get(&row_id).copied().unwrap_or(0),
                                pane.cwd.clone(),
                                None,
                                None,
                                0,
                                None,
                            )
                        };

                    let mut state = protocol_agent_state(
                        root.state,
                        root.kind,
                        notification,
                        pane.last_output.elapsed(),
                    );
                    let mut message = root
                        .message
                        .clone()
                        .or_else(|| notification.and_then(notification_message));
                    if matches!(state, AgentState::Working | AgentState::Attention)
                        && message.is_none()
                    {
                        message = notification.and_then(notification_message);
                    }
                    if matches!(state, AgentState::Idle) && notification.is_some() {
                        // Codex reports idle after a completed turn and sends
                        // its completion text through OSC 9.
                        if notification
                            .and_then(notification_message)
                            .as_deref()
                            .is_some_and(looks_finished)
                        {
                            state = AgentState::Done;
                        }
                    }

                    let seen = state.is_finished() && self.seen_agents.contains(&row_id);
                    let mut subagents = Vec::new();
                    for child in children {
                        if child.id == root.id {
                            continue;
                        }
                        let child_kind = child
                            .app
                            .as_deref()
                            .map(kind_from_protocol_app)
                            .unwrap_or_else(|| kind.clone());
                        subagents.push(AgentChild {
                            id: child.id.clone(),
                            kind: child_kind,
                            state: protocol_agent_state(
                                child.state,
                                child.kind,
                                None,
                                pane.last_output.elapsed(),
                            ),
                            message: child.message.clone(),
                            progress: child.progress,
                        });
                    }
                    rows.push(AgentRow {
                        id: row_id,
                        kind,
                        state,
                        message,
                        title: root.title.clone().or_else(|| pane.title.clone()),
                        cwd,
                        pane: Some(pane.id),
                        tab_title: Some(tab.title.clone()),
                        pane_label: pane_label(pane, &self.shells),
                        pid,
                        started,
                        progress: root.progress,
                        source: AgentSource::Protocol,
                        subagents,
                        seen,
                        memory_bytes,
                        cpu_tenths,
                        child_processes,
                        command,
                        git_branch: git_branch.clone(),
                        git_diff,
                        last_output: Some(pane.last_output),
                        preview_lines: preview_lines.clone(),
                    });
                }

                if root.is_none()
                    && let Some(hook) = hook
                {
                    let detected_match = detected.first();
                    if let Some(agent) = detected_match {
                        used_detected.insert(agent.pid);
                    }
                    let kind = detected_match
                        .map(|agent| agent.kind.clone())
                        .unwrap_or(AgentKind::Junie);
                    let row_id = AgentId::Terminal {
                        pane: pane.id,
                        record: "hook".into(),
                    };
                    let started = detected_match
                        .map(|agent| agent.started)
                        .filter(|started| *started > 0)
                        .or_else(|| self.agent_times.get(&row_id).copied())
                        .unwrap_or(0);
                    rows.push(AgentRow {
                        id: row_id.clone(),
                        kind,
                        state: hook.state.clone(),
                        message: hook.message.clone(),
                        title: pane.title.clone(),
                        cwd: detected_match
                            .and_then(|agent| agent.cwd.clone())
                            .or_else(|| pane.cwd.clone()),
                        pane: Some(pane.id),
                        tab_title: Some(tab.title.clone()),
                        pane_label: pane_label(pane, &self.shells),
                        pid: detected_match.map(|agent| agent.pid),
                        started,
                        progress: None,
                        source: AgentSource::Hook,
                        subagents: Vec::new(),
                        seen: hook.state.is_finished() && self.seen_agents.contains(&row_id),
                        memory_bytes: detected_match.map(|agent| agent.memory_bytes),
                        cpu_tenths: detected_match.map(|agent| agent.cpu_tenths),
                        child_processes: detected_match
                            .map(|agent| agent.child_processes)
                            .unwrap_or(0),
                        command: detected_match.and_then(|agent| agent.command.clone()),
                        git_branch: git_branch.clone(),
                        git_diff,
                        last_output: Some(pane.last_output),
                        preview_lines: preview_lines.clone(),
                    });
                }

                for agent in detected
                    .iter()
                    .filter(|agent| !used_detected.contains(&agent.pid))
                {
                    let id = AgentId::Terminal {
                        pane: pane.id,
                        record: format!("process:{}", agent.pid),
                    };
                    let started = if agent.started > 0 {
                        agent.started
                    } else {
                        self.agent_times.get(&id).copied().unwrap_or(0)
                    };
                    let mut row = process_agent_row(
                        pane,
                        &tab.title,
                        pane_label(pane, &self.shells),
                        agent,
                        notification,
                        started,
                        preview_lines.clone(),
                    );
                    row.seen = row.state.is_finished() && self.seen_agents.contains(&row.id);
                    rows.push(row);
                }
            }
        }

        for agent in &self.external_agents {
            let id = AgentId::External { pid: agent.pid };
            let started = if agent.started > 0 {
                agent.started
            } else {
                self.agent_times.get(&id).copied().unwrap_or(0)
            };
            rows.push(AgentRow {
                id,
                kind: agent.kind.clone(),
                state: AgentState::Detected,
                message: None,
                title: None,
                cwd: agent.cwd.clone(),
                pane: None,
                tab_title: None,
                pane_label: None,
                pid: Some(agent.pid),
                started,
                progress: None,
                source: AgentSource::External,
                subagents: Vec::new(),
                seen: false,
                memory_bytes: Some(agent.memory_bytes),
                cpu_tenths: Some(agent.cpu_tenths),
                child_processes: agent.child_processes,
                command: agent.command.clone(),
                git_branch: None,
                git_diff: None,
                last_output: None,
                preview_lines: Vec::new(),
            });
        }

        let active: HashSet<AgentId> = rows.iter().map(|row| row.id.clone()).collect();
        self.agent_times.retain(|id, _| active.contains(id));
        self.seen_agents
            .retain(|id| rows.iter().any(|row| &row.id == id && row.seen));
        for row in &mut rows {
            if row.started == 0 {
                row.started = now_epoch;
                self.agent_times.insert(row.id.clone(), now_epoch);
            }
        }

        rows.sort_by(|a, b| {
            b.state
                .priority(b.seen)
                .cmp(&a.state.priority(a.seen))
                .then_with(|| a.pane.is_none().cmp(&b.pane.is_none()))
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| a.pid.cmp(&b.pid))
        });

        let had_previous_snapshot = self.agent_snapshot.generated.is_some();
        if had_previous_snapshot {
            for row in &rows {
                if row.source == AgentSource::External {
                    continue;
                }
                let Some(pane) = row.pane else {
                    continue;
                };
                let prev = self.last_notified_agent_states.get(&row.id);
                if prev == Some(&row.state) {
                    continue;
                }
                let detail = row
                    .message
                    .as_deref()
                    .or(row.title.as_deref())
                    .filter(|s| !s.trim().is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| self.pane_notification_body(pane));
                let agent_name = row.kind.label();
                match row.state {
                    AgentState::Blocked(kind) => {
                        let kind_label = match kind {
                            BlockKind::Permission => "Needs permission",
                            BlockKind::Question => "Needs input",
                            BlockKind::Auth => "Needs login",
                        };
                        self.pending_os_notifications.push(NotificationEvent {
                            pane,
                            channel: NotifyChannel::AgentBlocked,
                            urgency: NotifyUrgency::Critical,
                            title: format!("{agent_name} — {kind_label}"),
                            body: detail,
                        });
                    }
                    AgentState::Attention => {
                        self.pending_os_notifications.push(NotificationEvent {
                            pane,
                            channel: NotifyChannel::AgentAttention,
                            urgency: NotifyUrgency::Normal,
                            title: format!("{agent_name} — Needs attention"),
                            body: detail,
                        });
                    }
                    AgentState::Done => {
                        self.pending_os_notifications.push(NotificationEvent {
                            pane,
                            channel: NotifyChannel::AgentDone,
                            urgency: NotifyUrgency::Normal,
                            title: format!("{agent_name} — Finished"),
                            body: detail,
                        });
                    }
                    AgentState::Error => {
                        self.pending_os_notifications.push(NotificationEvent {
                            pane,
                            channel: NotifyChannel::AgentError,
                            urgency: NotifyUrgency::Critical,
                            title: format!("{agent_name} — Error"),
                            body: detail,
                        });
                    }
                    AgentState::Working | AgentState::Idle | AgentState::Detected => {}
                }
            }
        }
        self.last_notified_agent_states.clear();
        for row in &rows {
            if row.source != AgentSource::External {
                self.last_notified_agent_states
                    .insert(row.id.clone(), row.state.clone());
            }
        }

        let visual_changed = self.agent_snapshot.rows.len() != rows.len()
            || self.agent_snapshot.rows.iter().zip(&rows).any(|(a, b)| {
                a.id != b.id || a.state != b.state || a.seen != b.seen || a.pane != b.pane
            });

        self.agent_snapshot = Arc::new(AgentSnapshot {
            rows,
            generated: Some(now),
        });
        self.agents_dirty = false;
        log::debug!(
            "agent snapshot: {} row(s), {} need attention",
            self.agent_snapshot.rows.len(),
            self.agent_snapshot.attention_count()
        );
        visual_changed
    }

    fn poll_background(&mut self, config: &Config, agent_window_open: bool) {
        let now = Instant::now();

        // Background polling is only useful while the user can see the
        // terminal or the Agent Mode window. Sleeping here also stops git
        // processes while another application owns the focus.
        if (!self.window_focused && !agent_window_open)
            || self.window.is_minimized().unwrap_or(false)
        {
            return;
        }

        if now.duration_since(self.last_cwd_poll) >= Duration::from_millis(750) {
            self.last_cwd_poll = now;
            self.refresh_cwds(config);
        }

        if now.duration_since(self.last_git_poll) >= GIT_STATUS_POLL_INTERVAL {
            self.last_git_poll = now;
            self.refresh_git_statuses();
        }

        if let Some(editor) = &self.editor
            && editor.revision != self.highlight_revision_seen
        {
            self.highlight_revision_seen = editor.revision;
            self.highlight_generation = self.highlight_generation.wrapping_add(1);
            self.highlight_due = Some(now + Duration::from_millis(120));
        }

        if self.highlight_in_flight {
            if self
                .highlight_in_flight_since
                .is_some_and(|at| now.duration_since(at) > Duration::from_secs(5))
            {
                log::warn!("syntax highlighter did not answer in time; retrying");
                self.highlight_in_flight = false;
                self.highlight_in_flight_since = None;
                self.highlight_in_flight_generation = 0;
                self.highlight_due = Some(now);
            } else {
                return;
            }
        }

        let Some(due) = self.highlight_due else {
            return;
        };
        if now < due || self.highlight_generation <= self.highlight_sent_generation {
            return;
        }

        let Some(editor) = &self.editor else {
            self.highlight_due = None;
            return;
        };
        if !editor.highlight_dirty {
            self.highlight_due = None;
            return;
        }

        let bytes: usize = editor.lines.iter().map(|line| line.len() + 1).sum();
        let too_large = bytes > HIGHLIGHT_LIMIT || editor.lines.len() > HIGHLIGHT_MAX_LINES;
        if too_large {
            self.highlight_due = None;
            self.highlight_sent_generation = self.highlight_generation;
            self.highlight_in_flight = false;
            self.highlight_in_flight_since = None;
            self.highlight_in_flight_generation = 0;
            if let Some(editor) = &mut self.editor {
                editor.highlight.clear();
                editor.highlight_dirty = false;
            }
            self.mark_editor_changed(true, None);
            return;
        }

        if self.highlight_tx.is_none() {
            self.highlight_tx = highlight::spawn_worker(self.proxy.clone());
        }
        let Some(sender) = self.highlight_tx.clone() else {
            self.highlight_due = None;
            self.highlight_sent_generation = self.highlight_generation;
            self.highlight_in_flight = false;
            self.highlight_in_flight_since = None;
            self.highlight_in_flight_generation = 0;
            if let Some(editor) = &mut self.editor {
                editor.highlight_dirty = false;
            }
            return;
        };

        let request = HighlightRequest {
            generation: self.highlight_generation,
            revision: editor.revision,
            path: editor.path.clone(),
            lines: editor.lines.clone(),
            theme: config.theme,
        };

        if sender.send(request).is_ok() {
            self.highlight_sent_generation = self.highlight_generation;
            self.highlight_due = None;
            self.highlight_in_flight = true;
            self.highlight_in_flight_since = Some(now);
            self.highlight_in_flight_generation = self.highlight_generation;
        } else {
            log::warn!("syntax highlighter stopped; disabling syntax colors");
            self.highlight_tx = None;
            self.highlight_sent_generation = self.highlight_generation;
            self.highlight_due = None;
            self.highlight_in_flight = false;
            self.highlight_in_flight_since = None;
            self.highlight_in_flight_generation = 0;
            if let Some(editor) = &mut self.editor {
                editor.highlight.clear();
                editor.highlight_dirty = false;
            }
            self.editor_dirty = true;
            self.editor_dirty_rows = None;
            self.editor_scroll_shift = 0;
        }
    }

    fn next_wake(&self) -> Duration {
        let now = Instant::now();
        let search_wait = self
            .search
            .as_ref()
            .filter(|search| search.dirty)
            .map(|search| search.refresh_at.saturating_duration_since(now))
            .unwrap_or(Duration::from_secs(1));
        if !self.ready_ptys.is_empty() {
            return Duration::from_millis(16);
        }
        if !self.window_focused || self.window.is_minimized().unwrap_or(false) {
            return search_wait.max(Duration::from_millis(16));
        }

        let cwd_wait =
            Duration::from_millis(750).saturating_sub(now.duration_since(self.last_cwd_poll));
        let highlight_wait = self
            .highlight_due
            .map(|due| due.saturating_duration_since(now))
            .unwrap_or(cwd_wait)
            .min(cwd_wait);
        let handshake_pending = self
            .workspace
            .tabs
            .iter()
            .flat_map(|tab| tab.panes.values())
            .any(|pane| !pane.is_startup_handshake_ready());
        let pending_input_wait = if self.pending_input.is_empty() && !handshake_pending {
            highlight_wait
        } else {
            highlight_wait.min(Duration::from_millis(100))
        };
        let toast_wait = self
            .toast
            .as_ref()
            .map(|toast| toast.until.saturating_duration_since(now))
            .unwrap_or(Duration::from_secs(1));
        let bell_wait = self
            .pane_bells
            .values()
            .map(|until| until.saturating_duration_since(now))
            .min()
            .unwrap_or(Duration::from_secs(1));

        pending_input_wait
            .min(search_wait)
            .min(toast_wait)
            .min(bell_wait)
            .max(Duration::from_millis(16))
    }

    fn on_highlight(&mut self, generation: u64, revision: u64, spans: Vec<Vec<StyledSpan>>) {
        if generation == self.highlight_in_flight_generation {
            self.highlight_in_flight = false;
            self.highlight_in_flight_since = None;
            self.highlight_in_flight_generation = 0;
        }
        let Some(editor) = &mut self.editor else {
            return;
        };
        if generation != self.highlight_generation || revision != editor.revision {
            // The user kept typing while this snapshot was being highlighted.
            // Preserve the pending debounce instead of restarting immediately.
            let now = Instant::now();
            if self.highlight_due.is_none_or(|due| due <= now) {
                self.highlight_due = Some(now);
            }
            return;
        }

        editor.highlight = spans;
        editor.highlight_dirty = false;
        self.editor_dirty = true;
        self.editor_dirty_rows = None;
        self.editor_scroll_shift = 0;
        log::debug!(
            "applied syntax highlighting for {} lines",
            editor.highlight.len()
        );
        self.window.request_redraw();
    }

    fn close_editor(&mut self, config: &Config) {
        if self.editor.take().is_some() {
            self.editor_switch = None;
            self.editor_find.open = false;
            self.editor_find.focused = false;
            self.editor_find.matches.clear();
            self.highlight_generation = self.highlight_generation.wrapping_add(1);
            self.highlight_due = None;
            self.highlight_in_flight = false;
            self.highlight_in_flight_since = None;
            self.highlight_in_flight_generation = 0;
            self.editor_dirty = false;
            self.editor_dirty_rows = None;
            self.editor_scroll_shift = 0;
            self.editor_gutter_dirty = false;
            self.editor_gutter_dirty_rows = None;
            self.editor_gutter_scroll_shift = 0;
            self.editor_gutter_cache = None;
            self.editor_scroll_accum_y = 0.0;
            self.editor_scroll_accum_x = 0.0;
            self.focus = Focus::Terminal;
            self.relayout(config);
        }
    }

    fn save_editor(&mut self) -> bool {
        let Some(editor) = &mut self.editor else {
            return false;
        };
        let file_name = editor
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| editor.path.display().to_string());
        let saved = match editor.save() {
            Ok(()) => {
                log::info!("saved {}", editor.path.display());
                true
            }
            Err(error) => {
                log::error!("failed to save {}: {error:#}", editor.path.display());
                false
            }
        };
        if saved {
            self.show_toast(
                format!("Saved {file_name}"),
                ToastKind::Success,
                Duration::from_millis(1600),
            );
        } else {
            self.show_toast(
                format!("Could not save {file_name}"),
                ToastKind::Error,
                Duration::from_millis(2600),
            );
        }
        saved
    }

    fn resolve_editor_switch(&mut self, choice: EditorSwitchChoice, config: &Config) {
        if choice == EditorSwitchChoice::Save && !self.save_editor() {
            if let Some(pending) = &mut self.editor_switch {
                pending.save_failed = true;
            }
            return;
        }
        if let Some(pending) = self.editor_switch.take() {
            let mut opened = false;
            if choice != EditorSwitchChoice::Cancel {
                // If the target cannot be read, the previous buffer is left
                // untouched (including its dirty state) rather than losing it.
                self.load_editor_file(pending.path);
                opened = true;
            }
            self.relayout(config);
            if opened {
                self.jump_editor_to(pending.target_line, pending.target_col);
            }
        }
    }

    fn editor_switch_choice_at(&self, x: f32, y: f32) -> Option<EditorSwitchChoice> {
        let layout = self.view.editor?;
        let scale = self.renderer.scale_factor() as f32;
        editor_switch_buttons(layout, scale)
            .into_iter()
            .find_map(|(choice, rect)| rect.contains(x, y).then_some(choice))
    }

    fn on_editor_switch_key(&mut self, key: &Key, config: &Config) {
        let Some(pending) = &mut self.editor_switch else {
            return;
        };
        let count = EditorSwitchChoice::ALL.len();
        match key {
            Key::Named(NamedKey::Escape) => {
                self.resolve_editor_switch(EditorSwitchChoice::Cancel, config);
            }
            Key::Named(NamedKey::Enter) => {
                let choice = EditorSwitchChoice::ALL[pending.selected];
                self.resolve_editor_switch(choice, config);
            }
            Key::Named(NamedKey::Tab | NamedKey::ArrowLeft | NamedKey::ArrowRight) => {
                let backwards = *key == Key::Named(NamedKey::ArrowLeft)
                    || (*key == Key::Named(NamedKey::Tab) && self.modifiers.shift_key());
                let step = if backwards { count - 1 } else { 1 };
                pending.selected = (pending.selected + step) % count;
                self.window.request_redraw();
            }
            _ => {}
        }
    }

    fn ensure_editor_visible(&mut self) {
        let Some(layout) = self.view.editor else {
            return;
        };
        let metrics = self.renderer.cell_metrics();
        let rows = (layout.text.height / metrics.height).floor().max(1.0) as usize;
        let cols = (layout.text.width / metrics.width).floor().max(1.0) as usize;
        if let Some(editor) = &mut self.editor {
            editor.ensure_visible(rows, cols);
        }
    }

    fn editor_state(&self) -> Option<EditorSnapshot> {
        self.editor.as_ref().map(|editor| EditorSnapshot {
            revision: editor.revision,
            lines: editor.lines.len(),
            scroll_row: editor.scroll_row,
            scroll_col: editor.scroll_col,
            cursor_row: editor.cursor_row,
            cursor_col: editor.cursor_col,
            selection_anchor: editor.selection_anchor,
        })
    }

    fn mark_editor_changed(&mut self, full: bool, row: Option<usize>) {
        if !self.editor_dirty {
            self.editor_dirty = true;
            self.editor_dirty_rows = Some(Vec::new());
            self.editor_scroll_shift = 0;
        }
        if full {
            self.editor_dirty_rows = None;
            self.editor_scroll_shift = 0;
            self.mark_editor_gutter_changed(true, None);
        } else if let Some(row) = row
            && let Some(rows) = &mut self.editor_dirty_rows
            && !rows.contains(&row)
        {
            rows.push(row);
        }
    }

    fn mark_editor_gutter_changed(&mut self, full: bool, row: Option<usize>) {
        if !self.editor_gutter_dirty {
            self.editor_gutter_dirty = true;
            self.editor_gutter_dirty_rows = Some(Vec::new());
            self.editor_gutter_scroll_shift = 0;
        }
        if full {
            self.editor_gutter_dirty_rows = None;
            self.editor_gutter_scroll_shift = 0;
        } else if let Some(row) = row
            && let Some(rows) = &mut self.editor_gutter_dirty_rows
            && !rows.contains(&row)
        {
            rows.push(row);
        }
    }

    fn mark_editor_scrolled(&mut self, delta_rows: i32) {
        if delta_rows == 0 {
            return;
        }
        if !self.editor_dirty {
            self.editor_dirty = true;
            self.editor_dirty_rows = Some(Vec::new());
            self.editor_scroll_shift = delta_rows;
        } else if let Some(rows) = &mut self.editor_dirty_rows {
            self.editor_scroll_shift = self.editor_scroll_shift.saturating_add(delta_rows);
            rows.retain_mut(|row| {
                let shifted = *row as isize - delta_rows as isize;
                if shifted >= 0 {
                    *row = shifted as usize;
                    true
                } else {
                    false
                }
            });
        }

        if !self.editor_gutter_dirty {
            self.editor_gutter_dirty = true;
            self.editor_gutter_dirty_rows = Some(Vec::new());
            self.editor_gutter_scroll_shift = delta_rows;
        } else if let Some(rows) = &mut self.editor_gutter_dirty_rows {
            self.editor_gutter_scroll_shift =
                self.editor_gutter_scroll_shift.saturating_add(delta_rows);
            rows.retain_mut(|row| {
                let shifted = *row as isize - delta_rows as isize;
                if shifted >= 0 {
                    *row = shifted as usize;
                    true
                } else {
                    false
                }
            });
        }
    }

    /// Recompute `gutter` and `text` rects when the number of digits in the
    /// line-number gutter changes (e.g. 999 -> 1000 lines).
    fn sync_editor_gutter_width(&mut self) -> bool {
        let Some(editor) = &self.editor else {
            return false;
        };
        let Some(layout) = &mut self.view.editor else {
            return false;
        };
        if self.diff_view.is_some() {
            return false;
        }
        let digits = editor_gutter_digits(editor.lines.len());
        if layout.gutter_digits == digits {
            return false;
        }
        let scale = self.renderer.scale_factor() as f32;
        let metrics = self.renderer.cell_metrics();
        let gutter_width = (digits as f32 * metrics.width).ceil();
        let gutter_gap = (10.0 * scale).round().max(4.0);
        layout.gutter.width = gutter_width;
        layout.gutter_digits = digits;
        let text_x = layout.gutter.right() + gutter_gap;
        layout.text.x = text_x;
        layout.text.width = (layout.panel.right() - layout.padding - text_x).max(1.0);
        true
    }

    /// Decide how much of the editor needs reshaping after a key, click or
    /// paste. Shape only the edited row when possible; vertical scrolling
    /// rotates existing row buffers and only shapes newly exposed rows.
    fn after_editor_change(&mut self, before: Option<EditorSnapshot>) {
        if self.sync_editor_gutter_width() {
            self.mark_editor_changed(true, None);
            if self.editor_find.open {
                self.recompute_editor_find(false);
            }
            return;
        }
        let Some(editor) = &self.editor else {
            return;
        };
        let Some(before) = before else {
            self.mark_editor_changed(true, None);
            if self.editor_find.open {
                self.recompute_editor_find(false);
            }
            return;
        };

        let content_changed = editor.revision != before.revision;
        let scroll_row_changed = editor.scroll_row != before.scroll_row;
        let scroll_col_changed = editor.scroll_col != before.scroll_col;
        let cursor_row_changed = editor.cursor_row != before.cursor_row;
        let changed = content_changed
            || editor.lines.len() != before.lines
            || scroll_row_changed
            || scroll_col_changed
            || cursor_row_changed
            || editor.cursor_col != before.cursor_col
            || editor.selection_anchor != before.selection_anchor;
        if !changed {
            return;
        }

        let new_scroll_row = editor.scroll_row;
        let new_cursor_row = editor.cursor_row;
        let multiline_edit = editor.last_edit_multiline;
        let lines_changed = editor.lines.len() != before.lines;

        if scroll_col_changed
            || lines_changed
            || (content_changed && (multiline_edit || cursor_row_changed))
        {
            self.mark_editor_changed(true, None);
        } else if scroll_row_changed {
            let delta = new_scroll_row as isize - before.scroll_row as isize;
            let row = new_cursor_row.saturating_sub(new_scroll_row);
            self.mark_editor_scrolled(delta.clamp(i32::MIN as isize, i32::MAX as isize) as i32);
            if content_changed {
                self.mark_editor_changed(false, Some(row));
            }
            if cursor_row_changed {
                if before.cursor_row >= new_scroll_row {
                    self.mark_editor_gutter_changed(
                        false,
                        Some(before.cursor_row - new_scroll_row),
                    );
                }
                if new_cursor_row >= new_scroll_row {
                    self.mark_editor_gutter_changed(false, Some(new_cursor_row - new_scroll_row));
                }
            }
        } else if content_changed {
            let row = new_cursor_row.saturating_sub(new_scroll_row);
            self.mark_editor_changed(false, Some(row));
        } else if cursor_row_changed {
            // Only the active line highlight in the gutter needs updating.
            if before.cursor_row >= new_scroll_row {
                self.mark_editor_gutter_changed(false, Some(before.cursor_row - new_scroll_row));
            }
            if new_cursor_row >= new_scroll_row {
                self.mark_editor_gutter_changed(false, Some(new_cursor_row - new_scroll_row));
            }
        }
        if content_changed && self.editor_find.open {
            self.recompute_editor_find(false);
        }
        // If only the cursor or selection moved, `editor_dirty` stays false:
        // `render()` updates the cursor in-place without rebuilding or
        // reshaping any text buffers.
    }

    fn handle_editor_key(&mut self, event: &winit::event::KeyEvent, config: &Config) -> bool {
        let ctrl = self.modifiers.control_key();
        let alt = self.modifiers.alt_key();
        let shift = self.modifiers.shift_key();
        let super_key = self.modifiers.super_key();
        let command = if cfg!(target_os = "macos") {
            super_key && !ctrl
        } else {
            ctrl && !super_key
        };

        if event.state != ElementState::Pressed || self.editor.is_none() {
            return false;
        }

        // AltGr must type composed characters, not act as a shortcut.
        if ctrl && alt && !super_key {
            if let Some(text) = &event.text
                && !text.is_empty()
            {
                if let Some(editor) = &mut self.editor {
                    editor.insert_str(text);
                }
                self.ensure_editor_visible();
                self.window.request_redraw();
            }
            return true;
        }

        let PhysicalKey::Code(code) = event.physical_key else {
            return false;
        };

        if command {
            match code {
                // Cmd/Ctrl+Shift+S is a split alias and must reach the global
                // handler; plain Cmd/Ctrl+S still saves.
                KeyCode::KeyS if shift => {
                    return false;
                }
                // Cmd/Ctrl+Shift+I toggles Agent IDE Mode globally.
                KeyCode::KeyI if shift => {
                    return false;
                }
                // Command Palette and Settings stay accessible while editing.
                KeyCode::KeyP if shift => {
                    return false;
                }
                KeyCode::Comma if !shift => {
                    return false;
                }
                KeyCode::KeyS => {
                    self.save_editor();
                    return true;
                }
                KeyCode::KeyZ if shift => {
                    if let Some(editor) = &mut self.editor
                        && editor.redo()
                    {
                        self.ensure_editor_visible();
                        self.window.request_redraw();
                    }
                    return true;
                }
                KeyCode::KeyZ => {
                    if let Some(editor) = &mut self.editor
                        && editor.undo()
                    {
                        self.ensure_editor_visible();
                        self.window.request_redraw();
                    }
                    return true;
                }
                KeyCode::KeyY if !cfg!(target_os = "macos") => {
                    if let Some(editor) = &mut self.editor
                        && editor.redo()
                    {
                        self.ensure_editor_visible();
                        self.window.request_redraw();
                    }
                    return true;
                }
                KeyCode::KeyA => {
                    if let Some(editor) = &mut self.editor {
                        editor.select_all();
                    }
                    self.window.request_redraw();
                    return true;
                }
                KeyCode::KeyC => {
                    self.copy_from_editor();
                    return true;
                }
                // Closing the whole session is intentional even while editing.
                // The editor keeps its buffer if other sessions remain.
                KeyCode::KeyX if shift => return false,
                KeyCode::KeyX => {
                    self.cut_from_editor();
                    return true;
                }
                KeyCode::KeyV => {
                    self.paste_into_editor();
                    return true;
                }
                KeyCode::KeyW => {
                    self.close_editor(config);
                    return true;
                }
                // Split and pane-zoom shortcuts stay global even while editing.
                KeyCode::ArrowLeft
                | KeyCode::ArrowRight
                | KeyCode::ArrowUp
                | KeyCode::ArrowDown
                | KeyCode::KeyD
                | KeyCode::Enter
                    if shift =>
                {
                    return false;
                }
                KeyCode::Backspace => {
                    if let Some(editor) = &mut self.editor {
                        if cfg!(target_os = "macos") {
                            editor.delete_to_line_start();
                        } else {
                            editor.delete_word_backward();
                        }
                    }
                    self.ensure_editor_visible();
                    self.window.request_redraw();
                    return true;
                }
                KeyCode::Delete => {
                    if let Some(editor) = &mut self.editor {
                        editor.delete_word_forward();
                    }
                    self.ensure_editor_visible();
                    self.window.request_redraw();
                    return true;
                }
                KeyCode::ArrowLeft => {
                    if let Some(editor) = &mut self.editor {
                        if cfg!(target_os = "macos") {
                            editor.move_home_selecting(false);
                        } else {
                            editor.move_word_left_selecting(false);
                        }
                    }
                    self.ensure_editor_visible();
                    self.window.request_redraw();
                    return true;
                }
                KeyCode::ArrowRight => {
                    if let Some(editor) = &mut self.editor {
                        if cfg!(target_os = "macos") {
                            editor.move_end_selecting(false);
                        } else {
                            editor.move_word_right_selecting(false);
                        }
                    }
                    self.ensure_editor_visible();
                    self.window.request_redraw();
                    return true;
                }
                KeyCode::ArrowUp => {
                    if cfg!(target_os = "macos")
                        && let Some(editor) = &mut self.editor
                    {
                        editor.move_doc_start_selecting(false);
                        self.ensure_editor_visible();
                        self.window.request_redraw();
                    }
                    return true;
                }
                KeyCode::ArrowDown => {
                    if cfg!(target_os = "macos")
                        && let Some(editor) = &mut self.editor
                    {
                        editor.move_doc_end_selecting(false);
                        self.ensure_editor_visible();
                        self.window.request_redraw();
                    }
                    return true;
                }
                KeyCode::Home => {
                    if let Some(editor) = &mut self.editor {
                        editor.move_doc_start_selecting(shift);
                    }
                    self.ensure_editor_visible();
                    self.window.request_redraw();
                    return true;
                }
                KeyCode::End => {
                    if let Some(editor) = &mut self.editor {
                        editor.move_doc_end_selecting(shift);
                    }
                    self.ensure_editor_visible();
                    self.window.request_redraw();
                    return true;
                }
                KeyCode::KeyK => return true,
                KeyCode::KeyF if !shift && !alt => {
                    self.open_editor_find(false, config);
                    return true;
                }
                KeyCode::KeyF if cfg!(target_os = "macos") && alt && !shift => {
                    self.open_editor_find(true, config);
                    return true;
                }
                KeyCode::KeyH if !cfg!(target_os = "macos") && !shift && !alt => {
                    self.open_editor_find(true, config);
                    return true;
                }
                // Let global shortcuts (new tab, split, sidebar, tabs, quit) run.
                KeyCode::KeyT
                | KeyCode::KeyB
                | KeyCode::KeyE
                | KeyCode::KeyH
                | KeyCode::KeyF
                | KeyCode::KeyO
                | KeyCode::KeyQ
                | KeyCode::BracketLeft
                | KeyCode::BracketRight
                | KeyCode::KeyP
                | KeyCode::Digit1
                | KeyCode::Digit2
                | KeyCode::Digit3
                | KeyCode::Digit4
                | KeyCode::Digit5
                | KeyCode::Digit6
                | KeyCode::Digit7
                | KeyCode::Digit8
                | KeyCode::Digit9
                | KeyCode::Digit0
                | KeyCode::Equal
                | KeyCode::Minus => return false,
                _ => return true,
            }
        }

        if alt {
            if let Key::Named(named) = &event.logical_key {
                let handled = match named {
                    NamedKey::ArrowLeft => {
                        if let Some(editor) = &mut self.editor {
                            editor.move_word_left_selecting(shift);
                        }
                        true
                    }
                    NamedKey::ArrowRight => {
                        if let Some(editor) = &mut self.editor {
                            editor.move_word_right_selecting(shift);
                        }
                        true
                    }
                    NamedKey::Backspace => {
                        if let Some(editor) = &mut self.editor {
                            editor.delete_word_backward();
                        }
                        true
                    }
                    NamedKey::Delete => {
                        if let Some(editor) = &mut self.editor {
                            editor.delete_word_forward();
                        }
                        true
                    }
                    _ => false,
                };
                if handled {
                    self.ensure_editor_visible();
                    self.window.request_redraw();
                    return true;
                }
            }
            // Avoid sending Alt-composed text to the shell while editing.
            if let Some(text) = &event.text
                && !text.is_empty()
                && let Some(editor) = &mut self.editor
            {
                editor.insert_str(text);
                self.ensure_editor_visible();
                self.window.request_redraw();
            }
            return true;
        }

        if let Key::Named(named) = &event.logical_key {
            let page_rows = self
                .view
                .editor
                .map(|layout| {
                    let metrics = self.renderer.cell_metrics();
                    (layout.text.height / metrics.height).floor().max(1.0) as usize
                })
                .unwrap_or(10);

            match named {
                NamedKey::Escape => {
                    if self.editor.as_ref().is_some_and(Editor::has_selection) {
                        if let Some(editor) = &mut self.editor {
                            editor.clear_selection();
                        }
                    } else {
                        self.close_editor(config);
                    }
                }
                NamedKey::Enter => {
                    if let Some(editor) = &mut self.editor {
                        editor.insert_newline();
                    }
                }
                NamedKey::Tab => {
                    if let Some(editor) = &mut self.editor {
                        if shift {
                            editor.unindent();
                        } else {
                            editor.indent();
                        }
                    }
                }
                NamedKey::Space => {
                    if let Some(editor) = &mut self.editor {
                        editor.insert_char(' ');
                    }
                }
                NamedKey::Backspace => {
                    if let Some(editor) = &mut self.editor {
                        editor.backspace();
                    }
                }
                NamedKey::Delete => {
                    if let Some(editor) = &mut self.editor {
                        editor.delete();
                    }
                }
                NamedKey::ArrowLeft => {
                    if let Some(editor) = &mut self.editor {
                        editor.move_left_selecting(shift);
                    }
                }
                NamedKey::ArrowRight => {
                    if let Some(editor) = &mut self.editor {
                        editor.move_right_selecting(shift);
                    }
                }
                NamedKey::ArrowUp => {
                    if let Some(editor) = &mut self.editor {
                        editor.move_up_selecting(shift);
                    }
                }
                NamedKey::ArrowDown => {
                    if let Some(editor) = &mut self.editor {
                        editor.move_down_selecting(shift);
                    }
                }
                NamedKey::Home => {
                    if let Some(editor) = &mut self.editor {
                        editor.move_home_selecting(shift);
                    }
                }
                NamedKey::End => {
                    if let Some(editor) = &mut self.editor {
                        editor.move_end_selecting(shift);
                    }
                }
                NamedKey::PageUp => {
                    if let Some(editor) = &mut self.editor {
                        editor.page_up_selecting(page_rows, shift);
                    }
                }
                NamedKey::PageDown => {
                    if let Some(editor) = &mut self.editor {
                        editor.page_down_selecting(page_rows, shift);
                    }
                }
                _ => {}
            }

            self.ensure_editor_visible();
            self.window.request_redraw();
            return true;
        }

        if let Some(text) = &event.text
            && !text.is_empty()
        {
            if let Some(editor) = &mut self.editor {
                editor.insert_str(text);
            }
            self.ensure_editor_visible();
            self.window.request_redraw();
            return true;
        }

        // Swallow other keys while the editor is focused.
        true
    }

    fn clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        self.clipboard.as_mut()
    }

    fn copy_from_editor(&mut self) {
        let Some(text) = self.editor.as_ref().and_then(Editor::selected_text) else {
            return;
        };
        if text.is_empty() {
            return;
        }
        match self.clipboard() {
            Some(clipboard) => {
                if let Err(error) = clipboard.set_text(text) {
                    log::warn!("clipboard copy failed: {error}");
                } else {
                    self.show_toast(
                        "Copied to clipboard",
                        ToastKind::Success,
                        Duration::from_millis(1400),
                    );
                }
            }
            None => log::warn!("clipboard is unavailable"),
        }
    }

    fn cut_from_editor(&mut self) {
        let Some(text) = self.editor.as_mut().and_then(Editor::cut_selection) else {
            return;
        };
        if !text.is_empty() {
            match self.clipboard() {
                Some(clipboard) => {
                    if let Err(error) = clipboard.set_text(text) {
                        log::warn!("clipboard copy failed: {error}");
                    }
                }
                None => log::warn!("clipboard is unavailable"),
            }
        }
        self.ensure_editor_visible();
        self.window.request_redraw();
    }

    fn paste_into_editor(&mut self) {
        let text = self
            .clipboard()
            .and_then(|clipboard| clipboard.get_text().ok());
        if let Some(text) = text
            && self.editor.is_some()
        {
            let before = self.editor_state();
            if let Some(editor) = &mut self.editor {
                editor.insert_str(&text);
            }
            self.ensure_editor_visible();
            self.after_editor_change(before);
            self.window.request_redraw();
        }
    }

    fn handle_editor_press(&mut self, position: PhysicalPosition<f64>) {
        let Some(layout) = self.view.editor else {
            return;
        };
        let Some(editor) = &self.editor else {
            return;
        };
        let metrics = self.renderer.cell_metrics();
        let (x, y) = (position.x as f32, position.y as f32);

        // Clicking a line number in the gutter selects that entire line.
        if layout.gutter.width > 0.0 && layout.gutter.contains(x, y) {
            let row = editor.scroll_row
                + ((y - layout.gutter.y) / metrics.height).floor().max(0.0) as usize;
            let before = self.editor_state();
            self.last_editor_click = None;
            if let Some(editor) = &mut self.editor {
                editor.select_line(row);
            }
            self.ensure_editor_visible();
            self.after_editor_change(before);
            self.window.request_redraw();
            return;
        }

        let Some((row, vis_col)) = editor_cursor_for_point(
            layout.text,
            metrics,
            editor.scroll_row,
            editor.scroll_col,
            position,
        ) else {
            return;
        };
        let col = editor.visual_to_col(row, vis_col);

        let before = self.editor_state();
        if self.modifiers.shift_key() {
            self.last_editor_click = None;
            if let Some(editor) = &mut self.editor {
                editor.extend_selection_to(row, col);
            }
            self.drag = Some(DragState::EditorSelection);
        } else {
            let now = Instant::now();
            let count = match self.last_editor_click {
                Some((time, last_row, last_col, last_count))
                    if last_row == row
                        && last_col == col
                        && now.duration_since(time) < Duration::from_millis(400) =>
                {
                    (last_count % 3) + 1
                }
                _ => 1,
            };
            self.last_editor_click = Some((now, row, col, count));

            if let Some(editor) = &mut self.editor {
                match count {
                    2 => editor.select_word_at(row, col),
                    3 => editor.select_line(row),
                    _ => {
                        editor.set_cursor(row, col);
                        self.drag = Some(DragState::EditorSelection);
                    }
                }
            }
        }
        self.ensure_editor_visible();
        self.after_editor_change(before);
        self.window.request_redraw();
    }

    fn extend_editor_selection_from_point(&mut self, position: PhysicalPosition<f64>) {
        let Some(layout) = self.view.editor else {
            return;
        };
        let Some(editor) = &self.editor else {
            return;
        };
        let metrics = self.renderer.cell_metrics();
        let (row, vis_col) = editor_cursor_for_point_clamped(
            layout.text,
            metrics,
            editor.scroll_row,
            editor.scroll_col,
            position,
        );
        let col = editor.visual_to_col(row, vis_col);
        let before = self.editor_state();
        if let Some(editor) = &mut self.editor {
            editor.extend_selection_to(row, col);
        }
        self.ensure_editor_visible();
        self.after_editor_change(before);
        self.window.request_redraw();
    }

    fn clear_focused(&mut self) {
        if let Some(pane_id) = self.workspace.focused_pane() {
            self.write_pane_input(pane_id, b"\x0c");
        }
    }

    fn copy(&mut self) {
        let Some(pane) = self.focused_pane() else {
            return;
        };
        let Some(text) = pane.terminal.selection_to_string() else {
            return;
        };
        if text.is_empty() {
            return;
        }

        match self.clipboard() {
            Some(clipboard) => {
                if let Err(error) = clipboard.set_text(text) {
                    log::warn!("clipboard copy failed: {error}");
                } else {
                    self.show_toast(
                        "Copied to clipboard",
                        ToastKind::Success,
                        Duration::from_millis(1400),
                    );
                }
            }
            None => log::warn!("clipboard is unavailable"),
        }
    }

    fn paste(&mut self) {
        let Some(clipboard) = self.clipboard() else {
            log::warn!("clipboard is unavailable");
            self.notify_paste_rejected("Clipboard is unavailable");
            return;
        };

        let text = match clipboard.get_text() {
            Ok(text) => text,
            Err(error) => {
                log::warn!("clipboard paste failed: {error}");
                self.notify_paste_rejected("Could not read text from the clipboard");
                return;
            }
        };
        let text = if text.contains("\x1b[201~") {
            text.replace("\x1b[201~", "")
        } else {
            text
        };
        if text.is_empty() {
            return;
        }

        let Some(pane_id) = self.workspace.focused_pane() else {
            return;
        };
        self.paste_text_to_pane(pane_id, text);
    }

    fn paste_text_to_pane(&mut self, pane_id: PaneId, text: String) {
        let text = if text.contains("\x1b[201~") {
            text.replace("\x1b[201~", "")
        } else {
            text
        };
        if text.is_empty() {
            return;
        }
        if !self.pane_accepts_direct_input(pane_id) {
            if self.workspace.contains_pane(pane_id) {
                self.queue_paste_input(pane_id, text);
            }
            return;
        }
        let mut accepted = false;
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            let bytes = input::encode_paste(text, pane.terminal.mode());
            accepted = pane.session.try_write(&bytes);
            if accepted {
                pane.suggestion_armed = true;
            } else {
                self.notify_paste_rejected("Paste rejected: terminal input is full or closed");
            }
        }
        if accepted
            && self
                .toast
                .as_ref()
                .is_some_and(|toast| toast.kind == ToastKind::Error)
        {
            self.toast = None;
            self.window.request_redraw();
        }
    }

    fn handle_dropped_file(&mut self, path: PathBuf, config: &Config) {
        let x = self.cursor_position.x as f32;
        let y = self.cursor_position.y as f32;
        if self.diff_view.is_none()
            && self.editor.is_some()
            && self
                .view
                .editor
                .is_some_and(|layout| layout.panel.contains(x, y))
            && path.is_file()
        {
            self.open_file(path, config);
            return;
        }
        let Some(pane_id) = self.pane_at(x, y).or_else(|| self.workspace.focused_pane()) else {
            return;
        };
        let profile = self
            .workspace
            .pane(pane_id)
            .and_then(|pane| self.shells.get(&pane.profile_id))
            .unwrap_or_else(|| self.shells.default_profile())
            .clone();
        let formatted = format_dropped_path(&path, &profile);
        self.focus = Focus::Terminal;
        self.workspace.focus_pane(pane_id);
        self.paste_text_to_pane(pane_id, formatted);
    }

    fn show_toast(&mut self, message: impl Into<String>, kind: ToastKind, duration: Duration) {
        self.toast = Some(Toast {
            message: message.into(),
            kind,
            until: Instant::now() + duration,
        });
        self.window.request_redraw();
    }

    fn notify_paste_rejected(&mut self, message: &'static str) {
        self.show_toast(message, ToastKind::Error, Duration::from_secs(4));
    }

    fn focus_direction(&mut self, direction: FocusDirection) {
        self.close_search();
        self.clear_link_hover();
        let Some(current) = self.workspace.focused_pane() else {
            return;
        };
        let Some(current_rect) = self
            .view
            .panes
            .iter()
            .find(|pane| pane.id == current)
            .map(|pane| pane.outer)
        else {
            return;
        };

        let (cx, cy) = current_rect.center();
        let mut best: Option<(f32, PaneId)> = None;

        for pane in &self.view.panes {
            if pane.id == current {
                continue;
            }
            let (px, py) = pane.outer.center();
            let (dx, dy) = (px - cx, py - cy);

            let (forward, primary, secondary) = match direction {
                FocusDirection::Left => (-dx, -dx, dy.abs()),
                FocusDirection::Right => (dx, dx, dy.abs()),
                FocusDirection::Up => (-dy, -dy, dx.abs()),
                FocusDirection::Down => (dy, dy, dx.abs()),
            };

            if forward <= 1.0 {
                continue;
            }

            let score = primary + secondary * 2.0;
            if best.is_none_or(|(best_score, _)| score < best_score) {
                best = Some((score, pane.id));
            }
        }

        if let Some((_, pane)) = best {
            self.workspace.focus_pane(pane);
            self.update_window_title();
            self.window.request_redraw();
        }
    }

    fn toggle_focused_pane_zoom(&mut self, config: &Config) {
        if let Some(pane) = self.workspace.focused_pane() {
            self.toggle_pane_zoom(pane, config);
        }
    }

    fn toggle_pane_zoom(&mut self, pane: PaneId, config: &Config) {
        self.close_search();
        self.clear_link_hover();
        self.clear_completion();
        self.branch_menu = None;
        self.selecting = None;
        self.drag = None;
        self.pane_drag_target = None;
        if self.workspace.toggle_zoom(pane).is_some() {
            self.focus = Focus::Terminal;
            self.relayout(config);
        } else {
            self.window.request_redraw();
        }
    }

    fn finish_pane_drag(&mut self, config: &Config) {
        let Some(DragState::Pane(drag)) = self.drag else {
            return;
        };
        let target = self.pane_drag_target.take();
        self.drag = None;
        self.topbar_hover = None;
        self.topbar_pressed = false;
        self.set_cursor(CursorIcon::Default);

        if drag.active {
            self.last_topbar_click = None;
            let changed = match target {
                Some(PaneDragTarget::Swap { pane, .. }) => {
                    self.workspace.swap_panes(drag.pane, pane)
                }
                Some(PaneDragTarget::MoveSide {
                    pane, direction, ..
                }) => self
                    .workspace
                    .move_pane_within_tab(drag.pane, pane, direction),
                Some(PaneDragTarget::Tab(tab)) => {
                    let moved =
                        self.workspace
                            .move_pane_to_tab(drag.pane, tab, SplitDirection::Right);
                    if moved {
                        self.sidebar.collapsed_tabs.remove(&tab);
                    }
                    moved
                }
                None => false,
            };
            if changed {
                self.focus = Focus::Terminal;
                self.relayout(config);
                self.save_session(config, false);
            }
        }
        self.window.request_redraw();
    }

    fn pane_drag_target_at(
        &self,
        drag: PaneDrag,
        position: PhysicalPosition<f64>,
    ) -> Option<PaneDragTarget> {
        let x = position.x as f32;
        let y = position.y as f32;

        if self.view.sidebar.rect.width > 0.0 && self.view.sidebar.rect.contains(x, y) {
            let tab = match sidebar::hit_test(&self.view.sidebar, x, y) {
                Some(SidebarHit::Select(tab)) | Some(SidebarHit::ToggleWorkspace(tab)) => Some(tab),
                Some(SidebarHit::SelectPane(tab, _)) => Some(tab),
                _ => None,
            };
            return tab
                .filter(|tab| *tab != drag.source_tab)
                .map(PaneDragTarget::Tab);
        }

        let tab = self.workspace.active_tab_id()?;
        if tab != drag.source_tab {
            return None;
        }
        self.view.panes.iter().find_map(|pane| {
            if pane.id == drag.pane || !pane.outer.contains(x, y) {
                return None;
            }
            match pane_drop_direction(pane.outer, x, y) {
                Some(direction) => Some(PaneDragTarget::MoveSide {
                    tab,
                    pane: pane.id,
                    direction,
                }),
                None => Some(PaneDragTarget::Swap { tab, pane: pane.id }),
            }
        })
    }

    fn focused_pane(&self) -> Option<&Pane> {
        self.workspace
            .focused_pane()
            .and_then(|pane| self.workspace.pane(pane))
    }

    // ------------------------------------------------------------------
    // Completion
    // ------------------------------------------------------------------

    fn on_completion_commands(&mut self, commands: Vec<String>, config: &Config) {
        self.completion.set_commands(commands);
        self.refresh_completion(config);
        self.window.request_redraw();
    }

    fn on_completion_history(&mut self, history: History) {
        self.completion.set_history(history);
    }

    fn on_shell_profiles(&mut self, profiles: Vec<TerminalProfile>, config: &Config) {
        let added = self.shells.merge_profiles(profiles);
        if added > 0 {
            log::info!("discovered {added} additional shell profile(s)");
            self.relayout(config);
        }
    }

    fn on_explorer_loaded(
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
        if self.sidebar.mode == SidebarMode::Files {
            self.relayout(config);
        }
    }

    fn request_explorer_scan(&mut self) {
        self.explorer_scan_id = self.explorer_scan_id.wrapping_add(1);
        let scan_id = self.explorer_scan_id;
        let root = self.explorer.root.clone();
        let expanded = self.explorer.expanded().clone();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("explorer-scan".into())
            .spawn(move || {
                let (rows, error) = FileExplorer::scan(&root, &expanded);
                let _ = proxy.send_event(UserEvent::ExplorerLoaded {
                    root,
                    scan_id,
                    rows,
                    error,
                });
            });
        if spawned.is_err() {
            // Keep the UI usable if the worker cannot start.
            self.explorer.rebuild();
        }
    }

    fn autosave_session(&mut self, config: &Config) {
        if !config.restore_session || self.session_writer.is_none() {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.last_session_save) >= Duration::from_secs(2) {
            self.save_session(config, false);
        }
        if self.scrollback_queue.is_empty()
            && now.duration_since(self.last_scrollback_save) >= Duration::from_secs(30)
        {
            self.scrollback_queue = self.collect_scrollback_candidates();
            if self.scrollback_queue.is_empty() {
                self.last_scrollback_save = now;
            }
        }
        if !self.scrollback_queue.is_empty() && self.save_scrollback_step(config) {
            self.last_scrollback_save = Instant::now();
        }
    }

    fn collect_scrollback_candidates(&self) -> Vec<PaneId> {
        let mut candidates = Vec::new();
        for tab in &self.workspace.tabs {
            for pane in tab.panes.values() {
                if pane.terminal.in_alt_screen() {
                    continue;
                }
                if self.saved_scrollback.get(&pane.id) == Some(&pane.content_revision) {
                    continue;
                }
                candidates.push(pane.id);
            }
        }
        candidates
    }

    /// Export at most one queued pane per tick so a full scrollback sweep never
    /// clones every grid on the same frame. The queue is fixed when the sweep
    /// starts, so continuous output cannot keep the sweep alive forever.
    fn save_scrollback_step(&mut self, config: &Config) -> bool {
        if !config.restore_scrollback {
            self.scrollback_queue.clear();
            return true;
        }
        if self.scrollback_queue.is_empty() {
            return true;
        }
        let pane_id = self.scrollback_queue.remove(0);
        let Some(state) = self.session_state() else {
            // A missing pending spawn is a bug, but do not throw away the
            // other panes' history because of it. Retry on the next tick.
            self.scrollback_queue.insert(0, pane_id);
            log::warn!("session snapshot unavailable while exporting scrollback");
            return false;
        };
        let mut keys = Vec::new();
        for tab in &state.tabs {
            keys.extend(tab.panes.iter().map(|pane| pane.key));
        }
        self.saved_scrollback
            .retain(|pane, _| self.workspace.pane(*pane).is_some());

        let Some(pane) = self.workspace.pane(pane_id) else {
            return self.scrollback_queue.is_empty();
        };
        if pane.terminal.in_alt_screen() {
            return self.scrollback_queue.is_empty();
        }

        let source = ScrollbackSource {
            key: pane.session_key,
            grid: pane.terminal.clone_grid(),
            size: pane.grid,
            theme: config.theme,
        };
        let revision = pane.content_revision;
        if let Some(writer) = &self.session_writer {
            writer.request(session::SaveJob {
                state: state.clone(),
                keys,
                scrollbacks: vec![source],
            });
        }
        self.last_saved_session = Some(state);
        self.last_session_save = Instant::now();
        self.saved_scrollback.insert(pane_id, revision);
        self.scrollback_queue.is_empty()
    }

    fn save_session(&mut self, config: &Config, with_scrollback: bool) {
        if !config.restore_session {
            return;
        }
        let Some(writer) = &self.session_writer else {
            return;
        };
        let Some(state) = self.session_state() else {
            return;
        };
        let mut keys = Vec::new();
        for tab in &state.tabs {
            keys.extend(tab.panes.iter().map(|pane| pane.key));
        }

        let mut scrollbacks = Vec::new();
        let mut revisions = Vec::new();
        if with_scrollback && config.restore_scrollback {
            self.saved_scrollback
                .retain(|pane, _| self.workspace.pane(*pane).is_some());
            for tab in &self.workspace.tabs {
                for pane in tab.panes.values() {
                    if pane.terminal.in_alt_screen() {
                        continue;
                    }
                    if self.saved_scrollback.get(&pane.id) == Some(&pane.content_revision) {
                        continue;
                    }
                    scrollbacks.push(ScrollbackSource {
                        key: pane.session_key,
                        grid: pane.terminal.clone_grid(),
                        size: pane.grid,
                        theme: config.theme,
                    });
                    revisions.push((pane.id, pane.content_revision));
                }
            }
        }

        let now = Instant::now();
        let changed = self.last_saved_session.as_ref() != Some(&state);
        if !changed && scrollbacks.is_empty() {
            self.last_session_save = now;
            if with_scrollback {
                self.last_scrollback_save = now;
            }
            return;
        }

        writer.request(session::SaveJob {
            state: state.clone(),
            keys,
            scrollbacks,
        });

        self.last_saved_session = Some(state);
        self.last_session_save = now;
        if with_scrollback {
            self.last_scrollback_save = now;
            for (pane, revision) in revisions {
                self.saved_scrollback.insert(pane, revision);
            }
        }
    }

    fn session_state(&self) -> Option<SessionState> {
        let size = self.window.inner_size();
        let scale = self.window.scale_factor();
        let logical = size.to_logical::<f32>(scale);
        let position = self.window.outer_position().ok();
        let (x, y) = match position {
            Some(position) => (Some(position.x), Some(position.y)),
            None => (None, None),
        };
        let window = SavedWindow {
            width: logical.width,
            height: logical.height,
            x,
            y,
            maximized: self.window.is_maximized(),
        };

        let mut tabs = Vec::with_capacity(self.workspace.tabs.len());
        for tab in &self.workspace.tabs {
            let leaves = tab.leaves();
            let mut indices = HashMap::with_capacity(leaves.len());
            for (index, pane) in leaves.iter().enumerate() {
                indices.insert(*pane, index);
            }
            let layout = saved_layout(&tab.layout, &indices)?;
            let focused = leaves
                .iter()
                .position(|pane| *pane == tab.focused)
                .unwrap_or(0);

            let mut panes = Vec::with_capacity(leaves.len());
            for pane_id in &leaves {
                if let Some(pane) = tab.panes.get(pane_id) {
                    panes.push(SavedPane {
                        key: pane.session_key,
                        profile_id: pane.profile_id.clone(),
                        cwd: pane
                            .cwd
                            .as_ref()
                            .map(|cwd| cwd.to_string_lossy().into_owned()),
                        grid: Some(SavedGrid {
                            cols: pane.grid.cols,
                            lines: pane.grid.lines,
                        }),
                        initial_command: None,
                    });
                } else {
                    let spawn = self.pending_spawns.get(pane_id)?;
                    panes.push(SavedPane {
                        key: spawn.session_key,
                        profile_id: spawn.profile_id.clone(),
                        cwd: Some(spawn.cwd.to_string_lossy().into_owned()),
                        grid: spawn.grid.map(|grid| SavedGrid {
                            cols: grid.cols,
                            lines: grid.lines,
                        }),
                        initial_command: spawn.initial_command.clone(),
                    });
                }
            }

            tabs.push(SavedTab {
                title: Some(tab.title.clone()),
                custom_title: tab.custom_title.clone(),
                pinned: tab.pinned,
                focused,
                layout,
                panes,
            });
        }

        let collapsed_tabs = self
            .sidebar
            .collapsed_tabs
            .iter()
            .filter_map(|id| self.workspace.tabs.iter().position(|tab| tab.id == *id))
            .collect();

        Some(SessionState {
            version: session::SESSION_VERSION,
            window: Some(window),
            active_tab: self.workspace.active_index(),
            tabs,
            collapsed_tabs,
            sidebar_width: Some(self.sidebar_width),
        })
    }

    fn apply_config(&mut self, old: &Config, config: &Config) {
        if old.font_family != config.font_family {
            log::warn!("font_family changes require a restart");
        }
        if (old.sidebar_width - config.sidebar_width).abs() > f32::EPSILON {
            self.sidebar_width = config.sidebar_width;
        }
        if old.render_mode != config.render_mode {
            log::warn!("render.mode changes require a restart");
        }
        if old.shell != config.shell {
            let extras = self.shells.profiles.clone();
            let mut shells = ShellCatalog::detect(config.shell.as_deref());
            shells.merge_profiles(extras);
            self.shells = shells;
        }
        if old.theme_name != config.theme_name
            && let Some(editor) = &mut self.editor
        {
            editor.highlight_dirty = true;
            self.highlight_generation = self.highlight_generation.wrapping_add(1);
            self.highlight_due = Some(Instant::now());
        }
        if old.agents.enabled != config.agents.enabled {
            if config.agents.enabled {
                if self.agent_watch_tx.is_none() {
                    self.agent_watch_tx = agents::spawn_watcher(self.proxy.clone());
                }
            } else {
                self.agent_watch_tx = None;
                self.detected_agents.clear();
                self.external_agents.clear();
                self.agent_notifications.clear();
                self.agent_snapshot = Arc::new(AgentSnapshot::default());
                self.agents_dirty = true;
            }
        }

        let fonts_changed = old.font_family != config.font_family
            || (old.font_size - config.font_size).abs() > f32::EPSILON
            || (old.line_height - config.line_height).abs() > f32::EPSILON
            || (old.ui_font_size - config.ui_font_size).abs() > f32::EPSILON;
        if fonts_changed {
            self.renderer.refresh_font_metrics(config);
        }
        self.frame_cache.clear();
        self.frame_dominant.clear();
        self.prompt_trims.clear();
        self.editor_frame_cache = None;
        self.editor_gutter_cache = None;
        self.diff_frame_cache = None;
        self.mark_editor_changed(true, None);
        self.clear_link_hover();
        if let Some(search) = &mut self.search {
            search.dirty = true;
        }
        let panes: Vec<PaneId> = self
            .workspace
            .tabs
            .iter()
            .flat_map(|tab| tab.panes.values().map(|pane| pane.id))
            .collect();
        if old.scrollback_lines != config.scrollback_lines {
            for pane_id in &panes {
                if let Some(pane) = self.workspace.pane_mut(*pane_id) {
                    pane.terminal.set_scrollback_limit(config.scrollback_lines);
                }
            }
        }
        self.dirty_panes.extend(panes);
        if fonts_changed
            || (old.sidebar_width - config.sidebar_width).abs() > f32::EPSILON
            || (old.padding - config.padding).abs() > f32::EPSILON
            || (old.padding_left - config.padding_left).abs() > f32::EPSILON
        {
            self.relayout(config);
        } else {
            self.window.request_redraw();
        }
    }

    fn invalidate_pane_frame(&mut self, pane_id: PaneId) {
        self.frame_cache.remove(&pane_id);
        self.frame_dominant.remove(&pane_id);
        self.prompt_trims.remove(&pane_id);
    }

    fn clear_completion(&mut self) {
        self.completion_view = None;
        self.completion_open = false;
        self.completion_selected = 0;
    }

    fn refresh_completion(&mut self, config: &Config) {
        if !config.completions
            || self.focus != Focus::Terminal
            || self.branch_menu.is_some()
            || self.search.is_some()
        {
            self.clear_completion();
            return;
        }

        let Some(pane_id) = self.workspace.focused_pane() else {
            self.clear_completion();
            return;
        };

        let (armed, is_fish) = {
            let Some(pane) = self.workspace.pane(pane_id) else {
                self.clear_completion();
                return;
            };
            let is_fish = self.shells.get(&pane.profile_id).is_some_and(|profile| {
                profile.short.eq_ignore_ascii_case("fish")
                    || profile.name.eq_ignore_ascii_case("fish")
            });
            (pane.suggestion_armed, is_fish)
        };

        // Most redraws (terminal output, hover, footer updates) do not need
        // to inspect the cursor line at all. Keep the expensive grid scan and
        // completion engine for frames where a suggestion is actually armed.
        if !armed && !self.completion_open {
            self.clear_completion();
            return;
        }
        if self.completion_open
            && self
                .completion_view
                .as_ref()
                .is_some_and(|view| view.pane != pane_id)
        {
            self.clear_completion();
            return;
        }

        let Some((input, command, cwd)) = self.workspace.pane(pane_id).and_then(|pane| {
            let input = pane.terminal.input_line()?;
            let prefix = complete::line::extract_command(&input)?;
            let cwd = pane.cwd.clone().unwrap_or_else(default_directory);
            Some((input, prefix.command, cwd))
        }) else {
            self.clear_completion();
            return;
        };

        if command.trim().is_empty() && !self.completion_open {
            self.clear_completion();
            return;
        }

        let options = complete::Options {
            history: config.completion_history,
            commands: config.completion_commands,
            paths: config.completion_paths,
            git: config.completion_git,
            is_fish,
        };

        // A redraw can be caused by mouse movement, output in another pane or
        // a footer update. If the command, cwd and options are unchanged, the
        // candidate list is still valid and only the cursor position needs to
        // be refreshed.
        if let Some(view) = &mut self.completion_view
            && view.pane == pane_id
            && view.line == command
            && view.cwd == cwd
            && view.options == options
        {
            view.row = input.row;
            view.col = input.col;
            view.right_limit = input.right_limit;
            return;
        }

        let completion = self.completion.completion(&command, &cwd, &options);
        if completion.candidates.is_empty() {
            self.clear_completion();
            return;
        }

        log::debug!(
            "completion: {:?} -> {} candidate(s)",
            command,
            completion.candidates.len()
        );
        self.completion_view = Some(CompletionView {
            pane: pane_id,
            row: input.row,
            col: input.col,
            line: command,
            cwd,
            options,
            candidates: completion.candidates,
            typed_line: completion.typed_line,
            typed_token: completion.typed_token,
            right_limit: input.right_limit,
        });
        self.completion_selected = 0;
    }

    fn ghost_candidate(&self, config: &Config) -> Option<&complete::Candidate> {
        if !config.completions || self.focus != Focus::Terminal || self.completion_open {
            return None;
        }
        let view = self.completion_view.as_ref()?;
        if self.workspace.focused_pane() != Some(view.pane) {
            return None;
        }
        let candidate = view.candidates.first()?;
        let typed = if candidate.kind == complete::Kind::History {
            view.typed_line
        } else {
            view.typed_token
        };
        (typed >= config.completion_min_chars).then_some(candidate)
    }

    fn prompt_shift(&self, pane: PaneId, row: usize) -> usize {
        self.prompt_trims
            .get(&pane)
            .and_then(|trims| trims.iter().find(|trim| trim.row == row))
            .map(|trim| trim.columns)
            .unwrap_or(0)
    }

    fn ghost_text(&self, config: &Config) -> Option<GhostText> {
        let view = self.completion_view.as_ref()?;
        let candidate = self.ghost_candidate(config)?;
        let shift = self.prompt_shift(view.pane, view.row);
        let col = view.col.saturating_sub(shift);
        let right_limit = view.right_limit.saturating_sub(shift);
        let free = right_limit.saturating_sub(col);
        if free < 3 {
            return None;
        }
        let mut text = candidate.append.clone();
        if text.chars().count() > free {
            text = text.chars().take(free).collect();
        }
        Some(GhostText {
            row: view.row,
            col,
            text,
            color: config.theme.sidebar_text_dim,
        })
    }

    fn accept_completion(&mut self, config: &Config, index: usize) -> bool {
        let Some(view) = self.completion_view.as_ref() else {
            return false;
        };
        let pane_id = view.pane;
        let expected_line = view.line.clone();
        if self.workspace.focused_pane() != Some(pane_id) {
            return false;
        }
        let Some(candidate) = view.candidates.get(index).cloned() else {
            return false;
        };
        let Some((command, _row, _col)) = self.workspace.pane(pane_id).and_then(|pane| {
            let input = pane.terminal.input_line()?;
            let prefix = complete::line::extract_command(&input)?;
            Some((prefix.command, input.row, input.col))
        }) else {
            self.clear_completion();
            return false;
        };

        if command != expected_line || candidate.append.is_empty() {
            log::debug!(
                "completion accept rejected: expected={:?} current={:?} append={:?}",
                expected_line,
                command,
                candidate.append
            );
            self.refresh_completion(config);
            return false;
        }

        log::debug!(
            "completion accept: {:?} + {:?}",
            expected_line,
            candidate.append
        );
        let Some(pane) = self.workspace.pane_mut(pane_id) else {
            return false;
        };
        pane.session.write(candidate.append.as_bytes());
        pane.suggestion_armed = true;

        self.completion_view = None;
        self.completion_open = false;
        self.completion_selected = 0;
        self.dirty_panes.insert(pane_id);
        self.window.request_redraw();
        true
    }

    fn toggle_completion(&mut self, config: &Config) {
        if self.completion_open {
            self.completion_open = false;
            self.completion_view = None;
            self.completion_selected = 0;
            self.window.request_redraw();
            return;
        }

        self.completion_open = true;
        self.completion_view = None;
        self.refresh_completion(config);
        if self
            .completion_view
            .as_ref()
            .is_none_or(|view| view.candidates.is_empty())
        {
            self.completion_open = false;
        }
        log::debug!(
            "completion popup: open={} candidates={} top={:?}",
            self.completion_open,
            self.completion_view
                .as_ref()
                .map(|view| view.candidates.len())
                .unwrap_or(0),
            self.completion_view
                .as_ref()
                .map(|view| view
                    .candidates
                    .iter()
                    .take(5)
                    .map(|candidate| candidate.label.as_str())
                    .collect::<Vec<_>>())
                .unwrap_or_default()
        );
        self.window.request_redraw();
    }

    fn handle_completion_key(&mut self, event: &winit::event::KeyEvent, config: &Config) -> bool {
        let ctrl = self.modifiers.control_key();
        let alt = self.modifiers.alt_key();
        let shift = self.modifiers.shift_key();
        let super_key = self.modifiers.super_key();

        if !config.completions {
            return false;
        }

        if ctrl && matches!(event.physical_key, PhysicalKey::Code(KeyCode::Space)) {
            self.toggle_completion(config);
            return true;
        }
        if alt
            && !ctrl
            && !super_key
            && matches!(event.physical_key, PhysicalKey::Code(KeyCode::Slash))
        {
            self.toggle_completion(config);
            return true;
        }
        if ctrl
            && !alt
            && !super_key
            && matches!(event.physical_key, PhysicalKey::Code(KeyCode::Period))
        {
            self.toggle_completion(config);
            return true;
        }

        if self.completion_open {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => {
                    self.completion_open = false;
                    self.completion_view = None;
                    self.completion_selected = 0;
                    self.window.request_redraw();
                    return true;
                }
                Key::Named(NamedKey::ArrowUp) => {
                    self.completion_selected = self.completion_selected.saturating_sub(1);
                    self.window.request_redraw();
                    return true;
                }
                Key::Named(NamedKey::ArrowDown) => {
                    if let Some(view) = &self.completion_view {
                        self.completion_selected = (self.completion_selected + 1)
                            .min(view.candidates.len().saturating_sub(1));
                    }
                    self.window.request_redraw();
                    return true;
                }
                Key::Named(NamedKey::Tab) => {
                    if !self.accept_completion(config, self.completion_selected) {
                        self.refresh_completion(config);
                    }
                    return true;
                }
                Key::Named(NamedKey::Enter) if !shift && !alt => {
                    if !self.accept_completion(config, self.completion_selected) {
                        self.refresh_completion(config);
                    }
                    return true;
                }
                Key::Named(NamedKey::ArrowRight) if !ctrl && !alt && !shift && !super_key => {
                    if !self.accept_completion(config, self.completion_selected) {
                        self.refresh_completion(config);
                    }
                    return true;
                }
                Key::Named(NamedKey::ArrowLeft)
                | Key::Named(NamedKey::Home)
                | Key::Named(NamedKey::End) => {
                    self.clear_completion();
                    self.window.request_redraw();
                    return false;
                }
                _ => {}
            }
            return false;
        }

        if !ctrl
            && !alt
            && !shift
            && !super_key
            && matches!(event.logical_key, Key::Named(NamedKey::ArrowRight))
            && self.ghost_candidate(config).is_some()
        {
            return self.accept_completion(config, 0);
        }

        false
    }

    fn capture_history(&mut self, pane_id: PaneId, config: &Config) {
        if !config.completions || !config.completion_history {
            return;
        }
        if self.workspace.pane(pane_id).is_some_and(|pane| {
            self.shells.get(&pane.profile_id).is_some_and(|profile| {
                profile.short.eq_ignore_ascii_case("fish")
                    || profile.name.eq_ignore_ascii_case("fish")
            })
        }) {
            return;
        }
        let Some(command) = self.workspace.pane(pane_id).and_then(|pane| {
            let input = pane.terminal.input_line()?;
            let prefix = complete::line::extract_command(&input)?;
            Some(prefix.command.trim().to_owned())
        }) else {
            return;
        };
        if command.is_empty() || command.ends_with('\\') {
            return;
        }
        self.completion.add_history(&command);
    }

    // ------------------------------------------------------------------
    // Keyboard
    // ------------------------------------------------------------------

    fn on_key(
        &mut self,
        event: winit::event::KeyEvent,
        event_loop: &ActiveEventLoop,
        config: &Config,
    ) {
        if event.state != ElementState::Pressed {
            return;
        }

        if self.editor_switch.is_some() {
            if !event.repeat {
                self.on_editor_switch_key(&event.logical_key, config);
            }
            return;
        }

        if self.file_prompt.is_some() {
            self.handle_file_prompt_key(&event, config);
            return;
        }

        if let Some(DragState::Pane(drag)) = self.drag {
            if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
                self.drag = None;
                self.pane_drag_target = None;
                self.topbar_hover = None;
                self.set_cursor(CursorIcon::Default);
                self.window.request_redraw();
                return;
            }
            if drag.active {
                return;
            }
        }

        if self.palette.is_some() {
            self.handle_palette_key(&event, event_loop, config);
            return;
        }

        if self.about_open && matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
            self.close_about();
            return;
        }

        if self.branch_menu.is_some() {
            self.on_branch_menu_key(&event);
            return;
        }

        if self.tab_menu.is_some() {
            self.handle_tab_menu_key(&event, config);
            return;
        }

        if self.file_menu.is_some() {
            self.handle_file_menu_key(&event, config);
            return;
        }

        if self.sidebar.profile_menu {
            self.on_profile_menu_key(&event, config);
            return;
        }

        if self.rename.is_some() {
            self.handle_rename_key(&event, config);
            return;
        }

        if self.search.is_some() && self.search_shortcut_pressed(&event) {
            self.close_search();
            return;
        }

        if self.search.is_some() && self.handle_search_key(&event) {
            return;
        }

        if self.focus == Focus::Diff && self.diff_view.is_some() {
            if self.handle_diff_key(&event, config) {
                return;
            }
            let _ = self.handle_shortcut(&event, event_loop, config);
            return;
        }

        if self.editor_find.open
            && self.editor_find.focused
            && self.editor.is_some()
            && self.diff_view.is_none()
            && self.handle_editor_find_key(&event, config)
        {
            return;
        }

        if self.focus == Focus::Editor && self.editor.is_some() {
            let before = self.editor_state();
            if self.handle_editor_key(&event, config) {
                self.after_editor_change(before);
                return;
            }
            // Whitelisted global shortcuts (new tab, split, sidebar, quit...).
            let _ = self.handle_shortcut(&event, event_loop, config);
            return;
        }

        if self.handle_shortcut(&event, event_loop, config) {
            return;
        }

        if matches!(event.logical_key, Key::Named(NamedKey::Enter))
            && let Some(pane_id) = self.workspace.focused_pane()
            && self.retry_failed_pane(pane_id, config)
        {
            return;
        }

        if self.handle_completion_key(&event, config) {
            return;
        }

        let Some(pane_id) = self.workspace.focused_pane() else {
            return;
        };
        let mode = self
            .workspace
            .pane(pane_id)
            .map(|pane| pane.terminal.mode())
            .unwrap_or_default();

        // Keep keys semantic until the shell has printed its first output and
        // enabled its cursor/paste modes. This also preserves ordering with
        // text already queued for the same pane.
        if !self.pane_accepts_direct_input(pane_id) {
            if self.workspace.contains_pane(pane_id) {
                self.queue_key_input(pane_id, event, self.modifiers, config.option_as_meta);
            }
            self.completion_view = None;
            self.completion_open = false;
            self.completion_selected = 0;
            return;
        }

        let enter = matches!(event.logical_key, Key::Named(NamedKey::Enter));
        let escape = matches!(event.logical_key, Key::Named(NamedKey::Escape));
        let ctrl_c = self.modifiers.control_key()
            && !self.modifiers.alt_key()
            && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyC));
        let ctrl_d = self.modifiers.control_key()
            && !self.modifiers.alt_key()
            && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyD));
        let disarm = enter || escape || ctrl_c || ctrl_d;
        let submit = enter && !self.modifiers.shift_key() && !self.modifiers.alt_key();

        if submit {
            self.capture_history(pane_id, config);
        }
        if disarm {
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                pane.suggestion_armed = false;
            }
            self.completion_view = None;
            self.completion_open = false;
            self.completion_selected = 0;
        }

        if let Key::Named(named) = &event.logical_key
            && matches!(named, NamedKey::PageUp | NamedKey::PageDown)
            && !mode.contains(TermMode::ALT_SCREEN)
            && let Some(pane) = self.workspace.pane_mut(pane_id)
        {
            let scroll = if matches!(named, NamedKey::PageUp) {
                Scroll::PageUp
            } else {
                Scroll::PageDown
            };
            pane.terminal.scroll(scroll);
            self.dirty_panes.insert(pane_id);
            self.invalidate_pane_frame(pane_id);
            self.window.request_redraw();
            return;
        }

        if let Some(bytes) = input::encode_key(&event, self.modifiers, mode, config.option_as_meta)
        {
            let mut scrolled_back = false;
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                if pane.terminal.display_offset() > 0 {
                    pane.terminal.scroll(Scroll::Bottom);
                    scrolled_back = true;
                }
                if !disarm {
                    pane.suggestion_armed = true;
                }
            }
            self.write_pane_input(pane_id, &bytes);
            if scrolled_back {
                self.dirty_panes.insert(pane_id);
                self.invalidate_pane_frame(pane_id);
                self.window.request_redraw();
            }
        }
    }

    fn on_branch_menu_key(&mut self, event: &winit::event::KeyEvent) {
        let Some(menu) = self.branch_menu.as_mut() else {
            return;
        };
        let count = menu.branches.len();

        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.branch_menu = None;
            }
            Key::Named(NamedKey::ArrowUp) => {
                menu.selected = menu.selected.saturating_sub(1);
            }
            Key::Named(NamedKey::ArrowDown) => {
                if count > 0 {
                    menu.selected = (menu.selected + 1).min(count - 1);
                }
            }
            Key::Named(NamedKey::Home) => menu.selected = 0,
            Key::Named(NamedKey::End) => menu.selected = count.saturating_sub(1),
            Key::Named(NamedKey::Enter) => {
                self.checkout_selected_branch();
            }
            _ => return,
        }

        self.window.request_redraw();
    }

    fn on_profile_menu_key(&mut self, event: &winit::event::KeyEvent, config: &Config) {
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.sidebar.profile_menu = false;
                self.sidebar.hovered_profile = None;
                self.relayout(config);
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.sidebar.profile_selected = self.sidebar.profile_selected.saturating_sub(1);
                self.window.request_redraw();
            }
            Key::Named(NamedKey::ArrowDown) => {
                if !self.shells.profiles.is_empty() {
                    self.sidebar.profile_selected =
                        (self.sidebar.profile_selected + 1).min(self.shells.profiles.len() - 1);
                }
                self.window.request_redraw();
            }
            Key::Named(NamedKey::Home) => {
                self.sidebar.profile_selected = 0;
                self.window.request_redraw();
            }
            Key::Named(NamedKey::End) => {
                self.sidebar.profile_selected = self.shells.profiles.len().saturating_sub(1);
                self.window.request_redraw();
            }
            Key::Named(NamedKey::Enter) => {
                self.select_profile(self.sidebar.profile_selected, config);
            }
            _ => {}
        }
    }

    fn open_palette(&mut self) {
        if self.palette.is_some() {
            self.close_palette(true);
            return;
        }
        self.close_about();
        self.close_search();
        self.branch_menu = None;
        self.tab_menu = None;
        self.clear_completion();
        self.palette = Some(PaletteState::commands());
        self.window.request_redraw();
    }

    fn open_theme_switcher(&mut self, config: &Config) {
        self.palette = Some(PaletteState::themes(config.theme_name.clone()));
        self.window.request_redraw();
    }

    fn close_palette(&mut self, revert_theme: bool) {
        let Some(palette) = self.palette.take() else {
            return;
        };
        if revert_theme && let PaletteMode::Themes { original_name } = palette.mode {
            let _ = self.proxy.send_event(UserEvent::SetTheme {
                name: original_name,
                persist: false,
            });
        }
        self.window.request_redraw();
    }

    fn palette_layout(&self, config: &Config) -> Option<palette::PaletteLayout> {
        let palette = self.palette.as_ref()?;
        let size = self.window.inner_size();
        let scale = self.renderer.scale_factor() as f32;
        let ui_font_size = self.renderer.physical(config.ui_font_size);
        Some(palette::compute_layout(
            palette,
            size.width.max(1) as f32,
            size.height.max(1) as f32,
            ui_font_size,
            scale,
        ))
    }

    fn preview_selected_theme(&self) {
        if let Some(palette) = &self.palette
            && let Some((id, _)) = palette.selected_theme()
        {
            let _ = self.proxy.send_event(UserEvent::SetTheme {
                name: id.to_owned(),
                persist: false,
            });
        }
    }

    fn execute_palette_selection(&mut self, event_loop: &ActiveEventLoop, config: &Config) {
        let Some(palette) = &self.palette else {
            return;
        };
        match &palette.mode {
            PaletteMode::Themes { .. } => {
                let selected = palette.selected_theme().map(|(id, _)| id.to_owned());
                self.palette = None;
                if let Some(name) = selected {
                    let _ = self.proxy.send_event(UserEvent::SetTheme {
                        name,
                        persist: true,
                    });
                }
                self.window.request_redraw();
            }
            PaletteMode::Commands => {
                let Some(command) = palette.selected_command() else {
                    return;
                };
                if command == PaletteCommand::SwitchTheme {
                    self.open_theme_switcher(config);
                    return;
                }
                self.palette = None;
                self.run_palette_command(command, event_loop, config);
                self.window.request_redraw();
            }
        }
    }

    fn run_palette_command(
        &mut self,
        command: PaletteCommand,
        event_loop: &ActiveEventLoop,
        config: &Config,
    ) {
        match command {
            PaletteCommand::SwitchTheme => self.open_theme_switcher(config),
            PaletteCommand::NewTerminal => self.new_terminal(config),
            PaletteCommand::ChooseShellProfile => self.toggle_profile_menu(config),
            PaletteCommand::SplitRight => self.split_focused(SplitDirection::Right, config),
            PaletteCommand::SplitDown => self.split_focused(SplitDirection::Down, config),
            PaletteCommand::TogglePaneZoom => self.toggle_focused_pane_zoom(config),
            PaletteCommand::ClosePane => self.close_focused_pane(event_loop, config),
            PaletteCommand::ToggleSidebar => self.toggle_sidebar(config),
            PaletteCommand::ToggleSidebarFiles => self.toggle_sidebar_mode(config),
            PaletteCommand::SearchScrollback => self.open_search(),
            PaletteCommand::JumpPreviousPrompt => self.jump_prev_prompt(),
            PaletteCommand::JumpNextPrompt => self.jump_next_prompt(),
            PaletteCommand::CopyLastCommandOutput => self.copy_last_command_output(),
            PaletteCommand::ClearTerminal => self.clear_focused(),
            PaletteCommand::RenameSession => {
                if let Some(tab) = self.workspace.active_tab_id() {
                    self.start_rename(tab, config);
                }
            }
            PaletteCommand::TogglePinSession => {
                if let Some(tab) = self.workspace.active_tab_id() {
                    self.toggle_tab_pinned(tab, config);
                }
            }
            PaletteCommand::OpenAgentIde => {
                self.refresh_cwds(config);
                let _ = self.proxy.send_event(UserEvent::OpenAgentIde {
                    cwd: self.focused_cwd(),
                });
            }
            PaletteCommand::OpenAgentCenter => {
                let _ = self.proxy.send_event(UserEvent::OpenAgentMode);
            }
            PaletteCommand::OpenAgentSubscriptions => {
                let _ = self.proxy.send_event(UserEvent::OpenAgentSubscriptions);
            }
            PaletteCommand::OpenGitManager => {
                self.refresh_cwds(config);
                let _ = self.proxy.send_event(UserEvent::OpenGitManager {
                    cwd: self.focused_cwd(),
                });
            }
            PaletteCommand::OpenCodeReview => {
                self.refresh_cwds(config);
                let _ = self.proxy.send_event(UserEvent::OpenCodeReview {
                    cwd: self.focused_cwd(),
                });
            }
            PaletteCommand::ToggleWorkingDiff => {
                if let Some(pane) = self.workspace.focused_pane() {
                    self.toggle_diff_view(pane, config);
                }
            }
            PaletteCommand::OpenExplorer => {
                self.refresh_cwds(config);
                menu::open_explorer(&self.focused_cwd());
            }
            PaletteCommand::OpenInVsCode => {
                self.refresh_cwds(config);
                menu::open_in_code(&self.focused_cwd());
            }
            PaletteCommand::FontZoomIn => {
                let _ = self
                    .proxy
                    .send_event(UserEvent::SetFontSize(config.font_size + 1.0));
            }
            PaletteCommand::FontZoomOut => {
                let _ = self
                    .proxy
                    .send_event(UserEvent::SetFontSize(config.font_size - 1.0));
            }
            PaletteCommand::FontZoomReset => {
                let _ = self
                    .proxy
                    .send_event(UserEvent::SetFontSize(Config::default().font_size));
            }
            PaletteCommand::OpenSettings => self.open_settings(config),
            PaletteCommand::CheckForUpdates => self.open_about_and_check_updates(),
            PaletteCommand::About => self.open_about(),
        }
    }

    fn palette_shortcut_pressed(&self, event: &winit::event::KeyEvent) -> bool {
        let PhysicalKey::Code(code) = event.physical_key else {
            return false;
        };
        let macos = cfg!(target_os = "macos");
        code == KeyCode::KeyP
            && self.modifiers.shift_key()
            && !self.modifiers.alt_key()
            && ((macos && self.modifiers.super_key() && !self.modifiers.control_key())
                || (!macos && self.modifiers.control_key() && !self.modifiers.super_key()))
    }

    fn handle_palette_key(
        &mut self,
        event: &winit::event::KeyEvent,
        event_loop: &ActiveEventLoop,
        config: &Config,
    ) {
        if self.palette_shortcut_pressed(event) {
            self.close_palette(true);
            return;
        }
        let max_visible = self
            .palette_layout(config)
            .map(|layout| layout.visible_rows)
            .unwrap_or(8);

        let command_mod = if cfg!(target_os = "macos") {
            self.modifiers.super_key() && !self.modifiers.control_key()
        } else {
            self.modifiers.control_key() && !self.modifiers.super_key()
        };
        if command_mod && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV)) {
            if let Some(text) = self.clipboard().and_then(|c| c.get_text().ok()) {
                let clean: String = text.chars().filter(|c| !c.is_control()).take(120).collect();
                if !clean.is_empty()
                    && let Some(palette) = &mut self.palette
                {
                    palette.query.push_str(&clean);
                    palette.selected = 0;
                    palette.scroll = 0;
                    palette.clamp_selection(max_visible);
                }
                self.preview_selected_theme();
                self.window.request_redraw();
            }
            return;
        }

        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.close_palette(true);
            }
            Key::Named(NamedKey::Enter) => {
                self.execute_palette_selection(event_loop, config);
            }
            Key::Named(NamedKey::ArrowUp) => {
                if let Some(palette) = &mut self.palette {
                    palette.move_selection(-1, max_visible);
                }
                self.preview_selected_theme();
                self.window.request_redraw();
            }
            Key::Named(NamedKey::ArrowDown) => {
                if let Some(palette) = &mut self.palette {
                    palette.move_selection(1, max_visible);
                }
                self.preview_selected_theme();
                self.window.request_redraw();
            }
            Key::Named(NamedKey::PageUp) => {
                if let Some(palette) = &mut self.palette {
                    palette.move_selection(-(max_visible as isize), max_visible);
                }
                self.preview_selected_theme();
                self.window.request_redraw();
            }
            Key::Named(NamedKey::PageDown) => {
                if let Some(palette) = &mut self.palette {
                    palette.move_selection(max_visible as isize, max_visible);
                }
                self.preview_selected_theme();
                self.window.request_redraw();
            }
            Key::Named(NamedKey::Backspace) => {
                let mut changed = false;
                if let Some(palette) = &mut self.palette {
                    if palette.query.pop().is_some() {
                        palette.selected = 0;
                        palette.scroll = 0;
                        palette.clamp_selection(max_visible);
                        changed = true;
                    } else if matches!(palette.mode, PaletteMode::Themes { .. }) {
                        // Backspace on empty theme filter steps back to Commands.
                        self.close_palette(true);
                        self.palette = Some(PaletteState::commands());
                        changed = true;
                    }
                }
                if changed {
                    self.preview_selected_theme();
                    self.window.request_redraw();
                }
            }
            _ => {
                if !command_mod && let Some(text) = &event.text {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty()
                        && let Some(palette) = &mut self.palette
                    {
                        let room = 120usize.saturating_sub(palette.query.chars().count());
                        if room > 0 {
                            palette.query.extend(clean.chars().take(room));
                            palette.selected = 0;
                            palette.scroll = 0;
                            palette.clamp_selection(max_visible);
                            self.preview_selected_theme();
                            self.window.request_redraw();
                        }
                    }
                }
            }
        }
    }

    fn handle_palette_click(
        &mut self,
        state: ElementState,
        button: MouseButton,
        x: f32,
        y: f32,
        event_loop: &ActiveEventLoop,
        config: &Config,
    ) -> bool {
        let Some(layout) = self.palette_layout(config) else {
            return false;
        };
        if !layout.rect.contains(x, y) {
            if state == ElementState::Pressed {
                self.close_palette(true);
            }
            return true;
        }
        if state == ElementState::Pressed && button == MouseButton::Left {
            let scroll = self.palette.as_ref().map(|p| p.scroll).unwrap_or(0);
            if let Some(index) = layout.row_at(scroll, x, y) {
                if let Some(palette) = &mut self.palette {
                    palette.selected = index;
                }
                self.execute_palette_selection(event_loop, config);
            }
        }
        true
    }

    fn handle_palette_wheel(&mut self, delta: MouseScrollDelta, config: &Config) -> bool {
        let Some(layout) = self.palette_layout(config) else {
            return false;
        };
        let rows = match delta {
            MouseScrollDelta::LineDelta(_, y) => -y.round() as isize,
            MouseScrollDelta::PixelDelta(position) => {
                -(position.y as f32 / layout.row_height.max(1.0)).round() as isize
            }
        };
        if rows != 0
            && let Some(palette) = &mut self.palette
        {
            let max_scroll = layout.total_rows.saturating_sub(layout.visible_rows);
            palette.scroll =
                (palette.scroll as isize + rows).clamp(0, max_scroll as isize) as usize;
            self.window.request_redraw();
        }
        true
    }

    fn open_search(&mut self) {
        if self.search.is_some() {
            self.close_search();
            return;
        }
        if self.focus != Focus::Terminal {
            return;
        }
        let Some(pane) = self.workspace.focused_pane() else {
            return;
        };
        self.clear_link_hover();
        self.search = Some(SearchState {
            pane,
            query: String::new(),
            options: SearchOptions::default(),
            compiled: None,
            regex_error: None,
            matches: Vec::new(),
            current: 0,
            dirty: false,
            refresh_at: Instant::now(),
        });
        self.window.request_redraw();
    }

    fn close_search(&mut self) {
        if self.search.take().is_some() {
            self.search_bar_hover = None;
            self.window.request_redraw();
        }
    }

    fn search_bar_layout(&self) -> Option<SearchBarLayout> {
        let search = self.search.as_ref()?;
        let layout = self.view.panes.iter().find(|pane| pane.id == search.pane)?;
        let scale = self.renderer.scale_factor() as f32;
        let bar_width = (496.0 * scale).min((layout.content.width - 16.0 * scale).max(1.0));
        let bar_height = (34.0 * scale).max(24.0);
        let rect = Rect::new(
            layout.content.right() - bar_width - 8.0 * scale,
            layout.content.y + 8.0 * scale,
            bar_width,
            bar_height,
        );
        let btn = (22.0 * scale)
            .round()
            .min((bar_height - 6.0 * scale).max(14.0));
        let opt_w = (24.0 * scale).round().max(btn);
        let gap = (2.0 * scale).round().max(1.0);
        let btn_y = rect.y + (rect.height - btn) * 0.5;
        let close = Rect::new(rect.right() - 6.0 * scale - btn, btn_y, btn, btn);
        let next = Rect::new(close.x - gap - btn, btn_y, btn, btn);
        let prev = Rect::new(next.x - gap - btn, btn_y, btn, btn);
        let regex = Rect::new(prev.x - gap * 2.0 - opt_w, btn_y, opt_w, btn);
        let whole_word = Rect::new(regex.x - gap - opt_w, btn_y, opt_w, btn);
        let case = Rect::new(whole_word.x - gap - opt_w, btn_y, opt_w, btn);
        Some(SearchBarLayout {
            rect,
            case,
            whole_word,
            regex,
            prev,
            next,
            close,
        })
    }

    fn recompile_search(&mut self) {
        let Some(search) = &mut self.search else {
            return;
        };
        match SearchQuery::compile(&search.query, search.options) {
            Ok(compiled) => {
                search.compiled = compiled;
                search.regex_error = None;
            }
            Err(error) => {
                search.compiled = None;
                search.regex_error = Some(error);
                search.matches.clear();
            }
        }
        search.current = 0;
        self.schedule_search_refresh();
    }

    fn toggle_search_case(&mut self) {
        if let Some(search) = &mut self.search {
            search.options.case_sensitive = !search.options.case_sensitive;
        }
        self.recompile_search();
    }

    fn toggle_search_whole_word(&mut self) {
        if let Some(search) = &mut self.search {
            search.options.whole_word = !search.options.whole_word;
        }
        self.recompile_search();
    }

    fn toggle_search_regex(&mut self) {
        if let Some(search) = &mut self.search {
            search.options.regex = !search.options.regex;
        }
        self.recompile_search();
    }

    fn jump_prev_prompt(&mut self) {
        if self.focus != Focus::Terminal {
            return;
        }
        let Some(pane_id) = self.workspace.focused_pane() else {
            return;
        };
        let moved = self
            .workspace
            .pane_mut(pane_id)
            .is_some_and(|pane| pane.terminal.jump_prev_prompt());
        if moved {
            self.dirty_panes.insert(pane_id);
            self.invalidate_pane_frame(pane_id);
            self.window.request_redraw();
        }
    }

    fn jump_next_prompt(&mut self) {
        if self.focus != Focus::Terminal {
            return;
        }
        let Some(pane_id) = self.workspace.focused_pane() else {
            return;
        };
        let moved = self
            .workspace
            .pane_mut(pane_id)
            .is_some_and(|pane| pane.terminal.jump_next_prompt());
        if moved {
            self.dirty_panes.insert(pane_id);
            self.invalidate_pane_frame(pane_id);
            self.window.request_redraw();
        }
    }

    fn copy_last_command_output(&mut self) {
        let Some(pane_id) = self.workspace.focused_pane() else {
            return;
        };
        let output = self
            .workspace
            .pane(pane_id)
            .and_then(|pane| pane.terminal.last_command_output());
        match output {
            Some(text) => {
                if let Some(clipboard) = self.clipboard()
                    && clipboard.set_text(text).is_ok()
                {
                    self.show_toast(
                        "Copied last command output",
                        ToastKind::Success,
                        Duration::from_secs(2),
                    );
                }
            }
            None => {
                self.show_toast(
                    "No command output to copy",
                    ToastKind::Info,
                    Duration::from_secs(2),
                );
            }
        }
        self.window.request_redraw();
    }

    fn search_bar_contains(&self, x: f32, y: f32) -> bool {
        self.search_bar_layout()
            .is_some_and(|bar| bar.rect.contains(x, y))
    }

    fn refresh_search(&mut self) {
        let Some(search) = &mut self.search else {
            return;
        };
        let mut matches = Vec::new();
        if let Some((pane, query)) = self
            .workspace
            .pane(search.pane)
            .zip(search.compiled.as_mut())
        {
            matches = pane.terminal.search_matches(query, 2000);
        }
        search.dirty = false;
        search.refresh_at = Instant::now() + LIVE_SEARCH_INTERVAL;
        search.current = search.current.min(matches.len().saturating_sub(1));
        search.matches = matches;
        self.scroll_to_search_match();
        self.window.request_redraw();
    }

    fn scroll_to_search_match(&mut self) {
        let Some((pane_id, point)) = self.search.as_ref().and_then(|search| {
            search
                .matches
                .get(search.current)
                .map(|matched| (search.pane, *matched.start()))
        }) else {
            return;
        };
        if let Some(pane) = self.workspace.pane_mut(pane_id)
            && pane.terminal.scroll_to_point(point)
        {
            self.dirty_panes.insert(pane_id);
            self.invalidate_pane_frame(pane_id);
        }
    }

    fn advance_search(&mut self, forward: bool) {
        if self.search.as_ref().is_some_and(|search| search.dirty) {
            self.refresh_search();
        }
        let Some(len) = self
            .search
            .as_ref()
            .map(|search| search.matches.len())
            .filter(|len| *len > 0)
        else {
            return;
        };
        if let Some(search) = &mut self.search {
            search.current = if forward {
                (search.current + 1) % len
            } else {
                (search.current + len - 1) % len
            };
        }
        self.scroll_to_search_match();
        self.window.request_redraw();
    }

    fn schedule_search_refresh(&mut self) {
        if let Some(search) = &mut self.search {
            search.dirty = true;
            search.refresh_at = Instant::now() + LIVE_SEARCH_INTERVAL;
        }
        self.window.request_redraw();
    }

    fn search_push(&mut self, text: &str) {
        let Some(search) = &mut self.search else {
            return;
        };
        let remaining = 256usize.saturating_sub(search.query.chars().count());
        let text: String = text
            .chars()
            .filter(|character| !character.is_control())
            .take(remaining)
            .collect();
        if text.is_empty() {
            return;
        }
        search.query.push_str(&text);
        self.recompile_search();
    }

    fn handle_search_key(&mut self, event: &winit::event::KeyEvent) -> bool {
        if self.search.is_none() {
            return false;
        }
        let macos = cfg!(target_os = "macos");
        let ctrl = self.modifiers.control_key();
        let alt = self.modifiers.alt_key();
        let super_key = self.modifiers.super_key();
        let cmd = if macos {
            super_key && !ctrl
        } else {
            ctrl && !super_key
        };
        if let PhysicalKey::Code(code) = event.physical_key {
            if cmd && !alt && code == KeyCode::KeyV {
                if let Some(clip) = self.clipboard().and_then(|c| c.get_text().ok()) {
                    self.search_push(&clip);
                }
                return true;
            }
            let option_mod = if macos {
                super_key && alt && !ctrl
            } else {
                alt && !ctrl && !super_key
            };
            if option_mod {
                match code {
                    KeyCode::KeyC => {
                        self.toggle_search_case();
                        return true;
                    }
                    KeyCode::KeyW => {
                        self.toggle_search_whole_word();
                        return true;
                    }
                    KeyCode::KeyR => {
                        self.toggle_search_regex();
                        return true;
                    }
                    _ => {}
                }
            }
        }
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                self.close_search();
                true
            }
            Key::Named(NamedKey::Backspace) => {
                if let Some(search) = &mut self.search {
                    search.query.pop();
                }
                self.recompile_search();
                true
            }
            Key::Named(NamedKey::Enter) => {
                self.advance_search(!self.modifiers.shift_key());
                true
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.advance_search(false);
                true
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.advance_search(true);
                true
            }
            _ => {
                if !(cmd || (ctrl && !alt))
                    && let Some(text) = &event.text
                    && !text.is_empty()
                {
                    self.search_push(text);
                }
                true
            }
        }
    }

    fn search_shortcut_pressed(&self, event: &winit::event::KeyEvent) -> bool {
        let PhysicalKey::Code(code) = event.physical_key else {
            return false;
        };
        if cfg!(target_os = "macos") {
            self.modifiers.super_key()
                && self.modifiers.shift_key()
                && !self.modifiers.control_key()
                && !self.modifiers.alt_key()
                && code == KeyCode::KeyF
        } else {
            self.modifiers.control_key()
                && self.modifiers.shift_key()
                && !self.modifiers.alt_key()
                && !self.modifiers.super_key()
                && code == KeyCode::KeyF
        }
    }

    fn handle_shortcut(
        &mut self,
        event: &winit::event::KeyEvent,
        event_loop: &ActiveEventLoop,
        config: &Config,
    ) -> bool {
        let macos = cfg!(target_os = "macos");
        let ctrl = self.modifiers.control_key();
        let shift = self.modifiers.shift_key();
        let alt = self.modifiers.alt_key();
        let super_key = self.modifiers.super_key();

        let PhysicalKey::Code(code) = event.physical_key else {
            return false;
        };

        // F2 renames the active sidebar session.
        if code == KeyCode::F2
            && !ctrl
            && !shift
            && !alt
            && !super_key
            && let Some(tab) = self.workspace.active_tab_id()
        {
            self.start_rename(tab, config);
            return true;
        }

        // Ctrl+Tab switches sidebar terminals on every platform.
        if ctrl && code == KeyCode::Tab {
            self.next_terminal(if shift { -1 } else { 1 }, config);
            return true;
        }

        // Terminal zoom: Ctrl/Cmd plus, minus and zero.
        let zoom_mod = if macos {
            super_key && !ctrl && !alt
        } else {
            ctrl && !alt
        };
        if zoom_mod {
            let size = match code {
                KeyCode::Equal | KeyCode::NumpadAdd => Some(config.font_size + 1.0),
                KeyCode::Minus | KeyCode::NumpadSubtract => Some(config.font_size - 1.0),
                KeyCode::Digit0 | KeyCode::Numpad0 => Some(Config::default().font_size),
                _ => None,
            };
            if let Some(size) = size {
                let _ = self.proxy.send_event(UserEvent::SetFontSize(size));
                return true;
            }
        }

        // Windows/Linux copy and paste shortcuts used by most terminals.
        if !alt && ctrl && !shift && code == KeyCode::Insert {
            self.copy();
            return true;
        }
        if !alt && !ctrl && shift && code == KeyCode::Insert {
            self.paste();
            return true;
        }

        if self.search_shortcut_pressed(event) {
            self.open_search();
            return true;
        }
        // Linux/Windows pane focus: Ctrl+Alt+Arrow.
        if !macos
            && ctrl
            && alt
            && !shift
            && let Some(direction) = arrow_direction(code)
        {
            self.focus_direction(direction);
            return true;
        }

        // Command Palette: Cmd+Shift+P on macOS and Ctrl+Shift+P on Linux/Windows.
        if self.palette_shortcut_pressed(event) {
            self.open_palette();
            return true;
        }

        // Settings: Cmd+, on macOS and Ctrl+, on Linux/Windows.
        if code == KeyCode::Comma
            && !shift
            && !alt
            && ((macos && super_key && !ctrl) || (!macos && ctrl && !super_key))
        {
            self.open_settings(config);
            return true;
        }

        let app_mod = if macos {
            super_key && !ctrl
        } else {
            ctrl && shift
        };
        if !app_mod {
            return false;
        }

        match code {
            KeyCode::KeyO if shift => {
                self.refresh_cwds(config);
                menu::open_explorer(&self.focused_cwd());
                true
            }
            KeyCode::KeyR if shift => {
                self.refresh_cwds(config);
                let _ = self.proxy.send_event(UserEvent::OpenCodeReview {
                    cwd: self.focused_cwd(),
                });
                true
            }
            KeyCode::KeyM if shift => {
                self.refresh_cwds(config);
                let _ = self.proxy.send_event(UserEvent::OpenGitManager {
                    cwd: self.focused_cwd(),
                });
                true
            }
            KeyCode::ArrowLeft if shift && !alt => {
                self.split_focused(SplitDirection::Left, config);
                true
            }
            KeyCode::ArrowRight if shift && !alt => {
                self.split_focused(SplitDirection::Right, config);
                true
            }
            KeyCode::ArrowUp if shift && !alt => {
                self.split_focused(SplitDirection::Up, config);
                true
            }
            KeyCode::ArrowDown if shift && !alt => {
                self.split_focused(SplitDirection::Down, config);
                true
            }
            // Legacy split aliases kept by habit: Cmd/Ctrl+Shift+D splits
            // right and Cmd/Ctrl+Shift+S splits down. AMD Adrenalin may
            // capture the Ctrl variants on Windows.
            KeyCode::KeyD if shift => {
                self.split_focused(SplitDirection::Right, config);
                true
            }
            KeyCode::KeyS if shift => {
                self.split_focused(SplitDirection::Down, config);
                true
            }
            KeyCode::KeyC => {
                self.copy();
                true
            }
            KeyCode::KeyV => {
                self.paste();
                true
            }
            KeyCode::KeyK => {
                self.clear_focused();
                true
            }
            KeyCode::KeyT => {
                self.new_terminal(config);
                true
            }
            KeyCode::Enter if shift => {
                self.toggle_focused_pane_zoom(config);
                true
            }
            KeyCode::KeyN if shift => {
                self.toggle_profile_menu(config);
                true
            }
            KeyCode::KeyW => {
                if macos && shift {
                    if let Some(tab) = self.workspace.active_tab_id() {
                        self.close_tab(tab, event_loop, config);
                    }
                } else {
                    self.close_focused_pane(event_loop, config);
                }
                true
            }
            // `Cmd+Shift+X` / `Ctrl+Shift+X` closes the whole session. On
            // macOS `Cmd+Shift+W` remains as an alias. `X` does not collide
            // with Cmd+Shift+Q (system log out) or with AMD Adrenalin.
            KeyCode::KeyX if shift => {
                if let Some(tab) = self.workspace.active_tab_id() {
                    self.close_tab(tab, event_loop, config);
                }
                true
            }
            KeyCode::KeyE if shift => {
                self.toggle_sidebar_mode(config);
                true
            }
            // AMD Adrenalin captures `Ctrl+Shift+E` on Windows to start/stop
            // recording, so `Ctrl+Shift+H` is the reliable alternative there.
            // macOS uses the same alias with its app modifier: `Cmd+Shift+H`.
            KeyCode::KeyH if shift => {
                self.toggle_sidebar_mode(config);
                true
            }
            KeyCode::KeyB => {
                self.toggle_sidebar(config);
                true
            }
            KeyCode::KeyA if shift => {
                let _ = self.proxy.send_event(UserEvent::OpenAgentMode);
                true
            }
            KeyCode::KeyI if shift => {
                let _ = self.proxy.send_event(UserEvent::OpenAgentIde {
                    cwd: self.focused_cwd(),
                });
                true
            }
            KeyCode::Backquote => {
                if self.workspace.cycle_pane(true) {
                    self.relayout(config);
                }
                true
            }
            KeyCode::BracketLeft => {
                if !macos || shift {
                    self.next_terminal(-1, config);
                    true
                } else {
                    false
                }
            }
            KeyCode::BracketRight => {
                if !macos || shift {
                    self.next_terminal(1, config);
                    true
                } else {
                    false
                }
            }
            KeyCode::Digit1
            | KeyCode::Digit2
            | KeyCode::Digit3
            | KeyCode::Digit4
            | KeyCode::Digit5
            | KeyCode::Digit6
            | KeyCode::Digit7
            | KeyCode::Digit8
            | KeyCode::Digit9 => {
                if let Some(index) = digit_index(code) {
                    self.select_tab_index(index, config);
                }
                true
            }
            KeyCode::ArrowLeft if macos && alt => {
                self.focus_direction(FocusDirection::Left);
                true
            }
            KeyCode::ArrowRight if macos && alt => {
                self.focus_direction(FocusDirection::Right);
                true
            }
            KeyCode::ArrowUp if macos && alt => {
                self.focus_direction(FocusDirection::Up);
                true
            }
            KeyCode::ArrowDown if macos && alt => {
                self.focus_direction(FocusDirection::Down);
                true
            }
            // Readline/Emacs style navigation.
            KeyCode::ArrowLeft if macos && !alt => {
                self.write_focused(b"\x01");
                true
            }
            KeyCode::ArrowRight if macos && !alt => {
                self.write_focused(b"\x05");
                true
            }
            KeyCode::Backspace if macos && !alt => {
                self.write_focused(b"\x15");
                true
            }
            KeyCode::ArrowUp if macos && !shift && !alt => {
                self.jump_prev_prompt();
                true
            }
            KeyCode::ArrowDown if macos && !shift && !alt => {
                self.jump_next_prompt();
                true
            }
            KeyCode::PageUp if !macos && !alt => {
                self.jump_prev_prompt();
                true
            }
            KeyCode::PageDown if !macos && !alt => {
                self.jump_next_prompt();
                true
            }
            KeyCode::KeyL if shift && !alt => {
                self.copy_last_command_output();
                true
            }
            KeyCode::KeyQ if macos => {
                self.request_close(event_loop, config);
                true
            }
            _ => false,
        }
    }

    fn write_focused(&mut self, bytes: &[u8]) {
        if let Some(pane_id) = self.workspace.focused_pane() {
            self.write_pane_input(pane_id, bytes);
        }
    }

    // ------------------------------------------------------------------
    // Mouse
    // ------------------------------------------------------------------

    fn on_cursor_moved(&mut self, position: PhysicalPosition<f64>, config: &Config) {
        self.cursor_position = position;

        if self.palette.is_some() {
            let x = position.x as f32;
            let y = position.y as f32;
            let hovered = self.palette_layout(config).and_then(|layout| {
                let scroll = self.palette.as_ref().map(|p| p.scroll).unwrap_or(0);
                layout.row_at(scroll, x, y)
            });
            let changed = self
                .palette
                .as_ref()
                .is_some_and(|palette| palette.hovered != hovered);
            if let Some(palette) = &mut self.palette {
                palette.hovered = hovered;
            }
            if changed {
                self.window.request_redraw();
            }
            self.set_cursor(if hovered.is_some() {
                CursorIcon::Pointer
            } else {
                CursorIcon::Default
            });
            return;
        }

        if self.editor_switch.is_some() {
            let hovered = self.editor_switch_choice_at(position.x as f32, position.y as f32);
            let changed = self
                .editor_switch
                .as_ref()
                .is_some_and(|pending| pending.hovered != hovered);
            if let Some(pending) = &mut self.editor_switch {
                pending.hovered = hovered;
            }
            if changed {
                self.window.request_redraw();
            }
            self.set_cursor(if hovered.is_some() {
                CursorIcon::Pointer
            } else {
                CursorIcon::Default
            });
            return;
        }

        if self.manual_resize.is_some() {
            self.update_manual_resize(position);
            return;
        }

        if let Some(mut drag) = self.sidebar_drag {
            let threshold = 4.0 * self.renderer.scale_factor() as f32;
            if (position.y as f32 - drag.start_y).abs() > threshold {
                drag.active = true;
            }
            if drag.active {
                drag.target = self
                    .workspace
                    .clamp_tab_target(drag.tab, self.sidebar_insertion_index(position.y as f32));
                self.window.request_redraw();
            }
            self.sidebar_drag = Some(drag);
            return;
        }

        if let Some(drag) = self.drag {
            match drag {
                DragState::Split(split_id) => {
                    let Some((direction, area, gap)) = self
                        .view
                        .dividers
                        .iter()
                        .find(|divider| divider.split_id == split_id)
                        .map(|divider| {
                            let gap = match divider.direction {
                                SplitDirection::Left | SplitDirection::Right => divider.line.width,
                                SplitDirection::Up | SplitDirection::Down => divider.line.height,
                            };
                            (divider.direction, divider.area, gap)
                        })
                    else {
                        self.drag = None;
                        return;
                    };

                    let ratio = match direction {
                        SplitDirection::Left | SplitDirection::Right => {
                            let usable = (area.width - gap).max(1.0);
                            ((position.x as f32 - area.x) / usable).clamp(0.1, 0.9)
                        }
                        SplitDirection::Up | SplitDirection::Down => {
                            let usable = (area.height - gap).max(1.0);
                            ((position.y as f32 - area.y) / usable).clamp(0.1, 0.9)
                        }
                    };

                    if self.workspace.set_split_ratio(split_id, ratio) {
                        self.relayout(config);
                    }
                }
                DragState::Editor => {
                    if let Some(layout) = self.view.editor {
                        let ratio = ((layout.split_area.right() - position.x as f32)
                            / layout.split_area.width)
                            .clamp(0.2, 0.75);
                        self.editor_ratio = ratio;
                        self.relayout(config);
                    }
                }
                DragState::EditorSelection => {
                    self.extend_editor_selection_from_point(position);
                    self.set_cursor(CursorIcon::Text);
                }
                DragState::Sidebar => {
                    let scale = (self.renderer.scale_factor() as f32).max(0.5);
                    let window_width = self.window.inner_size().width as f32;
                    let width_logical = sidebar::clamp_width_logical(
                        position.x as f32 / scale,
                        window_width,
                        scale,
                    );
                    if (width_logical - self.sidebar_width).abs() > f32::EPSILON {
                        self.sidebar_width = width_logical;
                        self.relayout(config);
                    }
                    self.set_cursor(CursorIcon::ColResize);
                }
                DragState::Pane(mut pane_drag) => {
                    let threshold = 4.0 * self.renderer.scale_factor();
                    let dx = position.x - pane_drag.start_cursor.x;
                    let dy = position.y - pane_drag.start_cursor.y;
                    if !pane_drag.active && (dx * dx + dy * dy).sqrt() > threshold {
                        pane_drag.active = true;
                        self.topbar_hover = None;
                        self.last_topbar_click = None;
                        self.selecting = None;
                        self.clear_link_hover();
                        self.window.request_redraw();
                    }
                    if pane_drag.active {
                        let target = self.pane_drag_target_at(pane_drag, position);
                        if target != self.pane_drag_target {
                            self.pane_drag_target = target;
                            self.window.request_redraw();
                        }
                        self.set_cursor(CursorIcon::Grabbing);
                    }
                    self.drag = Some(DragState::Pane(pane_drag));
                }
                DragState::PaneScroll(pane_id) => {
                    self.scroll_pane_to_track_y(pane_id, position.y as f32);
                }
            }
            return;
        }

        if let Some(pane_id) = self.selecting {
            if let Some((point, side)) = self.point_for_pane(pane_id, position)
                && let Some(pane) = self.workspace.pane_mut(pane_id)
            {
                pane.terminal.update_selection(point, side);
                self.dirty_panes.insert(pane_id);
                self.invalidate_pane_frame(pane_id);
                self.window.request_redraw();
            }
            return;
        }

        self.report_mouse_motion(position);

        if self.tab_menu.is_some()
            && let Some(layout) = self.tab_menu_layout(config)
        {
            let x = position.x as f32;
            let y = position.y as f32;
            if let Some(selected) = layout.rows.iter().position(|row| row.contains(x, y))
                && let Some(menu) = self.tab_menu.as_mut()
                && menu.selected != selected
            {
                menu.selected = selected;
                self.window.request_redraw();
            }
        }

        if self.file_menu.is_some()
            && let Some(layout) = self.file_menu_layout(config)
        {
            let x = position.x as f32;
            let y = position.y as f32;
            if let Some(selected) = layout.rows.iter().position(|row| row.contains(x, y))
                && let Some(menu) = self.file_menu.as_mut()
                && menu.selected != selected
            {
                menu.selected = selected;
                self.window.request_redraw();
            }
        }

        self.update_hovered_link(position);

        let mut hovered_tab = None;
        let mut hovered_pane = None;
        let mut hovered_file = None;
        let mut hovered_profile = None;
        let mut sidebar_header_hover = None;
        if self.view.sidebar.rect.width > 0.0 {
            match sidebar::hit_test(&self.view.sidebar, position.x as f32, position.y as f32) {
                Some(SidebarHit::ToggleSidebar) => {
                    sidebar_header_hover = Some(SidebarHeaderButton::Collapse);
                }
                Some(SidebarHit::ToggleMode) => {
                    sidebar_header_hover = Some(SidebarHeaderButton::Mode);
                }
                Some(SidebarHit::NewTerminal) | Some(SidebarHit::RefreshFiles) => {
                    sidebar_header_hover = Some(SidebarHeaderButton::New);
                }
                Some(SidebarHit::ToggleProfiles) => {
                    sidebar_header_hover = Some(SidebarHeaderButton::Profiles);
                }
                Some(SidebarHit::Select(tab))
                | Some(SidebarHit::Close(tab))
                | Some(SidebarHit::ToggleWorkspace(tab)) => {
                    hovered_tab = Some(tab);
                }
                Some(SidebarHit::SelectPane(_, pane)) | Some(SidebarHit::ClosePane(pane)) => {
                    hovered_pane = Some(pane);
                }
                Some(SidebarHit::File(row)) => hovered_file = Some(row),
                Some(SidebarHit::Profile(index)) => hovered_profile = Some(index),
                _ => {}
            }
        }

        if hovered_tab != self.sidebar.hovered
            || hovered_pane != self.sidebar.hovered_pane
            || hovered_file != self.sidebar.hovered_file
            || hovered_profile != self.sidebar.hovered_profile
            || sidebar_header_hover != self.sidebar_header_hover
        {
            self.sidebar.hovered = hovered_tab;
            self.sidebar.hovered_pane = hovered_pane;
            self.sidebar.hovered_file = hovered_file;
            self.sidebar.hovered_profile = hovered_profile;
            self.sidebar_header_hover = sidebar_header_hover;
            self.window.request_redraw();
        }

        if self.branch_menu.is_some() {
            self.window.request_redraw();
        }

        let x = position.x as f32;
        let y = position.y as f32;
        let title_hover = self.view.title_bar.button_at(x, y);
        if title_hover != self.title_hover {
            self.title_hover = title_hover;
            self.window.request_redraw();
        }
        let about_hover = if self.about_open {
            self.about_action_at(x, y).filter(|action| match action {
                AboutAction::Github => true,
                AboutAction::Update => self.update_state.is_clickable(),
            })
        } else {
            None
        };
        if about_hover != self.about_hover {
            self.about_hover = about_hover;
            self.window.request_redraw();
        }

        let topbar_hover = self
            .topbar_at(x, y)
            .map(|(pane, topbar)| (pane, topbar.button_at(x, y)));
        if topbar_hover != self.topbar_hover {
            self.topbar_hover = topbar_hover;
            self.window.request_redraw();
        }

        let sidebar_divider_hovered = self.sidebar_divider_at(x, y);
        if sidebar_divider_hovered != self.sidebar_divider_hovered {
            self.sidebar_divider_hovered = sidebar_divider_hovered;
            self.window.request_redraw();
        }

        let hovered_divider = self.divider_at(x, y);
        if hovered_divider != self.hovered_divider {
            self.hovered_divider = hovered_divider;
            self.window.request_redraw();
        }

        let search_bar_hover = self.search_bar_layout().and_then(|bar| bar.button_at(x, y));
        if search_bar_hover != self.search_bar_hover {
            self.search_bar_hover = search_bar_hover;
            self.window.request_redraw();
        }

        let scroll_bottom_hover = self.pane_scroll_hits.iter().find_map(|(pane, hit)| {
            hit.jump_chip
                .is_some_and(|rect| rect.contains(x, y))
                .then_some(*pane)
        });
        if scroll_bottom_hover != self.scroll_bottom_hover {
            self.scroll_bottom_hover = scroll_bottom_hover;
            self.window.request_redraw();
        }

        let footer_hover = self.footer_hits.iter().find_map(|(pane, hits)| {
            if hits.branch.is_some_and(|rect| rect.contains(x, y)) {
                Some((*pane, FooterPart::Branch))
            } else if hits.changes.is_some_and(|rect| rect.contains(x, y)) {
                Some((*pane, FooterPart::Changes))
            } else if hits.agent.is_some_and(|rect| rect.contains(x, y)) {
                Some((*pane, FooterPart::Agent))
            } else if hits.cwd.is_some_and(|rect| rect.contains(x, y)) {
                Some((*pane, FooterPart::Cwd))
            } else {
                None
            }
        });
        if footer_hover != self.footer_hover {
            self.footer_hover = footer_hover;
            self.window.request_redraw();
        }

        let hovered_divider_cursor = hovered_divider.and_then(|split_id| {
            self.view
                .dividers
                .iter()
                .find(|divider| divider.split_id == split_id)
                .map(|divider| match divider.direction {
                    SplitDirection::Left | SplitDirection::Right => CursorIcon::ColResize,
                    SplitDirection::Up | SplitDirection::Down => CursorIcon::RowResize,
                })
        });

        let cursor = if let Some((_, button)) = self.topbar_hover {
            if button.is_some() {
                CursorIcon::Pointer
            } else {
                CursorIcon::Grab
            }
        } else if let Some(direction) = self.resize_direction_at(x, y) {
            cursor_for_resize(direction)
        } else if let Some(divider_cursor) = hovered_divider_cursor {
            divider_cursor
        } else if sidebar_divider_hovered || self.editor_divider_at(x, y) {
            CursorIcon::ColResize
        } else if self
            .view
            .editor
            .is_some_and(|panel| self.diff_view.is_none() && panel.text.contains(x, y))
        {
            CursorIcon::Text
        } else if self.title_hover.is_some()
            || self.about_hover.is_some()
            || self.hovered_link.is_some()
            || self.footer_hover.is_some()
            || self.scroll_bottom_hover.is_some()
            || self.search_bar_hover.is_some()
            || self.sidebar_header_hover.is_some()
        {
            CursorIcon::Pointer
        } else {
            CursorIcon::Default
        };
        self.set_cursor(cursor);
    }

    fn on_mouse_input(
        &mut self,
        state: ElementState,
        button: MouseButton,
        event_loop: &ActiveEventLoop,
        config: &Config,
    ) {
        let x = self.cursor_position.x as f32;
        let y = self.cursor_position.y as f32;

        if self.handle_mouse_grab(state, button, x, y) {
            return;
        }
        if state == ElementState::Released
            && button == MouseButton::Left
            && let Some(pane_id) = self.selecting.take()
        {
            if let Some(pane) = self.workspace.pane_mut(pane_id)
                && pane.terminal.selection_to_string().is_none()
            {
                pane.terminal.clear_selection();
                self.dirty_panes.insert(pane_id);
                self.invalidate_pane_frame(pane_id);
            }
            self.window.request_redraw();
            return;
        }
        if self.editor_switch.is_some() {
            if state == ElementState::Pressed
                && button == MouseButton::Left
                && let Some(choice) = self.editor_switch_choice_at(x, y)
            {
                self.resolve_editor_switch(choice, config);
            }
            return;
        }

        if state == ElementState::Pressed {
            self.topbar_pressed = false;
        }

        if state == ElementState::Released
            && button == MouseButton::Left
            && self.manual_resize.take().is_some()
        {
            return;
        }

        if state == ElementState::Released && matches!(self.drag, Some(DragState::Pane(_))) {
            self.finish_pane_drag(config);
            return;
        }

        if state == ElementState::Released
            && let Some(drag) = self.drag.take()
        {
            if matches!(drag, DragState::Sidebar) {
                self.save_session(config, false);
            }
            self.window.request_redraw();
            return;
        }

        if state == ElementState::Released && self.topbar_pressed {
            self.topbar_pressed = false;
            return;
        }

        if state == ElementState::Released
            && button == MouseButton::Left
            && let Some(drag) = self.sidebar_drag.take()
        {
            if drag.active && self.workspace.move_tab(drag.tab, drag.target) {
                self.save_session(config, false);
                self.relayout(config);
            }
            return;
        }

        if self.file_prompt.is_some() && self.handle_file_prompt_click(state, button, x, y, config)
        {
            return;
        }

        if self.palette.is_some()
            && self.handle_palette_click(state, button, x, y, event_loop, config)
        {
            return;
        }

        if self.tab_menu.is_some() && self.handle_tab_menu_click(state, button, x, y, config) {
            return;
        }

        if self.file_menu.is_some() && self.handle_file_menu_click(state, button, x, y, config) {
            return;
        }

        if self.about_open && self.handle_about_click(state, button, x, y) {
            return;
        }

        if state == ElementState::Pressed && button == MouseButton::Left && self.rename.is_some() {
            self.commit_rename(config);
        }

        if self.branch_menu.is_some() && self.handle_branch_menu_click(state, button, x, y, config)
        {
            return;
        }

        if state == ElementState::Pressed
            && button == MouseButton::Left
            && let Some(direction) = self.resize_direction_at(x, y)
        {
            if self.window.drag_resize_window(direction).is_err() {
                self.begin_manual_resize(direction, self.cursor_position);
            }
            return;
        }

        if state == ElementState::Pressed
            && button == MouseButton::Left
            && self.view.title_bar.rect.contains(x, y)
            && self.on_title_bar_press(x, y, event_loop, config)
        {
            return;
        }

        if state == ElementState::Pressed
            && button == MouseButton::Right
            && self.view.title_bar.rect.contains(x, y)
        {
            self.close_about();
            self.tab_menu = None;
            self.file_menu = None;
            return;
        }

        if state == ElementState::Pressed
            && button == MouseButton::Right
            && self.view.sidebar.rect.width > 0.0
        {
            if let Some(SidebarHit::File(row)) = sidebar::hit_test(&self.view.sidebar, x, y) {
                self.open_file_menu(row, x, y);
                return;
            }
            let tab = match sidebar::hit_test(&self.view.sidebar, x, y) {
                Some(SidebarHit::Select(tab))
                | Some(SidebarHit::Close(tab))
                | Some(SidebarHit::ToggleWorkspace(tab)) => Some(tab),
                Some(SidebarHit::SelectPane(tab, _)) => Some(tab),
                Some(SidebarHit::ClosePane(pane)) => self
                    .workspace
                    .tabs
                    .iter()
                    .find(|tab| tab.layout.contains(pane))
                    .map(|tab| tab.id),
                _ => None,
            };
            if let Some(tab) = tab {
                self.file_menu = None;
                self.open_tab_menu(tab, x, y, config);
                return;
            }
            if self.view.sidebar.rect.contains(x, y) {
                self.close_tab_menu();
                self.close_file_menu();
                return;
            }
        }

        if state == ElementState::Pressed
            && button == MouseButton::Left
            && self.sidebar.profile_menu
            && !self.view.sidebar.rect.contains(x, y)
        {
            self.sidebar.profile_menu = false;
            self.sidebar.hovered_profile = None;
            self.relayout(config);
            return;
        }

        if state == ElementState::Pressed
            && button != MouseButton::Left
            && self.topbar_at(x, y).is_some()
        {
            self.topbar_pressed = true;
            return;
        }

        if state == ElementState::Pressed
            && button == MouseButton::Left
            && let Some((pane_id, topbar)) = self.topbar_at(x, y)
        {
            self.topbar_pressed = true;
            if let Some(button) = topbar.button_at(x, y) {
                self.last_topbar_click = None;
                self.topbar_hover = None;
                match button {
                    TopbarButton::Close => self.close_pane(pane_id, event_loop, config),
                    TopbarButton::Maximize => {
                        let _ = self.workspace.focus_pane(pane_id);
                        self.toggle_pane_zoom(pane_id, config);
                    }
                }
                return;
            }

            self.close_search();
            self.clear_link_hover();
            self.clear_completion();
            self.branch_menu = None;
            self.selecting = None;
            self.last_click = None;
            self.focus = Focus::Terminal;
            if self.workspace.focus_pane(pane_id) {
                self.sync_explorer_to_focused();
                self.update_window_title();
            }

            let now = Instant::now();
            let double_click = self.last_topbar_click.is_some_and(|(time, last)| {
                last == pane_id && now.duration_since(time) < Duration::from_millis(400)
            });
            self.last_topbar_click = Some((now, pane_id));
            if double_click {
                self.last_topbar_click = None;
                self.toggle_pane_zoom(pane_id, config);
            } else if let Some(source_tab) = self.workspace.active_tab_id() {
                self.drag = Some(DragState::Pane(PaneDrag {
                    pane: pane_id,
                    source_tab,
                    start_cursor: self.cursor_position,
                    active: false,
                }));
                self.pane_drag_target = None;
                self.set_cursor(CursorIcon::Grab);
                self.window.request_redraw();
            }
            return;
        }

        if state == ElementState::Pressed && button == MouseButton::Left {
            if self.completion_open {
                self.clear_completion();
                self.window.request_redraw();
            }

            if self.sidebar.profile_menu && !self.view.sidebar.rect.contains(x, y) {
                self.sidebar.profile_menu = false;
                self.sidebar.hovered_profile = None;
                self.relayout(config);
                return;
            }

            if self.sidebar_divider_at(x, y) {
                self.drag = Some(DragState::Sidebar);
                self.set_cursor(CursorIcon::ColResize);
                self.window.request_redraw();
                return;
            }

            if self.view.sidebar.rect.width > 0.0 {
                if let Some(hit) = sidebar::hit_test(&self.view.sidebar, x, y) {
                    match hit {
                        SidebarHit::ToggleSidebar => self.toggle_sidebar(config),
                        SidebarHit::ToggleMode => self.toggle_sidebar_mode(config),
                        SidebarHit::ToggleProfiles => self.toggle_profile_menu(config),
                        SidebarHit::NewTerminal => self.new_terminal(config),
                        SidebarHit::RefreshFiles => self.refresh_files(config),
                        SidebarHit::ExplorerUp => self.explorer_go_up(config),
                        SidebarHit::ToggleWorkspace(tab) => {
                            self.toggle_workspace(tab, config);
                        }
                        SidebarHit::Select(tab) => {
                            let now = Instant::now();
                            let double_click =
                                self.last_sidebar_click.is_some_and(|(time, last_tab)| {
                                    last_tab == tab
                                        && now.duration_since(time) < Duration::from_millis(400)
                                });
                            self.last_sidebar_click = Some((now, tab));
                            if double_click {
                                self.start_rename(tab, config);
                                return;
                            }
                            self.sidebar_drag = Some(SidebarDrag {
                                tab,
                                start_y: y,
                                active: false,
                                target: self
                                    .workspace
                                    .tabs
                                    .iter()
                                    .position(|item| item.id == tab)
                                    .unwrap_or(0),
                            });
                            self.select_tab(tab, config);
                        }
                        SidebarHit::SelectPane(tab, pane) => {
                            self.select_pane(tab, pane, config);
                        }
                        SidebarHit::Close(tab) => self.close_tab(tab, event_loop, config),
                        SidebarHit::ClosePane(pane) => {
                            self.close_pane(pane, event_loop, config);
                        }
                        SidebarHit::File(row) => self.activate_file_row(row, config),
                        SidebarHit::Profile(index) => self.select_profile(index, config),
                    }
                    return;
                }
                if self.view.sidebar.rect.contains(x, y) {
                    return;
                }
            }

            if self.editor_divider_at(x, y) {
                self.drag = Some(DragState::Editor);
                return;
            }

            if let Some(split_id) = self.divider_at(x, y) {
                self.drag = Some(DragState::Split(split_id));
                return;
            }
        }

        if self.drag.is_some() {
            if state == ElementState::Released {
                self.drag = None;
                self.window.request_redraw();
            }
            return;
        }

        if let Some(panel) = self.view.editor
            && panel.panel.contains(x, y)
        {
            self.close_search();
            self.clear_link_hover();
            if state == ElementState::Pressed && button == MouseButton::Left {
                if panel.close.contains(x, y) {
                    if self.diff_view.is_some() {
                        self.close_diff_view(config);
                    } else {
                        self.close_editor(config);
                    }
                } else if self.diff_view.is_some() {
                    self.focus = Focus::Diff;
                    if let Some(index) = self.diff_file_at(x, y) {
                        let pending = self.diff_view.as_ref().and_then(|diff| diff.pending_revert);
                        if pending == Some(index) {
                            self.revert_diff_file(index);
                        } else if let Some(diff) = self.diff_view.as_mut() {
                            diff.pending_revert = Some(index);
                            diff.status = None;
                        }
                    } else if let Some(diff) = self.diff_view.as_mut() {
                        diff.pending_revert = None;
                    }
                    self.diff_frame_cache = None;
                } else if let Some(fb) = panel.find_bar
                    && fb.bar.contains(x, y)
                {
                    self.focus = Focus::Editor;
                    if fb.toggle_replace.contains(x, y) {
                        self.editor_find.replace_open = !self.editor_find.replace_open;
                        if !self.editor_find.replace_open {
                            self.editor_find.focus_field = EditorFindField::Find;
                        }
                        self.relayout(config);
                    } else if fb.close_btn.contains(x, y) {
                        self.close_editor_find(config);
                    } else if fb.case_btn.contains(x, y) {
                        self.editor_find.case_sensitive = !self.editor_find.case_sensitive;
                        self.recompute_editor_find(true);
                    } else if fb.prev_btn.contains(x, y) {
                        self.step_editor_find(false);
                    } else if fb.next_btn.contains(x, y) {
                        self.step_editor_find(true);
                    } else if fb.replace_btn.width > 1.0 && fb.replace_btn.contains(x, y) {
                        self.replace_current_editor_match();
                    } else if fb.replace_all_btn.width > 1.0 && fb.replace_all_btn.contains(x, y) {
                        self.replace_all_editor_matches();
                    } else if fb.find_input.contains(x, y) {
                        self.editor_find.focused = true;
                        self.editor_find.focus_field = EditorFindField::Find;
                    } else if fb.replace_input.width > 1.0 && fb.replace_input.contains(x, y) {
                        self.editor_find.focused = true;
                        self.editor_find.focus_field = EditorFindField::Replace;
                    }
                } else {
                    self.editor_find.focused = false;
                    self.focus = Focus::Editor;
                    self.handle_editor_press(self.cursor_position);
                }
                self.window.request_redraw();
            }
            return;
        }

        if self.search.is_some() && state == ElementState::Pressed && button == MouseButton::Left {
            if let Some(bar) = self.search_bar_layout()
                && bar.rect.contains(x, y)
            {
                match bar.button_at(x, y) {
                    Some(SearchBarButton::Case) => self.toggle_search_case(),
                    Some(SearchBarButton::WholeWord) => self.toggle_search_whole_word(),
                    Some(SearchBarButton::Regex) => self.toggle_search_regex(),
                    Some(SearchBarButton::Prev) => self.advance_search(false),
                    Some(SearchBarButton::Next) => self.advance_search(true),
                    Some(SearchBarButton::Close) => self.close_search(),
                    None => {}
                }
                return;
            }
            self.close_search();
        }

        if state == ElementState::Pressed && button == MouseButton::Left {
            if let Some((pane_id, _)) = self
                .pane_scroll_hits
                .iter()
                .find(|(_, hit)| hit.jump_chip.is_some_and(|rect| rect.contains(x, y)))
            {
                let pane_id = *pane_id;
                if let Some(pane) = self.workspace.pane_mut(pane_id) {
                    pane.terminal.scroll(Scroll::Bottom);
                }
                self.dirty_panes.insert(pane_id);
                self.invalidate_pane_frame(pane_id);
                self.window.request_redraw();
                return;
            }
            if let Some((pane_id, _)) = self
                .pane_scroll_hits
                .iter()
                .find(|(_, hit)| hit.track.contains(x, y))
            {
                let pane_id = *pane_id;
                self.focus = Focus::Terminal;
                self.workspace.focus_pane(pane_id);
                self.drag = Some(DragState::PaneScroll(pane_id));
                self.scroll_pane_to_track_y(pane_id, y);
                return;
            }
        }

        let Some(pane_id) = self.pane_at(x, y) else {
            return;
        };

        let link_modifier = self.link_modifier_active();

        if state == ElementState::Pressed
            && button == MouseButton::Left
            && link_modifier
            && self.search.is_none()
            && let Some((point, _)) = self.point_for_pane(pane_id, self.cursor_position)
            && let Some((link, _)) = self.link_in_pane(pane_id, point, true)
        {
            self.focus = Focus::Terminal;
            self.workspace.focus_pane(pane_id);
            self.sync_explorer_to_focused();
            self.update_window_title();
            self.window.request_redraw();
            match link {
                TerminalLink::Url(uri) => {
                    menu::open_url(&uri);
                }
                TerminalLink::File { path, line, col } => {
                    self.open_file_at(path, line, col, config);
                }
            }
            return;
        }

        if state == ElementState::Pressed {
            self.focus = Focus::Terminal;
            self.last_topbar_click = None;
            self.workspace.focus_pane(pane_id);
            self.sync_explorer_to_focused();
            self.update_window_title();
            self.window.request_redraw();
        }

        if let Some(hits) = self.footer_hits.get(&pane_id).copied() {
            if hits.branch.is_some_and(|rect| rect.contains(x, y)) {
                if state == ElementState::Pressed && button == MouseButton::Left {
                    self.toggle_branch_menu(pane_id);
                }
                return;
            }
            if hits.changes.is_some_and(|rect| rect.contains(x, y)) {
                if state == ElementState::Pressed && button == MouseButton::Left {
                    self.toggle_diff_view(pane_id, config);
                }
                return;
            }
            if hits.agent.is_some_and(|rect| rect.contains(x, y)) {
                if state == ElementState::Pressed && button == MouseButton::Left {
                    let _ = self.proxy.send_event(UserEvent::OpenAgentMode);
                }
                return;
            }
            if hits.cwd.is_some_and(|rect| rect.contains(x, y)) {
                if state == ElementState::Pressed && button == MouseButton::Left {
                    self.refresh_cwds(config);
                    self.sidebar.visible = true;
                    self.sidebar.mode = SidebarMode::Files;
                    self.sidebar.scroll = 0.0;
                    self.explorer_pinned = false;
                    self.explorer.prepare_root(self.focused_cwd());
                    self.request_explorer_scan();
                    self.relayout(config);
                }
                return;
            }
        }

        if self
            .view
            .panes
            .iter()
            .find(|pane| pane.id == pane_id)
            .is_some_and(|pane| pane_footer_band(pane, self.renderer.cell_metrics()).contains(x, y))
        {
            return;
        }

        let mouse_mode = self
            .workspace
            .pane(pane_id)
            .map(|pane| pane.terminal.mode())
            .unwrap_or_default();

        if mouse_mode.intersects(TermMode::MOUSE_MODE) && !self.modifiers.shift_key() {
            if state == ElementState::Pressed
                && let Some(cell) = self.cell_in_pane(pane_id, x, y)
                && self.send_mouse_report(pane_id, cell, input::MouseReport::Press(button))
            {
                self.mouse_cell = Some((pane_id, cell.0, cell.1));
                self.mouse_grab = Some(MouseGrab {
                    pane: pane_id,
                    buttons: vec![button],
                    cell,
                });
            }
            return;
        }

        if button != MouseButton::Left || state != ElementState::Pressed {
            return;
        }

        let Some((point, side)) = self.point_for_pane(pane_id, self.cursor_position) else {
            return;
        };

        let now = Instant::now();
        let double_click = self
            .last_click
            .is_some_and(|(time, last_point, last_pane)| {
                last_pane == pane_id
                    && now.duration_since(time) < Duration::from_millis(400)
                    && last_point == point
            });

        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            if double_click {
                pane.terminal.start_word_selection(point, side);
            } else {
                pane.terminal.start_selection(point, side);
            }
        }

        self.last_click = Some((now, point, pane_id));
        self.selecting = Some(pane_id);
        self.clear_link_hover();
        self.dirty_panes.insert(pane_id);
        self.invalidate_pane_frame(pane_id);
        self.window.request_redraw();
    }

    fn on_mouse_wheel(&mut self, delta: MouseScrollDelta, config: &Config) {
        if self.palette.is_some() {
            self.handle_palette_wheel(delta, config);
            return;
        }
        if self.editor_switch.is_some() {
            return;
        }
        let x = self.cursor_position.x as f32;
        let y = self.cursor_position.y as f32;

        if matches!(self.drag, Some(DragState::Pane(_))) || self.topbar_at(x, y).is_some() {
            return;
        }

        if self.branch_menu.is_some() && self.handle_branch_menu_wheel(delta, config) {
            return;
        }

        if self.view.sidebar.rect.width > 0.0 && self.view.sidebar.rect.contains(x, y) {
            let item_height = self.view.sidebar.item_height.max(1.0);
            let lines = match delta {
                MouseScrollDelta::LineDelta(_, y) => y,
                MouseScrollDelta::PixelDelta(position) => position.y as f32 / item_height,
            };
            if lines != 0.0 {
                self.sidebar.scroll = (self.sidebar.scroll - lines * item_height)
                    .clamp(0.0, self.view.sidebar.max_scroll);
                self.relayout(config);
            }
            return;
        }

        if let Some(layout) = self.view.editor
            && layout.panel.contains(x, y)
        {
            let metrics = self.renderer.cell_metrics();
            let (rows_delta, cols_delta) = match delta {
                MouseScrollDelta::LineDelta(x, y) => {
                    if self.modifiers.shift_key() && x == 0.0 {
                        (0.0, y * 4.0)
                    } else {
                        (y * 3.0, x * 4.0)
                    }
                }
                MouseScrollDelta::PixelDelta(position) => {
                    if self.modifiers.shift_key() && position.x == 0.0 {
                        (0.0, position.y as f32 / metrics.width)
                    } else {
                        (
                            position.y as f32 / metrics.height,
                            position.x as f32 / metrics.width,
                        )
                    }
                }
            };
            if self.diff_view.is_some() {
                if self.modifiers.shift_key() {
                    self.scroll_diff(0.0, cols_delta);
                } else {
                    self.scroll_diff(rows_delta, cols_delta);
                }
                return;
            }
            let visible_rows = (layout.text.height / metrics.height).floor().max(1.0) as usize;
            let visible_cols = (layout.text.width / metrics.width).floor().max(1.0) as usize;
            self.editor_scroll_accum_y += rows_delta;
            self.editor_scroll_accum_x += cols_delta;
            let row_steps = self.editor_scroll_accum_y.trunc() as i32;
            let col_steps = self.editor_scroll_accum_x.trunc() as i32;
            self.editor_scroll_accum_y -= row_steps as f32;
            self.editor_scroll_accum_x -= col_steps as f32;

            if row_steps == 0 && col_steps == 0 {
                return;
            }

            let mut scroll_row_delta = 0i32;
            let mut scroll_col_changed = false;
            if let Some(editor) = &mut self.editor {
                if row_steps != 0 {
                    let old_row = editor.scroll_row;
                    let max_scroll = editor.lines.len().saturating_sub(visible_rows) as i32;
                    editor.scroll_row =
                        (editor.scroll_row as i32 - row_steps).clamp(0, max_scroll) as usize;
                    scroll_row_delta = editor.scroll_row as i32 - old_row as i32;
                }
                if col_steps != 0 {
                    let old_col = editor.scroll_col;
                    let max_line = editor
                        .lines
                        .iter()
                        .skip(editor.scroll_row)
                        .take(visible_rows)
                        .map(|line| Editor::line_visual_len(line))
                        .max()
                        .unwrap_or(0);
                    let max_col = max_line.saturating_sub(visible_cols / 2) as i32;
                    editor.scroll_col =
                        (editor.scroll_col as i32 - col_steps).clamp(0, max_col) as usize;
                    scroll_col_changed = editor.scroll_col != old_col;
                }
            }
            if scroll_col_changed {
                self.mark_editor_changed(true, None);
                self.window.request_redraw();
            } else if scroll_row_delta != 0 {
                self.mark_editor_scrolled(scroll_row_delta);
                self.window.request_redraw();
            }
            return;
        }

        let Some(pane_id) = self.pane_at(x, y) else {
            return;
        };
        if self.workspace.pane(pane_id).is_none() {
            return;
        }

        if self
            .view
            .panes
            .iter()
            .find(|pane| pane.id == pane_id)
            .is_some_and(|pane| pane_footer_band(pane, self.renderer.cell_metrics()).contains(x, y))
        {
            return;
        }

        let metrics = self.renderer.cell_metrics();
        let (rows, wheel_notches) = match delta {
            MouseScrollDelta::LineDelta(_, y) => (y * 3.0, y),
            MouseScrollDelta::PixelDelta(position) => {
                let rows = position.y as f32 / metrics.height;
                (rows, rows)
            }
        };
        if rows == 0.0 {
            return;
        }

        let mode = self
            .workspace
            .pane(pane_id)
            .map(|pane| pane.terminal.mode())
            .unwrap_or_default();

        self.clear_link_hover();

        if mode.intersects(TermMode::MOUSE_MODE) && !self.modifiers.shift_key() {
            if let Some(cell) = self.cell_in_pane(pane_id, x, y) {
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
                let sequence: &[u8] = if wheel_notches > 0.0 {
                    b"\x1b[A"
                } else {
                    b"\x1b[B"
                };
                let count = (wheel_notches.abs().ceil() as usize).min(5);
                if let Some(pane) = self.workspace.pane_mut(pane_id) {
                    for _ in 0..count {
                        pane.session.write(sequence);
                    }
                }
            }
            return;
        }

        let accumulator = self.scroll_accumulators.entry(pane_id).or_insert(0.0);
        *accumulator += rows;
        let whole_rows = accumulator.trunc();
        if whole_rows != 0.0 {
            *accumulator -= whole_rows;
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                pane.terminal.scroll(Scroll::Delta(whole_rows as i32));
                self.dirty_panes.insert(pane_id);
                self.invalidate_pane_frame(pane_id);
                self.window.request_redraw();
            }
        }
    }

    fn scroll_pane_to_track_y(&mut self, pane_id: PaneId, y: f32) {
        let Some(hit) = self.pane_scroll_hits.get(&pane_id).copied() else {
            return;
        };
        if hit.history == 0 || hit.track.height <= 1.0 {
            return;
        }
        let frac = ((y - hit.track.y) / hit.track.height).clamp(0.0, 1.0);
        let target = ((1.0 - frac) * hit.history as f32).round() as usize;
        if let Some(pane) = self.workspace.pane_mut(pane_id)
            && pane.terminal.scroll_to_offset(target)
        {
            self.dirty_panes.insert(pane_id);
            self.invalidate_pane_frame(pane_id);
            self.window.request_redraw();
        }
    }

    fn send_mouse_report(
        &self,
        pane_id: PaneId,
        cell: (usize, usize),
        report: input::MouseReport,
    ) -> bool {
        let Some(pane) = self.workspace.pane(pane_id) else {
            return false;
        };
        let mode = pane.terminal.mode();
        mode.intersects(TermMode::MOUSE_MODE)
            && input::encode_mouse(report, cell.0, cell.1, self.modifiers, mode)
                .is_some_and(|bytes| pane.session.try_write(&bytes))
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
                if let Some(cell) = self.cell_in_pane(grab.pane, x, y)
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
                    let cell = self.cell_in_pane(grab.pane, x, y).unwrap_or(grab.cell);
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
        if self.modifiers.shift_key() || !self.window_focused {
            self.mouse_cell = None;
            return;
        }
        let x = position.x as f32;
        let y = position.y as f32;
        let pane_id = self.mouse_grab.as_ref().map(|grab| grab.pane).or_else(|| {
            self.pane_at(x, y).filter(|_| {
                !self.search_bar_contains(x, y) && !self.about_open && self.tab_menu.is_none()
            })
        });
        let Some((pane, column, row)) = pane_id.and_then(|id| {
            let (column, row) = self.cell_in_pane(id, x, y)?;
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
        if self.workspace.pane(pane).is_some_and(|pane| {
            let mode = pane.terminal.mode();
            mode.contains(TermMode::MOUSE_MOTION)
                || (button.is_some() && mode.contains(TermMode::MOUSE_DRAG))
        }) {
            self.send_mouse_report(pane, (column, row), input::MouseReport::Motion(button));
        }
    }

    fn divider_at(&self, x: f32, y: f32) -> Option<u64> {
        let threshold = (4.0 * self.renderer.scale_factor() as f32).max(2.0);

        self.view
            .dividers
            .iter()
            .find(|divider| match divider.direction {
                SplitDirection::Left | SplitDirection::Right => {
                    x >= divider.line.x - threshold
                        && x <= divider.line.right() + threshold
                        && y >= divider.area.y
                        && y <= divider.area.bottom()
                }
                SplitDirection::Up | SplitDirection::Down => {
                    y >= divider.line.y - threshold
                        && y <= divider.line.bottom() + threshold
                        && x >= divider.area.x
                        && x <= divider.area.right()
                }
            })
            .map(|divider| divider.split_id)
    }

    fn sidebar_divider_at(&self, x: f32, y: f32) -> bool {
        if !self.sidebar.visible || self.view.sidebar.collapsed {
            return false;
        }
        let rect = self.view.sidebar.rect;
        if rect.width <= 0.0 {
            return false;
        }
        let threshold = (4.0 * self.renderer.scale_factor() as f32).max(2.0);
        let border = rect.right();

        x >= border - threshold && x <= border + threshold && y >= rect.y && y <= rect.bottom()
    }

    fn editor_divider_at(&self, x: f32, y: f32) -> bool {
        let Some(layout) = self.view.editor else {
            return false;
        };
        let threshold = (4.0 * self.renderer.scale_factor() as f32).max(2.0);
        let divider = layout.divider;

        x >= divider.x - threshold
            && x <= divider.right() + threshold
            && y >= divider.y
            && y <= divider.bottom()
    }

    fn pane_at(&self, x: f32, y: f32) -> Option<PaneId> {
        self.view
            .panes
            .iter()
            .find(|pane| pane.outer.contains(x, y))
            .map(|pane| pane.id)
    }

    fn show_maximize_button(&self) -> bool {
        self.workspace
            .active_tab()
            .is_some_and(|tab| tab.zoomed.is_some() || tab.layout.leaf_count() > 1)
    }

    fn pane_topbar_layout(&self, pane: &PaneLayout) -> TopbarLayout {
        topbar_layout(
            pane.topbar,
            self.renderer.scale_factor() as f32,
            self.show_maximize_button(),
        )
    }

    fn topbar_at(&self, x: f32, y: f32) -> Option<(PaneId, TopbarLayout)> {
        self.view.panes.iter().find_map(|pane| {
            let topbar = self.pane_topbar_layout(pane);
            topbar.bar.contains(x, y).then_some((pane.id, topbar))
        })
    }

    fn sidebar_insertion_index(&self, y: f32) -> usize {
        let mut target = 0;
        for row in &self.view.sidebar.rows {
            if let SidebarRow::Workspace(item) = row
                && y > item.rect.y + item.rect.height * 0.5
            {
                target += 1;
            }
        }
        target
    }

    fn link_modifier_active(&self) -> bool {
        if cfg!(target_os = "macos") {
            self.modifiers.super_key() && !self.modifiers.control_key()
        } else {
            self.modifiers.control_key() && !self.modifiers.super_key()
        }
    }

    fn pane_cwd_and_wsl_distro(&self, pane_id: PaneId) -> (PathBuf, Option<String>) {
        let Some(pane) = self.workspace.pane(pane_id) else {
            return (default_directory(), None);
        };
        let cwd = pane.cwd.clone().unwrap_or_else(default_directory);
        let distro = self
            .shells
            .get(&pane.profile_id)
            .and_then(|profile| profile.wsl_distro_name())
            .map(ToOwned::to_owned);
        (cwd, distro)
    }

    fn link_in_pane(
        &mut self,
        pane_id: PaneId,
        point: Point,
        detect_files: bool,
    ) -> Option<(TerminalLink, std::ops::RangeInclusive<Point>)> {
        let (cwd, distro) = self.pane_cwd_and_wsl_distro(pane_id);
        let pane = self.workspace.pane(pane_id)?;
        pane.terminal.link_at_with_context(
            point,
            Some(&cwd),
            distro.as_deref(),
            detect_files,
            Some(&mut self.link_stat_cache),
        )
    }

    fn update_hovered_link(&mut self, position: PhysicalPosition<f64>) {
        let mut hovered = None;
        let x = position.x as f32;
        let y = position.y as f32;
        let detect_files = self.link_modifier_active();
        if self.search.is_none()
            && !self.search_bar_contains(x, y)
            && let Some(pane_id) = self.pane_at(x, y)
            && let Some((point, _)) = self.point_for_pane(pane_id, position)
            && let Some((link, range)) = self.link_in_pane(pane_id, point, detect_files)
        {
            hovered = Some(LinkHover {
                pane: pane_id,
                link,
                range,
            });
        }

        if self.hovered_link != hovered {
            self.hovered_link = hovered;
            self.window.request_redraw();
        }
    }

    fn set_cursor(&mut self, cursor: CursorIcon) {
        if self.cursor_icon != cursor {
            self.cursor_icon = cursor;
            self.window.set_cursor(cursor);
        }
    }

    fn clear_link_hover(&mut self) {
        if self.hovered_link.take().is_some() {
            self.set_cursor(CursorIcon::Default);
            self.window.request_redraw();
        }
    }

    fn point_for_pane(
        &self,
        pane_id: PaneId,
        position: PhysicalPosition<f64>,
    ) -> Option<(Point, Side)> {
        let pane_layout = self.view.panes.iter().find(|pane| pane.id == pane_id)?;
        let pane = self.workspace.pane(pane_id)?;
        let metrics = self.renderer.cell_metrics();
        let x = position.x as f32 - pane_layout.content.x;
        let y = position.y as f32 - pane_layout.content.y;

        if x < 0.0 || y < 0.0 {
            return None;
        }

        let column = (x / metrics.width).floor() as usize;
        let row = (y / metrics.height).floor() as usize;
        if column >= pane.grid.cols || row >= pane.grid.lines {
            return None;
        }

        let shift = self.prompt_shift(pane_id, row);
        let actual_column = (column + shift).min(pane.grid.cols - 1);
        let offset = x - column as f32 * metrics.width;
        let side = if offset < metrics.width / 2.0 {
            Side::Left
        } else {
            Side::Right
        };
        let line = row as i32 - pane.terminal.display_offset() as i32;

        Some((Point::new(Line(line), Column(actual_column)), side))
    }

    fn cell_in_pane(&self, pane_id: PaneId, x: f32, y: f32) -> Option<(usize, usize)> {
        let pane_layout = self.view.panes.iter().find(|pane| pane.id == pane_id)?;
        let pane = self.workspace.pane(pane_id)?;
        let metrics = self.renderer.cell_metrics();
        let local_x = x - pane_layout.content.x;
        let local_y = y - pane_layout.content.y;

        if local_x < 0.0 || local_y < 0.0 {
            return None;
        }

        let column = (local_x / metrics.width).floor() as usize;
        let row = (local_y / metrics.height).floor() as usize;
        if column >= pane.grid.cols || row >= pane.grid.lines {
            return None;
        }

        Some((
            (column + self.prompt_shift(pane_id, row)).min(pane.grid.cols - 1),
            row,
        ))
    }

    // ------------------------------------------------------------------
    // PTY / terminal events
    // ------------------------------------------------------------------

    fn drain_pty_output(&mut self, event_loop: &ActiveEventLoop, config: &Config) {
        // Each ready pane has a bounded batch. Yield to input, resize, and
        // redraw events even when many panes produce continuous output.
        let mut relayout = false;
        let mut bytes = std::mem::take(&mut self.pty_output_scratch);
        for _ in 0..4 {
            let Some(pane) = self.ready_ptys.pop_front() else {
                break;
            };
            if let Some(finished) = self
                .workspace
                .pane(pane)
                .and_then(|pane| pane.session.take_output(&mut bytes))
            {
                if !bytes.is_empty() {
                    relayout |= self.on_pty_data(pane, &bytes, true);
                }
                if finished {
                    self.close_pane(pane, event_loop, config);
                }
            }
        }
        bytes.clear();
        if bytes.capacity() > 64 * 1024 {
            bytes.shrink_to(64 * 1024);
        }
        self.pty_output_scratch = bytes;
        if relayout {
            self.relayout(config);
        }
    }

    fn sync_terminal_focus(&mut self) {
        if self
            .ime_preedit
            .as_ref()
            .is_some_and(|preedit| Some(preedit.target) != self.ime_target())
        {
            self.clear_ime_preedit();
        }
        let next = if self.window_focused
            && self.focus == Focus::Terminal
            && self.palette.is_none()
            && self.search.is_none()
            && self.rename.is_none()
            && self.editor_switch.is_none()
            && !self.about_open
        {
            self.focused_pane()
                .filter(|pane| pane.terminal.mode().contains(TermMode::FOCUS_IN_OUT))
                .map(|pane| pane.id)
        } else {
            None
        };
        if self.focus_reported == next {
            return;
        }
        if let Some(pane) = self.focus_reported.and_then(|id| self.workspace.pane(id))
            && pane.terminal.mode().contains(TermMode::FOCUS_IN_OUT)
            && !pane.session.try_write(b"\x1b[O")
        {
            // Retry the transition on the next tick instead of losing it.
            return;
        }
        self.focus_reported = None;
        if let Some(pane) = next.and_then(|id| self.workspace.pane(id))
            && (!pane.is_startup_handshake_ready() || !pane.session.try_write(b"\x1b[I"))
        {
            return;
        }
        self.focus_reported = next;
    }

    fn ime_target(&self) -> Option<ImeTarget> {
        if let Some(prompt) = &self.file_prompt {
            return (!matches!(prompt.kind, FilePromptKind::ConfirmDelete { .. }))
                .then_some(ImeTarget::FilePrompt);
        }
        if self.palette.is_some()
            || self.editor_switch.is_some()
            || self.rename.is_some()
            || self.about_open
        {
            return None;
        }
        if let Some(search) = &self.search {
            return Some(ImeTarget::Search(search.pane));
        }
        if self.editor_find.open && self.editor_find.focused && self.editor.is_some() {
            return Some(ImeTarget::EditorFind);
        }
        match self.focus {
            Focus::Editor => Some(ImeTarget::Editor),
            Focus::Terminal => self.workspace.focused_pane().map(ImeTarget::Terminal),
            Focus::Diff => None,
        }
    }

    fn clear_ime_preedit(&mut self) {
        if self.ime_preedit.take().is_some() {
            self.window.request_redraw();
        }
    }

    /// Consume output that is still buffered in the PTYs when the window is
    /// closing. The bounded loop keeps a process that keeps producing output
    /// from blocking shutdown forever.
    fn flush_pending_output(&mut self) {
        let mut bytes = std::mem::take(&mut self.pty_output_scratch);
        let panes: Vec<PaneId> = self
            .workspace
            .tabs
            .iter()
            .flat_map(|tab| tab.panes.keys().copied())
            .collect();
        for pane in panes {
            for _ in 0..8 {
                let Some(_finished) = self
                    .workspace
                    .pane(pane)
                    .and_then(|pane| pane.session.take_output(&mut bytes))
                else {
                    break;
                };
                if bytes.is_empty() {
                    break;
                }
                self.on_pty_data(pane, &bytes, false);
            }
        }
        bytes.clear();
        if bytes.capacity() > 64 * 1024 {
            bytes.shrink_to(64 * 1024);
        }
        self.pty_output_scratch = bytes;
    }

    fn is_focused(&self) -> bool {
        self.window_focused
    }

    fn request_attention(&self, urgency: NotifyUrgency) {
        let attention = match urgency {
            NotifyUrgency::Critical => UserAttentionType::Critical,
            NotifyUrgency::Normal => UserAttentionType::Informational,
        };
        self.window.request_user_attention(Some(attention));
    }

    fn clear_attention(&self) {
        self.window.request_user_attention(None);
    }

    fn take_os_notifications(&mut self) -> Vec<NotificationEvent> {
        std::mem::take(&mut self.pending_os_notifications)
    }

    fn pane_notification_body(&self, pane_id: PaneId) -> String {
        if let Some(pane) = self.workspace.pane(pane_id) {
            if let Some(title) = pane.title.as_deref().filter(|t| !t.trim().is_empty()) {
                return title.to_owned();
            }
            if let Some(cwd) = pane
                .cwd
                .as_deref()
                .and_then(|path| path.file_name())
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
            {
                return cwd.to_owned();
            }
        }
        "Terminal".to_owned()
    }

    fn on_pty_data(&mut self, pane_id: PaneId, bytes: &[u8], emit_os_notifications: bool) -> bool {
        let detected_present = self
            .detected_agents
            .iter()
            .any(|agent| agent.pane == Some(pane_id));
        let Some(pane) = self.workspace.pane_mut(pane_id) else {
            return false;
        };
        let first_output = !pane.has_output;
        let startup_latency = pane.last_output.elapsed();
        pane.terminal.feed(bytes);
        let pty_writes = pane.terminal.take_pty_writes();
        let sent_pty_write = !pty_writes.is_empty();
        for reply in pty_writes {
            pane.session.write(reply.as_bytes());
        }
        pane.content_revision = pane.content_revision.wrapping_add(1);
        pane.has_output = true;
        pane.last_output = Instant::now();
        if first_output {
            log::debug!(
                "pane {} produced its first output after {:?}",
                pane_id.0,
                startup_latency
            );
        }
        if let Some(search) = &mut self.search
            && search.pane == pane_id
            && search.compiled.is_some()
        {
            search.dirty = true;
        }

        let revision = pane.terminal.program_status_revision();
        let status_changed = revision != pane.program_status_revision;
        pane.program_status_revision = revision;

        for reply in pane.terminal.take_program_status_replies() {
            pane.session.write(reply.as_bytes());
        }
        pane.advance_startup_handshake(bytes, sent_pty_write);
        let handshake_ready = pane.is_startup_handshake_ready();
        let notifications = pane.terminal.take_program_notifications();
        let agent_present = detected_present || pane.terminal.has_program_status();
        let mut cwd_changed = false;
        if let Some(cwd) = pane.terminal.take_cwd() {
            pane.cwd_from_shell = true;
            if pane.cwd.as_ref() != Some(&cwd) {
                log::debug!("pane {} shell cwd: {}", pane_id.0, cwd.display());
                pane.cwd = Some(cwd);
                cwd_changed = true;
            }
        }

        let visible = self.workspace.is_pane_visible(pane_id);
        self.dirty_panes.insert(pane_id);
        if cwd_changed {
            self.request_git_status(pane_id);
        }

        if status_changed || !notifications.is_empty() {
            self.agents_dirty = true;
            log::debug!("pane {} program status revision {}", pane_id.0, revision);
        } else if agent_present {
            self.agent_preview_dirty = true;
        }
        for notification in notifications {
            let skip_empty_osc9 =
                notification.source == NotificationSource::Osc9 && notification.message.is_none();
            if emit_os_notifications && !skip_empty_osc9 {
                let fallback_body = self.pane_notification_body(pane_id);
                let title = notification
                    .title
                    .clone()
                    .unwrap_or_else(|| "F-Terminal".to_owned());
                let body = notification.message.clone().unwrap_or(fallback_body);
                self.pending_os_notifications.push(NotificationEvent {
                    pane: pane_id,
                    channel: NotifyChannel::Osc,
                    urgency: NotifyUrgency::Normal,
                    title,
                    body,
                });
            }
            if !agent_present {
                continue;
            }
            self.agent_notifications.insert(
                pane_id,
                PaneNotification {
                    title: notification.title,
                    message: notification.message,
                    at: Instant::now(),
                },
            );
        }

        if handshake_ready && self.pending_input.contains_key(&pane_id) {
            self.flush_pending_input(pane_id);
        }

        let focused_cwd_changed = cwd_changed && self.workspace.focused_pane() == Some(pane_id);
        if focused_cwd_changed {
            self.explorer_pinned = false;
        }
        if visible || status_changed || cwd_changed {
            self.window.request_redraw();
        }
        focused_cwd_changed
    }

    fn on_term_event(
        &mut self,
        pane_id: PaneId,
        event: Event,
        event_loop: &ActiveEventLoop,
        config: &Config,
    ) {
        match event {
            Event::PtyWrite(text) => {
                if let Some(pane) = self.workspace.pane_mut(pane_id) {
                    pane.session.write(text.as_bytes());
                }
            }
            Event::Title(title) => {
                let title = clean_pty_title(&title, config.show_user_in_prompt);
                self.workspace.set_pane_title(pane_id, title);
                self.update_window_title();
            }
            Event::ResetTitle => {
                self.workspace.set_pane_title(pane_id, None);
                self.update_window_title();
            }
            Event::Bell => {
                if self.view.panes.iter().any(|pane| pane.id == pane_id) {
                    self.pane_bells
                        .insert(pane_id, Instant::now() + Duration::from_millis(180));
                }
                let body = self.pane_notification_body(pane_id);
                self.pending_os_notifications.push(NotificationEvent {
                    pane: pane_id,
                    channel: NotifyChannel::Bell,
                    urgency: NotifyUrgency::Normal,
                    title: "Terminal Bell".to_owned(),
                    body,
                });
                if self.pane_has_agent(pane_id) {
                    self.agent_notifications.insert(
                        pane_id,
                        PaneNotification {
                            title: None,
                            message: None,
                            at: Instant::now(),
                        },
                    );
                    self.agents_dirty = true;
                }
            }
            Event::ColorRequest(index, formatter) => {
                let color = config.theme.special(index);
                let response = formatter(color);
                if let Some(pane) = self.workspace.pane_mut(pane_id) {
                    pane.session.write(response.as_bytes());
                }
            }
            Event::TextAreaSizeRequest(formatter) => {
                if let Some(pane) = self.workspace.pane(pane_id) {
                    let metrics = self.renderer.cell_metrics();
                    let window_size = WindowSize {
                        num_lines: pane.grid.lines as u16,
                        num_cols: pane.grid.cols as u16,
                        cell_width: metrics.width.round().max(1.0) as u16,
                        cell_height: metrics.height.round().max(1.0) as u16,
                    };
                    let response = formatter(window_size);
                    if let Some(pane) = self.workspace.pane_mut(pane_id) {
                        pane.session.write(response.as_bytes());
                    }
                }
            }
            Event::ClipboardStore(_, text) => {
                if let Some(clipboard) = self.clipboard()
                    && let Err(error) = clipboard.set_text(text)
                {
                    log::warn!("OSC 52 clipboard store failed: {error}");
                }
            }
            Event::ClipboardLoad(_, formatter) => {
                let text = self
                    .clipboard()
                    .and_then(|clipboard| clipboard.get_text().ok())
                    .unwrap_or_default();
                let response = formatter(&text);
                if let Some(pane) = self.workspace.pane_mut(pane_id) {
                    pane.session.write(response.as_bytes());
                }
            }
            Event::Wakeup | Event::MouseCursorDirty | Event::CursorBlinkingChange => {
                if !self.view.panes.iter().any(|pane| pane.id == pane_id) {
                    return;
                }
            }
            Event::Exit | Event::ChildExit(_) => {
                self.close_pane(pane_id, event_loop, config);
                return;
            }
        }

        self.window.request_redraw();
    }

    fn on_redraw(&mut self, config: &Config) {
        if self.window.is_minimized().unwrap_or(false) {
            return;
        }
        let theme = &config.theme;
        let scale = self.renderer.scale_factor() as f32;
        let metrics = self.renderer.cell_metrics();
        let ui_font_size = self.renderer.physical(config.ui_font_size);
        let header_font_size = (ui_font_size * 0.95).max(10.0);

        if self
            .search
            .as_ref()
            .is_some_and(|search| !self.view.panes.iter().any(|pane| pane.id == search.pane))
        {
            self.search = None;
        }
        self.refresh_completion(config);

        let Some(tab) = self.workspace.active_tab() else {
            return;
        };
        let focused = tab.focused;

        // Frames are expensive to build (one String and several Vecs per
        // visible row). Reuse the cached frame for panes whose content did not
        // change; UI-only redraws (hover, footer, agent state) then carry no
        // terminal-grid work.
        let mut frames: Vec<FrameEntry> = Vec::with_capacity(self.view.panes.len());
        let mut built: Vec<BuiltFrame> = Vec::new();
        for pane_layout in &self.view.panes {
            let pane_id = pane_layout.id;
            let Some(pane) = self.workspace.pane(pane_id) else {
                continue;
            };
            let is_dirty = self.dirty_panes.contains(&pane_id);
            let has_cache = self.frame_cache.contains_key(&pane_id);
            let can_update = config.show_user_in_prompt && is_dirty && has_cache;

            let (frame, dominant, dirty_rows) = if !is_dirty && has_cache {
                let frame = self
                    .frame_cache
                    .get(&pane_id)
                    .cloned()
                    .expect("frame cache checked above");
                let dominant = self
                    .frame_dominant
                    .get(&pane_id)
                    .copied()
                    .unwrap_or_else(|| dominant_background(&frame));
                (frame, dominant, None)
            } else if can_update {
                let mut frame = self
                    .frame_cache
                    .remove(&pane_id)
                    .expect("cached frame checked above");
                let old_dominant = self
                    .frame_dominant
                    .get(&pane_id)
                    .copied()
                    .unwrap_or_else(|| dominant_background(&frame));
                let rows = self
                    .workspace
                    .pane_mut(pane_id)
                    .map(|pane| pane.terminal.update_frame(theme, Arc::make_mut(&mut frame)))
                    .unwrap_or_default();
                let dominant = if rows.is_empty() {
                    old_dominant
                } else {
                    dominant_background(&frame)
                };
                built.push((pane_id, frame.clone(), dominant, None));
                (frame, dominant, Some(rows))
            } else {
                let mut frame = pane.terminal.frame(theme);
                let trims = if pane.terminal.mode().contains(TermMode::ALT_SCREEN) {
                    Vec::new()
                } else {
                    collect_prompt_trims(&frame, !config.show_user_in_prompt)
                };
                for trim in &trims {
                    trim_prompt_row(&mut frame, trim.row, trim.columns);
                }
                let dominant = dominant_background(&frame);
                let frame = Arc::new(frame);
                built.push((pane_id, frame.clone(), dominant, Some(trims.clone())));
                (frame, dominant, None)
            };
            frames.push((pane_id, pane_layout.content, frame, dominant, dirty_rows));
        }
        for (pane_id, frame, dominant, trims) in built {
            self.frame_cache.insert(pane_id, frame);
            self.frame_dominant.insert(pane_id, dominant);
            if let Some(trims) = trims {
                if trims.is_empty() {
                    self.prompt_trims.remove(&pane_id);
                } else {
                    self.prompt_trims.insert(pane_id, trims);
                }
            }
        }
        let visible_panes: HashSet<PaneId> = self.view.panes.iter().map(|pane| pane.id).collect();
        self.frame_cache
            .retain(|pane_id, _| visible_panes.contains(pane_id));
        self.frame_dominant
            .retain(|pane_id, _| visible_panes.contains(pane_id));
        self.prompt_trims
            .retain(|pane_id, _| visible_panes.contains(pane_id));

        let mut editor_frame = if self.diff_view.is_some() {
            None
        } else {
            self.editor
                .as_ref()
                .zip(self.view.editor)
                .map(|(editor, layout)| {
                    let cached = (!self.editor_dirty)
                        .then(|| self.editor_frame_cache.take())
                        .flatten();
                    let frame = if let Some(mut frame) = cached {
                        // Update only the cursor position in-place when text
                        // buffers did not change (refcount is 1 -> zero clones).
                        let rows = frame.rows.len();
                        let cols = frame.cols;
                        Arc::make_mut(&mut frame).cursor = editor.cursor_in_viewport(rows, cols);
                        self.editor_frame_cache = Some(frame.clone());
                        frame
                    } else {
                        let frame =
                            Arc::new(build_editor_frame(editor, layout.text, metrics, theme));
                        self.editor_frame_cache = Some(frame.clone());
                        frame
                    };
                    (layout.text, frame)
                })
        };

        let mut editor_gutter_frame = if self.diff_view.is_some() {
            None
        } else {
            self.editor
                .as_ref()
                .zip(self.view.editor)
                .filter(|(_, layout)| layout.gutter.width > 0.0)
                .map(|(editor, layout)| {
                    let cached = (!self.editor_gutter_dirty)
                        .then(|| self.editor_gutter_cache.clone())
                        .flatten();
                    let frame = if let Some(frame) = cached {
                        frame
                    } else {
                        let frame = Arc::new(build_editor_gutter_frame(
                            editor,
                            layout.gutter,
                            layout.gutter_digits,
                            metrics,
                            theme,
                        ));
                        self.editor_gutter_cache = Some(frame.clone());
                        frame
                    };
                    (layout.gutter, frame)
                })
        };

        let mut quads = std::mem::take(&mut self.quad_scratch);
        quads.clear();
        let mut labels = std::mem::take(&mut self.label_scratch);
        labels.clear();

        let mut diff_frame = self
            .diff_view
            .as_ref()
            .zip(self.view.editor)
            .map(|(diff, layout)| {
                let cached = (!self.editor_dirty)
                    .then(|| self.diff_frame_cache.clone())
                    .flatten();
                let rebuilt = cached.is_none();
                let frame = if let Some(frame) = cached {
                    frame
                } else {
                    let frame = Arc::new(build_diff_frame(
                        diff,
                        layout.text,
                        metrics,
                        theme,
                        &mut quads,
                    ));
                    self.diff_frame_cache = Some(frame.clone());
                    frame
                };
                if !rebuilt {
                    push_diff_row_quads(diff, layout.text, metrics, theme, &mut quads);
                }
                (layout.text, frame)
            });

        self.build_sidebar_chrome(
            &config.theme,
            &mut quads,
            &mut labels,
            ui_font_size,
            header_font_size,
        );
        self.build_title_bar(&config.theme, &mut quads, &mut labels, scale, ui_font_size);

        if let Some(drag) = &self.sidebar_drag
            && drag.active
        {
            let mut y = self.view.sidebar.list.y;
            let mut index = 0;
            for row in &self.view.sidebar.rows {
                if let SidebarRow::Workspace(item) = row {
                    if index == drag.target {
                        y = item.rect.y;
                        break;
                    }
                    y = item.rect.bottom();
                    index += 1;
                }
            }
            quads.push(Quad::new(
                self.view.sidebar.list.x,
                y.clamp(self.view.sidebar.list.y, self.view.sidebar.list.bottom()) - 1.0,
                self.view.sidebar.list.width,
                2.0,
                to_linear(theme.accent, 1.0),
            ));
        }

        for divider in &self.view.dividers {
            let active = self.hovered_divider == Some(divider.split_id)
                || matches!(self.drag, Some(DragState::Split(id)) if id == divider.split_id);
            if active {
                let thickness = (3.0 * scale).round().max(2.0);
                let (x, y, w, h) = match divider.direction {
                    SplitDirection::Left | SplitDirection::Right => (
                        divider.line.x + (divider.line.width - thickness) * 0.5,
                        divider.line.y,
                        thickness,
                        divider.line.height,
                    ),
                    SplitDirection::Up | SplitDirection::Down => (
                        divider.line.x,
                        divider.line.y + (divider.line.height - thickness) * 0.5,
                        divider.line.width,
                        thickness,
                    ),
                };
                quads.push(Quad::new(x, y, w, h, to_linear(theme.accent, 0.9)));
            } else {
                quads.push(Quad::new(
                    divider.line.x,
                    divider.line.y,
                    divider.line.width,
                    divider.line.height,
                    to_linear(theme.border, 1.0),
                ));
            }
        }

        if let Some(layout) = self.view.editor {
            let color = if matches!(self.drag, Some(DragState::Editor)) {
                theme.accent
            } else {
                theme.border
            };
            quads.push(Quad::new(
                layout.divider.x,
                layout.divider.y,
                layout.divider.width,
                layout.divider.height,
                to_linear(color, 1.0),
            ));
        }

        // Paint each pane with its dominant terminal background, including
        // full-screen TUIs that set their own SGR background. This keeps the
        // padding, footer and row-rounding strip flush with the TUI instead of
        // showing the app frame.
        for (id, _, _, dominant, _) in &frames {
            let Some(pane_layout) = self.view.panes.iter().find(|pane| pane.id == *id) else {
                continue;
            };
            let outer = pane_layout.outer;
            quads.push(Quad::new(
                outer.x,
                outer.y,
                outer.width,
                outer.height,
                to_linear(*dominant, 1.0),
            ));
        }

        // A fresh PTY can take a few hundred milliseconds to print its first
        // prompt. Panes that are still being spawned on a worker thread get a
        // placeholder so the first frame never waits for a shell.
        for pane_layout in &self.view.panes {
            let pane_id = pane_layout.id;
            let profile = self
                .workspace
                .pane(pane_id)
                .map(|pane| pane.profile_id.clone())
                .or_else(|| {
                    self.pending_spawns
                        .get(&pane_id)
                        .map(|spawn| spawn.profile_id.clone())
                });
            let profile = profile
                .as_deref()
                .and_then(|id| self.shells.get(id))
                .map(|profile| profile.name.as_str())
                .unwrap_or("shell");
            let (text, color) = match self.workspace.pane(pane_id) {
                Some(pane) => {
                    if pane.has_output {
                        continue;
                    }
                    if self.spawn_errors.contains_key(&pane_id) {
                        (
                            format!("Failed to start {profile} — close this pane and retry"),
                            theme.accent,
                        )
                    } else {
                        (format!("Starting {profile}…"), theme.sidebar_text_dim)
                    }
                }
                None => {
                    quads.push(Quad::new(
                        pane_layout.outer.x,
                        pane_layout.outer.y,
                        pane_layout.outer.width,
                        pane_layout.outer.height,
                        to_linear(theme.background, 1.0),
                    ));
                    if self.spawn_errors.contains_key(&pane_id) {
                        (
                            format!("Failed to start {profile} — press Enter to retry"),
                            theme.accent,
                        )
                    } else {
                        (format!("Starting {profile}…"), theme.sidebar_text_dim)
                    }
                }
            };
            let font = (ui_font_size * 0.95).max(11.0);
            labels.push(Label {
                text,
                x: pane_layout.content.x + 16.0 * scale,
                y: pane_layout.content.y + (pane_layout.content.height - font * 1.35) * 0.5,
                width: (pane_layout.content.width - 32.0 * scale).max(1.0),
                font_size: font,
                color,
                bold: false,
            });
        }

        self.build_pane_topbars(theme, &mut quads, &mut labels, scale, ui_font_size, focused);

        let multi_pane = self.view.panes.len() > 1;
        for (pane_id, content, frame, _, _) in &frames {
            let dimmed = multi_pane && *pane_id != focused;
            for (row_index, row) in frame.rows.iter().enumerate() {
                let y = content.y + row_index as f32 * metrics.height;
                for background in &row.backgrounds {
                    let x = content.x + background.start as f32 * metrics.width;
                    let width = (background.end - background.start) as f32 * metrics.width;
                    let color = if dimmed {
                        ui::mix(background.color, theme.background, 0.22)
                    } else {
                        background.color
                    };
                    quads.push(Quad::new(
                        x,
                        y,
                        width,
                        metrics.height,
                        to_linear(color, 1.0),
                    ));
                }
                for decoration in &row.decorations {
                    use crate::term::frame::DecorationKind;
                    let unit = (metrics.height * 0.06).round().max(1.0);
                    let x = content.x + decoration.columns.start as f32 * metrics.width;
                    let end = (content.x + decoration.columns.end as f32 * metrics.width)
                        .min(content.right());
                    if end <= x {
                        continue;
                    }
                    let bottom = y + metrics.height - unit;
                    let deco_rgb = if dimmed {
                        ui::mix(decoration.color, theme.background, 0.28)
                    } else {
                        decoration.color
                    };
                    let color = to_linear(deco_rgb, 1.0);
                    let line_y = match decoration.kind {
                        DecorationKind::Strike => y + (metrics.height * 0.55).round(),
                        DecorationKind::Underline | DecorationKind::DoubleUnderline => bottom,
                    };
                    quads.push(Quad::new(x, line_y, end - x, unit, color));
                    if decoration.kind == DecorationKind::DoubleUnderline {
                        quads.push(Quad::new(x, bottom - 2.0 * unit, end - x, unit, color));
                    }
                }
            }
        }

        self.build_pane_drag_highlight(&mut quads, theme, scale);

        if let Some(search) = &self.search
            && let Some(pane) = self.workspace.pane(search.pane)
            && let Some(layout) = self.view.panes.iter().find(|pane| pane.id == search.pane)
        {
            let offset = pane.terminal.display_offset() as i32;
            for (index, matched) in search.matches.iter().enumerate() {
                let current = index == search.current;
                let color = if current {
                    theme.accent
                } else {
                    theme.selection
                };
                let alpha = if current { 0.55 } else { 0.35 };
                let start = matched.start();
                let end = matched.end();
                for line in start.line.0..=end.line.0 {
                    let row = line + offset;
                    if row < 0 || row >= pane.grid.lines as i32 {
                        continue;
                    }
                    let start_column = if line == start.line.0 {
                        start.column.0
                    } else {
                        0
                    };
                    let end_column = if line == end.line.0 {
                        end.column.0
                    } else {
                        pane.grid.cols.saturating_sub(1)
                    };
                    if start_column > end_column {
                        continue;
                    }
                    quads.push(Quad::new(
                        layout.content.x + start_column as f32 * metrics.width,
                        layout.content.y + row as f32 * metrics.height,
                        (end_column - start_column + 1) as f32 * metrics.width,
                        metrics.height,
                        to_linear(color, alpha),
                    ));
                }
            }
        }

        if let Some(link) = &self.hovered_link
            && let Some(pane) = self.workspace.pane(link.pane)
            && let Some(layout) = self.view.panes.iter().find(|pane| pane.id == link.pane)
        {
            let offset = pane.terminal.display_offset() as i32;
            let start = link.range.start();
            let end = link.range.end();
            for line in start.line.0..=end.line.0 {
                let row = line + offset;
                if row < 0 || row >= pane.grid.lines as i32 {
                    continue;
                }
                let shift = self.prompt_shift(link.pane, row as usize);
                let start_column = if line == start.line.0 {
                    start.column.0.saturating_sub(shift)
                } else {
                    0
                };
                let end_column = if line == end.line.0 {
                    end.column.0.saturating_sub(shift)
                } else {
                    pane.grid.cols.saturating_sub(1)
                };
                if start_column > end_column {
                    continue;
                }
                quads.push(Quad::new(
                    layout.content.x + start_column as f32 * metrics.width,
                    layout.content.y + (row as f32 + 1.0) * metrics.height - scale,
                    (end_column - start_column + 1) as f32 * metrics.width,
                    scale.max(1.0),
                    to_linear(theme.accent, 1.0),
                ));
            }
        }

        if self.file_drop_hover {
            let x = self.cursor_position.x as f32;
            let y = self.cursor_position.y as f32;
            let drop_rect = if self.diff_view.is_none()
                && self.editor.is_some()
                && let Some(ed) = self.view.editor
                && ed.panel.contains(x, y)
            {
                Some(ed.panel)
            } else {
                let target_pane = self.pane_at(x, y).or_else(|| self.workspace.focused_pane());
                target_pane
                    .and_then(|id| self.view.panes.iter().find(|p| p.id == id).map(|p| p.outer))
            };
            if let Some(rect) = drop_rect {
                quads.push(Quad::new(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    to_linear(theme.accent, 0.08),
                ));
                push_rect_outline(
                    &mut quads,
                    rect,
                    (2.0 * scale).round().max(2.0),
                    to_linear(theme.accent, 0.85),
                );
            }
        }

        let now_bell = Instant::now();
        for pane_layout in &self.view.panes {
            if self
                .pane_bells
                .get(&pane_layout.id)
                .is_some_and(|until| now_bell < *until)
            {
                push_rect_outline(
                    &mut quads,
                    pane_layout.outer,
                    (2.0 * scale).round().max(2.0),
                    to_linear(theme.accent, 0.85),
                );
            }
        }

        for (pane_id, content, frame, _, _) in &frames {
            let cursor_focused = self.window_focused
                && self.focus == Focus::Terminal
                && (!multi_pane || *pane_id == focused);
            push_cursor_quads(
                &mut quads,
                *content,
                frame,
                metrics,
                theme,
                cursor_focused,
                scale,
            );
        }
        if let Some((content, frame)) = &editor_frame {
            if let Some(editor) = &self.editor {
                if let Some((start, end)) = editor.selection_range() {
                    let visible_rows = frame.rows.len();
                    let visible_cols = frame.cols;
                    let selection_color = to_linear(theme.selection, 1.0);
                    for row_index in 0..visible_rows {
                        let line_index = editor.scroll_row + row_index;
                        if line_index < start.row || line_index > end.row {
                            continue;
                        }
                        let line_len = editor
                            .lines
                            .get(line_index)
                            .map_or(0, |line| Editor::line_visual_len(line));
                        let sel_start = if line_index == start.row {
                            editor.line_col_to_visual(line_index, start.col)
                        } else {
                            0
                        };
                        let sel_end = if line_index == end.row {
                            editor.line_col_to_visual(line_index, end.col)
                        } else {
                            line_len + 1
                        };
                        if sel_end <= editor.scroll_col {
                            continue;
                        }
                        let vis_start = sel_start.saturating_sub(editor.scroll_col);
                        let vis_end = sel_end.saturating_sub(editor.scroll_col).min(visible_cols);
                        if vis_end <= vis_start {
                            continue;
                        }
                        quads.push(Quad::new(
                            content.x + vis_start as f32 * metrics.width,
                            content.y + row_index as f32 * metrics.height,
                            (vis_end - vis_start) as f32 * metrics.width,
                            metrics.height,
                            selection_color,
                        ));
                    }
                }
                if self.editor_find.open && !self.editor_find.matches.is_empty() {
                    editor.push_search_match_quads(
                        *content,
                        frame.as_ref(),
                        metrics,
                        theme,
                        &self.editor_find.matches,
                        self.editor_find.current,
                        &mut quads,
                    );
                }
            }
            push_cursor_quads(
                &mut quads,
                *content,
                frame.as_ref(),
                metrics,
                theme,
                self.window_focused && self.focus == Focus::Editor,
                scale,
            );
        }

        let pane_agents: HashMap<PaneId, (String, AgentState)> = self
            .view
            .panes
            .iter()
            .filter_map(|pane_layout| {
                let row = self
                    .agent_snapshot
                    .rows
                    .iter()
                    .filter(|row| row.pane == Some(pane_layout.id))
                    .filter(|row| !(row.seen && row.state.is_finished()))
                    .max_by_key(|row| row.state.priority(row.seen))?;
                Some((
                    pane_layout.id,
                    (row.kind.label().to_owned(), row.state.clone()),
                ))
            })
            .collect();
        let footer_hover = self.footer_hover;
        let mut footer_hits = Vec::with_capacity(self.view.panes.len());
        {
            let view = &self.view;
            let workspace = &self.workspace;
            let renderer = &mut self.renderer;
            for pane_layout in &view.panes {
                let Some(pane) = workspace.pane(pane_layout.id) else {
                    continue;
                };
                let hovered = footer_hover
                    .filter(|(id, _)| *id == pane_layout.id)
                    .map(|(_, part)| part);
                let agent_badge = pane_agents
                    .get(&pane_layout.id)
                    .map(|(label, state)| (label.as_str(), state));
                let hits = build_pane_footer(
                    pane,
                    pane_footer_band(pane_layout, metrics),
                    PaneFooterStyle {
                        scale,
                        ui_font_size,
                        theme,
                        hovered,
                        agent_badge,
                    },
                    renderer,
                    &mut quads,
                    &mut labels,
                );
                footer_hits.push((pane_layout.id, hits));
            }
        }
        self.footer_hits.clear();
        self.footer_hits.extend(footer_hits);

        if let Some(layout) = self.view.editor {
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
            if self.diff_view.is_none() && layout.gutter.width > 0.0 {
                let separator_x = (layout.gutter.right()
                    + (layout.text.x - layout.gutter.right()) * 0.45)
                    .round();
                quads.push(Quad::new(
                    separator_x,
                    layout.header.bottom(),
                    1.0,
                    (layout.panel.bottom() - layout.header.bottom()).max(0.0),
                    to_linear(theme.border, 0.55),
                ));
            }

            let focused_panel = matches!(self.focus, Focus::Editor | Focus::Diff);
            let thickness = if focused_panel {
                (2.0 * scale).round().max(1.0)
            } else {
                1.0
            };
            let border = if focused_panel {
                to_linear(theme.accent, 1.0)
            } else {
                to_linear(theme.border, 1.0)
            };
            quads.push(Quad::new(
                layout.panel.x,
                layout.panel.y,
                layout.panel.width,
                thickness,
                border,
            ));
            quads.push(Quad::new(
                layout.panel.x,
                layout.panel.bottom() - thickness,
                layout.panel.width,
                thickness,
                border,
            ));
            quads.push(Quad::new(
                layout.panel.x,
                layout.panel.y,
                thickness,
                layout.panel.height,
                border,
            ));
            quads.push(Quad::new(
                layout.panel.right() - thickness,
                layout.panel.y,
                thickness,
                layout.panel.height,
                border,
            ));

            let header_font = ui_font_size * 0.88;
            let header_line = header_font * 1.35;
            let (title, title_color) = if let Some(pending) = &self.editor_switch {
                if pending.save_failed {
                    ("Could not save changes".to_owned(), theme.diff_remove_text)
                } else {
                    (
                        "Save changes before opening another file?".to_owned(),
                        theme.sidebar_text,
                    )
                }
            } else if let Some(diff) = &self.diff_view {
                if let Some(index) = diff.pending_revert {
                    let file = diff
                        .detail
                        .as_ref()
                        .and_then(|detail| detail.files.get(index));
                    match file {
                        Some(file) => {
                            let verb = if file.untracked {
                                "Delete untracked"
                            } else {
                                "Revert changes in"
                            };
                            (
                                format!("{verb} {}? Click again or press Enter", file.path),
                                theme.diff_remove_text,
                            )
                        }
                        None => ("Local changes".to_owned(), theme.sidebar_text),
                    }
                } else if let Some((status, is_error)) = &diff.status {
                    (
                        status.clone(),
                        if *is_error {
                            theme.diff_remove_text
                        } else {
                            theme.diff_add_text
                        },
                    )
                } else {
                    let title = diff
                        .detail
                        .as_ref()
                        .map(|detail| {
                            format!(
                                "Local changes · {} files · +{} −{}",
                                detail.files.len(),
                                detail.additions,
                                detail.deletions
                            )
                        })
                        .unwrap_or_else(|| "Local changes".to_owned());
                    (title, theme.sidebar_text)
                }
            } else {
                (
                    self.editor
                        .as_ref()
                        .map(|editor| editor.path.display().to_string())
                        .unwrap_or_default(),
                    theme.sidebar_text,
                )
            };
            let editor_dirty = self.diff_view.is_none()
                && self.editor_switch.is_none()
                && self.editor.as_ref().is_some_and(|editor| editor.dirty);
            let dirty_width = if editor_dirty { 16.0 * scale } else { 0.0 };
            let header_height = (28.0 * scale).round();
            let title_right = if self.editor_switch.is_some() {
                layout.header.right()
            } else {
                layout.close.x
            };

            labels.push(Label {
                text: title,
                x: layout.header.x + layout.padding,
                y: layout.header.y + (header_height - header_line) / 2.0,
                width: (title_right - layout.header.x - layout.padding * 2.0 - dirty_width)
                    .max(1.0),
                font_size: header_font,
                color: title_color,
                bold: false,
            });

            if editor_dirty {
                labels.push(Label {
                    text: "●".into(),
                    x: layout.close.x - 16.0 * scale,
                    y: layout.header.y + (layout.header.height - header_font * 1.35) / 2.0,
                    width: 12.0 * scale,
                    font_size: header_font,
                    color: theme.accent,
                    bold: false,
                });
            }

            if let Some(pending) = &self.editor_switch {
                for (index, (choice, rect)) in
                    editor_switch_buttons(layout, scale).into_iter().enumerate()
                {
                    ui::button(
                        &mut quads,
                        &mut labels,
                        ui::ButtonSpec {
                            rect,
                            label: choice.label(),
                            kind: match choice {
                                EditorSwitchChoice::Save => ui::ButtonKind::Primary,
                                EditorSwitchChoice::Discard => ui::ButtonKind::Danger,
                                EditorSwitchChoice::Cancel => ui::ButtonKind::Secondary,
                            },
                            enabled: true,
                            hovered: pending.hovered == Some(choice),
                            focused: pending.selected == index,
                        },
                        theme,
                        ui::Tokens::new(ui_font_size, scale),
                    );
                }
            } else {
                push_close_icon(&mut quads, layout.close, scale, theme.sidebar_text);
            }

            if let Some(fb) = layout.find_bar {
                let tokens = ui::Tokens::new(ui_font_size, scale);
                let (cx, cy) = (self.cursor_position.x as f32, self.cursor_position.y as f32);
                quads.push(Quad::new(
                    fb.bar.x,
                    fb.bar.y,
                    fb.bar.width,
                    fb.bar.height,
                    to_linear(theme.sidebar_background, 0.96),
                ));
                quads.push(Quad::new(
                    fb.bar.x,
                    fb.bar.bottom() - 1.0,
                    fb.bar.width,
                    1.0,
                    border,
                ));
                ui::button(
                    &mut quads,
                    &mut labels,
                    ui::ButtonSpec {
                        rect: fb.toggle_replace,
                        label: if self.editor_find.replace_open {
                            "▾"
                        } else {
                            "▸"
                        },
                        kind: ui::ButtonKind::Ghost,
                        enabled: true,
                        hovered: fb.toggle_replace.contains(cx, cy),
                        focused: false,
                    },
                    theme,
                    tokens,
                );
                let find_focused = self.editor_find.focused
                    && self.editor_find.focus_field == EditorFindField::Find;
                quads.push(Quad::rounded(
                    fb.find_input.x,
                    fb.find_input.y,
                    fb.find_input.width,
                    fb.find_input.height,
                    4.0 * scale,
                    to_linear(theme.background, 1.0),
                ));
                quads.push(Quad::new(
                    fb.find_input.x,
                    fb.find_input.bottom() - (1.5 * scale).max(1.0),
                    fb.find_input.width,
                    (1.5 * scale).max(1.0),
                    to_linear(
                        if find_focused {
                            theme.accent
                        } else {
                            theme.border
                        },
                        1.0,
                    ),
                ));
                let q_disp = if self.editor_find.query.is_empty() {
                    if find_focused {
                        "|".to_owned()
                    } else {
                        "Find…".to_owned()
                    }
                } else if find_focused {
                    format!("{}|", self.editor_find.query)
                } else {
                    self.editor_find.query.clone()
                };
                labels.push(Label {
                    text: q_disp,
                    x: fb.find_input.x + 6.0 * scale,
                    y: fb.find_input.y + ((fb.find_input.height - tokens.small) / 2.0).max(0.0),
                    width: (fb.find_input.width - 12.0 * scale).max(1.0),
                    font_size: tokens.small,
                    color: if self.editor_find.query.is_empty() && !find_focused {
                        theme.sidebar_text_dim
                    } else {
                        theme.foreground
                    },
                    bold: false,
                });
                if !self.editor_find.query.is_empty() {
                    let count_text = if self.editor_find.matches.is_empty() {
                        "0/0".to_owned()
                    } else {
                        format!(
                            "{}/{}",
                            self.editor_find.current + 1,
                            self.editor_find.matches.len()
                        )
                    };
                    labels.push(Label {
                        text: count_text,
                        x: fb.find_input.right() + 6.0 * scale,
                        y: fb.find_input.y
                            + ((fb.find_input.height - tokens.caption) / 2.0).max(0.0),
                        width: 48.0 * scale,
                        font_size: tokens.caption,
                        color: if self.editor_find.matches.is_empty() {
                            theme.ansi[1]
                        } else {
                            theme.sidebar_text_dim
                        },
                        bold: false,
                    });
                }
                for (rect, lbl, kind) in [
                    (
                        fb.case_btn,
                        "Aa",
                        if self.editor_find.case_sensitive {
                            ui::ButtonKind::Primary
                        } else {
                            ui::ButtonKind::Secondary
                        },
                    ),
                    (fb.prev_btn, "‹", ui::ButtonKind::Secondary),
                    (fb.next_btn, "›", ui::ButtonKind::Secondary),
                    (fb.close_btn, "×", ui::ButtonKind::Ghost),
                ] {
                    ui::button(
                        &mut quads,
                        &mut labels,
                        ui::ButtonSpec {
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
                if self.editor_find.replace_open && fb.replace_input.width > 1.0 {
                    let repl_focused = self.editor_find.focused
                        && self.editor_find.focus_field == EditorFindField::Replace;
                    quads.push(Quad::rounded(
                        fb.replace_input.x,
                        fb.replace_input.y,
                        fb.replace_input.width,
                        fb.replace_input.height,
                        4.0 * scale,
                        to_linear(theme.background, 1.0),
                    ));
                    quads.push(Quad::new(
                        fb.replace_input.x,
                        fb.replace_input.bottom() - (1.5 * scale).max(1.0),
                        fb.replace_input.width,
                        (1.5 * scale).max(1.0),
                        to_linear(
                            if repl_focused {
                                theme.accent
                            } else {
                                theme.border
                            },
                            1.0,
                        ),
                    ));
                    let r_disp = if self.editor_find.replace_query.is_empty() {
                        if repl_focused {
                            "|".to_owned()
                        } else {
                            "Replace…".to_owned()
                        }
                    } else if repl_focused {
                        format!("{}|", self.editor_find.replace_query)
                    } else {
                        self.editor_find.replace_query.clone()
                    };
                    labels.push(Label {
                        text: r_disp,
                        x: fb.replace_input.x + 6.0 * scale,
                        y: fb.replace_input.y
                            + ((fb.replace_input.height - tokens.small) / 2.0).max(0.0),
                        width: (fb.replace_input.width - 12.0 * scale).max(1.0),
                        font_size: tokens.small,
                        color: if self.editor_find.replace_query.is_empty() && !repl_focused {
                            theme.sidebar_text_dim
                        } else {
                            theme.foreground
                        },
                        bold: false,
                    });
                    let has_matches = !self.editor_find.matches.is_empty();
                    for (rect, lbl) in [(fb.replace_btn, "Replace"), (fb.replace_all_btn, "All")] {
                        ui::button(
                            &mut quads,
                            &mut labels,
                            ui::ButtonSpec {
                                rect,
                                label: lbl,
                                kind: ui::ButtonKind::Secondary,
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
        }

        let mut occlusions: Vec<Occlusion> = Vec::new();

        // Interactive scrollback scrollbars and "↓ N lines" jump-to-bottom pills.
        let scroll_specs: Vec<(PaneId, Rect, Rect, usize, usize, usize)> = self
            .view
            .panes
            .iter()
            .filter_map(|pane_layout| {
                let pane = self.workspace.pane(pane_layout.id)?;
                if pane.terminal.mode().contains(TermMode::ALT_SCREEN) {
                    return None;
                }
                let history = pane.terminal.history_size();
                if history == 0 {
                    return None;
                }
                let offset = pane.terminal.display_offset();
                let visible = pane.grid.lines.max(1);
                let track_w = (8.0 * scale).round().max(6.0);
                let track = Rect::new(
                    pane_layout.outer.right() - track_w - 2.0 * scale,
                    pane_layout.content.y,
                    track_w,
                    pane_layout.content.height,
                );
                Some((
                    pane_layout.id,
                    pane_layout.content,
                    track,
                    history,
                    offset,
                    visible,
                ))
            })
            .collect();
        self.pane_scroll_hits.clear();
        for (pane_id, content, track, history, offset, visible) in scroll_specs {
            ui::scrollbar(
                &mut quads,
                track,
                history.saturating_sub(offset),
                history + visible,
                visible,
                theme,
                scale,
            );
            let mut jump_chip = None;
            if offset > 0 && content.width > 120.0 * scale && content.height > 44.0 * scale {
                let chip_font = (ui_font_size * 0.80).max(10.0 * scale);
                let chip_text = if offset == 1 {
                    "↓ 1 line".to_owned()
                } else {
                    format!("↓ {offset} lines")
                };
                let text_w = self.renderer.measure_ui_text(&chip_text, chip_font, true);
                let chip_h = (chip_font * 1.75).max(22.0 * scale).round();
                let chip_w = (text_w + 18.0 * scale).min(content.width - 24.0 * scale);
                let chip = Rect::new(
                    (content.right() - chip_w - 14.0 * scale).max(content.x + 6.0 * scale),
                    (content.bottom() - chip_h - 6.0 * scale).max(content.y + 4.0 * scale),
                    chip_w,
                    chip_h,
                );
                let hovered = self.scroll_bottom_hover == Some(pane_id);
                let radius = chip_h * 0.5;
                let border = (1.0 * scale).max(1.0);
                quads.push(Quad::rounded(
                    chip.x - 1.0 * scale,
                    chip.y + 2.0 * scale,
                    chip.width + 2.0 * scale,
                    chip.height + 2.0 * scale,
                    radius + 1.0 * scale,
                    [0.0, 0.0, 0.0, 0.30],
                ));
                quads.push(Quad::rounded(
                    chip.x - border,
                    chip.y - border,
                    chip.width + border * 2.0,
                    chip.height + border * 2.0,
                    radius + border,
                    to_linear(
                        if hovered {
                            theme.accent
                        } else {
                            ui::mix(theme.border, theme.accent, 0.55)
                        },
                        1.0,
                    ),
                ));
                quads.push(Quad::rounded(
                    chip.x,
                    chip.y,
                    chip.width,
                    chip.height,
                    radius,
                    to_linear(
                        if hovered {
                            theme.sidebar_active
                        } else {
                            theme.sidebar_background
                        },
                        0.98,
                    ),
                ));
                labels.push(Label {
                    text: chip_text,
                    x: chip.x + 9.0 * scale,
                    y: chip.y + (chip.height - chip_font * 1.3) * 0.5,
                    width: (chip.width - 14.0 * scale).max(1.0),
                    font_size: chip_font,
                    color: if hovered {
                        theme.foreground
                    } else {
                        theme.accent
                    },
                    bold: true,
                });
                if let Some((_, pane_content, frame, _, _)) =
                    frames.iter_mut().find(|(id, _, _, _, _)| *id == pane_id)
                    && let Some(region) =
                        blank_frame_rect(Arc::make_mut(frame), *pane_content, chip, metrics, theme)
                {
                    occlusions.push((pane_id, region.0, region.1, region.2, region.3));
                }
                jump_chip = Some(chip);
            }
            self.pane_scroll_hits.insert(
                pane_id,
                PaneScrollHit {
                    track,
                    jump_chip,
                    history,
                },
            );
        }

        if let Some(menu) = &self.branch_menu
            && let Some(anchor) = self
                .footer_hits
                .get(&menu.pane)
                .and_then(|hits| hits.branch)
            && let Some(pane_layout) = self.view.panes.iter().find(|pane| pane.id == menu.pane)
        {
            let layout = branch_menu_layout(menu, anchor, pane_layout.outer, scale, ui_font_size);
            if let Some((_, content, frame, _, _)) =
                frames.iter_mut().find(|(id, _, _, _, _)| *id == menu.pane)
            {
                let frame = Arc::make_mut(frame);
                let rect = layout.rect;
                let row_start = (((rect.y - content.y) / metrics.height).floor() as isize)
                    .clamp(0, frame.rows.len() as isize - 1)
                    as usize;
                let row_end = (((rect.bottom() - content.y) / metrics.height).ceil() as usize)
                    .min(frame.rows.len());
                let col_start = (((rect.x - content.x) / metrics.width).floor() as isize)
                    .clamp(0, frame.cols as isize - 1) as usize;
                let col_end =
                    (((rect.right() - content.x) / metrics.width).ceil() as usize).min(frame.cols);
                blank_region(frame, row_start..row_end, col_start..col_end, theme);
                occlusions.push((menu.pane, row_start, row_end, col_start, col_end));
            }

            build_branch_menu(
                menu,
                anchor,
                pane_layout.outer,
                (self.cursor_position.x as f32, self.cursor_position.y as f32),
                BranchMenuStyle {
                    scale,
                    ui_font_size,
                    theme,
                },
                &mut quads,
                &mut labels,
            );
        }

        if self.completion_open
            && let Some(view) = &self.completion_view
            && let Some((_, content, frame, _, _)) =
                frames.iter_mut().find(|(id, _, _, _, _)| *id == view.pane)
        {
            let frame = Arc::make_mut(frame);
            let layout = popup_layout(
                PopupGeometry {
                    content: *content,
                    row: view.row,
                    col: view
                        .col
                        .saturating_sub(self.prompt_shift(view.pane, view.row)),
                    selected: self.completion_selected,
                    metrics,
                    ui_font_size,
                    scale,
                },
                &view.candidates,
            );
            let rect = layout.rect;
            if rect.width > 1.0 && rect.height > 1.0 {
                quads.push(Quad::rounded(
                    rect.x - 1.0,
                    rect.y - 1.0,
                    rect.width + 2.0,
                    rect.height + 2.0,
                    5.0 * scale,
                    to_linear(theme.border, 1.0),
                ));
                quads.push(Quad::rounded(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    4.0 * scale,
                    to_linear(theme.sidebar_background, 1.0),
                ));

                let selected_y = rect.y
                    + layout.padding
                    + (self.completion_selected - layout.first) as f32 * layout.row_height;
                quads.push(Quad::rounded(
                    rect.x + layout.padding * 0.5,
                    selected_y,
                    rect.width - layout.padding,
                    layout.row_height,
                    3.0 * scale,
                    to_linear(theme.sidebar_active, 0.95),
                ));

                let detail_width = (rect.width * 0.30).max(40.0 * scale);
                let label_width = (rect.width - layout.padding * 2.0 - detail_width).max(1.0);
                let line_height = ui_font_size * 1.35;
                for (offset, candidate) in view.candidates[layout.first..layout.first + layout.rows]
                    .iter()
                    .enumerate()
                {
                    let index = layout.first + offset;
                    let selected = index == self.completion_selected;
                    let row_y = rect.y
                        + layout.padding
                        + offset as f32 * layout.row_height
                        + (layout.row_height - line_height) / 2.0;
                    labels.push(Label {
                        text: candidate.label.clone(),
                        x: rect.x + layout.padding,
                        y: row_y,
                        width: label_width,
                        font_size: ui_font_size,
                        color: if selected {
                            theme.foreground
                        } else {
                            theme.sidebar_text
                        },
                        bold: selected,
                    });
                    labels.push(Label {
                        text: candidate.detail.clone(),
                        x: rect.right() - layout.padding - detail_width,
                        y: row_y,
                        width: detail_width,
                        font_size: ui_font_size * 0.86,
                        color: theme.sidebar_text_dim,
                        bold: false,
                    });
                }

                let row_start = (((rect.y - content.y) / metrics.height).floor() as isize)
                    .clamp(0, frame.rows.len() as isize - 1)
                    as usize;
                let row_end = (((rect.bottom() - content.y) / metrics.height).ceil() as usize)
                    .min(frame.rows.len());
                let col_start = (((rect.x - content.x) / metrics.width).floor() as isize)
                    .clamp(0, frame.cols as isize - 1) as usize;
                let col_end =
                    (((rect.right() - content.x) / metrics.width).ceil() as usize).min(frame.cols);
                blank_region(frame, row_start..row_end, col_start..col_end, theme);
                occlusions.push((view.pane, row_start, row_end, col_start, col_end));
            }
        }

        if let Some(layout) = self.tab_menu_layout(config)
            && let Some(menu) = &self.tab_menu
        {
            // The menu floats over the sidebar rows, so their labels must not
            // be drawn on top of it.
            labels.retain(|label| !label_intersects_rect(label, layout.rect));

            let border = (1.0 * scale).max(1.0);
            quads.push(Quad::rounded(
                layout.rect.x - border,
                layout.rect.y - border,
                layout.rect.width + border * 2.0,
                layout.rect.height + border * 2.0,
                8.0 * scale,
                to_linear(theme.border, 1.0),
            ));
            quads.push(Quad::rounded(
                layout.rect.x,
                layout.rect.y,
                layout.rect.width,
                layout.rect.height,
                7.0 * scale,
                to_linear(theme.sidebar_background, 1.0),
            ));

            let pinned = self
                .workspace
                .tabs
                .iter()
                .find(|tab| tab.id == menu.tab)
                .is_some_and(|tab| tab.pinned);
            let item_font = ui_font_size * 0.92;
            let line_height = item_font * 1.35;
            for (index, row) in layout.rows.iter().enumerate() {
                let selected = index == menu.selected;
                if selected {
                    quads.push(Quad::rounded(
                        row.x + 2.0 * scale,
                        row.y + 1.0 * scale,
                        (row.width - 4.0 * scale).max(1.0),
                        (row.height - 2.0 * scale).max(1.0),
                        4.0 * scale,
                        to_linear(theme.sidebar_active, 1.0),
                    ));
                }

                let text = match index {
                    0 if pinned => "Unpin tab",
                    0 => "Pin tab",
                    1 => "Rename",
                    _ => continue,
                };
                labels.push(Label {
                    text: text.into(),
                    x: row.x + 10.0 * scale,
                    y: row.y + (row.height - line_height) / 2.0,
                    width: (row.width - 46.0 * scale).max(1.0),
                    font_size: item_font,
                    color: if selected {
                        theme.sidebar_text
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: selected,
                });
                if index == 1 {
                    labels.push(Label {
                        text: "F2".into(),
                        x: row.right() - 34.0 * scale,
                        y: row.y + (row.height - line_height) / 2.0,
                        width: 24.0 * scale,
                        font_size: item_font * 0.82,
                        color: theme.sidebar_text_dim,
                        bold: false,
                    });
                }
            }
        }

        if let Some(layout) = self.about_layout() {
            // The popup floats over the terminal, so its text and the rows
            // behind it cannot be drawn at the same time.
            labels.retain(|label| !label_intersects_rect(label, layout.rect));
            self.build_about_popup(layout, theme, &mut quads, &mut labels, scale, ui_font_size);

            for (pane_id, content, frame, _, _) in frames.iter_mut() {
                if let Some(region) =
                    blank_frame_rect(Arc::make_mut(frame), *content, layout.rect, metrics, theme)
                {
                    occlusions.push((*pane_id, region.0, region.1, region.2, region.3));
                }
            }
            for (content, frame) in editor_frame.as_mut().into_iter().chain(diff_frame.as_mut()) {
                blank_frame_rect(Arc::make_mut(frame), *content, layout.rect, metrics, theme);
            }
        }

        if let Some(layout) = self.file_menu_layout(config)
            && let Some(menu) = &self.file_menu
        {
            labels.retain(|label| !label_intersects_rect(label, layout.rect));
            for (pane_id, content, frame, _, _) in frames.iter_mut() {
                if let Some(region) =
                    blank_frame_rect(Arc::make_mut(frame), *content, layout.rect, metrics, theme)
                {
                    occlusions.push((*pane_id, region.0, region.1, region.2, region.3));
                }
            }
            let border = (1.0 * scale).max(1.0);
            quads.push(Quad::rounded(
                layout.rect.x - border,
                layout.rect.y - border,
                layout.rect.width + border * 2.0,
                layout.rect.height + border * 2.0,
                8.0 * scale,
                to_linear(theme.border, 1.0),
            ));
            quads.push(Quad::rounded(
                layout.rect.x,
                layout.rect.y,
                layout.rect.width,
                layout.rect.height,
                7.0 * scale,
                to_linear(theme.sidebar_background, 1.0),
            ));
            let item_font = ui_font_size * 0.92;
            let line_height = item_font * 1.35;
            for (index, (&action, row)) in SidebarFileAction::ALL
                .iter()
                .zip(layout.rows.iter())
                .enumerate()
            {
                let selected = index == menu.selected;
                let danger = action.is_danger();
                if selected {
                    quads.push(Quad::rounded(
                        row.x + 2.0 * scale,
                        row.y + 1.0 * scale,
                        (row.width - 4.0 * scale).max(1.0),
                        (row.height - 2.0 * scale).max(1.0),
                        4.0 * scale,
                        to_linear(
                            if danger {
                                theme.ansi[1]
                            } else {
                                theme.sidebar_active
                            },
                            if danger { 0.25 } else { 1.0 },
                        ),
                    ));
                }
                labels.push(Label {
                    text: action.label().into(),
                    x: row.x + 10.0 * scale,
                    y: row.y + (row.height - line_height) / 2.0,
                    width: (row.width - 20.0 * scale).max(1.0),
                    font_size: item_font,
                    color: if danger {
                        theme.ansi[1]
                    } else if selected {
                        theme.sidebar_text
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: selected,
                });
            }
        }

        if let Some(layout) = self.file_prompt_layout()
            && let Some(prompt) = &self.file_prompt
        {
            let size = self.window.inner_size();
            let win_w = size.width.max(1) as f32;
            let win_h = size.height.max(1) as f32;
            labels.retain(|label| !label_intersects_rect(label, layout.card));
            for (pane_id, content, frame, _, _) in frames.iter_mut() {
                if let Some(region) =
                    blank_frame_rect(Arc::make_mut(frame), *content, layout.card, metrics, theme)
                {
                    occlusions.push((*pane_id, region.0, region.1, region.2, region.3));
                }
            }
            for (content, frame) in editor_frame
                .as_mut()
                .into_iter()
                .chain(editor_gutter_frame.as_mut())
                .chain(diff_frame.as_mut())
            {
                blank_frame_rect(Arc::make_mut(frame), *content, layout.card, metrics, theme);
            }

            quads.push(Quad::new(0.0, 0.0, win_w, win_h, [0.0, 0.0, 0.0, 0.42]));
            let border = (1.0 * scale).max(1.0);
            quads.push(Quad::rounded(
                layout.card.x - border,
                layout.card.y - border,
                layout.card.width + border * 2.0,
                layout.card.height + border * 2.0,
                9.0 * scale,
                to_linear(theme.border, 1.0),
            ));
            quads.push(Quad::rounded(
                layout.card.x,
                layout.card.y,
                layout.card.width,
                layout.card.height,
                8.0 * scale,
                to_linear(theme.sidebar_background, 1.0),
            ));
            let tokens = ui::Tokens::new(ui_font_size, scale);
            let pad = (16.0 * scale).round();
            let (cx, cy) = (self.cursor_position.x as f32, self.cursor_position.y as f32);
            let (title, confirm_label, confirm_kind, is_delete) = match &prompt.kind {
                FilePromptKind::NewFile { .. } => (
                    "New File".to_owned(),
                    "Create",
                    ui::ButtonKind::Primary,
                    false,
                ),
                FilePromptKind::NewFolder { .. } => (
                    "New Folder".to_owned(),
                    "Create",
                    ui::ButtonKind::Primary,
                    false,
                ),
                FilePromptKind::Rename { is_dir, .. } => (
                    if *is_dir {
                        "Rename Folder".to_owned()
                    } else {
                        "Rename File".to_owned()
                    },
                    "Rename",
                    ui::ButtonKind::Primary,
                    false,
                ),
                FilePromptKind::ConfirmDelete {
                    is_dir,
                    display_name,
                    ..
                } => (
                    format!(
                        "Delete {} {}?",
                        if *is_dir { "folder" } else { "file" },
                        display_name
                    ),
                    "Delete",
                    ui::ButtonKind::Danger,
                    true,
                ),
            };
            labels.push(Label {
                text: title,
                x: layout.card.x + pad,
                y: layout.card.y + pad,
                width: (layout.card.width - pad * 2.0).max(1.0),
                font_size: tokens.section,
                color: theme.foreground,
                bold: true,
            });
            if is_delete {
                labels.push(Label {
                    text: "This removes the item permanently from disk.".to_owned(),
                    x: layout.card.x + pad,
                    y: layout.input.y + 4.0 * scale,
                    width: (layout.card.width - pad * 2.0).max(1.0),
                    font_size: tokens.small,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            } else {
                quads.push(Quad::rounded(
                    layout.input.x,
                    layout.input.y,
                    layout.input.width,
                    layout.input.height,
                    5.0 * scale,
                    to_linear(theme.background, 1.0),
                ));
                quads.push(Quad::new(
                    layout.input.x,
                    layout.input.bottom() - (1.5 * scale).max(1.0),
                    layout.input.width,
                    (1.5 * scale).max(1.0),
                    to_linear(theme.accent, 1.0),
                ));
                labels.push(Label {
                    text: format!("{}|", prompt.input),
                    x: layout.input.x + 8.0 * scale,
                    y: layout.input.y + ((layout.input.height - tokens.small) / 2.0).max(0.0),
                    width: (layout.input.width - 16.0 * scale).max(1.0),
                    font_size: tokens.small,
                    color: theme.foreground,
                    bold: false,
                });
            }
            for (rect, label, kind) in [
                (layout.btn_cancel, "Cancel", ui::ButtonKind::Ghost),
                (layout.btn_confirm, confirm_label, confirm_kind),
            ] {
                ui::button(
                    &mut quads,
                    &mut labels,
                    ui::ButtonSpec {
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

        if let Some(bar_layout) = self.search_bar_layout()
            && let Some(search) = &self.search
        {
            let bar = bar_layout.rect;
            labels.retain(|label| !label_intersects_rect(label, bar));
            for (pane_id, content, frame, _, _) in frames.iter_mut() {
                if let Some(region) =
                    blank_frame_rect(Arc::make_mut(frame), *content, bar, metrics, theme)
                {
                    occlusions.push((*pane_id, region.0, region.1, region.2, region.3));
                }
            }

            let border = (1.0 * scale).max(1.0);
            quads.push(Quad::rounded(
                bar.x - 2.0 * scale,
                bar.y + 3.0 * scale,
                bar.width + 4.0 * scale,
                bar.height + 3.0 * scale,
                8.0 * scale,
                [0.0, 0.0, 0.0, 0.34],
            ));
            let border_color = if search.regex_error.is_some() {
                theme.diff_remove_text
            } else {
                ui::mix(theme.border, theme.accent, 0.45)
            };
            quads.push(Quad::rounded(
                bar.x - border,
                bar.y - border,
                bar.width + border * 2.0,
                bar.height + border * 2.0,
                7.0 * scale,
                to_linear(border_color, 1.0),
            ));
            quads.push(Quad::rounded(
                bar.x,
                bar.y,
                bar.width,
                bar.height,
                6.0 * scale,
                to_linear(theme.sidebar_background, 0.99),
            ));
            quads.push(Quad::rounded_corners(
                bar.x,
                bar.y,
                bar.width,
                (2.0 * scale).max(1.5),
                [6.0 * scale, 6.0 * scale, 0.0, 0.0],
                to_linear(
                    if search.regex_error.is_some() {
                        theme.diff_remove_text
                    } else {
                        theme.accent
                    },
                    0.9,
                ),
            ));

            let count = if search.query.is_empty() {
                String::new()
            } else if search.regex_error.is_some() {
                "invalid".to_owned()
            } else if search.matches.is_empty() {
                "0/0".to_owned()
            } else {
                format!("{}/{}", search.current + 1, search.matches.len())
            };
            let font = (ui_font_size * 0.9).max(10.0);
            let count_font = (ui_font_size * 0.78).max(9.5 * scale);
            let count_w = if count.is_empty() {
                0.0
            } else {
                self.renderer.measure_ui_text(&count, count_font, true) + 12.0 * scale
            };
            let query_right = bar_layout.case.x - 8.0 * scale - count_w;
            let preedit = self
                .ime_preedit
                .as_ref()
                .filter(|preedit| preedit.target == ImeTarget::Search(search.pane));
            let text = if let Some(preedit) = preedit {
                format!("{}{}▌", search.query, preedit.text)
            } else if search.query.is_empty() {
                "Search scrollback…".to_owned()
            } else {
                format!("{}▌", search.query)
            };
            if self.ime_enabled && self.ime_target() == Some(ImeTarget::Search(search.pane)) {
                let query_width = self.renderer.measure_ui_text(&search.query, font, false);
                let x = (bar.x + 10.0 * scale + query_width).min(query_right);
                self.set_ime_cursor_area(x, bar.y, metrics.width, bar.height);
            }
            labels.push(Label {
                text,
                x: bar.x + 10.0 * scale,
                y: bar.y + (bar.height - font * 1.25) * 0.5,
                width: (query_right - bar.x - 12.0 * scale).max(1.0),
                font_size: font,
                color: if search.query.is_empty() && preedit.is_none() {
                    theme.sidebar_text_dim
                } else {
                    theme.foreground
                },
                bold: false,
            });
            if !count.is_empty() {
                let count_x = bar_layout.case.x - 6.0 * scale - count_w;
                let pill_h = (bar.height - 10.0 * scale).max(14.0 * scale);
                let pill_y = bar.y + (bar.height - pill_h) * 0.5;
                quads.push(Quad::rounded(
                    count_x,
                    pill_y,
                    count_w,
                    pill_h,
                    4.0 * scale,
                    to_linear(theme.background, 0.9),
                ));
                labels.push(Label {
                    text: count,
                    x: count_x + 6.0 * scale,
                    y: pill_y + (pill_h - count_font * 1.25) * 0.5,
                    width: (count_w - 8.0 * scale).max(1.0),
                    font_size: count_font,
                    color: if search.regex_error.is_some() || search.matches.is_empty() {
                        theme.diff_remove_text
                    } else {
                        theme.accent
                    },
                    bold: true,
                });
            }

            let opt_font = (ui_font_size * 0.78).max(9.5 * scale);
            let toggles = [
                (
                    SearchBarButton::Case,
                    bar_layout.case,
                    "Aa",
                    search.options.case_sensitive,
                ),
                (
                    SearchBarButton::WholeWord,
                    bar_layout.whole_word,
                    "ab",
                    search.options.whole_word,
                ),
                (
                    SearchBarButton::Regex,
                    bar_layout.regex,
                    ".*",
                    search.options.regex,
                ),
            ];
            for (kind, rect, label, active) in toggles {
                let hovered = self.search_bar_hover == Some(kind);
                if active {
                    quads.push(Quad::rounded(
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        4.0 * scale,
                        to_linear(theme.accent, 0.24),
                    ));
                } else if hovered {
                    quads.push(Quad::rounded(
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        4.0 * scale,
                        to_linear(theme.sidebar_hover, 1.0),
                    ));
                }
                let text_w = self.renderer.measure_ui_text(label, opt_font, active);
                labels.push(Label {
                    text: label.into(),
                    x: rect.x + ((rect.width - text_w) * 0.5).max(1.0),
                    y: rect.y + (rect.height - opt_font * 1.32) * 0.5,
                    width: rect.width,
                    font_size: opt_font,
                    color: if active {
                        theme.accent
                    } else if hovered {
                        theme.foreground
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: active || hovered,
                });
            }

            let buttons = [
                (SearchBarButton::Prev, bar_layout.prev, "‹"),
                (SearchBarButton::Next, bar_layout.next, "›"),
                (SearchBarButton::Close, bar_layout.close, "×"),
            ];
            let btn_font = (ui_font_size * 1.0).max(11.0 * scale);
            for (kind, rect, glyph) in buttons {
                let hovered = self.search_bar_hover == Some(kind);
                if hovered {
                    quads.push(Quad::rounded(
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        4.0 * scale,
                        to_linear(theme.sidebar_hover, 1.0),
                    ));
                }
                labels.push(Label {
                    text: glyph.into(),
                    x: rect.x + (rect.width - btn_font * 0.52) * 0.5,
                    y: rect.y + (rect.height - btn_font * 1.32) * 0.5,
                    width: rect.width,
                    font_size: btn_font,
                    color: if hovered {
                        if kind == SearchBarButton::Close {
                            theme.diff_remove_text
                        } else {
                            theme.foreground
                        }
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: hovered,
                });
            }
        }

        if let Some(palette) = &self.palette {
            let size = self.window.inner_size();
            let window_size = (size.width.max(1) as f32, size.height.max(1) as f32);
            let layout =
                palette::compute_layout(palette, window_size.0, window_size.1, ui_font_size, scale);
            labels.retain(|label| !label_intersects_rect(label, layout.rect));
            for (pane_id, content, frame, _, _) in frames.iter_mut() {
                if let Some(region) =
                    blank_frame_rect(Arc::make_mut(frame), *content, layout.rect, metrics, theme)
                {
                    occlusions.push((*pane_id, region.0, region.1, region.2, region.3));
                }
            }
            for (content, frame) in editor_frame.as_mut().into_iter().chain(diff_frame.as_mut()) {
                blank_frame_rect(Arc::make_mut(frame), *content, layout.rect, metrics, theme);
            }
            palette::build_palette(
                palette,
                &config.theme_name,
                window_size,
                theme,
                ui_font_size,
                scale,
                &mut quads,
                &mut labels,
            );
        }

        if occlusions != self.popup_occlusion {
            for (pane, _, _, _, _) in &self.popup_occlusion {
                self.dirty_panes.insert(*pane);
            }
            for (pane, _, _, _, _) in &occlusions {
                self.dirty_panes.insert(*pane);
            }
            self.popup_occlusion = occlusions;
        }

        let ime_target = self.ime_target();
        let ime_frame = match ime_target {
            Some(ImeTarget::Editor) => editor_frame
                .as_ref()
                .map(|(content, frame)| (0, *content, frame.as_ref())),
            Some(ImeTarget::Terminal(pane)) => frames
                .iter()
                .find(|(id, _, _, _, _)| *id == pane)
                .map(|(id, content, frame, _, _)| (id.0, *content, frame.as_ref())),
            _ => None,
        };
        let mut ime_occlusion = None;
        if let Some((id, content, frame)) = ime_frame
            && let Some(cursor) = frame.cursor
        {
            let x = content.x + cursor.col as f32 * metrics.width;
            let y = content.y + cursor.row as f32 * metrics.height;
            self.set_ime_cursor_area(x, y, metrics.width, metrics.height);
            if self.ime_preedit.is_some() {
                let area = Rect::new(content.x, y, content.width, metrics.height);
                let font = (metrics.height * 0.73).max(1.0);
                if let Some(rect) =
                    self.draw_ime_preedit(area, x, font, theme, &mut quads, &mut labels)
                {
                    ime_occlusion = Some((id, rect));
                }
            }
        }

        let ghost = self
            .ime_preedit
            .is_none()
            .then(|| self.ghost_text(config))
            .flatten();
        let ghost_pane = if ghost.is_some() {
            self.completion_view.as_ref().map(|view| view.pane)
        } else {
            None
        };

        let notice_occlusion = if let Some(toast) = &self.toast {
            let size = self.window.inner_size();
            let toast_font = (ui_font_size * 0.92).max(11.0 * scale);
            let text_w = self
                .renderer
                .measure_ui_text(&toast.message, toast_font, true);
            let width = (text_w + 34.0 * scale)
                .clamp(
                    160.0 * scale,
                    (440.0 * scale).min(size.width as f32 - 24.0 * scale),
                )
                .max(1.0);
            let height = (32.0 * scale).round();
            let x = ((size.width as f32 - width) * 0.5).round();
            let y = (size.height as f32 - height - 16.0 * scale).round();
            let rect = Rect::new(x, y, width, height);
            let accent = match toast.kind {
                ToastKind::Info => theme.accent,
                ToastKind::Success => theme.diff_add_text,
                ToastKind::Error => theme.diff_remove_text,
            };
            let border = (1.0 * scale).max(1.0);
            labels.retain(|label| !label_intersects_rect(label, rect));
            quads.push(Quad::rounded(
                x - 2.0 * scale,
                y + 3.0 * scale,
                width + 4.0 * scale,
                height + 3.0 * scale,
                8.0 * scale,
                [0.0, 0.0, 0.0, 0.36],
            ));
            quads.push(Quad::rounded(
                x - border,
                y - border,
                width + border * 2.0,
                height + border * 2.0,
                7.0 * scale,
                to_linear(ui::mix(theme.border, accent, 0.45), 1.0),
            ));
            quads.push(Quad::rounded(
                x,
                y,
                width,
                height,
                6.0 * scale,
                to_linear(theme.sidebar_background, 0.99),
            ));
            quads.push(Quad::rounded_corners(
                x,
                y,
                (3.5 * scale).max(3.0),
                height,
                [6.0 * scale, 0.0, 0.0, 6.0 * scale],
                to_linear(accent, 1.0),
            ));
            labels.push(Label {
                text: toast.message.clone(),
                x: x + 14.0 * scale,
                y: y + (height - toast_font * 1.32) * 0.5,
                width: (width - 24.0 * scale).max(1.0),
                font_size: toast_font,
                color: theme.foreground,
                bold: true,
            });
            Some(rect)
        } else {
            None
        };

        let mut scene_panes: Vec<PaneLayer<'_>> = frames
            .iter()
            .map(|(id, content, frame, _, dirty_rows)| PaneLayer {
                id: id.0,
                content: *content,
                frame: frame.as_ref(),
                dirty: self.dirty_panes.contains(id),
                dirty_rows: dirty_rows.clone(),
                scroll_shift: 0,
                ghost: if Some(*id) == ghost_pane {
                    ghost.clone()
                } else {
                    None
                },
                text_occlusion: ime_occlusion
                    .filter(|(pane, _)| *pane == id.0)
                    .map(|(_, rect)| rect)
                    .or(notice_occlusion),
                dimmed: multi_pane && *id != focused,
            })
            .collect();
        if let Some((content, frame)) = editor_gutter_frame.as_ref() {
            scene_panes.push(PaneLayer {
                id: EDITOR_GUTTER_LAYER_ID,
                content: *content,
                frame: frame.as_ref(),
                dirty: self.editor_gutter_dirty,
                dirty_rows: self.editor_gutter_dirty_rows.clone(),
                scroll_shift: self.editor_gutter_scroll_shift,
                ghost: None,
                text_occlusion: None,
                dimmed: false,
            });
        }
        if let Some((content, frame)) = diff_frame.as_ref().or(editor_frame.as_ref()) {
            scene_panes.push(PaneLayer {
                id: 0,
                content: *content,
                frame: frame.as_ref(),
                dirty: self.editor_dirty,
                dirty_rows: if diff_frame.is_some() {
                    None
                } else {
                    self.editor_dirty_rows.clone()
                },
                scroll_shift: if diff_frame.is_some() {
                    0
                } else {
                    self.editor_scroll_shift
                },
                ghost: None,
                text_occlusion: ime_occlusion
                    .filter(|(pane, _)| *pane == 0)
                    .map(|(_, rect)| rect)
                    .or(notice_occlusion),
                dimmed: false,
            });
        }

        let scene = Scene {
            panes: scene_panes,
            labels,
            quads,
            images: Vec::new(),
            overlay_quads: Vec::new(),
        };

        if let Err(error) = self.renderer.render(&scene, theme) {
            log::error!("render failed: {error:#}");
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

        self.dirty_panes.clear();
        self.editor_dirty = false;
        self.editor_dirty_rows = None;
        self.editor_scroll_shift = 0;
        self.editor_gutter_dirty = false;
        self.editor_gutter_dirty_rows = None;
        self.editor_gutter_scroll_shift = 0;
    }

    fn set_ime_cursor_area(&self, x: f32, y: f32, width: f32, height: f32) {
        if self.ime_enabled {
            self.window.set_ime_cursor_area(
                PhysicalPosition::new(x as f64, y as f64),
                PhysicalSize::new(width.ceil() as u32, height.ceil() as u32),
            );
        }
    }

    fn draw_ime_preedit(
        &mut self,
        area: Rect,
        cursor_x: f32,
        font: f32,
        theme: &Theme,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
    ) -> Option<Rect> {
        let preedit = self.ime_preedit.as_ref()?;
        if area.width < 2.0 {
            return None;
        }
        let padding = 2.0;
        let text_width = self.renderer.measure_ui_text(&preedit.text, font, false);
        let width = (text_width + padding * 2.0).min(area.width);
        let x = cursor_x.clamp(area.x, area.right() - width);
        let rect = Rect::new(x, area.y, width, area.height);
        quads.push(Quad::new(
            x,
            rect.y,
            width,
            rect.height,
            to_linear(theme.sidebar_background, 1.0),
        ));
        quads.push(Quad::new(
            x,
            rect.bottom() - 1.0,
            width,
            1.0,
            to_linear(theme.accent, 1.0),
        ));
        if let Some((start, end)) = preedit.cursor {
            let text_start = x + padding;
            let max_x = (rect.right() - 1.0).max(text_start);
            let mut cursor_x = |offset| {
                let prefix = preedit.text.get(..offset).unwrap_or_default();
                (text_start + self.renderer.measure_ui_text(prefix, font, false)).min(max_x)
            };
            let left = cursor_x(start.min(end));
            let right = cursor_x(start.max(end));
            quads.push(Quad::new(
                left,
                rect.y,
                (right - left).max(1.0),
                rect.height - 1.0,
                to_linear(theme.accent, if start == end { 0.9 } else { 0.4 }),
            ));
        }
        labels.push(Label {
            text: preedit.text.clone(),
            x: x + padding,
            y: rect.y + (rect.height - font * 1.25) * 0.5,
            width: (width - padding * 2.0).max(1.0),
            font_size: font,
            color: theme.foreground,
            bold: false,
        });
        Some(rect)
    }

    fn build_pane_topbars(
        &self,
        theme: &Theme,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
        scale: f32,
        ui_font_size: f32,
        focused: PaneId,
    ) {
        let show_maximize = self.show_maximize_button();
        let zoomed = self.workspace.active_tab().and_then(|tab| tab.zoomed);
        let title_font = (ui_font_size * 0.82).max(10.0);
        let line_height = title_font * 1.3;

        for pane_layout in &self.view.panes {
            let bar = pane_layout.topbar;
            if bar.width <= 1.0 || bar.height <= 1.0 {
                continue;
            }
            let topbar = topbar_layout(bar, scale, show_maximize);
            let is_focused = pane_layout.id == focused;
            let border_color = if is_focused {
                theme.accent
            } else {
                theme.border
            };
            let border = if is_focused {
                (2.0 * scale).max(1.0)
            } else {
                scale.max(1.0)
            };

            quads.push(Quad::new(
                bar.x,
                bar.y,
                bar.width,
                bar.height,
                to_linear(theme.sidebar_background, 1.0),
            ));
            quads.push(Quad::new(
                bar.x,
                bar.bottom() - border,
                bar.width,
                border,
                to_linear(border_color, 1.0),
            ));

            let title = self
                .workspace
                .pane(pane_layout.id)
                .and_then(|pane| pane_label(pane, &self.shells))
                .or_else(|| {
                    self.pending_spawns
                        .get(&pane_layout.id)
                        .and_then(|spawn| self.shells.get(&spawn.profile_id))
                        .map(|profile| profile.short.clone())
                })
                .unwrap_or_else(|| "Terminal".to_owned());
            labels.push(Label {
                text: title,
                x: topbar.title.x,
                y: topbar.title.y + (topbar.title.height - line_height) / 2.0,
                width: topbar.title.width,
                font_size: title_font,
                color: if is_focused {
                    theme.sidebar_text
                } else {
                    theme.sidebar_text_dim
                },
                bold: is_focused,
            });

            let hovered = self
                .topbar_hover
                .and_then(|(pane, button)| (pane == pane_layout.id).then_some(button))
                .flatten();
            let icon_color = if is_focused {
                theme.sidebar_text
            } else {
                theme.sidebar_text_dim
            };

            if let Some(maximize) = topbar.maximize {
                if hovered == Some(TopbarButton::Maximize) {
                    push_topbar_hover(quads, maximize, scale, theme);
                }
                let color = if hovered == Some(TopbarButton::Maximize) {
                    theme.foreground
                } else {
                    icon_color
                };
                push_maximize_icon(
                    quads,
                    maximize,
                    scale,
                    zoomed == Some(pane_layout.id),
                    color,
                );
            }

            if hovered == Some(TopbarButton::Close) {
                push_topbar_hover(quads, topbar.close, scale, theme);
            }
            let close_color = if hovered == Some(TopbarButton::Close) {
                theme.diff_remove_text
            } else {
                icon_color
            };
            push_close_icon(quads, topbar.close, scale, close_color);
        }
    }

    fn build_pane_drag_highlight(&self, quads: &mut Vec<Quad>, theme: &Theme, scale: f32) {
        let Some(target) = self.pane_drag_target else {
            return;
        };
        let outline = (2.0 * scale).max(1.0);
        let accent = to_linear(theme.accent, 1.0);
        let fill = to_linear(theme.accent, 0.18);

        match target {
            PaneDragTarget::Swap { tab, pane } => {
                if self.workspace.active_tab_id() != Some(tab) {
                    return;
                }
                let Some(layout) = self.view.panes.iter().find(|layout| layout.id == pane) else {
                    return;
                };
                quads.push(Quad::new(
                    layout.outer.x,
                    layout.outer.y,
                    layout.outer.width,
                    layout.outer.height,
                    to_linear(theme.accent, 0.08),
                ));
                push_rect_outline(quads, layout.outer, outline, accent);
            }
            PaneDragTarget::MoveSide {
                tab,
                pane,
                direction,
            } => {
                if self.workspace.active_tab_id() != Some(tab) {
                    return;
                }
                let Some(layout) = self.view.panes.iter().find(|layout| layout.id == pane) else {
                    return;
                };
                let outer = layout.outer;
                let half = match direction {
                    SplitDirection::Left => {
                        Rect::new(outer.x, outer.y, outer.width * 0.5, outer.height)
                    }
                    SplitDirection::Right => Rect::new(
                        outer.x + outer.width * 0.5,
                        outer.y,
                        outer.width * 0.5,
                        outer.height,
                    ),
                    SplitDirection::Up => {
                        Rect::new(outer.x, outer.y, outer.width, outer.height * 0.5)
                    }
                    SplitDirection::Down => Rect::new(
                        outer.x,
                        outer.y + outer.height * 0.5,
                        outer.width,
                        outer.height * 0.5,
                    ),
                };
                quads.push(Quad::new(half.x, half.y, half.width, half.height, fill));
                match direction {
                    SplitDirection::Left => {
                        quads.push(Quad::new(outer.x, outer.y, outline, outer.height, accent))
                    }
                    SplitDirection::Right => quads.push(Quad::new(
                        outer.right() - outline,
                        outer.y,
                        outline,
                        outer.height,
                        accent,
                    )),
                    SplitDirection::Up => {
                        quads.push(Quad::new(outer.x, outer.y, outer.width, outline, accent))
                    }
                    SplitDirection::Down => quads.push(Quad::new(
                        outer.x,
                        outer.bottom() - outline,
                        outer.width,
                        outline,
                        accent,
                    )),
                }
            }
            PaneDragTarget::Tab(tab) => {
                for row in &self.view.sidebar.rows {
                    let SidebarRow::Workspace(item) = row else {
                        continue;
                    };
                    if item.tab != tab {
                        continue;
                    }
                    quads.push(Quad::new(
                        item.rect.x,
                        item.rect.y,
                        item.rect.width,
                        item.rect.height,
                        to_linear(theme.accent, 0.22),
                    ));
                    push_rect_outline(quads, item.rect, outline, accent);
                    break;
                }
            }
        }
    }

    fn build_sidebar_chrome(
        &self,
        theme: &Theme,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
        ui_font_size: f32,
        header_font_size: f32,
    ) {
        let layout = &self.view.sidebar;
        if layout.rect.width <= 0.0 {
            return;
        }

        let scale = self.renderer.scale_factor() as f32;

        quads.push(Quad::new(
            layout.rect.x,
            layout.rect.y,
            layout.rect.width,
            layout.rect.height,
            to_linear(theme.sidebar_background, 1.0),
        ));
        let dragging_sidebar = matches!(self.drag, Some(DragState::Sidebar));
        let border_active = dragging_sidebar || self.sidebar_divider_hovered;
        let border_width = if border_active {
            (2.0 * scale).round().max(1.0)
        } else {
            1.0
        };
        let border_color = if border_active {
            theme.accent
        } else {
            theme.border
        };
        quads.push(Quad::new(
            layout.rect.right() - border_width,
            layout.rect.y,
            border_width,
            layout.rect.height,
            to_linear(border_color, 1.0),
        ));
        if layout.header.height > 0.0 {
            quads.push(Quad::new(
                layout.rect.x,
                layout.header.bottom() - 1.0,
                layout.rect.width,
                1.0,
                to_linear(theme.border, 1.0),
            ));
        }

        if layout.collapsed {
            let chevron_size = ui_font_size * 0.95;
            labels.push(Label {
                text: "»".into(),
                x: layout.rect.x + (layout.rect.width - chevron_size * 0.55) / 2.0,
                y: layout.rect.y + layout.padding,
                width: layout.rect.width,
                font_size: chevron_size,
                color: theme.sidebar_text_dim,
                bold: false,
            });
            return;
        }

        let header_line_height = header_font_size * 1.35;
        let title = if layout.profile_menu {
            "New terminal"
        } else {
            match layout.mode {
                SidebarMode::Terminals => "Sessions",
                SidebarMode::Files => "Files",
            }
        };
        labels.push(Label {
            text: title.into(),
            x: layout.header_label.x,
            y: layout.header.y + (layout.header.height - header_line_height) / 2.0,
            width: layout.header_label.width,
            font_size: header_font_size,
            color: theme.sidebar_text_dim,
            bold: true,
        });

        let collapse_hovered = self.sidebar_header_hover == Some(SidebarHeaderButton::Collapse);
        if collapse_hovered {
            quads.push(Quad::rounded(
                layout.collapse_button.x,
                layout.collapse_button.y,
                layout.collapse_button.width,
                layout.collapse_button.height,
                5.0 * scale,
                to_linear(theme.sidebar_hover, 1.0),
            ));
        }
        let collapse_size = ui_font_size * 0.95;
        labels.push(Label {
            text: "«".into(),
            x: layout.collapse_button.x
                + (layout.collapse_button.width - collapse_size * 0.55) / 2.0,
            y: layout.collapse_button.y
                + (layout.collapse_button.height - collapse_size * 1.35) / 2.0,
            width: layout.collapse_button.width,
            font_size: collapse_size,
            color: if collapse_hovered {
                theme.sidebar_text
            } else {
                theme.sidebar_text_dim
            },
            bold: false,
        });

        let mode_hovered = self.sidebar_header_hover == Some(SidebarHeaderButton::Mode);
        quads.push(Quad::rounded(
            layout.mode_button.x,
            layout.mode_button.y,
            layout.mode_button.width,
            layout.mode_button.height,
            5.0 * scale,
            to_linear(
                if mode_hovered {
                    theme.sidebar_active
                } else {
                    theme.sidebar_hover
                },
                1.0,
            ),
        ));
        let mode_size = ui_font_size * 0.9;
        let mode_label = match layout.mode {
            SidebarMode::Terminals => "E",
            SidebarMode::Files => "T",
        };
        labels.push(Label {
            text: mode_label.into(),
            x: layout.mode_button.x + (layout.mode_button.width - mode_size * 0.55) / 2.0,
            y: layout.mode_button.y + (layout.mode_button.height - mode_size * 1.35) / 2.0,
            width: layout.mode_button.width,
            font_size: mode_size,
            color: theme.accent,
            bold: true,
        });

        let new_hovered = self.sidebar_header_hover == Some(SidebarHeaderButton::New);
        if new_hovered {
            quads.push(Quad::rounded(
                layout.new_button.x,
                layout.new_button.y,
                layout.new_button.width,
                layout.new_button.height,
                5.0 * scale,
                to_linear(theme.sidebar_hover, 1.0),
            ));
        }
        let action_size = ui_font_size * 1.15;
        let action_label = match layout.mode {
            SidebarMode::Terminals => "+",
            SidebarMode::Files => "↻",
        };
        labels.push(Label {
            text: action_label.into(),
            x: layout.new_button.x + (layout.new_button.width - action_size * 0.55) / 2.0,
            y: layout.new_button.y + (layout.new_button.height - action_size * 1.35) / 2.0,
            width: layout.new_button.width,
            font_size: action_size,
            color: theme.accent,
            bold: new_hovered,
        });

        if layout.mode == SidebarMode::Terminals {
            let profiles_hovered = self.sidebar_header_hover == Some(SidebarHeaderButton::Profiles);
            if profiles_hovered || layout.profile_menu {
                quads.push(Quad::rounded(
                    layout.profile_button.x,
                    layout.profile_button.y,
                    layout.profile_button.width,
                    layout.profile_button.height,
                    4.0 * scale,
                    to_linear(
                        if layout.profile_menu {
                            theme.sidebar_active
                        } else {
                            theme.sidebar_hover
                        },
                        1.0,
                    ),
                ));
            }
            let chevron_size = ui_font_size * 0.9;
            labels.push(Label {
                text: "▾".into(),
                x: layout.profile_button.x
                    + (layout.profile_button.width - chevron_size * 0.55) / 2.0,
                y: layout.profile_button.y
                    + (layout.profile_button.height - chevron_size * 1.35) / 2.0,
                width: layout.profile_button.width,
                font_size: chevron_size,
                color: if layout.profile_menu || profiles_hovered {
                    theme.accent
                } else {
                    theme.sidebar_text_dim
                },
                bold: layout.profile_menu,
            });
        }

        if layout.profile_menu {
            let default_index = self.shells.index_of(&self.shells.default_id);
            for item in &layout.profile_items {
                let Some(profile) = self.shells.profiles.get(item.index) else {
                    continue;
                };
                let hovered = self.sidebar.hovered_profile == Some(item.index);
                let selected = self.sidebar.profile_selected == item.index;
                if hovered || selected {
                    quads.push(Quad::rounded(
                        item.rect.x + 4.0 * scale,
                        item.rect.y + 1.0 * scale,
                        (item.rect.width - 8.0 * scale).max(1.0),
                        (item.rect.height - 2.0 * scale).max(1.0),
                        5.0 * scale,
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
                    quads.push(Quad::rounded(
                        item.rect.x + 5.0 * scale,
                        item.rect.y + 5.0 * scale,
                        (2.5 * scale).max(2.0),
                        (item.rect.height - 10.0 * scale).max(4.0),
                        2.0 * scale,
                        to_linear(theme.accent, 1.0),
                    ));
                }

                let is_default = Some(item.index) == default_index;
                labels.push(Label {
                    text: profile.name.clone(),
                    x: item.rect.x + 10.0 * scale,
                    y: item.rect.y + (item.rect.height - ui_font_size * 1.35) / 2.0,
                    width: (item.rect.width - 68.0 * scale).max(1.0),
                    font_size: ui_font_size * 0.88,
                    color: if selected || is_default {
                        theme.sidebar_text
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: selected || is_default,
                });
                labels.push(Label {
                    text: profile.short.clone(),
                    x: item.rect.right() - 52.0 * scale,
                    y: item.rect.y + (item.rect.height - ui_font_size * 1.35) / 2.0,
                    width: 42.0 * scale,
                    font_size: ui_font_size * 0.7,
                    color: if is_default {
                        theme.accent
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: false,
                });
            }

            if self.shells.profiles.is_empty() {
                labels.push(Label {
                    text: "No shells detected".into(),
                    x: layout.list.x + layout.padding,
                    y: layout.list.y + layout.padding,
                    width: (layout.list.width - layout.padding * 2.0).max(1.0),
                    font_size: ui_font_size * 0.85,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            }
            return;
        }

        if layout.mode == SidebarMode::Files {
            let can_go_up = self.explorer.root.parent().is_some();
            quads.push(Quad::rounded(
                layout.back_button.x,
                layout.back_button.y,
                layout.back_button.width,
                layout.back_button.height,
                4.0 * scale,
                to_linear(
                    if can_go_up {
                        theme.sidebar_hover
                    } else {
                        theme.background
                    },
                    1.0,
                ),
            ));
            let back_font = ui_font_size * 0.9;
            labels.push(Label {
                text: "←".into(),
                x: layout.back_button.x + (layout.back_button.width - back_font * 0.55) / 2.0,
                y: layout.back_button.y + (layout.back_button.height - back_font * 1.35) / 2.0,
                width: layout.back_button.width,
                font_size: back_font,
                color: if can_go_up {
                    theme.accent
                } else {
                    theme.sidebar_text_dim
                },
                bold: false,
            });

            let path_font = ui_font_size * 0.82;
            let path_line = path_font * 1.35;
            labels.push(Label {
                text: self.explorer.display_root(),
                x: layout.path_rect.x,
                y: layout.path_rect.y + (layout.path_rect.height - path_line) / 2.0,
                width: layout.path_rect.width,
                font_size: path_font,
                color: theme.sidebar_text_dim,
                bold: false,
            });
        }

        let line_height = ui_font_size * 1.35;

        match layout.mode {
            SidebarMode::Terminals => {
                let hovered_tab = self.sidebar.hovered;
                let hovered_pane = self.sidebar.hovered_pane;
                let cx = self.cursor_position.x as f32;
                let cy = self.cursor_position.y as f32;

                for row in &layout.rows {
                    match row {
                        SidebarRow::Workspace(item) => {
                            let is_hovered = Some(item.tab) == hovered_tab;
                            let card_x = item.rect.x + 4.0 * scale;
                            let card_w = (item.rect.width - 8.0 * scale).max(1.0);
                            if item.is_active || is_hovered {
                                let background = if item.is_active {
                                    theme.sidebar_active
                                } else {
                                    theme.sidebar_hover
                                };
                                quads.push(Quad::rounded(
                                    card_x,
                                    item.rect.y + 1.0 * scale,
                                    card_w,
                                    (item.rect.height - 2.0 * scale).max(1.0),
                                    5.0 * scale,
                                    to_linear(background, 1.0),
                                ));
                            }
                            if item.is_active {
                                quads.push(Quad::rounded(
                                    card_x + 1.0 * scale,
                                    item.rect.y + 5.0 * scale,
                                    (2.5 * scale).max(2.0),
                                    (item.rect.height - 10.0 * scale).max(4.0),
                                    2.0 * scale,
                                    to_linear(theme.accent, 1.0),
                                ));
                            }

                            let tab = self.workspace.tabs.iter().find(|tab| tab.id == item.tab);
                            let is_pinned = tab.is_some_and(|tab| tab.pinned);

                            if item.pane_count > 1 {
                                let chevron_size = ui_font_size * 0.82;
                                labels.push(Label {
                                    text: if item.expanded { "▾" } else { "▸" }.into(),
                                    x: item.toggle.x
                                        + (item.toggle.width - chevron_size * 0.55) / 2.0,
                                    y: item.toggle.y
                                        + (item.toggle.height - chevron_size * 1.35) / 2.0,
                                    width: item.toggle.width,
                                    font_size: chevron_size,
                                    color: if item.is_active {
                                        theme.accent
                                    } else {
                                        theme.sidebar_text_dim
                                    },
                                    bold: false,
                                });
                            }

                            let renaming =
                                self.rename.as_ref().filter(|rename| rename.tab == item.tab);
                            let (title, title_color, title_bold) = match renaming {
                                Some(rename) => (format!("{}▌", rename.text), theme.accent, true),
                                None => {
                                    let raw = tab.map(|tab| tab.title.clone()).unwrap_or_default();
                                    let display =
                                        if is_pinned { format!("◆ {raw}") } else { raw };
                                    (
                                        display,
                                        if item.is_active {
                                            theme.sidebar_text
                                        } else if is_pinned {
                                            ui::mix(theme.sidebar_text, theme.accent, 0.25)
                                        } else {
                                            theme.sidebar_text_dim
                                        },
                                        item.is_active || is_pinned,
                                    )
                                }
                            };
                            labels.push(Label {
                                text: title,
                                x: item.label.x,
                                y: item.label.y + (item.label.height - line_height) / 2.0,
                                width: item.label.width,
                                font_size: ui_font_size,
                                color: title_color,
                                bold: title_bold,
                            });

                            if item.pane_count > 1 {
                                labels.push(Label {
                                    text: item.pane_count.to_string(),
                                    x: item.close.x - 20.0 * scale,
                                    y: item.close.y
                                        + (item.close.height - ui_font_size * 1.35) / 2.0,
                                    width: 16.0 * scale,
                                    font_size: ui_font_size * 0.72,
                                    color: theme.sidebar_text_dim,
                                    bold: false,
                                });
                            }

                            if let Some(state) = self.tab_agent_state(item.tab) {
                                push_agent_dot(
                                    &mut *quads,
                                    item.close.x - 36.0 * scale,
                                    item.rect.y + item.rect.height / 2.0,
                                    scale,
                                    agent_state_color(theme, &state),
                                );
                            }

                            if is_hovered || item.is_active {
                                let close_hot = item.close.contains(cx, cy);
                                push_close_icon(
                                    &mut *quads,
                                    item.close,
                                    scale,
                                    if close_hot {
                                        theme.diff_remove_text
                                    } else if is_hovered {
                                        theme.sidebar_text
                                    } else {
                                        theme.sidebar_text_dim
                                    },
                                );
                            }
                        }
                        SidebarRow::Pane(item) => {
                            let is_hovered = Some(item.pane) == hovered_pane;
                            if item.is_focused || is_hovered {
                                let background = if item.is_focused {
                                    theme.sidebar_active
                                } else {
                                    theme.sidebar_hover
                                };
                                quads.push(Quad::rounded(
                                    item.rect.x + 14.0 * scale,
                                    item.rect.y + 1.0 * scale,
                                    (item.rect.width - 18.0 * scale).max(1.0),
                                    (item.rect.height - 2.0 * scale).max(1.0),
                                    5.0 * scale,
                                    to_linear(background, 1.0),
                                ));
                            }
                            if item.is_focused {
                                quads.push(Quad::rounded(
                                    item.rect.x + 15.0 * scale,
                                    item.rect.y + 5.0 * scale,
                                    (2.5 * scale).max(2.0),
                                    (item.rect.height - 10.0 * scale).max(4.0),
                                    2.0 * scale,
                                    to_linear(theme.accent, 1.0),
                                ));
                            }

                            let connector_size = ui_font_size * 0.9;
                            labels.push(Label {
                                text: if item.last { "└" } else { "├" }.into(),
                                x: item.rect.x + 20.0 * scale,
                                y: item.rect.y + (item.rect.height - connector_size * 1.35) / 2.0,
                                width: 16.0 * scale,
                                font_size: connector_size,
                                color: theme.sidebar_text_dim,
                                bold: false,
                            });

                            let pane = self.workspace.pane(item.pane);
                            let profile_id =
                                pane.map(|pane| pane.profile_id.as_str()).or_else(|| {
                                    self.pending_spawns
                                        .get(&item.pane)
                                        .map(|spawn| spawn.profile_id.as_str())
                                });
                            let profile = profile_id
                                .and_then(|id| self.shells.get(id))
                                .map(|profile| profile.short.as_str())
                                .unwrap_or("sh");
                            let title = pane
                                .and_then(|pane| pane.title.clone())
                                .filter(|title| !title.is_empty())
                                .unwrap_or_else(|| profile.to_owned());

                            labels.push(Label {
                                text: title,
                                x: item.label.x,
                                y: item.label.y
                                    + (item.label.height - ui_font_size * 0.88 * 1.35) / 2.0,
                                width: item.label.width,
                                font_size: ui_font_size * 0.88,
                                color: if item.is_focused {
                                    theme.sidebar_text
                                } else {
                                    theme.sidebar_text_dim
                                },
                                bold: item.is_focused,
                            });

                            if let Some(state) = self.pane_agent_state(item.pane) {
                                push_agent_dot(
                                    &mut *quads,
                                    item.close.x - 26.0 * scale,
                                    item.rect.y + item.rect.height / 2.0,
                                    scale,
                                    agent_state_color(theme, &state),
                                );
                            }

                            if is_hovered || item.is_focused {
                                let close_hot = item.close.contains(cx, cy);
                                push_close_icon(
                                    &mut *quads,
                                    item.close,
                                    scale,
                                    if close_hot {
                                        theme.diff_remove_text
                                    } else if is_hovered {
                                        theme.sidebar_text
                                    } else {
                                        theme.sidebar_text_dim
                                    },
                                );
                            }
                        }
                    }
                }
            }
            SidebarMode::Files => {
                let hovered = self.sidebar.hovered_file;
                let file_font = ui_font_size * 0.92;

                for item in &layout.file_items {
                    let Some(row) = self.explorer.rows.get(item.row) else {
                        continue;
                    };

                    let is_hovered = Some(item.row) == hovered;
                    let is_open = self
                        .editor
                        .as_ref()
                        .is_some_and(|editor| editor.path == row.path);

                    if is_hovered || is_open {
                        let background = if is_open {
                            theme.sidebar_active
                        } else {
                            theme.sidebar_hover
                        };
                        quads.push(Quad::rounded(
                            item.rect.x + 4.0 * scale,
                            item.rect.y + 1.0 * scale,
                            (item.rect.width - 8.0 * scale).max(1.0),
                            (item.rect.height - 2.0 * scale).max(1.0),
                            5.0 * scale,
                            to_linear(background, 1.0),
                        ));
                    }

                    if is_open {
                        quads.push(Quad::rounded(
                            item.rect.x + 5.0 * scale,
                            item.rect.y + 4.0 * scale,
                            (2.5 * scale).max(2.0),
                            (item.rect.height - 8.0 * scale).max(4.0),
                            2.0 * scale,
                            to_linear(theme.accent, 1.0),
                        ));
                    }

                    let usable_w = (item.rect.right() - item.label.x - 6.0 * scale).max(1.0);
                    let max_indent = (usable_w - 96.0 * scale).max(0.0);
                    let indent = (row.depth as f32 * 12.0 * scale).min(max_indent);
                    let icon = if row.is_dir {
                        if row.expanded { "▾" } else { "▸" }
                    } else {
                        "·"
                    };
                    let x = item.label.x + indent;
                    let width = (usable_w - indent).max(1.0);

                    labels.push(Label {
                        text: format!("{icon} {}", row.name),
                        x,
                        y: item.label.y + (item.label.height - file_font * 1.35) / 2.0,
                        width,
                        font_size: file_font,
                        color: if is_open {
                            theme.sidebar_text
                        } else {
                            theme.sidebar_text_dim
                        },
                        bold: is_open,
                    });
                }

                if self.explorer.rows.is_empty() {
                    let message = self
                        .explorer
                        .error
                        .clone()
                        .unwrap_or_else(|| "empty directory".into());
                    labels.push(Label {
                        text: message,
                        x: layout.list.x + layout.padding,
                        y: layout.list.y + layout.padding,
                        width: (layout.list.width - layout.padding * 2.0).max(1.0),
                        font_size: ui_font_size * 0.85,
                        color: theme.sidebar_text_dim,
                        bold: false,
                    });
                }
            }
        }

        if layout.max_scroll > 0.0 {
            let total_height = (layout.list.height + layout.max_scroll).round().max(1.0) as usize;
            let visible_height = layout.list.height.round().max(1.0) as usize;
            let scroll_offset = self.sidebar.scroll.clamp(0.0, layout.max_scroll).round() as usize;
            ui::scrollbar(
                quads,
                layout.list,
                scroll_offset,
                total_height,
                visible_height,
                theme,
                scale,
            );
        }
    }

    fn build_title_bar(
        &mut self,
        theme: &Theme,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
        scale: f32,
        ui_font_size: f32,
    ) {
        let layout = self.view.title_bar;
        if layout.rect.width <= 1.0 || layout.rect.height <= 1.0 {
            return;
        }

        quads.push(Quad::new(
            layout.rect.x,
            layout.rect.y,
            layout.rect.width,
            layout.rect.height,
            to_linear(theme.sidebar_background, 1.0),
        ));
        if layout.rect.x > 0.0 {
            quads.push(Quad::new(
                layout.rect.x,
                layout.rect.y,
                1.0,
                layout.rect.height,
                to_linear(theme.border, 1.0),
            ));
        }
        quads.push(Quad::new(
            layout.rect.x,
            layout.rect.bottom() - 1.0,
            layout.rect.width,
            1.0,
            to_linear(theme.border, 1.0),
        ));

        push_app_icon(quads, layout.icon);

        let line_height = ui_font_size * 1.35;
        let app_name = if self.session_transient {
            "F-Terminal · Session not saved"
        } else {
            "F-Terminal"
        };
        let app_width = self
            .renderer
            .measure_ui_text(app_name, ui_font_size, true)
            .min(layout.title.width)
            .max(1.0);
        labels.push(Label {
            text: app_name.into(),
            x: layout.title.x,
            y: layout.title.y + (layout.title.height - line_height) / 2.0,
            width: app_width,
            font_size: ui_font_size,
            color: theme.sidebar_text,
            bold: true,
        });
        if !cfg!(target_os = "macos")
            && let Some(tab) = self.workspace.active_tab()
        {
            let x = layout.title.x + app_width + (10.0 * scale);
            if x < layout.title.right() - 10.0 * scale {
                labels.push(Label {
                    text: tab.title.clone(),
                    x,
                    y: layout.title.y + (layout.title.height - line_height) / 2.0,
                    width: (layout.title.right() - x).max(1.0),
                    font_size: ui_font_size * 0.92,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            }
        }

        // Compact quick-launcher chips on the right of the titlebar.
        let chip_font = (ui_font_size * 0.78).max(9.5 * scale);
        let chip_line = chip_font * 1.3;
        let chip_border = (1.0 * scale).max(1.0);
        let attention_agents = self.agent_snapshot.attention_count();
        let any_agents = !self.agent_snapshot.rows.is_empty();
        let palette_label = if cfg!(target_os = "macos") {
            "⌘⇧P Cmd"
        } else {
            "Ctrl+P"
        };
        let chips: [(TitleButton, Rect, &str, bool); 5] = [
            (TitleButton::Palette, layout.palette, palette_label, false),
            (TitleButton::Git, layout.git, "Git", false),
            (TitleButton::Review, layout.review, "Review", false),
            (TitleButton::Agents, layout.agents, "Agents", false),
            (TitleButton::Ide, layout.ide, "IDE", true),
        ];
        for (btn, rect, text, accented) in chips {
            if rect.width <= 1.0 || rect.height <= 1.0 {
                continue;
            }
            let hovered = self.title_hover == Some(btn)
                || (btn == TitleButton::Palette && self.palette.is_some());
            let radius = 5.0 * scale;
            let border_color = if hovered {
                theme.accent
            } else if accented {
                ui::mix(theme.border, theme.accent, 0.5)
            } else {
                theme.border
            };
            let fill_color = if hovered {
                theme.sidebar_active
            } else if accented {
                ui::mix(theme.sidebar_background, theme.accent, 0.14)
            } else {
                ui::mix(theme.sidebar_background, theme.sidebar_hover, 0.55)
            };
            quads.push(Quad::rounded(
                rect.x - chip_border,
                rect.y - chip_border,
                rect.width + chip_border * 2.0,
                rect.height + chip_border * 2.0,
                radius + chip_border,
                to_linear(border_color, 0.9),
            ));
            quads.push(Quad::rounded(
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                radius,
                to_linear(fill_color, 1.0),
            ));
            let text_w = self
                .renderer
                .measure_ui_text(text, chip_font, accented || hovered);
            let show_agent_dot = btn == TitleButton::Agents && any_agents;
            let dot_pad = if show_agent_dot { 8.0 * scale } else { 0.0 };
            let text_x = (rect.x + (rect.width - text_w - dot_pad) * 0.5 + dot_pad)
                .max(rect.x + 4.0 * scale);
            if show_agent_dot {
                let dot_color = if attention_agents > 0 {
                    theme.accent
                } else {
                    theme.diff_add_text
                };
                let dot = (5.0 * scale).max(4.0);
                quads.push(Quad::rounded(
                    text_x - dot - 4.0 * scale,
                    rect.y + (rect.height - dot) * 0.5,
                    dot,
                    dot,
                    dot * 0.5,
                    to_linear(dot_color, 1.0),
                ));
            }
            labels.push(Label {
                text: text.to_owned(),
                x: text_x,
                y: rect.y + (rect.height - chip_line) * 0.5,
                width: (rect.right() - text_x - 3.0 * scale).max(1.0),
                font_size: chip_font,
                color: if accented || hovered {
                    if accented && !hovered {
                        theme.accent
                    } else {
                        theme.foreground
                    }
                } else {
                    theme.sidebar_text_dim
                },
                bold: accented || hovered,
            });
        }

        let about_active = self.about_open || self.title_hover == Some(TitleButton::About);
        if about_active {
            quads.push(Quad::rounded(
                layout.about.x,
                layout.about.y,
                layout.about.width,
                layout.about.height,
                5.0 * scale,
                to_linear(
                    if self.about_open {
                        theme.sidebar_active
                    } else {
                        theme.sidebar_hover
                    },
                    1.0,
                ),
            ));
        }
        let about_font = ui_font_size * 1.1;
        labels.push(Label {
            text: "?".into(),
            x: layout.about.x + (layout.about.width - about_font * 0.55) / 2.0,
            y: layout.about.y + (layout.about.height - about_font * 1.35) / 2.0,
            width: layout.about.width,
            font_size: about_font,
            color: if self.about_open {
                theme.accent
            } else if about_active {
                theme.sidebar_text
            } else {
                theme.sidebar_text_dim
            },
            bold: self.about_open,
        });

        if !cfg!(target_os = "macos") {
            let maximized = self.window.is_maximized();
            let controls = [
                (TitleButton::Minimize, layout.minimize),
                (TitleButton::Maximize, layout.maximize),
                (TitleButton::Close, layout.close),
            ];
            for (button, rect) in controls {
                let hovered = self.title_hover == Some(button);
                if hovered {
                    quads.push(Quad::new(
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        to_linear(
                            if button == TitleButton::Close {
                                Rgb {
                                    r: 0xc4,
                                    g: 0x2b,
                                    b: 0x1c,
                                }
                            } else {
                                theme.sidebar_hover
                            },
                            1.0,
                        ),
                    ));
                }
                let color = if hovered {
                    theme.sidebar_text
                } else {
                    theme.sidebar_text_dim
                };
                match button {
                    TitleButton::Minimize => {
                        push_minimize_icon(&mut *quads, rect, scale, color);
                    }
                    TitleButton::Maximize => {
                        push_maximize_icon(&mut *quads, rect, scale, maximized, color);
                    }
                    TitleButton::Close => {
                        let extent = (11.0 * scale).max(7.0);
                        push_close_icon(
                            &mut *quads,
                            Rect::new(
                                rect.x + (rect.width - extent) / 2.0,
                                rect.y + (rect.height - extent) / 2.0,
                                extent,
                                extent,
                            ),
                            scale,
                            color,
                        );
                    }
                    TitleButton::Palette
                    | TitleButton::Git
                    | TitleButton::Review
                    | TitleButton::Agents
                    | TitleButton::Ide
                    | TitleButton::About => {}
                }
            }
        }
    }

    fn build_about_popup(
        &mut self,
        layout: AboutLayout,
        theme: &Theme,
        quads: &mut Vec<Quad>,
        labels: &mut Vec<Label>,
        scale: f32,
        ui_font_size: f32,
    ) {
        let rect = layout.rect;
        let border = (1.0 * scale).max(1.0);
        quads.push(Quad::rounded(
            rect.x - border,
            rect.y - border,
            rect.width + border * 2.0,
            rect.height + border * 2.0,
            9.0 * scale,
            to_linear(theme.border, 1.0),
        ));
        quads.push(Quad::rounded(
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            8.0 * scale,
            to_linear(theme.sidebar_background, 1.0),
        ));
        quads.push(Quad::rounded(
            rect.x,
            rect.y,
            rect.width,
            (2.0 * scale).max(1.0),
            1.0 * scale,
            to_linear(theme.accent, 1.0),
        ));

        let padding = (14.0 * scale).max(8.0);
        let icon_size = (40.0 * scale).min(rect.height - padding * 2.0);
        let icon = Rect::new(rect.x + padding, rect.y + padding, icon_size, icon_size);
        push_app_icon(&mut *quads, icon);

        let title_font = ui_font_size * 1.15;
        let small_font = ui_font_size * 0.82;
        let text_x = icon.right() + (12.0 * scale).max(6.0);
        labels.push(Label {
            text: "F-Terminal".into(),
            x: text_x,
            y: rect.y + padding,
            width: (rect.right() - padding - text_x).max(1.0),
            font_size: title_font,
            color: theme.sidebar_text,
            bold: true,
        });
        labels.push(Label {
            text: format!("Version {APP_VERSION}"),
            x: text_x,
            y: rect.y + padding + title_font * 1.35,
            width: (rect.right() - padding - text_x).max(1.0),
            font_size: small_font,
            color: theme.sidebar_text_dim,
            bold: false,
        });
        labels.push(Label {
            text: format!("Developed by {APP_DEVELOPER}"),
            x: rect.x + padding,
            y: rect.y + padding + (52.0 * scale).max(32.0),
            width: (rect.width - padding * 2.0).max(1.0),
            font_size: small_font,
            color: theme.sidebar_text,
            bold: false,
        });

        let divider_y = layout.update.y - (9.0 * scale).max(4.0);
        quads.push(Quad::new(
            rect.x + padding,
            divider_y,
            (rect.width - padding * 2.0).max(1.0),
            1.0,
            to_linear(theme.border, 1.0),
        ));

        let row_font = ui_font_size * 0.9;
        let line_height = row_font * 1.35;
        let update_hovered =
            self.about_hover == Some(AboutAction::Update) && self.update_state.is_clickable();
        if update_hovered {
            quads.push(Quad::rounded(
                layout.update.x,
                layout.update.y,
                layout.update.width,
                layout.update.height,
                4.0 * scale,
                to_linear(theme.sidebar_hover, 1.0),
            ));
        } else if matches!(self.update_state, UpdateUiState::Available { .. }) {
            quads.push(Quad::rounded(
                layout.update.x,
                layout.update.y,
                layout.update.width,
                layout.update.height,
                4.0 * scale,
                to_linear(theme.accent, 0.14),
            ));
        }
        if self.about_hover == Some(AboutAction::Github) {
            quads.push(Quad::rounded(
                layout.github.x,
                layout.github.y,
                layout.github.width,
                layout.github.height,
                4.0 * scale,
                to_linear(theme.sidebar_hover, 1.0),
            ));
        }

        let (
            update_left,
            update_left_color,
            update_left_bold,
            update_right,
            update_right_color,
            update_right_bold,
        ) = match &self.update_state {
            UpdateUiState::Idle => (
                "Check for updates".to_owned(),
                if update_hovered {
                    theme.sidebar_text
                } else {
                    theme.sidebar_text_dim
                },
                update_hovered,
                "Check".to_owned(),
                theme.accent,
                update_hovered,
            ),
            UpdateUiState::Checking => (
                "Checking GitHub…".to_owned(),
                theme.sidebar_text_dim,
                false,
                "…".to_owned(),
                theme.sidebar_text_dim,
                false,
            ),
            UpdateUiState::UpToDate { .. } => (
                "Up to date".to_owned(),
                theme.ansi[2],
                update_hovered,
                "Check".to_owned(),
                if update_hovered {
                    theme.accent
                } else {
                    theme.sidebar_text_dim
                },
                update_hovered,
            ),
            UpdateUiState::Available { release, .. } => (
                format!("Update v{} available", release.version),
                theme.sidebar_text,
                true,
                if release.asset.is_some() {
                    "Update".to_owned()
                } else {
                    "Open".to_owned()
                },
                theme.accent,
                true,
            ),
            UpdateUiState::Installing { release, stage } => (
                format!("Updating to v{}", release.version),
                theme.sidebar_text,
                false,
                stage.label().to_owned(),
                theme.accent,
                true,
            ),
            UpdateUiState::OpenedInstaller { version, .. } => (
                if version.is_empty() {
                    "Update ready".to_owned()
                } else {
                    format!("v{version} ready")
                },
                theme.ansi[2],
                update_hovered,
                "Check".to_owned(),
                if update_hovered {
                    theme.accent
                } else {
                    theme.sidebar_text_dim
                },
                update_hovered,
            ),
            UpdateUiState::Failed { release, .. } => (
                if release.is_some() {
                    "Update failed".to_owned()
                } else {
                    "Check failed".to_owned()
                },
                theme.ansi[1],
                update_hovered,
                "Retry".to_owned(),
                theme.accent,
                true,
            ),
        };
        let row_pad_x = 8.0 * scale;
        let small_line_height = small_font * 1.35;
        let update_right_w = self
            .renderer
            .measure_ui_text(&update_right, small_font, update_right_bold)
            .ceil()
            .min((layout.update.width * 0.45).max(1.0));
        labels.push(Label {
            text: update_left,
            x: layout.update.x + row_pad_x,
            y: layout.update.y + (layout.update.height - line_height) / 2.0,
            width: (layout.update.width - row_pad_x * 2.0 - update_right_w - 10.0 * scale).max(1.0),
            font_size: row_font,
            color: update_left_color,
            bold: update_left_bold,
        });
        labels.push(Label {
            text: update_right,
            x: layout.update.right() - row_pad_x - update_right_w,
            y: layout.update.y + (layout.update.height - small_line_height) / 2.0,
            width: (update_right_w + 4.0 * scale).max(1.0),
            font_size: small_font,
            color: update_right_color,
            bold: update_right_bold,
        });

        if let Some(detail_rect) = layout.update_detail
            && let Some(detail) = self.update_state.detail_line()
        {
            let detail_color = match self.update_state {
                UpdateUiState::Failed { .. } => theme.ansi[1],
                _ => theme.sidebar_text_dim,
            };
            let detail_text = if detail.chars().count() > 54 {
                let mut s: String = detail.chars().take(53).collect();
                s.push('…');
                s
            } else {
                detail.to_owned()
            };
            labels.push(Label {
                text: detail_text,
                x: detail_rect.x,
                y: detail_rect.y,
                width: detail_rect.width,
                font_size: small_font * 0.92,
                color: detail_color,
                bold: false,
            });
        }

        let github_hovered = self.about_hover == Some(AboutAction::Github);
        let github_right = "Open";
        let github_right_w = self
            .renderer
            .measure_ui_text(github_right, small_font, github_hovered)
            .ceil()
            .min((layout.github.width * 0.4).max(1.0));
        labels.push(Label {
            text: "GitHub repository".into(),
            x: layout.github.x + row_pad_x,
            y: layout.github.y + (layout.github.height - line_height) / 2.0,
            width: (layout.github.width - row_pad_x * 2.0 - github_right_w - 10.0 * scale).max(1.0),
            font_size: row_font,
            color: if github_hovered {
                theme.sidebar_text
            } else {
                theme.sidebar_text_dim
            },
            bold: github_hovered,
        });
        labels.push(Label {
            text: github_right.into(),
            x: layout.github.right() - row_pad_x - github_right_w,
            y: layout.github.y + (layout.github.height - small_line_height) / 2.0,
            width: (github_right_w + 4.0 * scale).max(1.0),
            font_size: small_font,
            color: theme.accent,
            bold: github_hovered,
        });
    }
}

fn process_agent_row(
    pane: &Pane,
    tab_title: &str,
    pane_label: Option<String>,
    agent: &DetectedAgent,
    notification: Option<&PaneNotification>,
    started: u64,
    preview_lines: Vec<String>,
) -> AgentRow {
    AgentRow {
        id: AgentId::Terminal {
            pane: pane.id,
            record: format!("process:{}", agent.pid),
        },
        kind: agent.kind.clone(),
        state: fallback_agent_state(pane, notification),
        message: notification.and_then(notification_message),
        title: pane.title.clone(),
        cwd: agent.cwd.clone().or_else(|| pane.cwd.clone()),
        pane: Some(pane.id),
        tab_title: Some(tab_title.to_owned()),
        pane_label,
        pid: Some(agent.pid),
        started,
        progress: None,
        source: AgentSource::Process,
        subagents: Vec::new(),
        seen: false,
        memory_bytes: Some(agent.memory_bytes),
        cpu_tenths: Some(agent.cpu_tenths),
        child_processes: agent.child_processes,
        command: agent.command.clone(),
        git_branch: pane.git_status.as_ref().map(|status| status.branch.clone()),
        git_diff: pane
            .git_status
            .as_ref()
            .map(|status| (status.additions, status.deletions)),
        last_output: Some(pane.last_output),
        preview_lines,
    }
}

fn notification_message(notification: &PaneNotification) -> Option<String> {
    notification
        .message
        .clone()
        .or_else(|| notification.title.clone())
}

fn pane_label(pane: &Pane, shells: &ShellCatalog) -> Option<String> {
    pane.title
        .as_deref()
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            shells
                .get(&pane.profile_id)
                .map(|profile| profile.short.clone())
        })
}

fn looks_finished(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("complete")
        || message.contains("finished")
        || message.contains("turn ended")
        || message.contains("done")
}

fn fallback_agent_state(pane: &Pane, notification: Option<&PaneNotification>) -> AgentState {
    let quiet = pane.last_output.elapsed();
    if let Some(notification) = notification {
        if quiet > Duration::from_millis(800) {
            if notification_message(notification)
                .as_deref()
                .is_some_and(looks_finished)
            {
                return AgentState::Done;
            }
            return AgentState::Attention;
        }
        return AgentState::Working;
    }

    if quiet <= Duration::from_millis(2500) {
        AgentState::Working
    } else {
        AgentState::Idle
    }
}

fn protocol_agent_state(
    state: ProgramState,
    block: Option<BlockKind>,
    notification: Option<&PaneNotification>,
    quiet: Duration,
) -> AgentState {
    match state {
        ProgramState::Working => AgentState::Working,
        ProgramState::Blocked => match block {
            Some(BlockKind::Permission) => AgentState::Blocked(BlockKind::Permission),
            Some(BlockKind::Question) => AgentState::Blocked(BlockKind::Question),
            Some(BlockKind::Auth) => AgentState::Blocked(BlockKind::Auth),
            None => AgentState::Attention,
        },
        ProgramState::Done => AgentState::Done,
        ProgramState::Error => AgentState::Error,
        ProgramState::Idle => {
            if let Some(notification) = notification
                && quiet > Duration::from_millis(800)
            {
                if notification_message(notification)
                    .as_deref()
                    .is_some_and(looks_finished)
                {
                    return AgentState::Done;
                }
                return AgentState::Attention;
            }
            AgentState::Idle
        }
    }
}

fn epoch_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn open_url(uri: &str) -> bool {
    menu::open_url(uri)
}

fn config_modified_time() -> Option<SystemTime> {
    config_path()
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|metadata| metadata.modified().ok())
}

fn default_directory() -> PathBuf {
    let interactive = std::io::stdin().is_terminal() || std::io::stdout().is_terminal();
    let cwd = std::env::current_dir().ok();
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    choose_launch_directory(interactive, cwd, home)
}

/// Normalize the title reported by the shell.
///
/// ConPTY (and cmd.exe) use the current directory as the console title, which
/// looks like noise in the sidebar. Path-only titles are dropped so the pane
/// keeps its default label. The `user@host` prefix is optionally removed as
/// well.
fn clean_pty_title(title: &str, show_user: bool) -> Option<String> {
    let mut title = title.trim().to_owned();
    if !show_user && let Some(len) = complete::line::user_host_prefix_len(&title) {
        title = title.chars().skip(len).collect::<String>();
        title = title.trim_start().to_owned();
    }

    let title = title.trim();
    if title.is_empty() || title_looks_like_path(title) {
        return None;
    }
    Some(title.to_owned())
}

/// Detect terminal titles that are only a filesystem path.
fn title_looks_like_path(title: &str) -> bool {
    let bytes = title.as_bytes();
    let windows_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');

    windows_drive
        || title.starts_with('/')
        || title.starts_with('\\')
        || title == "~"
        || title.starts_with("~/")
        || title.starts_with("~\\")
}

fn choose_launch_directory(
    interactive: bool,
    cwd: Option<PathBuf>,
    home: Option<PathBuf>,
) -> PathBuf {
    if !interactive && let Some(home) = home {
        return home;
    }
    cwd.or(home).unwrap_or_else(|| PathBuf::from("."))
}

/// Area from the last rendered terminal row down to the bottom of the pane.
///
/// The grid rounds down to whole rows, so there is usually a small unused
/// strip above the reserved footer. The footer is drawn in that strip too,
/// which keeps its text at a readable size without stealing rows from the
/// terminal.
fn pane_footer_band(pane: &PaneLayout, metrics: CellMetrics) -> Rect {
    let rows = (pane.content.height / metrics.height).floor().max(1.0);
    let top = (pane.content.y + rows * metrics.height).min(pane.footer.bottom());
    Rect::new(
        pane.footer.x,
        top,
        pane.footer.width,
        (pane.footer.bottom() - top).max(1.0),
    )
}

/// Most common background color in a frame, including the default one.
///
/// Full-screen TUIs such as opencode can paint their own background with SGR
/// colors instead of OSC 11. Using the dominant color for the pane lets the
/// footer share that background and removes the app-colored strip around it.
fn dominant_background(frame: &Frame) -> Rgb {
    let total = frame.rows.len().saturating_mul(frame.cols).max(1);
    let mut counts = HashMap::new();

    for row in &frame.rows {
        for background in &row.backgrounds {
            let width = background.end.saturating_sub(background.start);
            if width == 0 {
                continue;
            }
            let order = counts.len();
            let color = (background.color.r, background.color.g, background.color.b);
            let (count, _) = counts.entry(color).or_insert((0, order));
            *count += width;
        }
    }

    counts
        .into_iter()
        .max_by_key(|(_, count_and_order)| *count_and_order)
        .filter(|(_, (count, _))| *count >= total.div_ceil(2))
        .map(|((r, g, b), _)| Rgb { r, g, b })
        .unwrap_or(frame.background)
}

fn branch_menu_layout(
    menu: &BranchMenu,
    anchor: Rect,
    outer: Rect,
    scale: f32,
    ui_font_size: f32,
) -> BranchMenuLayout {
    let padding = (6.0 * scale).max(4.0);
    let header_height = (ui_font_size * 1.75).max(22.0 * scale);
    let row_height = (ui_font_size * 1.75).max(24.0 * scale);
    let message_height = if menu.error.is_some() || menu.busy.is_some() {
        row_height
    } else {
        0.0
    };

    let max_width = (outer.width - 8.0 * scale).max(1.0);
    let width = (240.0 * scale)
        .max(anchor.width + 24.0 * scale)
        .min(max_width);

    let available_rows = ((outer.height
        - 8.0 * scale
        - padding * 2.0
        - header_height
        - message_height)
        / row_height)
        .floor()
        .max(1.0) as usize;
    let visible_rows = menu.branches.len().clamp(1, 10.min(available_rows));
    let height =
        (padding + header_height + visible_rows as f32 * row_height + message_height + padding)
            .min((outer.height - 8.0 * scale).max(1.0));

    let x = anchor
        .x
        .min(outer.right() - width - 4.0 * scale)
        .max(outer.x + 4.0 * scale);
    let mut y = anchor.y - height - 4.0 * scale;
    if y < outer.y + 4.0 * scale {
        y = (anchor.bottom() + 4.0 * scale)
            .min(outer.bottom() - height - 4.0 * scale)
            .max(outer.y + 4.0 * scale);
    }

    let list = Rect::new(
        x + padding,
        y + padding + header_height,
        (width - padding * 2.0).max(1.0),
        visible_rows as f32 * row_height,
    );
    let message = (menu.error.is_some() || menu.busy.is_some()).then(|| {
        Rect::new(
            x + padding,
            list.bottom(),
            (width - padding * 2.0).max(1.0),
            row_height,
        )
    });
    let offset = if menu.branches.is_empty() {
        0
    } else {
        menu.selected
            .saturating_sub(visible_rows.saturating_sub(1))
            .min(menu.branches.len().saturating_sub(visible_rows))
    };

    BranchMenuLayout {
        rect: Rect::new(x, y, width, height),
        list,
        row_height,
        visible_rows,
        offset,
        message,
    }
}

fn build_diff_frame(
    diff: &DiffView,
    area: Rect,
    metrics: CellMetrics,
    theme: &Theme,
    quads: &mut Vec<Quad>,
) -> Frame {
    let cols = (area.width / metrics.width).floor().max(1.0) as usize;
    let rows = (area.height / metrics.height).floor().max(1.0) as usize;
    let mut frame_rows = Vec::with_capacity(rows);

    if diff.rows.is_empty() {
        let (text, color) = if diff.loading {
            ("Loading working diff…".to_owned(), theme.sidebar_text_dim)
        } else if let Some(error) = &diff.error {
            (error.replace('\n', " "), theme.diff_remove_text)
        } else {
            ("No changes".to_owned(), theme.sidebar_text_dim)
        };
        let text: String = text.chars().take(cols).collect();
        let mut row = Row::default();
        if !text.is_empty() {
            row.runs.push(Run::plain(0..text.len(), color));
            row.text = text;
        }
        frame_rows.push(row);
        while frame_rows.len() < rows {
            frame_rows.push(Row::default());
        }
        return Frame {
            rows: frame_rows,
            cols,
            cursor: None,
            background: theme.background,
        };
    }

    push_diff_row_quads(diff, area, metrics, theme, quads);

    let start = diff.scroll_row.min(diff.rows.len().saturating_sub(rows));
    for index in 0..rows {
        let mut row = Row::default();
        if let Some(diff_row) = diff.rows.get(start + index) {
            let text: String = diff_row
                .text
                .chars()
                .skip(diff.scroll_col)
                .take(cols)
                .collect();
            let color = match diff_row.kind {
                DiffRowKind::File => {
                    if diff.pending_revert.is_some() && diff.pending_revert == diff_row.file {
                        theme.diff_remove_text
                    } else {
                        theme.accent
                    }
                }
                DiffRowKind::Add => theme.diff_add_text,
                DiffRowKind::Remove => theme.diff_remove_text,
                DiffRowKind::Context => theme.foreground,
                DiffRowKind::Hunk => theme.diff_hunk_text,
                DiffRowKind::Meta => theme.diff_meta_text,
                DiffRowKind::Separator => theme.background,
            };
            if !text.is_empty() {
                if diff_row.kind == DiffRowKind::File {
                    if let Some(action) = text.find('⟲') {
                        row.runs.push(Run::plain(0..action, color));
                        row.runs
                            .push(Run::plain(action..text.len(), theme.diff_remove_text));
                    } else {
                        row.runs.push(Run::plain(0..text.len(), color));
                    }
                } else if !diff_row.spans.is_empty() {
                    let start_byte = diff_row
                        .text
                        .char_indices()
                        .nth(diff.scroll_col)
                        .map_or(diff_row.text.len(), |(idx, _)| idx);
                    let end_byte = (start_byte + text.len()).min(diff_row.text.len());
                    let gutter_color = match diff_row.kind {
                        DiffRowKind::Add => theme.diff_add_text,
                        DiffRowKind::Remove => theme.diff_remove_text,
                        _ => theme.sidebar_text_dim,
                    };
                    let mut cursor = start_byte;
                    if cursor < diff_row.code_offset.min(end_byte) {
                        let g_end = diff_row.code_offset.min(end_byte);
                        row.runs.push(Run::plain(
                            (cursor - start_byte)..(g_end - start_byte),
                            gutter_color,
                        ));
                        cursor = g_end;
                    }
                    for span in &diff_row.spans {
                        if span.range.end <= cursor || span.range.start >= end_byte {
                            continue;
                        }
                        let s = span.range.start.max(cursor);
                        let e = span.range.end.min(end_byte);
                        if s > cursor {
                            row.runs
                                .push(Run::plain((cursor - start_byte)..(s - start_byte), color));
                        }
                        if e > s {
                            row.runs
                                .push(Run::plain((s - start_byte)..(e - start_byte), span.color));
                            cursor = e;
                        }
                    }
                    if cursor < end_byte {
                        row.runs.push(Run::plain(
                            (cursor - start_byte)..(end_byte - start_byte),
                            color,
                        ));
                    }
                } else {
                    row.runs.push(Run::plain(0..text.len(), color));
                }
                row.text = text;
            }
        }
        frame_rows.push(row);
    }

    Frame {
        rows: frame_rows,
        cols,
        cursor: None,
        background: theme.background,
    }
}

/// Backgrounds and rules for the visible diff rows. Kept separate from the
/// text frame so a cached frame still gets its decorations.
fn push_diff_row_quads(
    diff: &DiffView,
    area: Rect,
    metrics: CellMetrics,
    theme: &Theme,
    quads: &mut Vec<Quad>,
) {
    let rows = (area.height / metrics.height).floor().max(1.0) as usize;
    let start = diff.scroll_row.min(diff.rows.len().saturating_sub(rows));
    for index in 0..rows {
        let Some(row) = diff.rows.get(start + index) else {
            continue;
        };
        let y = area.y + index as f32 * metrics.height;
        match row.kind {
            DiffRowKind::File => {
                let pending = diff.pending_revert.is_some() && diff.pending_revert == row.file;
                let background = if pending {
                    theme.diff_remove_background
                } else {
                    theme.sidebar_active
                };
                let accent = if pending {
                    theme.diff_remove_text
                } else {
                    theme.accent
                };
                quads.push(Quad::new(
                    area.x,
                    y,
                    area.width,
                    metrics.height,
                    to_linear(background, 1.0),
                ));
                quads.push(Quad::new(
                    area.x,
                    y,
                    area.width,
                    2.0,
                    to_linear(accent, 1.0),
                ));
                quads.push(Quad::new(
                    area.x,
                    y,
                    3.0,
                    metrics.height,
                    to_linear(accent, 1.0),
                ));
                quads.push(Quad::new(
                    area.x,
                    y + metrics.height - 1.0,
                    area.width,
                    1.0,
                    to_linear(theme.border, 1.0),
                ));
            }
            DiffRowKind::Add => quads.push(Quad::new(
                area.x,
                y,
                area.width,
                metrics.height,
                to_linear(theme.diff_add_background, 1.0),
            )),
            DiffRowKind::Remove => quads.push(Quad::new(
                area.x,
                y,
                area.width,
                metrics.height,
                to_linear(theme.diff_remove_background, 1.0),
            )),
            DiffRowKind::Separator => quads.push(Quad::new(
                area.x,
                y + metrics.height / 2.0,
                area.width,
                1.0,
                to_linear(theme.border, 1.0),
            )),
            DiffRowKind::Hunk => quads.push(Quad::new(
                area.x,
                y,
                area.width,
                metrics.height,
                to_linear(theme.sidebar_hover, 1.0),
            )),
            DiffRowKind::Context | DiffRowKind::Meta => {}
        }
    }
}

struct BranchMenuStyle<'a> {
    scale: f32,
    ui_font_size: f32,
    theme: &'a Theme,
}

fn build_branch_menu(
    menu: &BranchMenu,
    anchor: Rect,
    outer: Rect,
    cursor: (f32, f32),
    style: BranchMenuStyle<'_>,
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
) {
    let BranchMenuStyle {
        scale,
        ui_font_size,
        theme,
    } = style;
    let layout = branch_menu_layout(menu, anchor, outer, scale, ui_font_size);
    let rect = layout.rect;
    if rect.width <= 1.0 || rect.height <= 1.0 {
        return;
    }

    let border = (1.0 * scale).max(1.0);
    quads.push(Quad::rounded(
        rect.x - border,
        rect.y - border,
        rect.width + border * 2.0,
        rect.height + border * 2.0,
        8.0 * scale,
        to_linear(theme.border, 1.0),
    ));
    quads.push(Quad::rounded(
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        7.0 * scale,
        to_linear(theme.sidebar_background, 1.0),
    ));

    let tokens = ui::Tokens::new(ui_font_size, scale);
    let padding = (6.0 * scale).max(4.0);
    labels.push(Label {
        text: "Branches".into(),
        x: rect.x + padding,
        y: rect.y + padding,
        width: (rect.width - padding * 2.0).max(1.0),
        font_size: tokens.caption,
        color: theme.sidebar_text_dim,
        bold: true,
    });

    let font = tokens.small;
    let line = font * 1.35;

    if menu.branches.is_empty() {
        let text = if menu.loading {
            "Loading branches…"
        } else {
            "No local branches"
        };
        labels.push(Label {
            text: text.into(),
            x: layout.list.x + 4.0 * scale,
            y: layout.list.y + (layout.row_height - line) / 2.0,
            width: (layout.list.width - 8.0 * scale).max(1.0),
            font_size: font,
            color: theme.sidebar_text_dim,
            bold: false,
        });
    } else {
        let text_x = layout.list.x + 16.0 * scale;
        let text_width = (layout.list.width - 20.0 * scale).max(1.0);
        for row in 0..layout.visible_rows {
            let index = layout.offset + row;
            let Some(branch) = menu.branches.get(index) else {
                break;
            };
            let row_rect = Rect::new(
                layout.list.x,
                layout.list.y + row as f32 * layout.row_height,
                layout.list.width,
                layout.row_height,
            );
            let selected = index == menu.selected;
            let hovered = row_rect.contains(cursor.0, cursor.1);
            if selected || hovered {
                quads.push(Quad::rounded(
                    row_rect.x + 2.0 * scale,
                    row_rect.y + 1.0 * scale,
                    (row_rect.width - 4.0 * scale).max(1.0),
                    (row_rect.height - 2.0 * scale).max(1.0),
                    4.0 * scale,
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

            let dot = (3.5 * scale).max(2.0);
            if branch.current {
                quads.push(Quad::rounded(
                    layout.list.x + 6.0 * scale,
                    row_rect.y + (row_rect.height - dot) / 2.0,
                    dot,
                    dot,
                    dot / 2.0,
                    to_linear(theme.accent, 1.0),
                ));
            }

            labels.push(Label {
                text: branch.name.clone(),
                x: text_x,
                y: row_rect.y + (layout.row_height - line) / 2.0,
                width: text_width,
                font_size: font,
                color: if branch.current {
                    theme.accent
                } else if selected {
                    theme.sidebar_text
                } else {
                    theme.sidebar_text_dim
                },
                bold: branch.current || selected,
            });
        }
    }

    if let Some(message) = layout.message {
        let (text, color) = if let Some(error) = &menu.error {
            (error.as_str(), theme.diff_remove_text)
        } else if let Some(busy) = &menu.busy {
            (busy.as_str(), theme.sidebar_text_dim)
        } else {
            ("", theme.sidebar_text_dim)
        };
        labels.push(Label {
            text: text.to_owned(),
            x: message.x,
            y: message.y + (message.height - line) / 2.0,
            width: message.width,
            font_size: font,
            color,
            bold: false,
        });
    }
}

struct PaneFooterStyle<'a> {
    scale: f32,
    ui_font_size: f32,
    theme: &'a Theme,
    hovered: Option<FooterPart>,
    agent_badge: Option<(&'a str, &'a AgentState)>,
}

fn format_compact_cwd(path: &Path) -> String {
    let raw = path.display().to_string();
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        && let Ok(stripped) = path.strip_prefix(&home)
    {
        let rel = stripped.display().to_string();
        if rel.is_empty() {
            return "~".to_owned();
        }
        return format!("~/{rel}");
    }
    raw
}

fn build_pane_footer(
    pane: &Pane,
    footer: Rect,
    style: PaneFooterStyle<'_>,
    renderer: &mut Renderer,
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
) -> FooterHits {
    let PaneFooterStyle {
        scale,
        ui_font_size,
        theme,
        hovered,
        agent_badge,
    } = style;

    let mut hits = FooterHits::default();

    if footer.width <= 1.0 || footer.height < 6.0 * scale {
        return hits;
    }

    let bottom_margin = (6.0 * scale).max(2.0);
    let available = (footer.height - bottom_margin).max(1.0);
    let block_height = (22.0 * scale).min(available);
    let font = (ui_font_size * 0.9)
        .max(11.0 * scale)
        .min(block_height * 0.7)
        .max(8.0 * scale);
    let line = (font * 1.3).min(block_height);
    let pill_height = (block_height - 3.0 * scale)
        .clamp(18.0 * scale, 40.0 * scale)
        .min(block_height);
    let radius = pill_height / 2.0;
    let padding = 10.0 * scale;
    let gap = 7.0 * scale;
    let edge = 5.0 * scale;
    let border = (1.0 * scale).max(1.0);
    let y = footer.bottom() - bottom_margin - pill_height;
    let text_y = y + (pill_height - line) / 2.0;

    // Optional right-aligned live Agent pill when an agent is running in this pane.
    let mut right_limit = footer.right() - edge;
    if let Some((agent_label, state)) = agent_badge {
        let state_label = match state {
            AgentState::Working => "Working",
            AgentState::Blocked(_) | AgentState::Attention => "Attention",
            AgentState::Done => "Done",
            AgentState::Error => "Error",
            AgentState::Idle | AgentState::Detected => "Active",
        };
        let badge_text = format!("{agent_label} · {state_label}");
        let dot = (5.0 * scale).max(4.0);
        let text_w = renderer.measure_ui_text(&badge_text, font, true);
        let badge_w = padding * 2.0 + dot + 6.0 * scale + text_w;
        if badge_w + edge * 2.0 < footer.width * 0.55 {
            let bx = right_limit - badge_w;
            let agent_hovered = hovered == Some(FooterPart::Agent);
            let state_color = agent_state_color(theme, state);
            quads.push(Quad::rounded(
                bx - border,
                y - border,
                badge_w + border * 2.0,
                pill_height + border * 2.0,
                radius + border,
                to_linear(
                    if agent_hovered {
                        state_color
                    } else {
                        ui::mix(theme.border, state_color, 0.5)
                    },
                    1.0,
                ),
            ));
            quads.push(Quad::rounded(
                bx,
                y,
                badge_w,
                pill_height,
                radius,
                to_linear(
                    if agent_hovered {
                        theme.sidebar_active
                    } else {
                        theme.sidebar_background
                    },
                    1.0,
                ),
            ));
            quads.push(Quad::rounded(
                bx + padding,
                y + (pill_height - dot) * 0.5,
                dot,
                dot,
                dot * 0.5,
                to_linear(state_color, 1.0),
            ));
            labels.push(Label {
                text: badge_text,
                x: bx + padding + dot + 6.0 * scale,
                y: text_y,
                width: (text_w + 4.0 * scale).max(1.0),
                font_size: font,
                color: if agent_hovered {
                    theme.foreground
                } else {
                    theme.sidebar_text
                },
                bold: true,
            });
            hits.agent = Some(Rect::new(bx, y, badge_w, pill_height));
            right_limit = bx - gap;
        }
    }

    let usable_width = (right_limit - (footer.x + edge)).max(0.0);

    let Some(status) = &pane.git_status else {
        // Non-Git pane: render a clean subtle CWD breadcrumb chip so the footer
        // stays informative and clickable (opens the Files sidebar).
        if let Some(cwd) = &pane.cwd
            && usable_width > 64.0 * scale
        {
            let compact = format_compact_cwd(cwd);
            let max_text = (usable_width - padding * 2.0).max(0.0);
            let display = truncate_to_width(&compact, max_text, font, false, renderer);
            if !display.is_empty() {
                let text_w = renderer.measure_ui_text(&display, font, false);
                let pill_w = (text_w + padding * 2.0).min(usable_width);
                let x = footer.x + edge;
                let cwd_hovered = hovered == Some(FooterPart::Cwd);
                quads.push(Quad::rounded(
                    x - border,
                    y - border,
                    pill_w + border * 2.0,
                    pill_height + border * 2.0,
                    radius + border,
                    to_linear(
                        if cwd_hovered {
                            theme.accent
                        } else {
                            theme.border
                        },
                        0.85,
                    ),
                ));
                quads.push(Quad::rounded(
                    x,
                    y,
                    pill_w,
                    pill_height,
                    radius,
                    to_linear(
                        if cwd_hovered {
                            theme.sidebar_active
                        } else {
                            theme.sidebar_background
                        },
                        0.92,
                    ),
                ));
                labels.push(Label {
                    text: display,
                    x: x + padding,
                    y: text_y,
                    width: (pill_w - padding * 2.0).max(1.0),
                    font_size: font,
                    color: if cwd_hovered {
                        theme.sidebar_text
                    } else {
                        theme.sidebar_text_dim
                    },
                    bold: false,
                });
                hits.cwd = Some(Rect::new(x, y, pill_w, pill_height));
            }
        }
        return hits;
    };

    let branch_icon = (font * 0.95).max(10.0 * scale);
    let icon_gap = 6.0 * scale;

    let additions = format!("+{}", status.additions);
    let deletions = format!("-{}", status.deletions);
    let additions_width = renderer.measure_ui_text(&additions, font, true);
    let deletions_width = renderer.measure_ui_text(&deletions, font, true);
    let changes_icon = (font * 0.85).max(9.0 * scale);
    let changes_width =
        padding * 2.0 + changes_icon + icon_gap + additions_width + gap + deletions_width;

    let can_show_changes = usable_width >= changes_width + 60.0 * scale;
    let branch_max = if can_show_changes {
        usable_width - changes_width - gap
    } else {
        usable_width
    }
    .max(0.0);

    let branch_text_max = (branch_max - padding * 2.0 - branch_icon - icon_gap).max(0.0);
    let branch = truncate_to_width(&status.branch, branch_text_max, font, true, renderer);

    let mut branch_width = 0.0;
    if !branch.is_empty() && branch_max > branch_icon + icon_gap + padding {
        let branch_text_width = renderer.measure_ui_text(&branch, font, true);
        let width = (branch_text_width + padding * 2.0 + branch_icon + icon_gap).min(branch_max);
        let x = footer.x + edge;
        let branch_hovered = hovered == Some(FooterPart::Branch);
        quads.push(Quad::rounded(
            x - border,
            y - border,
            width + border * 2.0,
            pill_height + border * 2.0,
            radius + border,
            to_linear(
                if branch_hovered {
                    theme.accent
                } else {
                    theme.border
                },
                1.0,
            ),
        ));
        quads.push(Quad::rounded(
            x,
            y,
            width,
            pill_height,
            radius,
            to_linear(
                if branch_hovered {
                    ui::mix(theme.sidebar_active, theme.accent, 0.14)
                } else {
                    theme.sidebar_active
                },
                1.0,
            ),
        ));
        push_branch_icon(
            quads,
            x + padding,
            y + (pill_height - branch_icon) / 2.0,
            branch_icon,
            scale,
            theme.accent,
        );
        labels.push(Label {
            text: branch,
            x: x + padding + branch_icon + icon_gap,
            y: text_y,
            width: (width - padding * 2.0 - branch_icon - icon_gap).max(1.0),
            font_size: font,
            color: if branch_hovered {
                theme.foreground
            } else {
                theme.sidebar_text
            },
            bold: true,
        });
        branch_width = width;
        hits.branch = Some(Rect::new(x, y, width, pill_height));
    }

    if !can_show_changes {
        return hits;
    }

    let changes_x = footer.x
        + edge
        + if branch_width > 0.0 {
            branch_width + gap
        } else {
            0.0
        };
    let changes_hovered = hovered == Some(FooterPart::Changes);
    hits.changes = Some(Rect::new(changes_x, y, changes_width, pill_height));
    quads.push(Quad::rounded(
        changes_x - border,
        y - border,
        changes_width + border * 2.0,
        pill_height + border * 2.0,
        radius + border,
        to_linear(
            if changes_hovered {
                theme.accent
            } else {
                theme.border
            },
            1.0,
        ),
    ));
    quads.push(Quad::rounded(
        changes_x,
        y,
        changes_width,
        pill_height,
        radius,
        to_linear(theme.sidebar_active, 1.0),
    ));

    let additions_background = if status.additions > 0 {
        theme.diff_add_background
    } else {
        theme.sidebar_hover
    };
    let deletions_background = if status.deletions > 0 {
        theme.diff_remove_background
    } else {
        theme.sidebar_hover
    };
    let green_width = padding + changes_icon + icon_gap + additions_width + gap * 0.5;
    let red_width = (changes_width - green_width).max(0.0);
    quads.push(Quad::rounded_corners(
        changes_x,
        y,
        green_width,
        pill_height,
        [radius, 0.0, 0.0, radius],
        to_linear(additions_background, 1.0),
    ));
    quads.push(Quad::rounded_corners(
        changes_x + green_width,
        y,
        red_width,
        pill_height,
        [0.0, radius, radius, 0.0],
        to_linear(deletions_background, 1.0),
    ));

    push_diff_icon(
        &mut *quads,
        changes_x + padding,
        y + (pill_height - changes_icon) / 2.0,
        changes_icon,
        scale,
        theme.sidebar_text,
    );

    let additions_color = if status.additions > 0 {
        theme.diff_add_text
    } else {
        theme.sidebar_text_dim
    };
    let additions_x = changes_x + padding + changes_icon + icon_gap;
    labels.push(Label {
        text: additions,
        x: additions_x,
        y: text_y,
        width: (additions_width + 2.0 * scale).max(1.0),
        font_size: font,
        color: additions_color,
        bold: true,
    });

    let deletions_color = if status.deletions > 0 {
        theme.diff_remove_text
    } else {
        theme.sidebar_text_dim
    };
    labels.push(Label {
        text: deletions,
        x: additions_x + additions_width + gap,
        y: text_y,
        width: (deletions_width + 2.0 * scale).max(1.0),
        font_size: font,
        color: deletions_color,
        bold: true,
    });

    // If plenty of horizontal room remains, show a subtle clickable CWD chip beside Git pills.
    let cwd_x = changes_x + changes_width + gap;
    let cwd_room = right_limit - cwd_x;
    if let Some(cwd) = &pane.cwd
        && cwd_room > 90.0 * scale
    {
        let compact = format_compact_cwd(cwd);
        let display = truncate_to_width(&compact, cwd_room - padding * 1.5, font, false, renderer);
        if !display.is_empty() {
            let text_w = renderer.measure_ui_text(&display, font, false);
            let pill_w = (text_w + padding * 1.5).min(cwd_room);
            let cwd_hovered = hovered == Some(FooterPart::Cwd);
            if cwd_hovered {
                quads.push(Quad::rounded(
                    cwd_x,
                    y,
                    pill_w,
                    pill_height,
                    radius,
                    to_linear(theme.sidebar_hover, 0.9),
                ));
            }
            labels.push(Label {
                text: display,
                x: cwd_x + padding * 0.75,
                y: text_y,
                width: (pill_w - padding).max(1.0),
                font_size: font * 0.92,
                color: if cwd_hovered {
                    theme.sidebar_text
                } else {
                    theme.sidebar_text_dim
                },
                bold: false,
            });
            hits.cwd = Some(Rect::new(cwd_x, y, pill_w, pill_height));
        }
    }

    hits
}

fn truncate_to_width(
    text: &str,
    max_width: f32,
    font_size: f32,
    bold: bool,
    renderer: &mut Renderer,
) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    if renderer.measure_ui_text(text, font_size, bold) <= max_width {
        return text.to_owned();
    }

    let chars: Vec<char> = text.chars().collect();
    let mut low = 0usize;
    let mut high = chars.len();
    let mut best = String::new();
    while low < high {
        let middle = (low + high) / 2;
        let mut candidate: String = chars[..middle].iter().collect();
        candidate.push('…');
        if renderer.measure_ui_text(&candidate, font_size, bold) <= max_width {
            best = candidate;
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    best
}

fn push_branch_icon(quads: &mut Vec<Quad>, x: f32, y: f32, size: f32, scale: f32, color: Rgb) {
    let color = to_linear(color, 1.0);
    let dot = (size * 0.28).max(2.0 * scale);
    let bar = (size * 0.12).max(1.0 * scale);
    let right = x + size - dot;
    let bottom = y + size - dot;

    quads.push(Quad::rounded(x, y, dot, dot, dot / 2.0, color));
    quads.push(Quad::rounded(x, bottom, dot, dot, dot / 2.0, color));
    quads.push(Quad::rounded(
        x + dot / 2.0 - bar / 2.0,
        y + dot / 2.0,
        bar,
        size - dot,
        bar / 2.0,
        color,
    ));

    let branch_y = y + size * 0.28;
    quads.push(Quad::rounded(right, branch_y, dot, dot, dot / 2.0, color));
    quads.push(Quad::rounded(
        x + dot / 2.0,
        branch_y + dot / 2.0 - bar / 2.0,
        size - dot,
        bar,
        bar / 2.0,
        color,
    ));
}

fn push_diff_icon(quads: &mut Vec<Quad>, x: f32, y: f32, size: f32, scale: f32, color: Rgb) {
    let color = to_linear(color, 1.0);
    let width = size * 0.68;
    let thickness = (1.2 * scale).max(1.0);

    quads.push(Quad::new(x, y, width, thickness, color));
    quads.push(Quad::new(x, y + size - thickness, width, thickness, color));
    quads.push(Quad::new(x, y, thickness, size, color));
    quads.push(Quad::new(x + width - thickness, y, thickness, size, color));
    quads.push(Quad::new(
        x + width * 0.22,
        y + size * 0.34,
        width * 0.5,
        thickness,
        color,
    ));
    quads.push(Quad::new(
        x + width * 0.22,
        y + size * 0.62,
        width * 0.34,
        thickness,
        color,
    ));
}

fn agent_state_color(theme: &Theme, state: &AgentState) -> Rgb {
    match state {
        AgentState::Working => theme.ansi[6],
        AgentState::Blocked(_) | AgentState::Attention => theme.ansi[3],
        AgentState::Error => theme.ansi[1],
        AgentState::Done => theme.ansi[2],
        AgentState::Idle | AgentState::Detected => theme.sidebar_text_dim,
    }
}

fn push_agent_dot(quads: &mut Vec<Quad>, x: f32, center_y: f32, scale: f32, color: Rgb) {
    let size = (6.0 * scale).max(4.0);
    quads.push(Quad::rounded(
        x,
        center_y - size / 2.0,
        size,
        size,
        size / 2.0,
        to_linear(color, 1.0),
    ));
}

fn push_app_icon(quads: &mut Vec<Quad>, rect: Rect) {
    let u = rect.width.min(rect.height) / 24.0;
    if u <= 0.1 {
        return;
    }
    let border = u.max(0.5);
    let body = Rgb {
        r: 0x1e,
        g: 0x1e,
        b: 0x2a,
    };
    let panel = Rgb {
        r: 0x16,
        g: 0x16,
        b: 0x20,
    };
    let blue = Rgb {
        r: 0x5b,
        g: 0x8c,
        b: 0xff,
    };

    quads.push(Quad::rounded(
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        5.5 * u,
        to_linear(
            Rgb {
                r: 0x3a,
                g: 0x3a,
                b: 0x4a,
            },
            1.0,
        ),
    ));
    quads.push(Quad::rounded(
        rect.x + border,
        rect.y + border,
        (rect.width - border * 2.0).max(1.0),
        (rect.height - border * 2.0).max(1.0),
        4.8 * u,
        to_linear(body, 1.0),
    ));

    let screen = Rect::new(rect.x + 3.0 * u, rect.y + 4.0 * u, 18.0 * u, 17.0 * u);
    quads.push(Quad::rounded(
        screen.x,
        screen.y,
        screen.width,
        screen.height,
        2.0 * u,
        to_linear(panel, 1.0),
    ));

    let dot = (1.4 * u).max(0.8);
    for (index, color) in [
        Rgb {
            r: 0xef,
            g: 0x6f,
            b: 0x6c,
        },
        Rgb {
            r: 0xf4,
            g: 0xc9,
            b: 0x6b,
        },
        Rgb {
            r: 0x8f,
            g: 0xce,
            b: 0x7a,
        },
    ]
    .into_iter()
    .enumerate()
    {
        quads.push(Quad::rounded(
            rect.x + (5.5 + index as f32 * 2.5) * u,
            rect.y + 5.2 * u,
            dot,
            dot,
            dot / 2.0,
            to_linear(color, 1.0),
        ));
    }

    let stroke = (1.6 * u).max(0.9);
    let steps = 5;
    let left = rect.x + 7.0 * u;
    let middle_x = rect.x + 11.0 * u;
    let top = rect.y + 10.5 * u;
    let middle_y = rect.y + 13.5 * u;
    let bottom = rect.y + 16.5 * u;
    for step in 0..steps {
        let t = step as f32 / (steps - 1) as f32;
        let x = left + (middle_x - left) * t;
        let y_top = top + (middle_y - top) * t;
        let y_bottom = bottom + (middle_y - bottom) * t;
        quads.push(Quad::rounded(
            x - stroke / 2.0,
            y_top - stroke / 2.0,
            stroke,
            stroke,
            stroke / 2.0,
            to_linear(blue, 1.0),
        ));
        quads.push(Quad::rounded(
            x - stroke / 2.0,
            y_bottom - stroke / 2.0,
            stroke,
            stroke,
            stroke / 2.0,
            to_linear(blue, 1.0),
        ));
    }
    quads.push(Quad::rounded(
        rect.x + 13.0 * u,
        rect.y + 15.6 * u,
        7.0 * u,
        2.2 * u,
        1.1 * u,
        to_linear(blue, 1.0),
    ));
}

fn push_minimize_icon(quads: &mut Vec<Quad>, rect: Rect, scale: f32, color: Rgb) {
    let width = (10.0 * scale).max(6.0);
    let thickness = (1.5 * scale).max(1.0);
    quads.push(Quad::rounded(
        rect.x + (rect.width - width) / 2.0,
        rect.y + (rect.height - thickness) / 2.0,
        width,
        thickness,
        thickness / 2.0,
        to_linear(color, 1.0),
    ));
}

fn push_square_outline(
    quads: &mut Vec<Quad>,
    x: f32,
    y: f32,
    size: f32,
    thickness: f32,
    color: [f32; 4],
) {
    quads.push(Quad::new(x, y, size, thickness, color));
    quads.push(Quad::new(x, y + size - thickness, size, thickness, color));
    quads.push(Quad::new(x, y, thickness, size, color));
    quads.push(Quad::new(x + size - thickness, y, thickness, size, color));
}

fn push_maximize_icon(quads: &mut Vec<Quad>, rect: Rect, scale: f32, maximized: bool, color: Rgb) {
    let color = to_linear(color, 1.0);
    let size = (9.0 * scale).max(6.0);
    let thickness = (1.2 * scale).max(1.0);
    let x = rect.x + (rect.width - size) / 2.0;
    let y = rect.y + (rect.height - size) / 2.0;
    if maximized {
        let offset = (2.0 * scale).max(1.5);
        push_square_outline(quads, x + offset, y - offset + 1.0, size, thickness, color);
        push_square_outline(quads, x - offset + 1.0, y + offset, size, thickness, color);
    } else {
        push_square_outline(quads, x, y, size, thickness, color);
    }
}

fn cursor_for_resize(direction: ResizeDirection) -> CursorIcon {
    match direction {
        ResizeDirection::East => CursorIcon::EResize,
        ResizeDirection::North => CursorIcon::NResize,
        ResizeDirection::NorthEast => CursorIcon::NeResize,
        ResizeDirection::NorthWest => CursorIcon::NwResize,
        ResizeDirection::South => CursorIcon::SResize,
        ResizeDirection::SouthEast => CursorIcon::SeResize,
        ResizeDirection::SouthWest => CursorIcon::SwResize,
        ResizeDirection::West => CursorIcon::WResize,
    }
}

fn window_icon() -> Option<Icon> {
    let bytes = include_bytes!("../assets/icon-512.png");
    let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .ok()?;
    let mut buffer = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    let data = &buffer[..info.buffer_size()];
    let rgba = match (info.color_type, info.bit_depth) {
        (png::ColorType::Rgba, png::BitDepth::Eight) => data.to_vec(),
        (png::ColorType::Rgb, png::BitDepth::Eight) => {
            let (pixels, remainder) = data.as_chunks::<3>();
            if !remainder.is_empty() {
                return None;
            }
            let mut rgba = Vec::with_capacity(pixels.len() * 4);
            for pixel in pixels {
                rgba.extend_from_slice(pixel);
                rgba.push(255);
            }
            rgba
        }
        _ => return None,
    };
    Icon::from_rgba(rgba, info.width, info.height).ok()
}

fn label_intersects_rect(label: &Label, rect: Rect) -> bool {
    let height = (label.font_size * 1.35).max(1.0);
    label.x < rect.right()
        && label.x + label.width > rect.x
        && label.y < rect.bottom()
        && label.y + height > rect.y
}

fn push_close_icon(quads: &mut Vec<Quad>, rect: Rect, scale: f32, color: Rgb) {
    let extent = (rect.width.min(rect.height) * 0.5).max(4.0 * scale);
    let thickness = (1.6 * scale).max(1.0);
    let left = rect.x + (rect.width - extent) / 2.0;
    let top = rect.y + (rect.height - extent) / 2.0;
    let travel = (extent - thickness).max(0.0);
    let steps = 5;

    for index in 0..steps {
        let t = index as f32 / (steps - 1) as f32;
        let x = left + t * travel;
        let y = top + t * travel;
        quads.push(Quad::rounded(
            x,
            y,
            thickness,
            thickness,
            thickness / 2.0,
            to_linear(color, 1.0),
        ));
        let x = left + (1.0 - t) * travel;
        quads.push(Quad::rounded(
            x,
            y,
            thickness,
            thickness,
            thickness / 2.0,
            to_linear(color, 1.0),
        ));
    }
}

fn push_topbar_hover(quads: &mut Vec<Quad>, rect: Rect, scale: f32, theme: &Theme) {
    let padding = (2.0 * scale).max(1.0);
    quads.push(Quad::rounded(
        rect.x - padding,
        rect.y - padding,
        rect.width + padding * 2.0,
        rect.height + padding * 2.0,
        3.0 * scale,
        to_linear(theme.sidebar_hover, 1.0),
    ));
}

fn push_rect_outline(quads: &mut Vec<Quad>, rect: Rect, thickness: f32, color: [f32; 4]) {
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

fn pane_drop_direction(rect: Rect, x: f32, y: f32) -> Option<SplitDirection> {
    if !rect.contains(x, y) || rect.width <= 1.0 || rect.height <= 1.0 {
        return None;
    }
    let edge = 0.3;
    let horizontal = (x - rect.x) / rect.width;
    let vertical = (y - rect.y) / rect.height;
    if horizontal < edge {
        Some(SplitDirection::Left)
    } else if horizontal > 1.0 - edge {
        Some(SplitDirection::Right)
    } else if vertical < edge {
        Some(SplitDirection::Up)
    } else if vertical > 1.0 - edge {
        Some(SplitDirection::Down)
    } else {
        None
    }
}

fn push_cursor_quads(
    quads: &mut Vec<Quad>,
    content: Rect,
    frame: &Frame,
    metrics: CellMetrics,
    theme: &Theme,
    focused: bool,
    scale: f32,
) {
    let Some(cursor) = frame.cursor else {
        return;
    };

    let x = content.x + cursor.col as f32 * metrics.width;
    let y = content.y + cursor.row as f32 * metrics.height;

    if !focused {
        push_rect_outline(
            quads,
            Rect::new(x, y, metrics.width, metrics.height),
            (1.25 * scale).max(1.0),
            to_linear(theme.cursor, 0.45),
        );
        return;
    }

    match cursor.shape {
        CursorShapeKind::Block => quads.push(Quad::new(
            x,
            y,
            metrics.width,
            metrics.height,
            to_linear(theme.cursor, 0.55),
        )),
        CursorShapeKind::Beam => quads.push(Quad::new(
            x,
            y,
            (2.0 * scale).max(2.0),
            metrics.height,
            to_linear(theme.cursor, 0.92),
        )),
        CursorShapeKind::Underline => quads.push(Quad::new(
            x,
            y + metrics.height - (2.0 * scale).max(2.0),
            metrics.width,
            (2.0 * scale).max(2.0),
            to_linear(theme.cursor, 0.92),
        )),
    }
}

const HIGHLIGHT_LIMIT: usize = 2 * 1024 * 1024;
const HIGHLIGHT_MAX_LINES: usize = 40_000;

struct PopupLayout {
    rect: Rect,
    first: usize,
    rows: usize,
    row_height: f32,
    padding: f32,
}

#[derive(Clone, Copy)]
struct PopupGeometry {
    content: Rect,
    row: usize,
    col: usize,
    selected: usize,
    metrics: CellMetrics,
    ui_font_size: f32,
    scale: f32,
}

fn popup_layout(geometry: PopupGeometry, candidates: &[complete::Candidate]) -> PopupLayout {
    let PopupGeometry {
        content,
        row,
        col,
        selected,
        metrics,
        ui_font_size,
        scale,
    } = geometry;
    let padding = 6.0 * scale;
    if candidates.is_empty() {
        return PopupLayout {
            rect: Rect::default(),
            first: 0,
            rows: 0,
            row_height: 1.0,
            padding,
        };
    }
    let row_height = (ui_font_size * 1.65).max(metrics.height * 0.9);
    let max_chars = candidates
        .iter()
        .map(|candidate| candidate.label.chars().count())
        .max()
        .unwrap_or(12)
        .min(72);
    let max_width = (content.width - 8.0 * scale).max(80.0);
    let width = ((max_chars as f32 * ui_font_size * 0.58) + 150.0 * scale)
        .max(180.0 * scale)
        .min(max_width);
    let max_rows = (((content.height - 18.0 * scale) / row_height).floor() as usize).max(1);
    let rows = candidates.len().min(8).min(max_rows).max(1);
    let selected = selected.min(candidates.len().saturating_sub(1));
    let first = if selected >= rows {
        (selected + 1 - rows).min(candidates.len() - rows)
    } else {
        0
    };
    let height = rows as f32 * row_height + padding * 2.0;

    let anchor_x = content.x + col as f32 * metrics.width;
    let x = anchor_x
        .min(content.right() - width - 3.0 * scale)
        .max(content.x + 3.0 * scale);
    let below = content.y + (row + 1) as f32 * metrics.height + 4.0 * scale;
    let y = if below + height <= content.bottom() - 3.0 * scale {
        below
    } else {
        (content.y + row as f32 * metrics.height - height - 4.0 * scale)
            .max(content.y + 3.0 * scale)
    };

    PopupLayout {
        rect: Rect::new(x, y, width, height),
        first,
        rows,
        row_height,
        padding,
    }
}

/// Replace part of the rendered terminal rows with spaces so the popup is not
/// drawn over terminal glyphs. Runs keep their byte ranges because only ASCII
/// characters are replaced; rows with wide or non-ASCII glyphs are cleared
/// entirely as a safe fallback.
fn collect_prompt_trims(frame: &Frame, enabled: bool) -> Vec<PromptTrim> {
    if !enabled {
        return Vec::new();
    }
    let mut trims = Vec::new();
    let mut row = 0;
    while row < frame.rows.len() {
        let text = &frame.rows[row].text;
        if let Some(columns) = complete::line::prompt_user_prefix_len(text, frame.cols) {
            trims.push(PromptTrim { row, columns });
            row += 1;
            continue;
        }

        // A narrow pane wraps the prompt: the `user@host` prefix, its trailing
        // space and even the prompt marker can spill onto following rows. Join
        // a few rows so the prefix can still be hidden while keeping the cwd
        // and the marker, which is what the user actually wants to see.
        let wrapped = complete::line::user_host_prefix_len(text).is_some()
            && text
                .chars()
                .last()
                .is_some_and(|character| character != ' ');
        if !wrapped {
            row += 1;
            continue;
        }

        let mut joined = text.clone();
        let mut rows_used = 1;
        let mut prefix = None;
        while rows_used < 4 && row + rows_used < frame.rows.len() {
            joined.push_str(&frame.rows[row + rows_used].text);
            rows_used += 1;
            if let Some(columns) = complete::line::prompt_user_prefix_len(&joined, usize::MAX) {
                prefix = Some(columns);
                break;
            }
        }

        let Some(mut remaining) = prefix else {
            row += 1;
            continue;
        };
        for offset in 0..rows_used {
            let row_len = frame.rows[row + offset].text.chars().count();
            let columns = remaining.min(row_len);
            remaining = remaining.saturating_sub(columns);
            if columns > 0 {
                trims.push(PromptTrim {
                    row: row + offset,
                    columns,
                });
            }
            if remaining == 0 {
                break;
            }
        }
        row += rows_used;
    }
    trims
}

fn trim_prompt_row(frame: &mut Frame, row_index: usize, columns: usize) {
    let cols = frame.cols;
    let cursor_row = frame.cursor.map(|cursor| cursor.row);
    let Some(row) = frame.rows.get_mut(row_index) else {
        return;
    };
    if columns == 0 {
        return;
    }

    if !row.cells.is_empty() {
        let Some(first_kept) = row
            .cells
            .iter()
            .position(|cell| usize::from(cell.col) >= columns)
        else {
            row.text.clear();
            row.text.extend(std::iter::repeat_n(' ', cols));
            row.runs.clear();
            row.backgrounds.clear();
            row.decorations.clear();
            row.cells.clear();
            if cursor_row == Some(row_index)
                && let Some(cursor) = &mut frame.cursor
            {
                cursor.col = 0;
            }
            return;
        };

        let prefix_bytes = row.cells[first_kept].byte_start as usize;
        let mut text = row.text.get(prefix_bytes..).unwrap_or_default().to_owned();
        row.cells.drain(..first_kept);
        for cell in &mut row.cells {
            cell.col = cell.col.saturating_sub(columns as u16);
            cell.byte_start = cell.byte_start.saturating_sub(prefix_bytes as u32);
            cell.byte_end = cell.byte_end.saturating_sub(prefix_bytes as u32);
        }
        let mut next_col = row
            .cells
            .last()
            .map_or(0, |cell| usize::from(cell.col) + usize::from(cell.width));
        while next_col < cols {
            let start = text.len() as u32;
            text.push(' ');
            row.cells.push(crate::term::frame::CellSpan {
                col: next_col as u16,
                width: 1,
                byte_start: start,
                byte_end: start + 1,
            });
            next_col += 1;
        }
        row.text = text;

        for run in &mut row.runs {
            run.range = run.range.start.saturating_sub(prefix_bytes)
                ..run.range.end.saturating_sub(prefix_bytes);
        }
        row.runs.retain(|run| !run.range.is_empty());

        let mut backgrounds = Vec::with_capacity(row.backgrounds.len());
        for background in &row.backgrounds {
            let start = background.start.saturating_sub(columns);
            let end = background.end.saturating_sub(columns);
            if end > start {
                backgrounds.push(Background {
                    start,
                    end,
                    color: background.color,
                });
            }
        }
        row.backgrounds = backgrounds;
        for decoration in &mut row.decorations {
            decoration.columns = decoration.columns.start.saturating_sub(columns)
                ..decoration.columns.end.saturating_sub(columns);
        }
        row.decorations
            .retain(|decoration| !decoration.columns.is_empty());

        if cursor_row == Some(row_index)
            && let Some(cursor) = &mut frame.cursor
        {
            cursor.col = cursor.col.saturating_sub(columns);
        }
        return;
    }

    let char_count = row.text.chars().count();
    if columns == 0 || char_count == 0 {
        return;
    }

    if columns >= char_count {
        // The whole row belongs to the hidden prefix. Keep an empty, padded
        // row so the rest of the grid stays aligned.
        row.text.clear();
        row.text.extend(std::iter::repeat_n(' ', cols));
        row.runs.clear();
        row.backgrounds.clear();
        row.decorations.clear();
        row.cells.clear();
        if cursor_row == Some(row_index)
            && let Some(cursor) = &mut frame.cursor
        {
            cursor.col = 0;
        }
        return;
    }

    let prefix_bytes: usize = row.text.chars().take(columns).map(char::len_utf8).sum();
    let mut text: String = row.text.chars().skip(columns).collect();
    while text.chars().count() < cols {
        text.push(' ');
    }
    row.text = text;

    for run in &mut row.runs {
        run.range = run.range.start.saturating_sub(prefix_bytes)
            ..run.range.end.saturating_sub(prefix_bytes);
    }
    row.runs.retain(|run| !run.range.is_empty());

    let mut backgrounds = Vec::with_capacity(row.backgrounds.len());
    for background in &row.backgrounds {
        let start = background.start.saturating_sub(columns);
        let end = background.end.saturating_sub(columns);
        if end > start {
            backgrounds.push(Background {
                start,
                end,
                color: background.color,
            });
        }
    }
    row.backgrounds = backgrounds;
    for decoration in &mut row.decorations {
        decoration.columns = decoration.columns.start.saturating_sub(columns)
            ..decoration.columns.end.saturating_sub(columns);
    }
    row.decorations
        .retain(|decoration| !decoration.columns.is_empty());

    if cursor_row == Some(row_index)
        && let Some(cursor) = &mut frame.cursor
    {
        cursor.col = cursor.col.saturating_sub(columns);
    }
}

fn blank_frame_rect(
    frame: &mut Frame,
    content: Rect,
    rect: Rect,
    metrics: CellMetrics,
    theme: &Theme,
) -> Option<(usize, usize, usize, usize)> {
    if frame.rows.is_empty()
        || rect.right() <= content.x
        || rect.x >= content.right()
        || rect.bottom() <= content.y
        || rect.y >= content.bottom()
    {
        return None;
    }
    let row_start = (((rect.y - content.y) / metrics.height).floor() as isize)
        .clamp(0, frame.rows.len() as isize - 1) as usize;
    let row_end =
        (((rect.bottom() - content.y) / metrics.height).ceil() as usize).min(frame.rows.len());
    let col_start = (((rect.x - content.x) / metrics.width).floor() as isize)
        .clamp(0, frame.cols as isize - 1) as usize;
    let col_end = (((rect.right() - content.x) / metrics.width).ceil() as usize).min(frame.cols);
    blank_region(frame, row_start..row_end, col_start..col_end, theme);
    Some((row_start, row_end, col_start, col_end))
}

fn blank_region(
    frame: &mut Frame,
    rows: std::ops::Range<usize>,
    cols: std::ops::Range<usize>,
    theme: &Theme,
) {
    if rows.is_empty() || cols.is_empty() {
        return;
    }
    let col_start = cols.start;
    let col_end = cols.end;

    for row in frame.rows.iter_mut().take(rows.end).skip(rows.start) {
        if !row.cells.is_empty() {
            clear_row(row, frame.cols, theme);
            continue;
        }
        let mut chars: Vec<char> = row.text.chars().collect();
        if chars.len() != frame.cols {
            clear_row(row, frame.cols, theme);
            continue;
        }
        if (col_start..col_end).any(|column| {
            chars
                .get(column)
                .is_some_and(|character| !character.is_ascii())
        }) {
            clear_row(row, frame.cols, theme);
            continue;
        }

        let mut changed = false;
        for character in chars.iter_mut().take(col_end).skip(col_start) {
            if *character != ' ' {
                *character = ' ';
                changed = true;
            }
        }
        if changed {
            row.text = chars.into_iter().collect();
            row.decorations.retain(|decoration| {
                decoration.columns.end <= col_start || decoration.columns.start >= col_end
            });
        }
    }
}

fn clear_row(row: &mut Row, cols: usize, theme: &Theme) {
    row.text = " ".repeat(cols);
    row.runs = vec![Run::plain(0..cols, theme.background)];
    row.decorations.clear();
    row.cells.clear();
}

fn editor_switch_buttons(layout: EditorLayout, scale: f32) -> [(EditorSwitchChoice, Rect); 3] {
    let gap = 4.0 * scale;
    let available = (layout.header.width - 2.0 * layout.padding - 2.0 * gap).max(0.0);
    let width = (available / 3.0).min(76.0 * scale);
    let x = layout.header.right() - layout.padding - 3.0 * width - 2.0 * gap;
    let height = (22.0 * scale).min(layout.header.height / 2.0);
    let y = layout.header.bottom() - height - gap;
    std::array::from_fn(|index| {
        (
            EditorSwitchChoice::ALL[index],
            Rect::new(x + (width + gap) * index as f32, y, width, height),
        )
    })
}

fn editor_cursor_for_point(
    text: Rect,
    metrics: CellMetrics,
    scroll_row: usize,
    scroll_col: usize,
    position: PhysicalPosition<f64>,
) -> Option<(usize, usize)> {
    let (x, y) = (position.x as f32, position.y as f32);
    if !text.contains(x, y) {
        return None;
    }
    let column = ((x - text.x) / metrics.width).floor().max(0.0) as usize;
    let row = ((y - text.y) / metrics.height).floor().max(0.0) as usize;
    Some((scroll_row + row, scroll_col + column))
}

fn editor_cursor_for_point_clamped(
    text: Rect,
    metrics: CellMetrics,
    scroll_row: usize,
    scroll_col: usize,
    position: PhysicalPosition<f64>,
) -> (usize, usize) {
    let x = (position.x as f32).clamp(text.x, text.right());
    let y = (position.y as f32).clamp(text.y, (text.bottom() - 1.0).max(text.y));
    let column = ((x - text.x) / metrics.width).round().max(0.0) as usize;
    let row = ((y - text.y) / metrics.height).floor().max(0.0) as usize;
    (scroll_row + row, scroll_col + column)
}

fn editor_gutter_digits(line_count: usize) -> usize {
    let mut n = line_count.max(1);
    let mut digits = 0usize;
    while n > 0 {
        n /= 10;
        digits += 1;
    }
    digits.max(3)
}

fn build_editor_gutter_frame(
    editor: &Editor,
    gutter: Rect,
    digits: usize,
    metrics: CellMetrics,
    theme: &Theme,
) -> Frame {
    editor.build_gutter_frame(gutter, digits, metrics, theme)
}

fn build_editor_frame(editor: &Editor, text: Rect, metrics: CellMetrics, theme: &Theme) -> Frame {
    editor.build_frame(text, metrics, theme, true)
}

/// Scrollback history budget constants and planning.
const MIN_SCROLLBACK_LINES: usize = 1_000;
const SCROLLBACK_CELL_BYTES: usize = 32;

#[derive(Clone, Copy, Debug)]
struct ScrollbackPane {
    id: PaneId,
    cols: usize,
    active: bool,
    focused: bool,
}

fn estimate_scrollback_bytes(cols: usize, lines: usize) -> usize {
    cols.saturating_mul(lines)
        .saturating_mul(SCROLLBACK_CELL_BYTES)
}

fn plan_scrollback_limits(panes: &[ScrollbackPane], config: &Config) -> HashMap<PaneId, usize> {
    let mut limits: HashMap<PaneId, usize> = panes
        .iter()
        .map(|pane| {
            let limit = if pane.active {
                config.scrollback_lines
            } else {
                config.hidden_scrollback_lines
            };
            (pane.id, limit)
        })
        .collect();

    if config.scrollback_budget_mb == 0 {
        return limits;
    }

    let budget = (config.scrollback_budget_mb as usize).saturating_mul(1024 * 1024);
    let estimate = |limits: &HashMap<PaneId, usize>| {
        panes.iter().fold(0usize, |total, pane| {
            let limit = limits.get(&pane.id).copied().unwrap_or(0);
            total.saturating_add(estimate_scrollback_bytes(pane.cols, limit))
        })
    };
    let mut total = estimate(&limits);
    if total <= budget {
        return limits;
    }

    // Hidden sessions yield their history first, then visible panes, then the
    // focused pane. Every pane keeps at least MIN_SCROLLBACK_LINES.
    for priority in 0..=2u8 {
        for pane in panes {
            if total <= budget {
                break;
            }
            let pane_priority = match (pane.active, pane.focused) {
                (false, _) => 0,
                (true, false) => 1,
                (true, true) => 2,
            };
            if pane_priority != priority {
                continue;
            }

            let current = limits.get(&pane.id).copied().unwrap_or(0);
            if current <= MIN_SCROLLBACK_LINES {
                continue;
            }

            let bytes_per_line = pane.cols.saturating_mul(SCROLLBACK_CELL_BYTES).max(1);
            let excess = total - budget;
            let reduce = excess
                .div_ceil(bytes_per_line)
                .max(1)
                .min(current - MIN_SCROLLBACK_LINES);
            let target = current - reduce;
            limits.insert(pane.id, target);
            total = total.saturating_sub((current - target).saturating_mul(bytes_per_line));
        }
    }

    limits
}

fn arrow_direction(code: KeyCode) -> Option<FocusDirection> {
    match code {
        KeyCode::ArrowLeft => Some(FocusDirection::Left),
        KeyCode::ArrowRight => Some(FocusDirection::Right),
        KeyCode::ArrowUp => Some(FocusDirection::Up),
        KeyCode::ArrowDown => Some(FocusDirection::Down),
        _ => None,
    }
}

fn digit_index(code: KeyCode) -> Option<usize> {
    match code {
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
    }
}

#[cfg(test)]
#[path = "tests/app.rs"]
mod tests;
