use std::collections::HashSet;
use std::sync::Arc;

use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::config::Config;
use crate::diff_view::{self, DiffViewMode, build_file_diff};
use crate::event::UserEvent;
use crate::forge::{ForgeKind, ForgeTokens};
use crate::git::ops as git_ops;
use crate::layout::Rect;
use crate::render::Renderer;
use crate::render::quads::Quad;
use crate::render::scene::{Label, PaneLayer, Scene};
use crate::review::{
    self, CodeReview, FileDiff, FileStatus, RemoteChange, ReviewDetail, ReviewKind, ReviewSummary,
};
use crate::term::color::to_linear;
use crate::ui::{self, ButtonKind, ButtonSpec, Tokens};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Reviews,
    Files,
    Diff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListMode {
    Local,
    PullRequests,
}

struct Layout {
    header: Rect,
    footer: Rect,
    refresh: Rect,
    reviews: Rect,
    tabs: [Rect; 2],
    search: Option<Rect>,
    list_area: Rect,
    files: Option<Rect>,
    diff: Option<Rect>,
    diff_title: Option<Rect>,
    diff_text: Option<Rect>,
    diff_mode_toggle: Option<Rect>,
    revert: Option<Rect>,
    content: Rect,
    review_rows: Vec<(usize, Rect)>,
    file_rows: Vec<(usize, Rect)>,
    padding: f32,
    reviews_visible: usize,
    files_visible: usize,
    diff_visible: usize,
}

pub struct ReviewWindow {
    window: Arc<Window>,
    renderer: Renderer,
    review: CodeReview,
    proxy: EventLoopProxy<UserEvent>,
    modifiers: ModifiersState,
    focused: bool,
    cursor: PhysicalPosition<f64>,
    focus: Focus,
    mode: ListMode,
    search: String,
    search_focused: bool,
    selected_file: usize,
    file_offset: usize,
    pr_selected: usize,
    pr_offset: usize,
    reviewed: HashSet<String>,
    request_id: u64,
    list_request_id: u64,
    list_loading: bool,
    prs_request_id: u64,
    pr_filtered: Vec<usize>,
    pr_search_text: Vec<String>,
    revert_request_id: u64,
    reverting: bool,
    pending_revert: Option<usize>,
    revert_status: Option<(String, bool)>,
    diff_mode: DiffViewMode,
    close_requested: bool,
}

impl ReviewWindow {
    pub fn new(
        window: Arc<Window>,
        renderer: Renderer,
        directory: std::path::PathBuf,
        proxy: EventLoopProxy<UserEvent>,
        tokens: ForgeTokens,
        diff_mode: DiffViewMode,
    ) -> Self {
        Self {
            window,
            renderer,
            review: CodeReview::pending(directory, tokens),
            proxy,
            modifiers: ModifiersState::empty(),
            focused: true,
            cursor: PhysicalPosition::new(0.0, 0.0),
            focus: Focus::Reviews,
            mode: ListMode::Local,
            search: String::new(),
            search_focused: false,
            selected_file: 0,
            file_offset: 0,
            pr_selected: 0,
            pr_offset: 0,
            reviewed: HashSet::new(),
            request_id: 0,
            list_request_id: 0,
            list_loading: false,
            prs_request_id: 0,
            pr_filtered: Vec::new(),
            pr_search_text: Vec::new(),
            revert_request_id: 0,
            reverting: false,
            pending_revert: None,
            revert_status: None,
            diff_mode,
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
        if !self.list_loading && self.review.reviews.is_empty() && self.review.error.is_none() {
            // Start only after the window is registered with the event loop;
            // otherwise a fast worker could reply before the event handler can
            // route the result back to this window.
            self.start_list_load();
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
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.on_mouse(state, button, config);
            }
            WindowEvent::MouseWheel { delta, .. } => self.on_wheel(delta, config),
            _ => {}
        }
    }

    pub fn apply_list(
        &mut self,
        request_id: u64,
        result: std::result::Result<crate::review::ReviewList, String>,
    ) {
        if request_id != self.list_request_id {
            return;
        }
        self.list_loading = false;
        self.review.apply_list(result);
        log::info!(
            "review list loaded: {} review(s)",
            self.review.reviews.len()
        );
        self.reviewed.clear();
        self.selected_file = 0;
        self.file_offset = 0;
        self.review.scroll_row = 0;
        self.review.scroll_col = 0;
        self.pending_revert = None;
        self.revert_status = None;
        self.window.request_redraw();
    }

    pub fn apply_detail(
        &mut self,
        request_id: u64,
        result: std::result::Result<ReviewDetail, String>,
    ) {
        if request_id != self.request_id {
            return;
        }

        if let Ok(detail) = &result {
            log::info!(
                "review window loaded: {} files, +{} −{}",
                detail.files.len(),
                detail.additions,
                detail.deletions
            );
        }

        self.review.apply_detail(request_id, result);
        self.selected_file = 0;
        self.file_offset = 0;
        self.review.scroll_row = 0;
        self.review.scroll_col = 0;
        self.reviewed.clear();
        self.window.request_redraw();
    }

    pub fn apply_revert(
        &mut self,
        request_id: u64,
        path: String,
        result: std::result::Result<String, String>,
    ) {
        if request_id != self.revert_request_id {
            return;
        }
        self.reverting = false;
        self.pending_revert = None;
        match result {
            Ok(message) => {
                let status = format!("{message} · {path}");
                if let Some(summary) = self
                    .review
                    .detail
                    .as_ref()
                    .map(|detail| detail.summary.clone())
                {
                    self.start_detail(summary);
                } else {
                    self.window.request_redraw();
                }
                self.revert_status = Some((status, false));
            }
            Err(error) => {
                self.revert_status = Some((format!("{error} · {path}"), true));
                self.window.request_redraw();
            }
        }
    }

    pub fn apply_pull_requests(
        &mut self,
        request_id: u64,
        result: std::result::Result<Vec<RemoteChange>, String>,
    ) {
        if request_id != self.prs_request_id {
            return;
        }

        if let Ok(changes) = &result {
            log::info!("loaded {} remote change(s)", changes.len());
        }

        self.review.apply_pull_requests(result);
        self.rebuild_pr_search_text();
        self.pr_selected = 0;
        self.pr_offset = 0;
        self.window.request_redraw();
    }

    fn refresh_current(&mut self) {
        self.revert_request_id = self.revert_request_id.wrapping_add(1);
        self.reverting = false;
        self.pending_revert = None;
        self.revert_status = None;
        match self.mode {
            ListMode::Local => {
                self.start_list_load();
                self.reviewed.clear();
                self.selected_file = 0;
                self.file_offset = 0;
            }
            ListMode::PullRequests => {
                self.review.prs_loaded = false;
                self.start_prs_load();
                self.pr_selected = 0;
                self.pr_offset = 0;
            }
        }
    }

    fn start_list_load(&mut self) {
        self.list_request_id = self.list_request_id.wrapping_add(1);
        let request_id = self.list_request_id;
        self.list_loading = true;
        self.review.error = None;

        let start = self.review.repo.clone();
        let proxy = self.proxy.clone();
        let window_id = self.window.id();
        let spawned = std::thread::Builder::new()
            .name("review-list".into())
            .spawn(move || {
                let result = review::load_list(&start).map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::ReviewListLoaded {
                    window_id,
                    request_id,
                    result,
                });
            });

        if let Err(error) = spawned {
            self.list_loading = false;
            self.review.error = Some(format!("Could not load Code Review: {error}"));
        }

        self.window.request_redraw();
    }

    fn start_prs_load(&mut self) {
        if self.review.prs_loading {
            return;
        }

        self.prs_request_id = self.prs_request_id.wrapping_add(1);
        let request_id = self.prs_request_id;
        self.review.prs_loading = true;
        self.review.prs_error = None;

        let repo = self.review.repo.clone();
        let tokens = self.review.tokens.clone();
        let proxy = self.proxy.clone();
        let window_id = self.window.id();
        let spawned = std::thread::Builder::new()
            .name("pull-requests".into())
            .spawn(move || {
                let result = crate::forge::load_open_changes(&repo, &tokens)
                    .map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::PullRequestsLoaded {
                    window_id,
                    request_id,
                    result,
                });
            });

        if let Err(error) = spawned {
            self.review.prs_loading = false;
            self.review.prs_error = Some(format!("Could not load pull requests: {error}"));
        }

        self.window.request_redraw();
    }

    fn rebuild_pr_search_text(&mut self) {
        self.pr_search_text = self
            .review
            .pull_requests
            .iter()
            .map(|pull| {
                format!(
                    "{} {} {} {} {} {}",
                    pull.id_label(),
                    pull.id,
                    pull.title,
                    pull.author,
                    pull.source_branch,
                    pull.target_branch
                )
                .to_lowercase()
            })
            .collect();
        self.rebuild_pr_filter();
    }

    fn rebuild_pr_filter(&mut self) {
        let terms: Vec<String> = self
            .search
            .split_whitespace()
            .map(|term| term.to_lowercase())
            .collect();

        self.pr_filtered = self
            .pr_search_text
            .iter()
            .enumerate()
            .filter(|(_, haystack)| terms.iter().all(|term| haystack.contains(term)))
            .map(|(index, _)| index)
            .collect();

        if self.mode == ListMode::PullRequests {
            self.pr_selected = self
                .pr_selected
                .min(self.pr_filtered.len().saturating_sub(1));
        }
    }

    fn item_count(&self) -> usize {
        match self.mode {
            ListMode::Local => self.review.reviews.len(),
            ListMode::PullRequests => self.pr_filtered.len(),
        }
    }

    fn selected_index(&self) -> usize {
        match self.mode {
            ListMode::Local => self.review.selected,
            ListMode::PullRequests => self.pr_selected,
        }
    }

    fn set_mode(&mut self, mode: ListMode) {
        if self.mode == mode {
            if mode == ListMode::PullRequests {
                self.focus = Focus::Reviews;
                self.search_focused = true;
                self.window.request_redraw();
            }
            return;
        }

        self.mode = mode;
        self.search_focused = false;
        self.review.back_to_list();
        self.reviewed.clear();
        self.selected_file = 0;
        self.file_offset = 0;
        self.revert_request_id = self.revert_request_id.wrapping_add(1);
        self.reverting = false;
        self.pending_revert = None;
        self.revert_status = None;

        if mode == ListMode::PullRequests {
            if !self.review.prs_loaded && !self.review.prs_loading {
                self.start_prs_load();
            }
            self.search_focused = true;
            self.pr_selected = 0;
            self.pr_offset = 0;
        }

        self.window.request_redraw();
    }

    fn reset_selection(&mut self) {
        self.review.back_to_list();
        self.reviewed.clear();
        self.selected_file = 0;
        self.file_offset = 0;
        self.revert_request_id = self.revert_request_id.wrapping_add(1);
        self.reverting = false;
        self.pending_revert = None;
        self.revert_status = None;
    }

    fn reset_pr_selection(&mut self) {
        self.rebuild_pr_filter();
        self.pr_selected = 0;
        self.pr_offset = 0;
        self.reset_selection();
    }

    fn set_selected(&mut self, index: usize) {
        match self.mode {
            ListMode::Local => self.review.selected = index,
            ListMode::PullRequests => self.pr_selected = index,
        }
        self.reset_selection();
    }

    fn select_relative(&mut self, delta: isize) {
        let count = self.item_count();
        if count == 0 {
            return;
        }

        let current = self.selected_index().min(count - 1);
        let next = (current as isize + delta).clamp(0, count as isize - 1) as usize;
        self.set_selected(next);
    }

    fn selected_summary(&self) -> Option<ReviewSummary> {
        match self.mode {
            ListMode::Local => self.review.reviews.get(self.review.selected).cloned(),
            ListMode::PullRequests => self
                .pr_filtered
                .get(self.pr_selected)
                .and_then(|index| self.review.pull_requests.get(*index))
                .map(RemoteChange::to_review),
        }
    }

    fn start_selected(&mut self) {
        let Some(summary) = self.selected_summary() else {
            return;
        };
        self.start_detail(summary);
    }

    fn start_detail(&mut self, summary: ReviewSummary) {
        self.request_id = self.request_id.wrapping_add(1);
        let request_id = self.request_id;
        self.revert_request_id = self.revert_request_id.wrapping_add(1);
        self.pending_revert = None;
        self.reverting = false;
        self.revert_status = None;
        let (repo, summary) = self.review.start_loading_summary(request_id, summary);

        let proxy = self.proxy.clone();
        let window_id = self.window.id();
        let tokens = self.review.tokens.clone();
        let spawned = std::thread::Builder::new()
            .name("code-review".into())
            .spawn(move || {
                let result = review::load_detail(&repo, &summary, &tokens)
                    .map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::ReviewLoaded {
                    window_id,
                    request_id,
                    result,
                });
            });

        if let Err(error) = spawned {
            self.review.loading = false;
            self.review.error = Some(format!("Could not open Code Review: {error}"));
        }

        self.window.request_redraw();
    }

    fn toggle_reviewed(&mut self, index: usize) {
        let Some(file) = self
            .review
            .detail
            .as_ref()
            .and_then(|detail| detail.files.get(index))
        else {
            return;
        };

        let path = file.path.clone();
        if !self.reviewed.remove(&path) {
            self.reviewed.insert(path);
        }
        self.window.request_redraw();
    }

    fn working_file(&self) -> Option<&FileDiff> {
        let detail = self.review.detail.as_ref()?;
        if !matches!(detail.summary.kind, ReviewKind::Working) {
            return None;
        }
        detail.files.get(self.selected_file)
    }

    fn request_revert(&mut self) {
        if self.reverting {
            return;
        }
        let Some(file) = self.working_file().cloned() else {
            return;
        };
        if self.pending_revert == Some(self.selected_file) {
            self.perform_revert(file);
        } else {
            self.pending_revert = Some(self.selected_file);
            self.revert_status = None;
            self.window.request_redraw();
        }
    }

    fn perform_revert(&mut self, file: FileDiff) {
        let repo = self.review.repo.clone();
        let paths = file.revert_paths();
        let untracked = file.untracked;
        let path = file.path.clone();
        self.pending_revert = None;
        self.reverting = true;
        self.revert_request_id = self.revert_request_id.wrapping_add(1);
        let request_id = self.revert_request_id;

        let proxy = self.proxy.clone();
        let window_id = self.window.id();
        let event_path = path.clone();
        let spawned = std::thread::Builder::new()
            .name("review-revert-file".into())
            .spawn(move || {
                let action = git_ops::Action::RevertFile { paths, untracked };
                let result = git_ops::apply(&repo, &action).map_err(|error| format!("{error:#}"));
                let _ = proxy.send_event(UserEvent::ReviewFileReverted {
                    window_id,
                    request_id,
                    path: event_path,
                    result,
                });
            });

        if spawned.is_err() {
            self.reverting = false;
            self.revert_status = Some(("Could not start the revert".to_owned(), true));
        } else {
            let verb = if untracked { "Deleting" } else { "Reverting" };
            self.revert_status = Some((format!("{verb} {path}…"), false));
        }
        self.window.request_redraw();
    }

    fn is_reviewed(&self, file: &FileDiff) -> bool {
        self.reviewed.contains(&file.path)
    }

    fn on_ime(&mut self, text: &str) {
        if !self.search_focused || self.focus != Focus::Reviews {
            return;
        }
        if text.chars().any(char::is_control) {
            return;
        }

        self.search.push_str(text);
        self.reset_pr_selection();
        self.window.request_redraw();
    }

    fn on_key(&mut self, event: KeyEvent, config: &Config) {
        if event.state != ElementState::Pressed {
            return;
        }

        let command = self.modifiers.super_key() || self.modifiers.control_key();
        let focusable_files = self
            .review
            .detail
            .as_ref()
            .is_some_and(|detail| !detail.files.is_empty());

        if matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyW)) && command {
            self.close_requested = true;
            return;
        }

        if matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyF)) && command {
            if self.mode != ListMode::PullRequests {
                self.set_mode(ListMode::PullRequests);
            }
            self.focus = Focus::Reviews;
            self.search_focused = true;
            self.window.request_redraw();
            return;
        }

        if matches!(event.logical_key, Key::Named(NamedKey::Escape)) {
            if self.pending_revert.take().is_some() {
                self.window.request_redraw();
                return;
            }
            if self.search_focused {
                self.search_focused = false;
                self.window.request_redraw();
            } else {
                self.close_requested = true;
            }
            return;
        }

        if self.pending_revert.is_some() && matches!(event.logical_key, Key::Named(NamedKey::Enter))
        {
            self.request_revert();
            return;
        }

        if matches!(event.logical_key, Key::Named(NamedKey::Tab)) {
            self.search_focused = false;
            self.focus = match self.focus {
                Focus::Reviews if focusable_files => Focus::Files,
                Focus::Reviews => Focus::Reviews,
                Focus::Files => Focus::Diff,
                Focus::Diff => Focus::Reviews,
            };
            self.window.request_redraw();
            return;
        }

        let layout = self.layout(config);

        if self.search_focused && self.focus == Focus::Reviews {
            match &event.logical_key {
                Key::Named(NamedKey::Backspace) => {
                    self.search.pop();
                    self.reset_pr_selection();
                }
                Key::Named(NamedKey::Enter) => {
                    self.search_focused = false;
                    self.start_selected();
                }
                Key::Named(NamedKey::ArrowUp) => self.select_relative(-1),
                Key::Named(NamedKey::ArrowDown) => self.select_relative(1),
                Key::Named(NamedKey::PageUp) => {
                    self.select_relative(-(layout.reviews_visible as isize));
                }
                Key::Named(NamedKey::PageDown) => {
                    self.select_relative(layout.reviews_visible as isize);
                }
                Key::Named(NamedKey::Home) => {
                    if self.item_count() > 0 {
                        self.set_selected(0);
                    }
                }
                Key::Named(NamedKey::End) => {
                    let count = self.item_count();
                    if count > 0 {
                        self.set_selected(count - 1);
                    }
                }
                Key::Named(NamedKey::Space) => {
                    self.search.push(' ');
                    self.reset_pr_selection();
                }
                Key::Character(character) if !command && !self.modifiers.alt_key() => {
                    let text = character.as_str();
                    if !text.is_empty() && text.chars().all(|ch| !ch.is_control()) {
                        self.search.push_str(text);
                        self.reset_pr_selection();
                    }
                }
                _ => {}
            }

            self.window.request_redraw();
            return;
        }

        if command
            && self.modifiers.shift_key()
            && matches!(event.physical_key, PhysicalKey::Code(KeyCode::KeyV))
        {
            self.diff_mode = self.diff_mode.toggle();
            self.review.scroll_row = 0;
            self.review.scroll_col = 0;
            self.window.request_redraw();
            return;
        }

        let mut start_detail = false;

        match self.focus {
            Focus::Reviews => match &event.logical_key {
                Key::Named(NamedKey::ArrowUp) => self.select_relative(-1),
                Key::Named(NamedKey::ArrowDown) => self.select_relative(1),
                Key::Named(NamedKey::PageUp) => {
                    self.select_relative(-(layout.reviews_visible as isize));
                }
                Key::Named(NamedKey::PageDown) => {
                    self.select_relative(layout.reviews_visible as isize);
                }
                Key::Named(NamedKey::Home) => {
                    if self.item_count() > 0 {
                        self.set_selected(0);
                    }
                }
                Key::Named(NamedKey::End) => {
                    let count = self.item_count();
                    if count > 0 {
                        self.set_selected(count - 1);
                    }
                }
                Key::Named(NamedKey::Enter) if !self.review.loading => {
                    start_detail = true;
                }
                Key::Character(character) if character.as_str() == "r" && !command => {
                    self.refresh_current();
                }
                Key::Character(character) if character.as_str() == "/" && !command => {
                    if self.mode != ListMode::PullRequests {
                        self.set_mode(ListMode::PullRequests);
                    }
                    self.search_focused = true;
                }
                _ => {}
            },
            Focus::Files => {
                let previous_file = self.selected_file;
                let file_count = self
                    .review
                    .detail
                    .as_ref()
                    .map(|detail| detail.files.len())
                    .unwrap_or(0);
                match &event.logical_key {
                    Key::Named(NamedKey::ArrowUp) => {
                        self.selected_file = self.selected_file.saturating_sub(1);
                        self.review.scroll_row = 0;
                        self.review.scroll_col = 0;
                    }
                    Key::Named(NamedKey::ArrowDown) => {
                        if file_count > 0 {
                            self.selected_file = (self.selected_file + 1).min(file_count - 1);
                            self.review.scroll_row = 0;
                            self.review.scroll_col = 0;
                        }
                    }
                    Key::Named(NamedKey::PageUp) => {
                        self.selected_file =
                            self.selected_file.saturating_sub(layout.files_visible);
                    }
                    Key::Named(NamedKey::PageDown) => {
                        if file_count > 0 {
                            self.selected_file =
                                (self.selected_file + layout.files_visible).min(file_count - 1);
                        }
                    }
                    Key::Named(NamedKey::Home) => self.selected_file = 0,
                    Key::Named(NamedKey::End) => {
                        self.selected_file = file_count.saturating_sub(1);
                    }
                    Key::Named(NamedKey::Space) => {
                        self.toggle_reviewed(self.selected_file);
                    }
                    Key::Character(character) if character.as_str() == "m" => {
                        self.toggle_reviewed(self.selected_file);
                    }
                    Key::Named(NamedKey::Delete) | Key::Named(NamedKey::Backspace) => {
                        self.request_revert();
                    }
                    Key::Named(NamedKey::Enter) => self.focus = Focus::Diff,
                    _ => {}
                }

                if self.selected_file != previous_file {
                    self.pending_revert = None;
                    self.revert_status = None;
                }
                self.review.scroll_row = 0;
                self.review.scroll_col = 0;
            }
            Focus::Diff => {
                let total = self
                    .review
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.files.get(self.selected_file))
                    .map(|file| diff_view::total_rows(file, self.diff_mode))
                    .unwrap_or(0);
                let max_row = total.saturating_sub(layout.diff_visible);

                match &event.logical_key {
                    Key::Named(NamedKey::ArrowUp) => {
                        self.review.scroll_row = self.review.scroll_row.saturating_sub(1);
                    }
                    Key::Named(NamedKey::ArrowDown) => {
                        self.review.scroll_row = (self.review.scroll_row + 1).min(max_row);
                    }
                    Key::Named(NamedKey::PageUp) => {
                        self.review.scroll_row =
                            self.review.scroll_row.saturating_sub(layout.diff_visible);
                    }
                    Key::Named(NamedKey::PageDown) => {
                        self.review.scroll_row =
                            (self.review.scroll_row + layout.diff_visible).min(max_row);
                    }
                    Key::Named(NamedKey::Home) => self.review.scroll_row = 0,
                    Key::Named(NamedKey::End) => self.review.scroll_row = max_row,
                    Key::Named(NamedKey::ArrowLeft) => {
                        self.review.scroll_col = self.review.scroll_col.saturating_sub(4);
                    }
                    Key::Named(NamedKey::ArrowRight) => {
                        self.review.scroll_col = (self.review.scroll_col + 4).min(4000);
                    }
                    Key::Named(NamedKey::Delete) | Key::Named(NamedKey::Backspace) => {
                        self.request_revert();
                    }
                    _ => {}
                }
            }
        }

        if start_detail {
            self.start_selected();
        }

        self.window.request_redraw();
    }

    fn on_mouse(&mut self, state: ElementState, button: MouseButton, config: &Config) {
        if state != ElementState::Pressed || button != MouseButton::Left {
            return;
        }

        let layout = self.layout(config);
        let x = self.cursor.x as f32;
        let y = self.cursor.y as f32;

        if layout.refresh.contains(x, y) {
            self.refresh_current();
            self.window.request_redraw();
            return;
        }

        if layout.tabs[0].contains(x, y) {
            self.set_mode(ListMode::Local);
            return;
        }

        if layout.tabs[1].contains(x, y) {
            self.set_mode(ListMode::PullRequests);
            return;
        }

        if let Some(search) = layout.search
            && search.contains(x, y)
        {
            self.focus = Focus::Reviews;
            self.search_focused = true;
            self.pending_revert = None;
            self.window.request_redraw();
            return;
        }

        if layout.reviews.contains(x, y) {
            self.focus = Focus::Reviews;
            self.search_focused = false;
            if let Some((index, _)) = layout
                .review_rows
                .iter()
                .find(|(_, rect)| rect.contains(x, y))
            {
                self.set_selected(*index);
                self.start_selected();
            }
            self.window.request_redraw();
            return;
        }

        if let Some(files) = layout.files
            && files.contains(x, y)
        {
            self.focus = Focus::Files;
            if let Some((index, rect)) = layout
                .file_rows
                .iter()
                .find(|(_, rect)| rect.contains(x, y))
            {
                if x <= rect.x + 28.0 * self.renderer.scale_factor() as f32 {
                    self.toggle_reviewed(*index);
                } else {
                    self.selected_file = *index;
                    self.review.scroll_row = 0;
                    self.review.scroll_col = 0;
                    self.pending_revert = None;
                    self.revert_status = None;
                }
            }
            self.window.request_redraw();
            return;
        }

        if let Some(toggle) = layout.diff_mode_toggle
            && toggle.contains(x, y)
        {
            self.diff_mode = self.diff_mode.toggle();
            self.review.scroll_row = 0;
            self.review.scroll_col = 0;
            self.window.request_redraw();
            return;
        }

        if let Some(revert) = layout.revert
            && revert.contains(x, y)
        {
            self.request_revert();
            return;
        }

        if let Some(diff) = layout.diff
            && diff.contains(x, y)
        {
            self.focus = Focus::Diff;
            self.pending_revert = None;
            self.window.request_redraw();
        }
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta, config: &Config) {
        let layout = self.layout(config);
        let x = self.cursor.x as f32;
        let y = self.cursor.y as f32;
        let steps = match delta {
            MouseScrollDelta::LineDelta(_, y) => (y * 3.0).round() as i32,
            MouseScrollDelta::PixelDelta(position) => {
                (position.y as f32 / self.renderer.cell_metrics().height).round() as i32
            }
        };
        if steps == 0 {
            return;
        }

        if layout.list_area.contains(x, y) {
            self.select_relative(-(steps as isize));
        } else if let Some(files) = layout.files
            && files.contains(x, y)
        {
            let count = self
                .review
                .detail
                .as_ref()
                .map(|detail| detail.files.len())
                .unwrap_or(0);
            if count > 0 {
                self.selected_file =
                    (self.selected_file as i32 - steps).clamp(0, count as i32 - 1) as usize;
                self.review.scroll_row = 0;
                self.review.scroll_col = 0;
            }
        } else if let Some(diff) = layout.diff
            && diff.contains(x, y)
        {
            let total = self
                .review
                .detail
                .as_ref()
                .and_then(|detail| detail.files.get(self.selected_file))
                .map(|file| diff_view::total_rows(file, self.diff_mode))
                .unwrap_or(0);
            let max_row = total.saturating_sub(layout.diff_visible) as i32;
            self.review.scroll_row =
                (self.review.scroll_row as i32 - steps).clamp(0, max_row) as usize;
        }

        self.window.request_redraw();
    }

    fn layout(&mut self, _config: &Config) -> Layout {
        let size = self.window.inner_size();
        let width = size.width.max(1) as f32;
        let height = size.height.max(1) as f32;
        let scale = self.renderer.scale_factor() as f32;
        let metrics = self.renderer.cell_metrics();
        let padding = ui::px(ui::GUTTER, scale);

        let header = Rect::new(0.0, 0.0, width, ui::px(ui::HEADER_HEIGHT, scale));
        let footer = Rect::new(
            0.0,
            height - ui::px(ui::FOOTER_HEIGHT, scale),
            width,
            ui::px(ui::FOOTER_HEIGHT, scale),
        );
        let body = Rect::new(
            0.0,
            header.bottom(),
            width,
            (footer.y - header.bottom()).max(1.0),
        );
        let button_size = ui::px(ui::CLOSE_SIZE, scale);
        let refresh = Rect::new(
            width - padding - button_size,
            (header.height - button_size) / 2.0,
            button_size,
            button_size,
        );

        let reviews_width = ui::px(300.0, scale)
            .min(body.width * 0.32)
            .max(ui::px(200.0, scale).min(body.width * 0.4));
        let reviews = Rect::new(body.x, body.y, reviews_width, body.height);
        let content = Rect::new(
            reviews.right() + 1.0,
            body.y,
            (body.right() - reviews.right() - 1.0).max(1.0),
            body.height,
        );

        let tabs_height = ui::px(32.0, scale);
        let half = reviews.width / 2.0;
        let tabs = [
            Rect::new(reviews.x, reviews.y, half, tabs_height),
            Rect::new(
                reviews.x + half,
                reviews.y,
                (reviews.width - half).max(1.0),
                tabs_height,
            ),
        ];
        let search = (self.mode == ListMode::PullRequests).then(|| {
            Rect::new(
                reviews.x + 8.0 * scale,
                reviews.y + tabs_height + ui::px(8.0, scale),
                (reviews.width - 16.0 * scale).max(1.0),
                ui::px(32.0, scale),
            )
        });
        let list_top = reviews.y
            + tabs_height
            + if self.mode == ListMode::PullRequests {
                (8.0 + 32.0 + 8.0) * scale
            } else {
                0.0
            };
        let list_area = Rect::new(
            reviews.x,
            list_top,
            reviews.width,
            (reviews.bottom() - list_top).max(1.0),
        );
        let reviews_visible = (list_area.height / ui::px(56.0, scale).max(1.0))
            .floor()
            .max(1.0) as usize;

        let count = self.item_count();
        let selected = self.selected_index();
        if count > 0 {
            let offset = match self.mode {
                ListMode::Local => &mut self.review.list_offset,
                ListMode::PullRequests => &mut self.pr_offset,
            };
            if selected < *offset {
                *offset = selected;
            }
            if selected >= *offset + reviews_visible {
                *offset = selected + 1 - reviews_visible;
            }
            *offset = (*offset).min(count.saturating_sub(reviews_visible));
        } else {
            match self.mode {
                ListMode::Local => self.review.list_offset = 0,
                ListMode::PullRequests => self.pr_offset = 0,
            }
        }

        let start = match self.mode {
            ListMode::Local => self.review.list_offset,
            ListMode::PullRequests => self.pr_offset,
        };
        let mut review_rows = Vec::new();
        let end = (start + reviews_visible).min(count);
        for position in start..end {
            let y = list_area.y + (position - start) as f32 * ui::px(56.0, scale);
            review_rows.push((
                position,
                Rect::new(
                    reviews.x + 6.0 * scale,
                    y,
                    (reviews.width - 12.0 * scale).max(1.0),
                    ui::px(52.0, scale).max(1.0),
                ),
            ));
        }

        let detail = self.review.detail.as_ref();
        let files_width = ui::px(300.0, scale)
            .min(content.width * 0.4)
            .max(ui::px(180.0, scale).min(content.width * 0.45));
        let files = detail.map(|_| Rect::new(content.x, content.y, files_width, content.height));
        let diff = detail.map(|_| {
            Rect::new(
                content.x + files_width + 1.0,
                content.y,
                (content.right() - content.x - files_width - 1.0).max(1.0),
                content.height,
            )
        });
        let (diff_title, diff_text) = diff
            .map(|area| {
                let title = Rect::new(
                    area.x + padding,
                    area.y + padding * 0.5,
                    (area.width - padding * 2.0).max(1.0),
                    ui::px(32.0, scale),
                );
                let text = Rect::new(
                    area.x + padding,
                    title.bottom() + padding * 0.5,
                    (area.width - padding * 2.0).max(1.0),
                    (area.bottom() - title.bottom() - padding * 1.5).max(1.0),
                );
                (Some(title), Some(text))
            })
            .unwrap_or((None, None));

        let revert = diff_title
            .filter(|_| {
                detail.is_some_and(|detail| matches!(detail.summary.kind, ReviewKind::Working))
            })
            .map(|title| {
                let width = ui::px(86.0, scale).min(title.width);
                Rect::new(title.right() - width, title.y, width, title.height)
            });
        let diff_mode_toggle = diff_title.map(|title| {
            let width = ui::px(74.0, scale).min(title.width);
            let right_edge = revert.map_or(title.right(), |r| r.x - ui::px(6.0, scale));
            Rect::new(
                (right_edge - width).max(title.x),
                title.y,
                width,
                title.height,
            )
        });

        let pane_title_height = ui::px(32.0, scale);
        let file_area_height = files.map(|rect| rect.height).unwrap_or(body.height);
        let file_visible = (((file_area_height - pane_title_height) / ui::px(38.0, scale).max(1.0))
            .floor()
            .max(1.0)) as usize;
        let diff_visible = diff_text
            .map(|area| (area.height / metrics.height).floor().max(1.0) as usize)
            .unwrap_or(1);

        let file_count = detail.map(|detail| detail.files.len()).unwrap_or(0);
        if file_count > 0 {
            if self.selected_file < self.file_offset {
                self.file_offset = self.selected_file;
            }
            if self.selected_file >= self.file_offset + file_visible {
                self.file_offset = self.selected_file + 1 - file_visible;
            }
            let max_offset = file_count.saturating_sub(file_visible);
            self.file_offset = self.file_offset.min(max_offset);
        }

        let mut file_rows = Vec::new();
        if let Some(files) = files {
            let end = (self.file_offset + file_visible).min(file_count);
            for index in self.file_offset..end {
                let y = files.y
                    + pane_title_height
                    + (index - self.file_offset) as f32 * ui::px(38.0, scale);
                file_rows.push((
                    index,
                    Rect::new(
                        files.x + 6.0 * scale,
                        y,
                        (files.width - 12.0 * scale).max(1.0),
                        ui::px(34.0, scale).max(1.0),
                    ),
                ));
            }
        }

        Layout {
            header,
            footer,
            refresh,
            reviews,
            tabs,
            search,
            list_area,
            files,
            diff,
            diff_title,
            diff_text,
            diff_mode_toggle,
            revert,
            content,
            review_rows,
            file_rows,
            padding,
            reviews_visible,
            files_visible: file_visible,
            diff_visible,
        }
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
        let layout = self.layout(config);

        let mut quads = Vec::new();
        let mut labels = Vec::new();

        quads.push(Quad::new(
            0.0,
            0.0,
            self.window.inner_size().width.max(1) as f32,
            self.window.inner_size().height.max(1) as f32,
            to_linear(theme.background, 1.0),
        ));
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
        quads.push(Quad::new(
            layout.footer.x,
            layout.footer.y,
            layout.footer.width,
            1.0,
            to_linear(theme.border, 1.0),
        ));

        labels.push(Label {
            text: "Code Review".into(),
            x: layout.padding,
            y: layout.header.y + ui::px(8.0, scale),
            width: (layout.refresh.x - layout.padding * 2.0).max(1.0),
            font_size: tokens.title,
            color: theme.sidebar_text,
            bold: true,
        });
        let subtitle = if let Some(detail) = &self.review.detail {
            format!(
                "{} · {} files · +{} −{} · {}",
                detail.summary.title,
                detail.files.len(),
                detail.additions,
                detail.deletions,
                self.review.repo.display()
            )
        } else {
            self.review.repo.display().to_string()
        };

        labels.push(Label {
            text: subtitle,
            x: layout.padding,
            y: layout.header.y + ui::px(33.0, scale),
            width: (layout.refresh.x - layout.padding * 2.0).max(1.0),
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });

        ui::icon_button(
            &mut quads,
            &mut labels,
            ui::IconButtonSpec {
                rect: layout.refresh,
                glyph: "↻",
                enabled: true,
                hovered: layout.refresh.contains(cursor.0, cursor.1),
                focused: false,
                danger: false,
            },
            theme,
            tokens,
        );

        // Reviews pane: tabs, search and list.
        quads.push(Quad::new(
            layout.reviews.x,
            layout.reviews.y,
            layout.reviews.width,
            layout.reviews.height,
            to_linear(theme.sidebar_background, 1.0),
        ));
        quads.push(Quad::new(
            layout.reviews.right(),
            layout.reviews.y,
            1.0,
            layout.reviews.height,
            to_linear(theme.border, 1.0),
        ));

        let remote_label = self
            .review
            .forge
            .map_or("Remote changes", ForgeKind::tab_label);
        let tab_labels = [
            format!("Local {}", self.review.reviews.len()),
            if self.review.prs_error.is_some() {
                format!("{remote_label} !")
            } else {
                format!("{remote_label} {}", self.review.pull_requests.len())
            },
        ];
        for (index, rect) in layout.tabs.iter().enumerate() {
            let active = (index == 0 && self.mode == ListMode::Local)
                || (index == 1 && self.mode == ListMode::PullRequests);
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
            quads.push(Quad::new(
                rect.x,
                rect.bottom() - 1.0,
                rect.width,
                1.0,
                to_linear(theme.border, 1.0),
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
                text: tab_labels[index].clone(),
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

        if let Some(search) = layout.search {
            quads.push(Quad::new(
                search.x,
                search.y,
                search.width,
                search.height,
                to_linear(theme.background, 1.0),
            ));
            push_outline(
                &mut quads,
                search,
                1.0,
                to_linear(
                    if self.search_focused {
                        theme.accent
                    } else {
                        theme.border
                    },
                    1.0,
                ),
            );

            let placeholder = self
                .review
                .forge
                .map_or("Search PRs/MRs…", ForgeKind::search_placeholder);
            let text = match (self.search.is_empty(), self.search_focused) {
                (true, true) => format!("{placeholder}▌"),
                (true, false) => placeholder.to_owned(),
                (false, true) => format!("{}▌", self.search),
                (false, false) => self.search.clone(),
            };
            labels.push(Label {
                text,
                x: search.x + 8.0 * scale,
                y: search.y + (search.height - tokens.small * 1.35) / 2.0,
                width: (search.width - 14.0 * scale).max(1.0),
                font_size: tokens.small,
                color: if self.search.is_empty() {
                    theme.sidebar_text_dim
                } else {
                    theme.sidebar_text
                },
                bold: false,
            });
        }

        for (position, rect) in &layout.review_rows {
            let (title, subtitle) = match self.mode {
                ListMode::Local => {
                    let Some(summary) = self.review.reviews.get(*position) else {
                        continue;
                    };
                    (summary.title.clone(), summary.subtitle.clone())
                }
                ListMode::PullRequests => {
                    let Some(pull) = self
                        .pr_filtered
                        .get(*position)
                        .and_then(|index| self.review.pull_requests.get(*index))
                    else {
                        continue;
                    };
                    let draft = if pull.draft { " · draft" } else { "" };
                    (
                        pull.list_title(),
                        format!(
                            "@{} · {} → {}{}",
                            pull.author, pull.source_branch, pull.target_branch, draft
                        ),
                    )
                }
            };

            let selected = *position == self.selected_index();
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
                text: title,
                x: rect.x + 8.0 * scale,
                y: rect.y + ui::px(7.0, scale),
                width: (rect.width - 14.0 * scale).max(1.0),
                font_size: tokens.small,
                color: if selected {
                    theme.sidebar_text
                } else {
                    theme.sidebar_text_dim
                },
                bold: selected,
            });
            labels.push(Label {
                text: subtitle,
                x: rect.x + 8.0 * scale,
                y: rect.y + ui::px(30.0, scale),
                width: (rect.width - 14.0 * scale).max(1.0),
                font_size: tokens.caption,
                color: theme.sidebar_text_dim,
                bold: false,
            });
        }

        if self.mode == ListMode::PullRequests && layout.review_rows.is_empty() {
            if let Some(error) = &self.review.prs_error {
                labels.push(Label {
                    text: error.clone(),
                    x: layout.list_area.x + layout.padding,
                    y: layout.list_area.y + layout.padding,
                    width: (layout.list_area.width - layout.padding * 2.0).max(1.0),
                    font_size: tokens.small,
                    color: theme.diff_remove_text,
                    bold: false,
                });
            } else if self.review.prs_loading {
                ui::skeleton_rows(&mut quads, layout.list_area, 4, theme, scale);
            } else if self.review.pull_requests.is_empty() {
                let empty = self
                    .review
                    .forge
                    .map_or("No open remote changes.".to_owned(), |forge| {
                        forge.empty_message().to_owned()
                    });
                ui::empty_state(
                    &mut quads,
                    &mut labels,
                    layout.list_area,
                    "No pull requests",
                    &empty,
                    theme,
                    tokens,
                );
            } else {
                ui::empty_state(
                    &mut quads,
                    &mut labels,
                    layout.list_area,
                    "No results",
                    "Try a different search.",
                    theme,
                    tokens,
                );
            }
        }
        if self.mode == ListMode::Local && layout.review_rows.is_empty() {
            if self.list_loading || self.review.loading {
                ui::skeleton_rows(&mut quads, layout.list_area, 4, theme, scale);
            } else {
                ui::empty_state(
                    &mut quads,
                    &mut labels,
                    layout.list_area,
                    "No reviews",
                    "No local changes or commits to review. Press R to refresh.",
                    theme,
                    tokens,
                );
            }
        }
        ui::scrollbar(
            &mut quads,
            layout.list_area,
            if self.mode == ListMode::Local {
                self.review.list_offset
            } else {
                self.pr_offset
            },
            self.item_count(),
            layout.reviews_visible,
            theme,
            scale,
        );
        if self.focus == Focus::Reviews {
            ui::focus_ring(&mut quads, layout.reviews, theme, scale);
        }

        let detail = self.review.detail.as_ref();

        if let Some(detail) = detail {
            if let Some(files) = layout.files {
                quads.push(Quad::new(
                    files.x,
                    files.y,
                    files.width,
                    files.height,
                    to_linear(theme.background, 1.0),
                ));
                quads.push(Quad::new(
                    files.right(),
                    files.y,
                    1.0,
                    files.height,
                    to_linear(theme.border, 1.0),
                ));

                let reviewed = detail
                    .files
                    .iter()
                    .filter(|file| self.is_reviewed(file))
                    .count();
                labels.push(Label {
                    text: format!("Files · {reviewed}/{} reviewed", detail.files.len()),
                    x: files.x + layout.padding,
                    y: files.y + ui::px(9.0, scale),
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
                    let reviewed = self.is_reviewed(file);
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

                    let status = match file.status {
                        FileStatus::Modified => "M",
                        FileStatus::Added => "A",
                        FileStatus::Deleted => "D",
                        FileStatus::Renamed => "R",
                        FileStatus::Binary => "B",
                    };
                    let check = if reviewed { "✓" } else { " " };
                    labels.push(Label {
                        text: check.into(),
                        x: rect.x + 6.0 * scale,
                        y: rect.y + ui::px(8.0, scale),
                        width: 18.0 * scale,
                        font_size: tokens.small,
                        color: if reviewed {
                            theme.accent
                        } else {
                            theme.sidebar_text_dim
                        },
                        bold: reviewed,
                    });
                    labels.push(Label {
                        text: format!("{status}  {}", file.path),
                        x: rect.x + 28.0 * scale,
                        y: rect.y + ui::px(5.0, scale),
                        width: (rect.width - 34.0 * scale).max(1.0),
                        font_size: tokens.small,
                        color: if reviewed {
                            theme.sidebar_text_dim
                        } else {
                            theme.sidebar_text
                        },
                        bold: selected,
                    });
                    labels.push(Label {
                        text: format!("+{} −{}", file.additions, file.deletions),
                        x: rect.x + 28.0 * scale,
                        y: rect.y + ui::px(23.0, scale),
                        width: (rect.width - 34.0 * scale).max(1.0),
                        font_size: tokens.caption,
                        color: theme.sidebar_text_dim,
                        bold: false,
                    });
                }
            }

            let selected_file = detail.files.get(self.selected_file);
            let mut diff_frames = Vec::new();
            if let (Some(area), Some(title)) = (layout.diff_text, layout.diff_title) {
                quads.push(Quad::new(
                    layout.diff.map(|r| r.x).unwrap_or(area.x),
                    layout.diff.map(|r| r.y).unwrap_or(area.y),
                    layout.diff.map(|r| r.width).unwrap_or(area.width),
                    layout.diff.map(|r| r.height).unwrap_or(area.height),
                    to_linear(theme.background, 1.0),
                ));

                if let Some(file) = selected_file {
                    let stats = format!(
                        "{}  {}   +{} −{}",
                        match file.status {
                            FileStatus::Modified => "M",
                            FileStatus::Added => "A",
                            FileStatus::Deleted => "D",
                            FileStatus::Renamed => "R",
                            FileStatus::Binary => "B",
                        },
                        file.path,
                        file.additions,
                        file.deletions
                    );
                    let (stats, stats_color) = if let Some((status, is_error)) = &self.revert_status
                    {
                        (
                            format!("{stats}   ·   {status}"),
                            if *is_error {
                                theme.diff_remove_text
                            } else {
                                theme.diff_add_text
                            },
                        )
                    } else {
                        (stats, theme.sidebar_text)
                    };
                    let right_limit = layout
                        .diff_mode_toggle
                        .or(layout.revert)
                        .map_or(title.width, |rect| {
                            (rect.x - title.x - 8.0 * scale).max(1.0)
                        });
                    labels.push(Label {
                        text: stats,
                        x: title.x,
                        y: title.y + (title.height - tokens.small * 1.35) / 2.0,
                        width: right_limit,
                        font_size: tokens.small,
                        color: stats_color,
                        bold: true,
                    });

                    if let Some(toggle_rect) = layout.diff_mode_toggle {
                        ui::button(
                            &mut quads,
                            &mut labels,
                            ButtonSpec {
                                rect: toggle_rect,
                                label: self.diff_mode.label(),
                                kind: if self.diff_mode == DiffViewMode::SideBySide {
                                    ButtonKind::Primary
                                } else {
                                    ButtonKind::Secondary
                                },
                                enabled: true,
                                hovered: toggle_rect.contains(cursor.0, cursor.1),
                                focused: false,
                            },
                            theme,
                            tokens,
                        );
                    }

                    if let Some(rect) = layout.revert {
                        let pending = self.pending_revert == Some(self.selected_file);
                        let label = if pending {
                            "Confirm"
                        } else if file.untracked {
                            "Delete"
                        } else {
                            "Revert"
                        };
                        ui::button(
                            &mut quads,
                            &mut labels,
                            ButtonSpec {
                                rect,
                                label,
                                kind: ButtonKind::Danger,
                                enabled: !self.reverting,
                                hovered: rect.contains(cursor.0, cursor.1),
                                focused: false,
                            },
                            theme,
                            tokens,
                        );
                    }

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
                        let reserve_hunk = self.diff_mode == DiffViewMode::SideBySide;
                        let output = build_file_diff(
                            file,
                            self.diff_mode,
                            area,
                            metrics,
                            theme,
                            self.review.scroll_row,
                            self.review.scroll_col,
                            reserve_hunk,
                            &mut quads,
                            scale,
                        );
                        diff_frames = output.panes;
                        if reserve_hunk {
                            for overlay in &output.hunk_overlays {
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
                        ui::scrollbar(
                            &mut quads,
                            area,
                            self.review.scroll_row,
                            output.total_rows,
                            layout.diff_visible,
                            theme,
                            scale,
                        );
                    }
                } else {
                    ui::empty_state(
                        &mut quads,
                        &mut labels,
                        area,
                        "Nothing selected",
                        "Select a file to view its diff.",
                        theme,
                        tokens,
                    );
                }
            }

            let mut scene_panes = Vec::new();
            for (idx, (area, frame)) in diff_frames.iter().enumerate() {
                scene_panes.push(PaneLayer {
                    id: u64::MAX - idx as u64,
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

            let focus = self.focus;
            if let Some(area) = match focus {
                Focus::Files => layout.files,
                Focus::Diff => layout.diff,
                Focus::Reviews => None,
            } {
                ui::focus_ring(&mut quads, area, theme, scale);
            }

            let hint = self.hint(focus);
            labels.push(Label {
                text: hint.into(),
                x: layout.footer.x + layout.padding,
                y: layout.footer.y + (layout.footer.height - tokens.caption * 1.35) / 2.0,
                width: (layout.footer.width - layout.padding * 2.0).max(1.0),
                font_size: tokens.caption,
                color: theme.sidebar_text_dim,
                bold: false,
            });

            let scene = Scene {
                panes: scene_panes,
                labels,
                quads,
                images: Vec::new(),
                overlay_quads: Vec::new(),
            };
            if let Err(error) = self.renderer.render(&scene, theme) {
                log::error!("review window render failed: {error:#}");
            }
            return;
        }

        // No detail: loading/error/welcome.
        let error = match self.mode {
            ListMode::PullRequests => self.review.prs_error.clone(),
            ListMode::Local => self.review.error.clone(),
        };
        if let Some(error) = error {
            labels.push(Label {
                text: error,
                x: layout.content.x + layout.padding,
                y: layout.content.y + ui::px(24.0, scale),
                width: (layout.content.width - layout.padding * 2.0).max(1.0),
                font_size: tokens.small,
                color: theme.diff_remove_text,
                bold: false,
            });
        } else {
            let (title, body) = match self.mode {
                ListMode::PullRequests if self.review.prs_loading => {
                    ("Loading pull requests…", "Querying the configured forge.")
                }
                ListMode::PullRequests if self.review.pull_requests.is_empty() => (
                    "No pull requests",
                    "There are no open remote changes in this repository. Press R to refresh.",
                ),
                ListMode::PullRequests => (
                    "Choose a pull request",
                    "Select a pull request or merge request on the left and press Enter.",
                ),
                ListMode::Local if self.list_loading => {
                    ("Loading reviews…", "Reading commits and local changes.")
                }
                ListMode::Local if self.review.loading => {
                    ("Loading review…", "Reading commits and local changes.")
                }
                ListMode::Local if self.review.reviews.is_empty() => (
                    "No changes",
                    "There are no changes or commits in this repository. Press R to refresh.",
                ),
                ListMode::Local => (
                    "Choose a review",
                    "Select a review on the left and press Enter.",
                ),
            };
            ui::empty_state(
                &mut quads,
                &mut labels,
                layout.content,
                title,
                body,
                theme,
                tokens,
            );
        }

        let hint = self.hint(Focus::Reviews);
        labels.push(Label {
            text: hint.into(),
            x: layout.footer.x + layout.padding,
            y: layout.footer.y + (layout.footer.height - tokens.caption * 1.35) / 2.0,
            width: (layout.footer.width - layout.padding * 2.0).max(1.0),
            font_size: tokens.caption,
            color: theme.sidebar_text_dim,
            bold: false,
        });

        let scene = Scene {
            panes: Vec::new(),
            labels,
            quads,
            images: Vec::new(),
            overlay_quads: Vec::new(),
        };
        if let Err(error) = self.renderer.render(&scene, theme) {
            log::error!("review window render failed: {error:#}");
        }
    }

    fn hint(&self, focus: Focus) -> &'static str {
        if self.search_focused && self.mode == ListMode::PullRequests {
            return "Type to filter   Enter open   ↑↓ move   Esc exit search";
        }
        if self.pending_revert.is_some() {
            return "Revert this file? Click Confirm or press Enter   Esc cancel";
        }

        let working = self
            .review
            .detail
            .as_ref()
            .is_some_and(|detail| matches!(detail.summary.kind, ReviewKind::Working));
        match focus {
            Focus::Reviews if self.mode == ListMode::PullRequests => {
                "↑↓ PR/MR   Enter review   / or Ctrl+F search   R refresh   Tab panel   Esc close"
            }
            Focus::Reviews => {
                "↑↓ review   Enter open   / search PRs   R refresh   Tab panel   Esc close"
            }
            Focus::Files if working => {
                "↑↓ file   Space mark   Enter diff   Del revert   Tab panel   Esc close"
            }
            Focus::Files => "↑↓ file   Space mark   Enter diff   Tab panel   Esc close",
            Focus::Diff if working => {
                "↑↓ scroll   ←→ horizontal   PgUp/PgDn   Del revert   Tab panel   Esc close"
            }
            Focus::Diff => "↑↓ scroll   ←→ horizontal   PgUp/PgDn   Tab panel   Esc close",
        }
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
