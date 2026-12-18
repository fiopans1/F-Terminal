use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::agents::AgentKind;
use crate::diff_view::DiffViewMode;
use crate::forge::ForgeTokens;
use crate::git::worktree;
use crate::term::color::Theme;

/// How secondary windows share rendering resources.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RenderMode {
    /// All windows share one GPU device and one text atlas.
    #[default]
    Shared,
    /// Every window owns its own renderer, device and text resources.
    Isolated,
}

/// Configuration loaded from `config.toml`.
#[derive(Clone, Debug)]
pub struct Config {
    /// Optional font family override. `None` means "pick a good monospace".
    pub font_family: Option<String>,
    /// Font size in logical points.
    pub font_size: f32,
    /// Line height as a multiple of the font size.
    pub line_height: f32,
    /// Padding around the terminal text area, in logical pixels. Zero keeps
    /// full-screen TUIs flush with the pane edges.
    pub padding: f32,
    /// Extra inset on the left side of the terminal grid, in logical pixels.
    pub padding_left: f32,
    /// Show the `user@host` prefix of the shell prompt.
    pub show_user_in_prompt: bool,
    /// Sidebar width in logical pixels.
    pub sidebar_width: f32,
    /// Sidebar label size in logical points.
    pub ui_font_size: f32,
    /// Optional shell override (path or name). `None` auto-detects profiles.
    pub shell: Option<String>,
    /// Auto-inject `OSC 133` shell integration hooks for prompt jumping and
    /// command-output copy (PowerShell, CMD, Bash, Zsh).
    pub shell_integration: bool,
    /// Treat Option/Alt as Meta (prefixed with ESC) instead of composing text.
    pub option_as_meta: bool,
    /// Canonical name of the active color theme preset.
    pub theme_name: String,
    /// Color palette.
    pub theme: Theme,
    /// Default diff layout (`unified` or `side-by-side`).
    pub diff_view: DiffViewMode,
    /// Scrollback for panes in the active session.
    pub scrollback_lines: usize,
    /// Scrollback for panes in hidden sessions.
    pub hidden_scrollback_lines: usize,
    /// Optional global scrollback budget. Zero disables it.
    pub scrollback_budget_mb: u64,
    /// Inline completion and popup master switch.
    pub completions: bool,
    pub completion_history: bool,
    pub completion_commands: bool,
    pub completion_paths: bool,
    pub completion_git: bool,
    /// Minimum number of typed characters before a ghost suggestion appears.
    pub completion_min_chars: usize,
    /// Shared or isolated renderer resources.
    pub render_mode: RenderMode,
    /// Restore tabs, splits, working directories and window geometry.
    pub restore_session: bool,
    /// Restore terminal scrollback along with the session layout.
    pub restore_scrollback: bool,
    /// Optional GitHub/GitLab tokens from the config file.
    pub forge_tokens: ForgeTokens,
    /// Agent discovery and Agent Mode settings.
    pub agents: AgentsConfig,
    /// Desktop OS notification settings.
    pub notifications: NotificationsConfig,
    /// Agent IDE editor, viewer, formatter, watcher, and LSP settings.
    pub ide: IdeConfig,
}

/// Optional custom language server configuration under `[ide.lsp.servers.<lang>]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LspServerConfig {
    pub command: String,
    pub args: Vec<String>,
}

/// Optional stdio Language Server Protocol settings under `[ide.lsp]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdeLspConfig {
    /// Automatically discover and start installed language servers on demand.
    pub enabled: bool,
    /// Per-language server overrides (e.g., `"rust"`, `"typescript"`, `"python"`, `"go"`).
    pub servers: HashMap<String, LspServerConfig>,
}

impl Default for IdeLspConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            servers: HashMap::new(),
        }
    }
}

/// Agent IDE configuration under `[ide]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdeConfig {
    /// Soft-wrap long lines in the IDE editor (`Alt+Z` toggles at runtime).
    pub word_wrap: bool,
    /// Run the matching external formatter before saving (`Shift+Alt+F` formats on demand).
    pub format_on_save: bool,
    /// Automatically follow files modified by the active agent.
    pub follow_agent: bool,
    /// Automatically reload clean open buffers when files change on disk.
    pub auto_reload_clean: bool,
    /// Watch the active workspace for file and tree changes.
    pub watch_files: bool,
    /// Persist and restore Agent IDE tabs and layout across launches.
    pub restore_session: bool,
    /// Default tab width in columns (overridden by `.editorconfig` when present).
    pub tab_width: usize,
    /// Custom per-extension formatter commands (e.g. `rs = ["rustfmt", "--edition", "2024"]`).
    pub formatters: HashMap<String, Vec<String>>,
    /// Language Server Protocol settings.
    pub lsp: IdeLspConfig,
}

impl Default for IdeConfig {
    fn default() -> Self {
        Self {
            word_wrap: false,
            format_on_save: false,
            follow_agent: false,
            auto_reload_clean: true,
            watch_files: true,
            restore_session: true,
            tab_width: 4,
            formatters: HashMap::new(),
            lsp: IdeLspConfig::default(),
        }
    }
}

/// Desktop OS notification settings configured under `[notifications]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationsConfig {
    /// Master switch for native OS notifications and window urgency hints.
    pub enabled: bool,
    /// Suppress desktop notifications while any F-Terminal window is focused.
    pub only_when_unfocused: bool,
    /// Notify when an agent asks for permission, input, login, or attention.
    pub on_agent_attention: bool,
    /// Notify when an agent finishes a turn.
    pub on_agent_done: bool,
    /// Notify when an agent ends with an error.
    pub on_agent_error: bool,
    /// Notify on terminal `OSC 9` / `OSC 777` notifications.
    pub on_osc: bool,
    /// Notify on terminal `BEL` (`\x07`). Off by default to avoid shell bell noise.
    pub on_bell: bool,
    /// Play the default OS notification sound when supported.
    pub sound: bool,
    /// Request taskbar flash / Dock bounce via winit when unfocused.
    pub request_attention: bool,
    /// Per-pane minimum interval between notifications, in milliseconds.
    pub cooldown_ms: u64,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            only_when_unfocused: true,
            on_agent_attention: true,
            on_agent_done: true,
            on_agent_error: true,
            on_osc: true,
            on_bell: false,
            sound: true,
            request_attention: true,
            cooldown_ms: 3_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentPresetConfig {
    pub command: String,
    pub args: Vec<String>,
}

/// Optional per-harness subscription metadata and quota budgets configured under
/// `[agents.subscriptions.<harness>]`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubscriptionConfig {
    /// Display name of the subscription tier (e.g. `"Max 20x"`, `"Plus"`, `"API"`).
    pub plan: Option<String>,
    /// Fixed monthly subscription cost in USD.
    pub monthly_cost_usd: Option<f64>,
    /// Optional 5-hour rolling token budget for local quota tracking.
    pub window_5h_tokens: Option<u64>,
    /// Optional 7-day rolling token budget for local quota tracking.
    pub weekly_tokens: Option<u64>,
    /// Optional 30-day API-equivalent spend budget in USD.
    pub monthly_budget_usd: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentsConfig {
    /// Enable process-tree discovery and Agent Mode.
    pub enabled: bool,
    /// Include agents running outside F-Terminal (read-only).
    pub show_external: bool,
    /// Process scan interval in milliseconds.
    pub poll_interval_ms: u64,
    /// Optional custom base directory for managed Git worktrees.
    pub worktree_dir: Option<PathBuf>,
    /// Default agent preset name when creating a new IDE task.
    pub default_agent: String,
    /// Prefix prepended to newly generated worktree branches.
    pub branch_prefix: String,
    /// Optional shell command run inside a newly created worktree before launching the agent.
    pub worktree_setup_command: Option<String>,
    /// Optional per-agent command and flag overrides.
    pub presets: HashMap<String, AgentPresetConfig>,
    /// Optional per-harness subscription plans and quota budgets.
    pub subscriptions: HashMap<String, SubscriptionConfig>,
}

impl Default for AgentsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            show_external: true,
            poll_interval_ms: 2_000,
            worktree_dir: None,
            default_agent: "claude".to_owned(),
            branch_prefix: "agent/".to_owned(),
            worktree_setup_command: None,
            presets: HashMap::new(),
            subscriptions: HashMap::new(),
        }
    }
}

impl AgentsConfig {
    /// Resolved base directory for managed Git worktrees, expanding a leading `~`.
    pub fn effective_worktree_dir(&self) -> Option<PathBuf> {
        if let Some(custom) = &self.worktree_dir {
            return Some(expand_tilde(custom));
        }
        worktree::default_base_dir()
    }

    /// Build the command line used to launch `kind` inside a task pane.
    pub fn launch_command(&self, kind: &AgentKind) -> Option<String> {
        let key = kind.command_name().unwrap_or("").to_ascii_lowercase();
        if let Some(preset) = self.presets.get(&key) {
            let cmd = preset.command.trim();
            if !cmd.is_empty() {
                if preset.args.is_empty() {
                    return Some(cmd.to_owned());
                }
                let args = preset
                    .args
                    .iter()
                    .map(|arg| shell_quote(arg))
                    .collect::<Vec<_>>()
                    .join(" ");
                return Some(format!("{cmd} {args}"));
            }
        }
        kind.command_name().map(ToOwned::to_owned)
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_family: None,
            font_size: 14.0,
            line_height: 1.3,
            padding: 0.0,
            padding_left: 8.0,
            show_user_in_prompt: true,
            sidebar_width: 210.0,
            ui_font_size: 12.5,
            shell: None,
            shell_integration: true,
            // On macOS Option is used for characters like @ and accents on
            // non-US layouts, so keep composition enabled by default there.
            option_as_meta: cfg!(not(target_os = "macos")),
            theme_name: "foundry".to_owned(),
            theme: Theme::foundry(),
            diff_view: DiffViewMode::Unified,
            scrollback_lines: 6_000,
            hidden_scrollback_lines: 3_000,
            scrollback_budget_mb: 0,
            completions: true,
            completion_history: true,
            completion_commands: true,
            completion_paths: true,
            completion_git: true,
            completion_min_chars: 2,
            render_mode: RenderMode::Shared,
            restore_session: true,
            restore_scrollback: true,
            forge_tokens: ForgeTokens::default(),
            agents: AgentsConfig::default(),
            notifications: NotificationsConfig::default(),
            ide: IdeConfig::default(),
        }
    }
}

impl Config {
    /// Load the unified config file, creating a template on first run.
    pub fn load() -> Self {
        let Some(path) = config_path() else {
            log::warn!("could not resolve the config path; using defaults");
            return Self::default();
        };

        match fs::read_to_string(&path) {
            Ok(text) => match Self::from_toml(&text) {
                Ok(config) => {
                    log::info!("loaded config from {}", path.display());
                    config
                }
                Err(error) => {
                    log::warn!(
                        "failed to parse {}; using defaults: {error}",
                        path.display()
                    );
                    Self::default()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match write_default_config(&path) {
                    Ok(()) => log::info!("created default config at {}", path.display()),
                    Err(error) => log::warn!(
                        "failed to create {}; using defaults: {error}",
                        path.display()
                    ),
                }
                Self::default()
            }
            Err(error) => {
                log::warn!("failed to read {}; using defaults: {error}", path.display());
                Self::default()
            }
        }
    }

    /// Read the config without falling back to defaults. Used by live reload so
    /// a partially written file cannot reset the current configuration.
    pub fn try_load() -> Option<Self> {
        let path = config_path()?;
        let text = fs::read_to_string(path).ok()?;
        match Self::from_toml(&text) {
            Ok(config) => Some(config),
            Err(error) => {
                log::warn!("could not reload config: {error}");
                None
            }
        }
    }

    pub fn from_toml(text: &str) -> Result<Self, toml::de::Error> {
        let file: FileConfig = toml::from_str(text)?;
        Ok(file.merge())
    }
}

#[derive(Deserialize, Default)]
struct FileConfig {
    #[serde(default)]
    appearance: FileAppearance,
    #[serde(default)]
    terminal: FileTerminal,
    #[serde(default)]
    shell: FileShell,
    #[serde(default)]
    render: FileRender,
    #[serde(default)]
    session: FileSession,
    #[serde(default)]
    forge: FileForge,
    #[serde(default)]
    agents: FileAgents,
    #[serde(default)]
    notifications: FileNotifications,
    #[serde(default)]
    ide: FileIde,
}

#[derive(Deserialize, Default)]
struct FileAppearance {
    font_family: Option<String>,
    font_size: Option<f32>,
    line_height: Option<f32>,
    padding: Option<f32>,
    padding_left: Option<f32>,
    show_user_in_prompt: Option<bool>,
    sidebar_width: Option<f32>,
    ui_font_size: Option<f32>,
    option_as_meta: Option<bool>,
    theme: Option<String>,
    diff_view: Option<String>,
}

#[derive(Deserialize, Default)]
struct FileTerminal {
    scrollback_lines: Option<usize>,
    hidden_scrollback_lines: Option<usize>,
    scrollback_budget_mb: Option<u64>,
    completions: Option<bool>,
    completion_history: Option<bool>,
    completion_commands: Option<bool>,
    completion_paths: Option<bool>,
    completion_git: Option<bool>,
    completion_min_chars: Option<usize>,
}

#[derive(Deserialize, Default)]
struct FileShell {
    default: Option<String>,
    integration: Option<bool>,
}

#[derive(Deserialize, Default)]
struct FileRender {
    mode: Option<String>,
}

#[derive(Deserialize, Default)]
struct FileSession {
    restore: Option<bool>,
    restore_scrollback: Option<bool>,
}

#[derive(Deserialize, Default)]
struct FileForge {
    #[serde(default)]
    github: FileForgeToken,
    #[serde(default)]
    gitlab: FileForgeToken,
}

#[derive(Deserialize, Default)]
struct FileForgeToken {
    token: Option<String>,
}

#[derive(Deserialize, Default)]
struct FileAgentPreset {
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Deserialize, Default)]
struct FileAgentSubscription {
    plan: Option<String>,
    monthly_cost_usd: Option<f64>,
    window_5h_tokens: Option<u64>,
    weekly_tokens: Option<u64>,
    monthly_budget_usd: Option<f64>,
}

#[derive(Deserialize, Default)]
struct FileAgents {
    enabled: Option<bool>,
    show_external: Option<bool>,
    poll_interval_ms: Option<u64>,
    worktree_dir: Option<String>,
    default_agent: Option<String>,
    branch_prefix: Option<String>,
    worktree_setup_command: Option<String>,
    #[serde(default)]
    presets: HashMap<String, FileAgentPreset>,
    #[serde(default)]
    subscriptions: HashMap<String, FileAgentSubscription>,
}

#[derive(Deserialize, Default)]
struct FileNotifications {
    enabled: Option<bool>,
    only_when_unfocused: Option<bool>,
    on_agent_attention: Option<bool>,
    on_agent_done: Option<bool>,
    on_agent_error: Option<bool>,
    on_osc: Option<bool>,
    on_bell: Option<bool>,
    sound: Option<bool>,
    request_attention: Option<bool>,
    cooldown_ms: Option<u64>,
}

#[derive(Deserialize, Default)]
struct FileLspServer {
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Deserialize, Default)]
struct FileIdeLsp {
    enabled: Option<bool>,
    #[serde(default)]
    servers: HashMap<String, FileLspServer>,
}

#[derive(Deserialize, Default)]
struct FileIde {
    word_wrap: Option<bool>,
    format_on_save: Option<bool>,
    follow_agent: Option<bool>,
    auto_reload_clean: Option<bool>,
    watch_files: Option<bool>,
    restore_session: Option<bool>,
    tab_width: Option<usize>,
    #[serde(default)]
    formatters: HashMap<String, Vec<String>>,
    #[serde(default)]
    lsp: FileIdeLsp,
}

impl FileConfig {
    fn merge(self) -> Config {
        let defaults = Config::default();
        let mut config = defaults.clone();

        if let Some(font_family) = self.appearance.font_family {
            let font_family = font_family.trim();
            config.font_family = (!font_family.is_empty()).then(|| font_family.to_owned());
        }
        config.font_size = number(self.appearance.font_size, defaults.font_size, 6.0, 48.0);
        config.line_height = number(self.appearance.line_height, defaults.line_height, 0.8, 2.5);
        config.padding = number(self.appearance.padding, defaults.padding, 0.0, 64.0);
        config.padding_left = number(
            self.appearance.padding_left,
            defaults.padding_left,
            0.0,
            64.0,
        );
        config.show_user_in_prompt = self
            .appearance
            .show_user_in_prompt
            .unwrap_or(defaults.show_user_in_prompt);
        config.sidebar_width = number(
            self.appearance.sidebar_width,
            defaults.sidebar_width,
            120.0,
            600.0,
        );
        config.ui_font_size = number(
            self.appearance.ui_font_size,
            defaults.ui_font_size,
            6.0,
            32.0,
        );
        if let Some(option_as_meta) = self.appearance.option_as_meta {
            config.option_as_meta = option_as_meta;
        }
        if let Some(theme) = self.appearance.theme {
            let normalized = theme.trim().to_ascii_lowercase();
            if let (Some(canonical), Some(palette)) = (
                Theme::canonical_name(&normalized),
                Theme::from_name(&normalized),
            ) {
                config.theme_name = canonical.to_owned();
                config.theme = palette;
            } else {
                log::warn!("unknown theme {theme:?}; using foundry");
            }
        }
        if let Some(diff_view) = self.appearance.diff_view {
            if let Some(mode) = DiffViewMode::from_config(&diff_view) {
                config.diff_view = mode;
            } else {
                log::warn!("unknown diff_view {diff_view:?}; using unified");
            }
        }

        config.scrollback_lines = self
            .terminal
            .scrollback_lines
            .unwrap_or(defaults.scrollback_lines)
            .clamp(500, 100_000);
        config.hidden_scrollback_lines = self
            .terminal
            .hidden_scrollback_lines
            .unwrap_or(defaults.hidden_scrollback_lines)
            .clamp(100, config.scrollback_lines);
        config.scrollback_budget_mb = self
            .terminal
            .scrollback_budget_mb
            .unwrap_or(defaults.scrollback_budget_mb)
            .min(4096);

        config.completions = self.terminal.completions.unwrap_or(defaults.completions);
        config.completion_history = self
            .terminal
            .completion_history
            .unwrap_or(defaults.completion_history);
        config.completion_commands = self
            .terminal
            .completion_commands
            .unwrap_or(defaults.completion_commands);
        config.completion_paths = self
            .terminal
            .completion_paths
            .unwrap_or(defaults.completion_paths);
        config.completion_git = self
            .terminal
            .completion_git
            .unwrap_or(defaults.completion_git);
        config.completion_min_chars = self
            .terminal
            .completion_min_chars
            .unwrap_or(defaults.completion_min_chars)
            .clamp(1, 8);

        if let Some(shell) = self.shell.default {
            let shell = shell.trim();
            config.shell = (!shell.is_empty()).then(|| shell.to_owned());
        }
        config.shell_integration = self.shell.integration.unwrap_or(defaults.shell_integration);

        if let Some(mode) = self.render.mode {
            config.render_mode = match mode.trim().to_ascii_lowercase().as_str() {
                "shared" => RenderMode::Shared,
                "isolated" => RenderMode::Isolated,
                other => {
                    log::warn!("unknown render mode {other:?}; using isolated");
                    RenderMode::Isolated
                }
            };
        }

        config.restore_session = self.session.restore.unwrap_or(defaults.restore_session);
        config.restore_scrollback = self
            .session
            .restore_scrollback
            .unwrap_or(defaults.restore_scrollback);

        config.forge_tokens = ForgeTokens {
            github: clean_token(self.forge.github.token),
            gitlab: clean_token(self.forge.gitlab.token),
        };

        let worktree_dir = clean_token(self.agents.worktree_dir).map(PathBuf::from);
        let default_agent = clean_token(self.agents.default_agent)
            .map(|value| value.to_ascii_lowercase())
            .unwrap_or_else(|| defaults.agents.default_agent.clone());
        let branch_prefix = clean_token(self.agents.branch_prefix)
            .unwrap_or_else(|| defaults.agents.branch_prefix.clone());
        let worktree_setup_command = clean_token(self.agents.worktree_setup_command);
        let mut presets = HashMap::new();
        for (name, preset) in self.agents.presets {
            let key = name.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            let command = clean_token(preset.command).unwrap_or_else(|| key.clone());
            presets.insert(
                key,
                AgentPresetConfig {
                    command,
                    args: preset.args,
                },
            );
        }

        let mut subscriptions = HashMap::new();
        for (name, sub) in self.agents.subscriptions {
            let key = normalize_harness_key(&name);
            if key.is_empty() {
                continue;
            }
            let parsed = SubscriptionConfig {
                plan: clean_token(sub.plan),
                monthly_cost_usd: positive_f64(sub.monthly_cost_usd, 100_000.0),
                window_5h_tokens: sub.window_5h_tokens.filter(|&v| v > 0),
                weekly_tokens: sub.weekly_tokens.filter(|&v| v > 0),
                monthly_budget_usd: positive_f64(sub.monthly_budget_usd, 100_000.0),
            };
            if parsed.plan.is_some()
                || parsed.monthly_cost_usd.is_some()
                || parsed.window_5h_tokens.is_some()
                || parsed.weekly_tokens.is_some()
                || parsed.monthly_budget_usd.is_some()
            {
                subscriptions.insert(key, parsed);
            }
        }

        config.agents = AgentsConfig {
            enabled: self.agents.enabled.unwrap_or(defaults.agents.enabled),
            show_external: self
                .agents
                .show_external
                .unwrap_or(defaults.agents.show_external),
            poll_interval_ms: self
                .agents
                .poll_interval_ms
                .unwrap_or(defaults.agents.poll_interval_ms)
                .clamp(500, 10_000),
            worktree_dir,
            default_agent,
            branch_prefix,
            worktree_setup_command,
            presets,
            subscriptions,
        };

        config.notifications = NotificationsConfig {
            enabled: self
                .notifications
                .enabled
                .unwrap_or(defaults.notifications.enabled),
            only_when_unfocused: self
                .notifications
                .only_when_unfocused
                .unwrap_or(defaults.notifications.only_when_unfocused),
            on_agent_attention: self
                .notifications
                .on_agent_attention
                .unwrap_or(defaults.notifications.on_agent_attention),
            on_agent_done: self
                .notifications
                .on_agent_done
                .unwrap_or(defaults.notifications.on_agent_done),
            on_agent_error: self
                .notifications
                .on_agent_error
                .unwrap_or(defaults.notifications.on_agent_error),
            on_osc: self
                .notifications
                .on_osc
                .unwrap_or(defaults.notifications.on_osc),
            on_bell: self
                .notifications
                .on_bell
                .unwrap_or(defaults.notifications.on_bell),
            sound: self
                .notifications
                .sound
                .unwrap_or(defaults.notifications.sound),
            request_attention: self
                .notifications
                .request_attention
                .unwrap_or(defaults.notifications.request_attention),
            cooldown_ms: self
                .notifications
                .cooldown_ms
                .unwrap_or(defaults.notifications.cooldown_ms)
                .min(60_000),
        };

        let mut lsp_servers = HashMap::new();
        for (lang, srv) in self.ide.lsp.servers {
            let key = lang.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            if let Some(command) = clean_token(srv.command) {
                lsp_servers.insert(
                    key,
                    LspServerConfig {
                        command,
                        args: srv.args,
                    },
                );
            }
        }

        let mut formatters = HashMap::new();
        for (ext, cmd) in self.ide.formatters {
            let key = ext.trim().trim_start_matches('.').to_ascii_lowercase();
            let cleaned: Vec<String> = cmd
                .into_iter()
                .map(|part| part.trim().to_owned())
                .filter(|part| !part.is_empty())
                .collect();
            if !key.is_empty() && !cleaned.is_empty() {
                formatters.insert(key, cleaned);
            }
        }

        config.ide = IdeConfig {
            word_wrap: self.ide.word_wrap.unwrap_or(defaults.ide.word_wrap),
            format_on_save: self
                .ide
                .format_on_save
                .unwrap_or(defaults.ide.format_on_save),
            follow_agent: self.ide.follow_agent.unwrap_or(defaults.ide.follow_agent),
            auto_reload_clean: self
                .ide
                .auto_reload_clean
                .unwrap_or(defaults.ide.auto_reload_clean),
            watch_files: self.ide.watch_files.unwrap_or(defaults.ide.watch_files),
            restore_session: self
                .ide
                .restore_session
                .unwrap_or(defaults.ide.restore_session),
            tab_width: self
                .ide
                .tab_width
                .unwrap_or(defaults.ide.tab_width)
                .clamp(1, 16),
            formatters,
            lsp: IdeLspConfig {
                enabled: self.ide.lsp.enabled.unwrap_or(defaults.ide.lsp.enabled),
                servers: lsp_servers,
            },
        };

        config
    }
}

fn number(value: Option<f32>, default: f32, min: f32, max: f32) -> f32 {
    value
        .filter(|value| value.is_finite())
        .unwrap_or(default)
        .clamp(min, max)
}

fn positive_f64(value: Option<f64>, max: f64) -> Option<f64> {
    value
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.min(max))
}

pub(crate) fn normalize_harness_key(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude-code" | "claude_code" | "claude" => "claude".to_owned(),
        "codex-cli" | "codex_cli" | "codex" => "codex".to_owned(),
        "open-code" | "open_code" | "opencode" => "opencode".to_owned(),
        "gemini-cli" | "gemini_cli" | "gemini" => "gemini".to_owned(),
        "agy" | "antigravity" | "google-antigravity" => "antigravity".to_owned(),
        "jetbrains-junie" | "jetbrains_junie" | "junie" | "jetbrains-ai" | "jetbrains_ai"
        | "central" | "jetbrains-central" | "jetbrains_central" => "junie".to_owned(),
        "copilot" | "github-copilot" | "github_copilot" | "gh-copilot" => "copilot".to_owned(),
        "kiro" | "kiro-cli" | "kiro_cli" => "kiro".to_owned(),
        other => other.to_owned(),
    }
}

fn clean_token(token: Option<String>) -> Option<String> {
    token.and_then(|token| {
        let token = token.trim();
        (!token.is_empty()).then(|| token.to_owned())
    })
}

fn expand_tilde(path: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        if let Some(home) = home {
            let rest = raw.trim_start_matches('~').trim_start_matches(['/', '\\']);
            return if rest.is_empty() {
                PathBuf::from(home)
            } else {
                PathBuf::from(home).join(rest)
            };
        }
    }
    path.to_path_buf()
}

fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b'=' | b':')
        })
    {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// Persist a runtime font-size change in `config.toml`, keeping the rest of
/// the file (comments and other sections) untouched.
pub fn save_font_size(font_size: f32) -> std::io::Result<()> {
    save_appearance_value("font_size", &format!("font_size = {font_size:.1}"))
}

/// Persist a runtime theme change in `config.toml`, keeping the rest of
/// the file (comments and other sections) untouched.
pub fn save_theme(theme_name: &str) -> std::io::Result<()> {
    let canonical = Theme::canonical_name(theme_name).unwrap_or("foundry");
    save_appearance_value("theme", &format!("theme = \"{canonical}\""))
}

fn save_appearance_value(key: &str, value_line: &str) -> std::io::Result<()> {
    let Some(path) = config_path() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "could not resolve the config path",
        ));
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if !path.exists() {
        let _ = write_default_config(&path);
    }
    let text = fs::read_to_string(&path).unwrap_or_else(|_| default_template());
    fs::write(&path, update_appearance_key(&text, key, value_line))
}

#[cfg(test)]
fn update_font_size(text: &str, font_size: f32) -> String {
    update_appearance_key(text, "font_size", &format!("font_size = {font_size:.1}"))
}

#[cfg(test)]
fn update_theme(text: &str, theme: &str) -> String {
    update_appearance_key(text, "theme", &format!("theme = \"{theme}\""))
}

fn update_appearance_key(text: &str, key_name: &str, value: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines = Vec::new();
    let mut in_appearance = false;
    let mut saw_appearance = false;
    let mut inserted = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("[appearance]") {
            saw_appearance = true;
            in_appearance = true;
            lines.push(line.to_owned());
            continue;
        }
        if in_appearance && trimmed.starts_with('[') && trimmed.ends_with(']') {
            if !inserted {
                lines.push(value.to_owned());
                inserted = true;
            }
            in_appearance = false;
        }
        if in_appearance
            && trimmed
                .split_once('=')
                .is_some_and(|(key, _)| key.trim() == key_name)
        {
            lines.push(value.to_owned());
            inserted = true;
            continue;
        }
        lines.push(line.to_owned());
    }

    if saw_appearance && in_appearance && !inserted {
        lines.push(value.to_owned());
    } else if !saw_appearance {
        lines.push(String::new());
        lines.push("[appearance]".to_owned());
        lines.push(value.to_owned());
    }

    let mut result = lines.join(newline);
    if !result.ends_with(newline) {
        result.push_str(newline);
    }
    result
}

pub fn config_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("F_TERMINAL_CONFIG") {
        let path = PathBuf::from(path);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }

    #[cfg(windows)]
    {
        let base = std::env::var_os("APPDATA")?;
        Some(PathBuf::from(base).join("f-terminal").join("config.toml"))
    }

    #[cfg(not(windows))]
    {
        if let Some(base) = std::env::var_os("XDG_CONFIG_HOME") {
            return Some(PathBuf::from(base).join("f-terminal").join("config.toml"));
        }
        if let Some(base) = std::env::var_os("HOME") {
            return Some(
                PathBuf::from(base)
                    .join(".config")
                    .join("f-terminal")
                    .join("config.toml"),
            );
        }
        None
    }
}

/// Directory for disposable caches such as the system font index.
///
/// `F_TERMINAL_CACHE_DIR` overrides the platform default and is treated as the
/// cache directory itself, not as a parent of it.
pub fn cache_dir() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("F_TERMINAL_CACHE_DIR") {
        let path = PathBuf::from(path);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }

    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(base).join("f-terminal").join("cache"))
    }

    #[cfg(target_os = "macos")]
    {
        let base = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(base)
                .join("Library")
                .join("Caches")
                .join("f-terminal"),
        )
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(base) = std::env::var_os("XDG_CACHE_HOME") {
            return Some(PathBuf::from(base).join("f-terminal"));
        }
        if let Some(base) = std::env::var_os("HOME") {
            return Some(PathBuf::from(base).join(".cache").join("f-terminal"));
        }
        None
    }

    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

fn write_default_config(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options.open(path)?;
    file.write_all(default_template().as_bytes())
}

fn default_template() -> String {
    let option_as_meta = Config::default().option_as_meta;
    format!(
        r#"# F-Terminal configuration
# This file is created automatically on first run.

[appearance]
# font_family = "SF Mono"
font_size = 14.0
line_height = 1.3
# No inset around the terminal grid; keeps TUIs edge-to-edge.
padding = 0.0
# Extra left inset for terminal text (logical pixels).
padding_left = 8.0
# Set to false to hide the user@host prefix from the shell prompt.
show_user_in_prompt = true
sidebar_width = 210.0
ui_font_size = 12.5
option_as_meta = {option_as_meta}
# Themes: foundry, tokyo-night, catppuccin-mocha, dracula, nord, gruvbox-dark,
# one-dark, solarized-dark, github-dark, kanagawa.
theme = "foundry"
# Diff view layout in Git Manager, Code Review, and Agent IDE ("unified" or "side-by-side").
diff_view = "unified"

[terminal]
# History per pane in the active session.
scrollback_lines = 6000
# History per pane in hidden sessions.
hidden_scrollback_lines = 3000
# Global scrollback budget in MB. 0 disables it.
scrollback_budget_mb = 0
# Inline completion and popup.
completions = true
completion_history = true
completion_commands = true
completion_paths = true
completion_git = true
completion_min_chars = 2

[render]
# "shared" shares GPU/font resources between windows.
# "isolated" gives every window its own renderer.
mode = "shared"

[session]
# Restore tabs, splits, working directories and window geometry on launch.
restore = true
# Replay the previous scrollback in each pane.
restore_scrollback = true

[agents]
# Discover coding agents in panes and answer OSC 7501 status queries.
enabled = true
# Also list agents running outside F-Terminal (read-only).
show_external = true
# Process-tree scan interval in milliseconds (500-10000).
poll_interval_ms = 2000
# Base directory for isolated Agent IDE Git worktrees.
# worktree_dir = "~/.local/share/f-terminal/worktrees"
# Default agent preset for new Agent IDE tasks ("claude", "codex", "opencode", "junie").
default_agent = "claude"
# Branch prefix used when creating worktree tasks.
branch_prefix = "agent/"
# Optional setup command executed inside newly created worktrees.
# worktree_setup_command = "pnpm install"
# Optional per-agent command and flag overrides:
# [agents.presets.claude]
# command = "claude"
# args = ["--dangerously-skip-permissions"]
# Optional per-harness subscription labels and quota budgets shown in Agent Center (U):
# [agents.subscriptions.claude]
# plan = "Max 5x"
# monthly_cost_usd = 100.0
# window_5h_tokens = 45000000
# weekly_tokens = 400000000
# [agents.subscriptions.codex]
# plan = "Plus"
# monthly_cost_usd = 20.0

[notifications]
# Send native OS notifications when agents need attention/finish or OSC 9/777 arrive.
enabled = true
# Only send desktop notifications while F-Terminal is unfocused.
only_when_unfocused = true
on_agent_attention = true
on_agent_done = true
on_agent_error = true
on_osc = true
# Terminal BEL (\x07) notifications are off by default to avoid shell bell noise.
on_bell = false
sound = true
# Flash taskbar / bounce Dock icon when unfocused.
request_attention = true
# Minimum milliseconds between notifications from the same pane (0-60000).
cooldown_ms = 3000

[shell]
# default = "zsh"
# Inject OSC 133 shell integration hooks (jump between prompts, copy last command output).
integration = true

[ide]
# Soft-wrap long lines in the Agent IDE editor (Alt+Z toggles at runtime).
word_wrap = false
# Run the detected formatter before saving (Shift+Alt+F formats on demand).
format_on_save = false
# Automatically open/focus files modified by the active agent.
follow_agent = false
# Reload clean open editor buffers when changed on disk.
auto_reload_clean = true
# Watch the active workspace for file and tree changes.
watch_files = true
# Restore open Agent IDE tabs and layout between launches.
restore_session = true
# Default tab stop width in columns (overridden by .editorconfig when present).
tab_width = 4
# Optional per-extension formatter overrides (stdin -> stdout):
# [ide.formatters]
# rs = ["rustfmt", "--edition", "2024"]
# ts = ["prettier", "--stdin-filepath"]

[ide.lsp]
# Start installed language servers (rust-analyzer, typescript-language-server, pyright, gopls, clangd...) on demand.
enabled = true
# Optional server overrides:
# [ide.lsp.servers.rust]
# command = "rust-analyzer"
# args = []

[forge.github]
# token = "github_pat_..."

[forge.gitlab]
# token = "glpat-..."
"#
    )
}

#[cfg(test)]
#[path = "tests/config.rs"]
mod tests;
