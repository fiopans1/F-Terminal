use crate::ide_search::fuzzy_score;
use crate::layout::Rect;
use crate::render::quads::Quad;
use crate::render::scene::Label;
use crate::term::color::{Theme, to_linear};
use crate::ui;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteCommand {
    SwitchTheme,
    NewTerminal,
    ChooseShellProfile,
    SplitRight,
    SplitDown,
    TogglePaneZoom,
    ClosePane,
    ToggleSidebar,
    ToggleSidebarFiles,
    SearchScrollback,
    JumpPreviousPrompt,
    JumpNextPrompt,
    CopyLastCommandOutput,
    ClearTerminal,
    RenameSession,
    TogglePinSession,
    OpenAgentIde,
    OpenAgentCenter,
    OpenAgentSubscriptions,
    OpenGitManager,
    OpenCodeReview,
    ToggleWorkingDiff,
    OpenExplorer,
    OpenInVsCode,
    FontZoomIn,
    FontZoomOut,
    FontZoomReset,
    OpenSettings,
    CheckForUpdates,
    About,
}

#[derive(Clone, Copy, Debug)]
pub struct CommandEntry {
    pub command: PaletteCommand,
    pub title: &'static str,
    pub category: &'static str,
    pub shortcut_mac: &'static str,
    pub shortcut_other: &'static str,
    pub keywords: &'static str,
}

impl CommandEntry {
    pub fn shortcut(&self) -> &'static str {
        if cfg!(target_os = "macos") {
            self.shortcut_mac
        } else {
            self.shortcut_other
        }
    }
}

pub const COMMANDS: &[CommandEntry] = &[
    CommandEntry {
        command: PaletteCommand::SwitchTheme,
        title: "Switch Color Theme…",
        category: "Appearance",
        shortcut_mac: "",
        shortcut_other: "",
        keywords: "theme palette color dark dracula nord tokyo catppuccin gruvbox kanagawa foundry",
    },
    CommandEntry {
        command: PaletteCommand::OpenAgentIde,
        title: "Open Agent IDE Mode",
        category: "Tools",
        shortcut_mac: "⌘⇧I",
        shortcut_other: "Ctrl+Shift+I",
        keywords: "ide editor agent worktree code workspace",
    },
    CommandEntry {
        command: PaletteCommand::OpenAgentCenter,
        title: "Open Agent Center",
        category: "Tools",
        shortcut_mac: "⌘⇧A",
        shortcut_other: "Ctrl+Shift+A",
        keywords: "agents claude codex opencode monitor",
    },
    CommandEntry {
        command: PaletteCommand::OpenAgentSubscriptions,
        title: "Agent Subscriptions & Harness Usage",
        category: "Tools",
        shortcut_mac: "",
        shortcut_other: "",
        keywords: "subscriptions harness quota limits usage tokens cost claude codex opencode gemini",
    },
    CommandEntry {
        command: PaletteCommand::OpenGitManager,
        title: "Open Git Manager",
        category: "Tools",
        shortcut_mac: "⌘⇧M",
        shortcut_other: "Ctrl+Shift+M",
        keywords: "git commit branch push pull stage history",
    },
    CommandEntry {
        command: PaletteCommand::OpenCodeReview,
        title: "Open Code Review",
        category: "Tools",
        shortcut_mac: "⌘⇧R",
        shortcut_other: "Ctrl+Shift+R",
        keywords: "review pr diff pull request merge",
    },
    CommandEntry {
        command: PaletteCommand::ToggleWorkingDiff,
        title: "Toggle Working Diff Panel",
        category: "Tools",
        shortcut_mac: "",
        shortcut_other: "",
        keywords: "diff changes local git panel",
    },
    CommandEntry {
        command: PaletteCommand::NewTerminal,
        title: "New Terminal Session",
        category: "Session",
        shortcut_mac: "⌘T",
        shortcut_other: "Ctrl+Shift+T",
        keywords: "tab shell create open",
    },
    CommandEntry {
        command: PaletteCommand::ChooseShellProfile,
        title: "New Terminal from Shell Profile…",
        category: "Session",
        shortcut_mac: "⌘⇧N",
        shortcut_other: "Ctrl+Shift+N",
        keywords: "profile zsh bash fish pwsh wsl",
    },
    CommandEntry {
        command: PaletteCommand::SplitRight,
        title: "Split Pane Right",
        category: "Panes",
        shortcut_mac: "⌘⇧→",
        shortcut_other: "Ctrl+Shift+→",
        keywords: "split horizontal vertical pane side",
    },
    CommandEntry {
        command: PaletteCommand::SplitDown,
        title: "Split Pane Down",
        category: "Panes",
        shortcut_mac: "⌘⇧↓",
        shortcut_other: "Ctrl+Shift+↓",
        keywords: "split below pane",
    },
    CommandEntry {
        command: PaletteCommand::TogglePaneZoom,
        title: "Toggle Pane Zoom",
        category: "Panes",
        shortcut_mac: "⌘⇧↵",
        shortcut_other: "Ctrl+Shift+↵",
        keywords: "maximize focus fullscreen pane",
    },
    CommandEntry {
        command: PaletteCommand::ClosePane,
        title: "Close Focused Pane",
        category: "Panes",
        shortcut_mac: "⌘W",
        shortcut_other: "Ctrl+Shift+W",
        keywords: "close exit kill pane",
    },
    CommandEntry {
        command: PaletteCommand::ToggleSidebar,
        title: "Toggle Sidebar",
        category: "View",
        shortcut_mac: "⌘B",
        shortcut_other: "Ctrl+Shift+B",
        keywords: "sidebar hide show collapse panel",
    },
    CommandEntry {
        command: PaletteCommand::ToggleSidebarFiles,
        title: "Toggle Sessions / Files Sidebar",
        category: "View",
        shortcut_mac: "⌘⇧E",
        shortcut_other: "Ctrl+Shift+E",
        keywords: "files explorer tree sessions sidebar",
    },
    CommandEntry {
        command: PaletteCommand::SearchScrollback,
        title: "Search in Scrollback",
        category: "Terminal",
        shortcut_mac: "⌘⇧F",
        shortcut_other: "Ctrl+Shift+F",
        keywords: "find grep regex scrollback output",
    },
    CommandEntry {
        command: PaletteCommand::JumpPreviousPrompt,
        title: "Jump to Previous Prompt",
        category: "Terminal",
        shortcut_mac: "⌘↑",
        shortcut_other: "Ctrl+Shift+PgUp",
        keywords: "prompt osc133 previous up command scrollback",
    },
    CommandEntry {
        command: PaletteCommand::JumpNextPrompt,
        title: "Jump to Next Prompt",
        category: "Terminal",
        shortcut_mac: "⌘↓",
        shortcut_other: "Ctrl+Shift+PgDn",
        keywords: "prompt osc133 next down command scrollback",
    },
    CommandEntry {
        command: PaletteCommand::CopyLastCommandOutput,
        title: "Copy Last Command Output",
        category: "Terminal",
        shortcut_mac: "⌘⇧L",
        shortcut_other: "Ctrl+Shift+L",
        keywords: "copy output last command osc133 clipboard",
    },
    CommandEntry {
        command: PaletteCommand::ClearTerminal,
        title: "Clear Terminal Screen",
        category: "Terminal",
        shortcut_mac: "⌘K",
        shortcut_other: "Ctrl+Shift+K",
        keywords: "clear reset cls",
    },
    CommandEntry {
        command: PaletteCommand::RenameSession,
        title: "Rename Current Session",
        category: "Session",
        shortcut_mac: "F2",
        shortcut_other: "F2",
        keywords: "rename tab title label",
    },
    CommandEntry {
        command: PaletteCommand::TogglePinSession,
        title: "Pin / Unpin Current Session",
        category: "Session",
        shortcut_mac: "",
        shortcut_other: "",
        keywords: "pin unpin tab lock keep",
    },
    CommandEntry {
        command: PaletteCommand::OpenExplorer,
        title: "Reveal Directory in System Explorer",
        category: "Tools",
        shortcut_mac: "⌘⇧O",
        shortcut_other: "Ctrl+Shift+O",
        keywords: "finder explorer folder directory open",
    },
    CommandEntry {
        command: PaletteCommand::OpenInVsCode,
        title: "Open Directory in VS Code",
        category: "Tools",
        shortcut_mac: "",
        shortcut_other: "",
        keywords: "vscode code editor external",
    },
    CommandEntry {
        command: PaletteCommand::FontZoomIn,
        title: "Increase Font Size",
        category: "Appearance",
        shortcut_mac: "⌘+",
        shortcut_other: "Ctrl++",
        keywords: "zoom bigger text size",
    },
    CommandEntry {
        command: PaletteCommand::FontZoomOut,
        title: "Decrease Font Size",
        category: "Appearance",
        shortcut_mac: "⌘-",
        shortcut_other: "Ctrl+-",
        keywords: "zoom smaller text size",
    },
    CommandEntry {
        command: PaletteCommand::FontZoomReset,
        title: "Reset Font Size",
        category: "Appearance",
        shortcut_mac: "⌘0",
        shortcut_other: "Ctrl+0",
        keywords: "zoom default text size",
    },
    CommandEntry {
        command: PaletteCommand::OpenSettings,
        title: "Open Settings (config.toml)",
        category: "Settings",
        shortcut_mac: "⌘,",
        shortcut_other: "Ctrl+,",
        keywords: "settings preferences config toml",
    },
    CommandEntry {
        command: PaletteCommand::CheckForUpdates,
        title: "Check for Updates",
        category: "Help",
        shortcut_mac: "",
        shortcut_other: "",
        keywords: "update upgrade version release github check",
    },
    CommandEntry {
        command: PaletteCommand::About,
        title: "About F-Terminal",
        category: "Help",
        shortcut_mac: "",
        shortcut_other: "",
        keywords: "about version github help",
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteMode {
    Commands,
    Themes { original_name: String },
}

#[derive(Clone, Debug)]
pub struct PaletteState {
    pub mode: PaletteMode,
    pub query: String,
    pub selected: usize,
    pub scroll: usize,
    pub hovered: Option<usize>,
}

impl PaletteState {
    pub fn commands() -> Self {
        Self {
            mode: PaletteMode::Commands,
            query: String::new(),
            selected: 0,
            scroll: 0,
            hovered: None,
        }
    }

    pub fn themes(original_name: String) -> Self {
        let selected = Theme::PRESETS
            .iter()
            .position(|(id, _)| *id == original_name)
            .unwrap_or(0);
        Self {
            mode: PaletteMode::Themes { original_name },
            query: String::new(),
            selected,
            scroll: 0,
            hovered: None,
        }
    }

    pub fn item_count(&self) -> usize {
        match &self.mode {
            PaletteMode::Commands => filter_commands(&self.query).len(),
            PaletteMode::Themes { .. } => filter_themes(&self.query).len(),
        }
    }

    pub fn clamp_selection(&mut self, max_visible: usize) {
        let count = self.item_count();
        if count == 0 {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        self.selected = self.selected.min(count - 1);
        let vis = max_visible.max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis {
            self.scroll = self.selected + 1 - vis;
        }
        let max_scroll = count.saturating_sub(vis);
        self.scroll = self.scroll.min(max_scroll);
    }

    pub fn move_selection(&mut self, delta: isize, max_visible: usize) {
        let count = self.item_count();
        if count == 0 {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        let next = (self.selected as isize + delta).rem_euclid(count as isize) as usize;
        self.selected = next;
        self.clamp_selection(max_visible);
    }

    pub fn selected_command(&self) -> Option<PaletteCommand> {
        if !matches!(self.mode, PaletteMode::Commands) {
            return None;
        }
        let items = filter_commands(&self.query);
        items.get(self.selected).map(|entry| entry.command)
    }

    pub fn selected_theme(&self) -> Option<(&'static str, &'static str)> {
        if !matches!(self.mode, PaletteMode::Themes { .. }) {
            return None;
        }
        let items = filter_themes(&self.query);
        items.get(self.selected).copied()
    }
}

pub fn filter_commands(query: &str) -> Vec<&'static CommandEntry> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return COMMANDS.iter().collect();
    }
    let mut scored: Vec<(i32, usize, &'static CommandEntry)> = COMMANDS
        .iter()
        .enumerate()
        .filter_map(|(idx, entry)| {
            let title_score = fuzzy_score(trimmed, entry.title).map(|s| s + 40);
            let cat_score = fuzzy_score(trimmed, entry.category).map(|s| s + 10);
            let kw_score = fuzzy_score(trimmed, entry.keywords);
            let best = [title_score, cat_score, kw_score]
                .into_iter()
                .flatten()
                .max()?;
            Some((best, idx, entry))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, entry)| entry).collect()
}

pub fn filter_themes(query: &str) -> Vec<(&'static str, &'static str)> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Theme::PRESETS.to_vec();
    }
    let mut scored: Vec<(i32, usize, (&'static str, &'static str))> = Theme::PRESETS
        .iter()
        .enumerate()
        .filter_map(|(idx, preset)| {
            let best = fuzzy_score(trimmed, preset.1)
                .into_iter()
                .chain(fuzzy_score(trimmed, preset.0))
                .max()?;
            Some((best, idx, *preset))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, preset)| preset).collect()
}

#[derive(Clone, Copy, Debug)]
pub struct PaletteLayout {
    pub rect: Rect,
    pub list: Rect,
    pub row_height: f32,
    pub visible_rows: usize,
    pub total_rows: usize,
}

impl PaletteLayout {
    pub fn row_at(&self, scroll: usize, x: f32, y: f32) -> Option<usize> {
        if !self.list.contains(x, y) || self.row_height <= 0.0 {
            return None;
        }
        let offset = ((y - self.list.y) / self.row_height).floor().max(0.0) as usize;
        if offset >= self.visible_rows {
            return None;
        }
        let index = scroll + offset;
        (index < self.total_rows).then_some(index)
    }
}

pub fn compute_layout(
    state: &PaletteState,
    window_width: f32,
    window_height: f32,
    ui_font_size: f32,
    scale: f32,
) -> PaletteLayout {
    let total_rows = state.item_count();
    let pad = (12.0 * scale).round();
    let header_h = (36.0 * scale).round();
    let row_height = (ui_font_size * 2.15).max(30.0 * scale).round();
    let footer_h = (22.0 * scale).round();
    let width = (540.0 * scale)
        .min((window_width - 32.0 * scale).max(220.0 * scale))
        .round();
    let max_list_h = ((window_height * 0.56) - header_h - footer_h - pad * 3.0).max(row_height);
    let max_visible = ((max_list_h / row_height).floor() as usize).clamp(1, 10);
    let visible_rows = total_rows.clamp(1, max_visible);
    let list_h = visible_rows as f32 * row_height;
    let height = (pad + header_h + 8.0 * scale + list_h + 6.0 * scale + footer_h + pad)
        .min((window_height - 24.0 * scale).max(120.0 * scale))
        .round();
    let x = ((window_width - width) * 0.5).max(8.0 * scale).round();
    let y = ((window_height * 0.13)
        .max(44.0 * scale)
        .min((window_height - height - 16.0 * scale).max(8.0 * scale)))
    .round();
    let list = Rect::new(
        x + pad,
        y + pad + header_h + 8.0 * scale,
        (width - pad * 2.0).max(1.0),
        list_h,
    );
    PaletteLayout {
        rect: Rect::new(x, y, width, height),
        list,
        row_height,
        visible_rows,
        total_rows,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_palette(
    state: &PaletteState,
    active_theme_name: &str,
    window_size: (f32, f32),
    theme: &Theme,
    ui_font_size: f32,
    scale: f32,
    quads: &mut Vec<Quad>,
    labels: &mut Vec<Label>,
) -> PaletteLayout {
    let layout = compute_layout(state, window_size.0, window_size.1, ui_font_size, scale);
    let rect = layout.rect;
    let pad = (12.0 * scale).round();
    let header_h = (36.0 * scale).round();
    let border = (1.0 * scale).max(1.0);
    let radius = 10.0 * scale;

    // Soft elevated backdrop shadow.
    quads.push(Quad::rounded(
        rect.x - 4.0 * scale,
        rect.y + 6.0 * scale,
        rect.width + 8.0 * scale,
        rect.height + 6.0 * scale,
        radius + 4.0 * scale,
        [0.0, 0.0, 0.0, 0.42],
    ));
    // Outer border & body surface.
    quads.push(Quad::rounded(
        rect.x - border,
        rect.y - border,
        rect.width + border * 2.0,
        rect.height + border * 2.0,
        radius + border,
        to_linear(ui::mix(theme.border, theme.accent, 0.28), 1.0),
    ));
    quads.push(Quad::rounded(
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        radius,
        to_linear(theme.sidebar_background, 0.99),
    ));
    // Top accent bar.
    quads.push(Quad::rounded_corners(
        rect.x,
        rect.y,
        rect.width,
        (2.0 * scale).max(2.0),
        [radius, radius, 0.0, 0.0],
        to_linear(theme.accent, 0.95),
    ));

    // Input box.
    let input = Rect::new(
        rect.x + pad,
        rect.y + pad,
        (rect.width - pad * 2.0).max(1.0),
        header_h,
    );
    quads.push(Quad::rounded(
        input.x - border,
        input.y - border,
        input.width + border * 2.0,
        input.height + border * 2.0,
        7.0 * scale,
        to_linear(ui::mix(theme.border, theme.accent, 0.45), 1.0),
    ));
    quads.push(Quad::rounded(
        input.x,
        input.y,
        input.width,
        input.height,
        6.0 * scale,
        to_linear(theme.background, 1.0),
    ));

    let prompt = match &state.mode {
        PaletteMode::Commands => ">",
        PaletteMode::Themes { .. } => "◆",
    };
    let input_font = (ui_font_size * 1.05).max(12.0 * scale);
    let input_line = input_font * 1.3;
    labels.push(Label {
        text: prompt.to_owned(),
        x: input.x + 10.0 * scale,
        y: input.y + (input.height - input_line) * 0.5,
        width: 18.0 * scale,
        font_size: input_font,
        color: theme.accent,
        bold: true,
    });

    let placeholder = match &state.mode {
        PaletteMode::Commands => "Type a command or search actions…",
        PaletteMode::Themes { .. } => "Filter color themes (live preview)…",
    };
    let (input_text, input_color) = if state.query.is_empty() {
        (placeholder.to_owned(), theme.sidebar_text_dim)
    } else {
        (format!("{}▌", state.query), theme.foreground)
    };
    labels.push(Label {
        text: input_text,
        x: input.x + 28.0 * scale,
        y: input.y + (input.height - input_line) * 0.5,
        width: (input.width - 38.0 * scale).max(1.0),
        font_size: input_font,
        color: input_color,
        bold: false,
    });

    let row_font = (ui_font_size * 0.96).max(11.0 * scale);
    let row_line = row_font * 1.3;
    let small_font = (ui_font_size * 0.80).max(9.5 * scale);
    let small_line = small_font * 1.3;
    let has_scrollbar = layout.total_rows > layout.visible_rows;
    let list_right_pad = if has_scrollbar { 12.0 * scale } else { 0.0 };

    match &state.mode {
        PaletteMode::Commands => {
            let items = filter_commands(&state.query);
            if items.is_empty() {
                labels.push(Label {
                    text: "No matching commands".into(),
                    x: layout.list.x + 10.0 * scale,
                    y: layout.list.y + (layout.row_height - row_line) * 0.5,
                    width: (layout.list.width - 20.0 * scale).max(1.0),
                    font_size: row_font,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            } else {
                let start = state
                    .scroll
                    .min(items.len().saturating_sub(layout.visible_rows));
                let end = (start + layout.visible_rows).min(items.len());
                for (vis_idx, entry) in items[start..end].iter().enumerate() {
                    let idx = start + vis_idx;
                    let selected = idx == state.selected;
                    let hovered = state.hovered == Some(idx);
                    let row = Rect::new(
                        layout.list.x,
                        layout.list.y + vis_idx as f32 * layout.row_height,
                        (layout.list.width - list_right_pad).max(1.0),
                        layout.row_height,
                    );
                    if selected || hovered {
                        quads.push(Quad::rounded(
                            row.x,
                            row.y + 1.5 * scale,
                            row.width,
                            (row.height - 3.0 * scale).max(1.0),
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
                            row.x + 2.0 * scale,
                            row.y + 5.0 * scale,
                            (3.0 * scale).max(2.0),
                            (row.height - 10.0 * scale).max(4.0),
                            2.0 * scale,
                            to_linear(theme.accent, 1.0),
                        ));
                    }

                    let cat_w = 78.0 * scale;
                    labels.push(Label {
                        text: entry.category.to_owned(),
                        x: row.x + 12.0 * scale,
                        y: row.y + (row.height - small_line) * 0.5,
                        width: cat_w,
                        font_size: small_font,
                        color: if selected {
                            theme.accent
                        } else {
                            theme.sidebar_text_dim
                        },
                        bold: selected,
                    });

                    let shortcut = entry.shortcut();
                    let shortcut_w = if shortcut.is_empty() {
                        0.0
                    } else {
                        ((shortcut.chars().count() as f32 * small_font * 0.64) + 14.0 * scale)
                            .max(36.0 * scale)
                    };
                    if !shortcut.is_empty() {
                        let pill_h = (small_line + 4.0 * scale).min(row.height - 6.0 * scale);
                        let pill = Rect::new(
                            row.right() - shortcut_w - 8.0 * scale,
                            row.y + (row.height - pill_h) * 0.5,
                            shortcut_w,
                            pill_h,
                        );
                        quads.push(Quad::rounded(
                            pill.x,
                            pill.y,
                            pill.width,
                            pill.height,
                            4.0 * scale,
                            to_linear(
                                if selected {
                                    theme.background
                                } else {
                                    theme.sidebar_hover
                                },
                                0.9,
                            ),
                        ));
                        labels.push(Label {
                            text: shortcut.to_owned(),
                            x: pill.x + 7.0 * scale,
                            y: pill.y + (pill.height - small_line) * 0.5,
                            width: (pill.width - 10.0 * scale).max(1.0),
                            font_size: small_font,
                            color: theme.sidebar_text_dim,
                            bold: false,
                        });
                    }

                    let title_x = row.x + 14.0 * scale + cat_w;
                    let title_right = if shortcut_w > 0.0 {
                        row.right() - shortcut_w - 16.0 * scale
                    } else {
                        row.right() - 10.0 * scale
                    };
                    labels.push(Label {
                        text: entry.title.to_owned(),
                        x: title_x,
                        y: row.y + (row.height - row_line) * 0.5,
                        width: (title_right - title_x).max(1.0),
                        font_size: row_font,
                        color: if selected {
                            theme.foreground
                        } else {
                            theme.sidebar_text
                        },
                        bold: selected,
                    });
                }
            }
        }
        PaletteMode::Themes { .. } => {
            let items = filter_themes(&state.query);
            if items.is_empty() {
                labels.push(Label {
                    text: "No matching themes".into(),
                    x: layout.list.x + 10.0 * scale,
                    y: layout.list.y + (layout.row_height - row_line) * 0.5,
                    width: (layout.list.width - 20.0 * scale).max(1.0),
                    font_size: row_font,
                    color: theme.sidebar_text_dim,
                    bold: false,
                });
            } else {
                let start = state
                    .scroll
                    .min(items.len().saturating_sub(layout.visible_rows));
                let end = (start + layout.visible_rows).min(items.len());
                for (vis_idx, (id, display_name)) in items[start..end].iter().enumerate() {
                    let idx = start + vis_idx;
                    let selected = idx == state.selected;
                    let hovered = state.hovered == Some(idx);
                    let row = Rect::new(
                        layout.list.x,
                        layout.list.y + vis_idx as f32 * layout.row_height,
                        (layout.list.width - list_right_pad).max(1.0),
                        layout.row_height,
                    );
                    if selected || hovered {
                        quads.push(Quad::rounded(
                            row.x,
                            row.y + 1.5 * scale,
                            row.width,
                            (row.height - 3.0 * scale).max(1.0),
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
                            row.x + 2.0 * scale,
                            row.y + 5.0 * scale,
                            (3.0 * scale).max(2.0),
                            (row.height - 10.0 * scale).max(4.0),
                            2.0 * scale,
                            to_linear(theme.accent, 1.0),
                        ));
                    }

                    // Render 5 live color swatches on the right for each preset.
                    let swatch_size = (12.0 * scale).round().max(8.0);
                    let swatch_gap = (4.0 * scale).round().max(2.0);
                    let swatch_block_w = 5.0 * swatch_size + 4.0 * swatch_gap;
                    let swatch_x0 = row.right() - swatch_block_w - 10.0 * scale;
                    let swatch_y = row.y + (row.height - swatch_size) * 0.5;
                    if let Some(preset) = Theme::from_name(id) {
                        let colors = [
                            preset.background,
                            preset.accent,
                            preset.ansi[1],
                            preset.ansi[2],
                            preset.ansi[4],
                        ];
                        for (ci, color) in colors.into_iter().enumerate() {
                            let sx = swatch_x0 + ci as f32 * (swatch_size + swatch_gap);
                            quads.push(Quad::rounded(
                                sx - 1.0,
                                swatch_y - 1.0,
                                swatch_size + 2.0,
                                swatch_size + 2.0,
                                3.5 * scale,
                                to_linear(theme.border, 0.8),
                            ));
                            quads.push(Quad::rounded(
                                sx,
                                swatch_y,
                                swatch_size,
                                swatch_size,
                                2.5 * scale,
                                to_linear(color, 1.0),
                            ));
                        }
                    }

                    let is_active = *id == active_theme_name;
                    let label_text = if is_active {
                        format!("{display_name}  ●")
                    } else {
                        (*display_name).to_owned()
                    };
                    labels.push(Label {
                        text: label_text,
                        x: row.x + 14.0 * scale,
                        y: row.y + (row.height - row_line) * 0.5,
                        width: (swatch_x0 - row.x - 22.0 * scale).max(1.0),
                        font_size: row_font,
                        color: if selected {
                            theme.foreground
                        } else if is_active {
                            theme.accent
                        } else {
                            theme.sidebar_text
                        },
                        bold: selected || is_active,
                    });
                }
            }
        }
    }

    if has_scrollbar {
        ui::scrollbar(
            quads,
            layout.list,
            state.scroll,
            layout.total_rows,
            layout.visible_rows,
            theme,
            scale,
        );
    }

    // Subtle footer hint strip.
    let footer_y = rect.bottom() - pad - (18.0 * scale);
    quads.push(Quad::new(
        rect.x + pad,
        footer_y - 5.0 * scale,
        (rect.width - pad * 2.0).max(1.0),
        1.0,
        to_linear(theme.border, 0.7),
    ));
    let hint = match &state.mode {
        PaletteMode::Commands => "↑↓ Navigate   ↵ Run   Esc Close",
        PaletteMode::Themes { .. } => "↑↓ Preview live   ↵ Save to config.toml   Esc Revert",
    };
    labels.push(Label {
        text: hint.into(),
        x: rect.x + pad + 2.0 * scale,
        y: footer_y,
        width: (rect.width - pad * 2.0).max(1.0),
        font_size: small_font,
        color: theme.sidebar_text_dim,
        bold: false,
    });

    layout
}

#[cfg(test)]
#[path = "tests/palette.rs"]
mod tests;
