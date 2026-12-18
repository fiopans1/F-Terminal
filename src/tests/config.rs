use super::*;

#[test]
fn empty_config_uses_defaults() {
    let config = Config::from_toml("").unwrap();
    assert_eq!(config.padding, 0.0);
    assert_eq!(config.padding_left, 8.0);
    assert!(config.show_user_in_prompt);
    assert_eq!(config.scrollback_lines, 6_000);
    assert_eq!(config.hidden_scrollback_lines, 3_000);
    assert_eq!(config.scrollback_budget_mb, 0);
    assert_eq!(config.render_mode, RenderMode::Shared);
    assert!(config.completions);
    assert_eq!(config.completion_min_chars, 2);
    assert_eq!(config.theme.background, Theme::foundry().background);
    assert!(config.agents.enabled);
    assert!(config.agents.show_external);
    assert_eq!(config.agents.poll_interval_ms, 2_000);
    assert!(config.restore_session);
    assert!(config.restore_scrollback);
}

#[test]
fn parses_scrollback_render_shell_and_tokens() {
    let text = r#"
[appearance]
font_size = 18.0
sidebar_width = 250.0
option_as_meta = true
show_user_in_prompt = false
theme = "dracula"
padding_left = 12.0

[terminal]
scrollback_lines = 10000
hidden_scrollback_lines = 10000
scrollback_budget_mb = 128
completions = false
completion_min_chars = 5

[render]
mode = "isolated"

[session]
restore = false
restore_scrollback = false

[agents]
enabled = false
show_external = false
poll_interval_ms = 100

[shell]
default = "bash"

[forge.github]
token = "ghp_test"

[forge.gitlab]
token = "glpat_test"
"#;
    let config = Config::from_toml(text).unwrap();
    assert_eq!(config.font_size, 18.0);
    assert_eq!(config.sidebar_width, 250.0);
    assert!(config.option_as_meta);
    assert!(!config.show_user_in_prompt);
    assert_eq!(config.theme.background, Theme::dracula().background);
    assert_eq!(config.padding_left, 12.0);
    assert_eq!(config.scrollback_lines, 10_000);
    assert_eq!(config.hidden_scrollback_lines, 10_000);
    assert_eq!(config.scrollback_budget_mb, 128);
    assert!(!config.completions);
    assert_eq!(config.completion_min_chars, 5);
    assert_eq!(config.render_mode, RenderMode::Isolated);
    assert!(!config.restore_session);
    assert!(!config.restore_scrollback);
    assert!(!config.agents.enabled);
    assert!(!config.agents.show_external);
    assert_eq!(config.agents.poll_interval_ms, 500);
    assert_eq!(config.shell.as_deref(), Some("bash"));
    assert_eq!(config.forge_tokens.github.as_deref(), Some("ghp_test"));
    assert_eq!(config.forge_tokens.gitlab.as_deref(), Some("glpat_test"));
}

#[test]
fn parses_agent_worktree_and_preset_settings() {
    let text = r#"
[agents]
worktree_dir = "~/custom-worktrees"
default_agent = "Codex"
branch_prefix = "ai/"
worktree_setup_command = "npm ci"

[agents.presets.claude]
command = "claude"
args = ["--dangerously-skip-permissions", "--model", "opus"]
"#;
    let config = Config::from_toml(text).unwrap();
    assert_eq!(
        config.agents.worktree_dir.as_deref(),
        Some(Path::new("~/custom-worktrees"))
    );
    assert_eq!(config.agents.default_agent, "codex");
    assert_eq!(config.agents.branch_prefix, "ai/");
    assert_eq!(
        config.agents.worktree_setup_command.as_deref(),
        Some("npm ci")
    );
    assert_eq!(
        config
            .agents
            .launch_command(&crate::agents::AgentKind::ClaudeCode)
            .as_deref(),
        Some("claude --dangerously-skip-permissions --model opus")
    );
    assert_eq!(
        config
            .agents
            .launch_command(&crate::agents::AgentKind::Codex)
            .as_deref(),
        Some("codex")
    );
}

#[test]
fn parses_agent_subscription_budgets_and_normalizes_keys() {
    let text = r#"
[agents.subscriptions.claude-code]
plan = "Max 20x"
monthly_cost_usd = 200.0
window_5h_tokens = 80000000
weekly_tokens = 800000000
monthly_budget_usd = 500.0

[agents.subscriptions.agy]
plan = "Pro"
monthly_cost_usd = -10.0
window_5h_tokens = 0
"#;
    let config = Config::from_toml(text).unwrap();
    let claude = config
        .agents
        .subscriptions
        .get("claude")
        .expect("claude-code alias should normalize to claude");
    assert_eq!(claude.plan.as_deref(), Some("Max 20x"));
    assert_eq!(claude.monthly_cost_usd, Some(200.0));
    assert_eq!(claude.window_5h_tokens, Some(80_000_000));
    assert_eq!(claude.weekly_tokens, Some(800_000_000));
    assert_eq!(claude.monthly_budget_usd, Some(500.0));

    let agy = config
        .agents
        .subscriptions
        .get("antigravity")
        .expect("agy alias should normalize to antigravity");
    assert_eq!(agy.plan.as_deref(), Some("Pro"));
    assert_eq!(agy.monthly_cost_usd, None);
    assert_eq!(agy.window_5h_tokens, None);
}

#[test]
fn clamps_and_repairs_invalid_values() {
    let text = r#"
[appearance]
font_size = 1.0

[terminal]
scrollback_lines = 100
hidden_scrollback_lines = 90000
scrollback_budget_mb = 9999

[render]
mode = "something-else"
"#;
    let config = Config::from_toml(text).unwrap();
    assert_eq!(config.font_size, 6.0);
    assert_eq!(config.scrollback_lines, 500);
    assert_eq!(config.hidden_scrollback_lines, 500);
    assert_eq!(config.scrollback_budget_mb, 4096);
    assert_eq!(config.render_mode, RenderMode::Isolated);
}

#[test]
fn hidden_scrollback_never_drops_below_the_floor() {
    let text = r#"
[terminal]
scrollback_lines = 5000
hidden_scrollback_lines = 0
"#;
    let config = Config::from_toml(text).unwrap();
    assert_eq!(config.scrollback_lines, 5_000);
    assert_eq!(config.hidden_scrollback_lines, 100);
}

#[test]
fn default_template_parses_to_the_defaults() {
    let config = Config::from_toml(&default_template()).unwrap();
    let defaults = Config::default();
    assert_eq!(config.font_size, defaults.font_size);
    assert_eq!(config.line_height, defaults.line_height);
    assert_eq!(config.padding, defaults.padding);
    assert_eq!(config.padding_left, defaults.padding_left);
    assert_eq!(config.show_user_in_prompt, defaults.show_user_in_prompt);
    assert_eq!(config.theme.background, defaults.theme.background);
    assert_eq!(config.sidebar_width, defaults.sidebar_width);
    assert_eq!(config.ui_font_size, defaults.ui_font_size);
    assert_eq!(config.option_as_meta, defaults.option_as_meta);
    assert_eq!(config.scrollback_lines, defaults.scrollback_lines);
    assert_eq!(
        config.hidden_scrollback_lines,
        defaults.hidden_scrollback_lines
    );
    assert_eq!(config.scrollback_budget_mb, defaults.scrollback_budget_mb);
    assert_eq!(config.completions, defaults.completions);
    assert_eq!(config.completion_min_chars, defaults.completion_min_chars);
    assert_eq!(config.render_mode, defaults.render_mode);
    assert_eq!(config.agents, defaults.agents);
    assert_eq!(config.notifications, defaults.notifications);
    assert_eq!(config.diff_view, defaults.diff_view);
    assert!(config.font_family.is_none());
    assert!(config.shell.is_none());
    assert!(config.forge_tokens.github.is_none());
    assert!(config.forge_tokens.gitlab.is_none());
}

#[test]
fn updates_font_size_in_place() {
    let text =
        "[appearance]\nfont_size = 14.0\nui_font_size = 12.5\n\n[terminal]\nfont_size = 99.0\n";
    let updated = update_font_size(text, 16.0);
    assert!(updated.contains("[appearance]\nfont_size = 16.0\nui_font_size = 12.5"));
    assert!(updated.contains("[terminal]\nfont_size = 99.0"));
}

#[test]
fn preserves_windows_line_endings_when_updating_font_size() {
    let updated = update_font_size("[appearance]\r\nfont_size = 14.0\r\n", 16.0);
    assert!(updated.contains("\r\nfont_size = 16.0\r\n"));
}

#[test]
fn inserts_font_size_when_missing() {
    let updated = update_font_size("[appearance]\nui_font_size = 12.5\n", 18.0);
    assert!(updated.contains("[appearance]\nui_font_size = 12.5\nfont_size = 18.0"));
    let updated = update_font_size("[terminal]\nscrollback_lines = 100\n", 18.0);
    assert!(updated.ends_with("[appearance]\nfont_size = 18.0\n"));
}

#[test]
fn updates_and_inserts_theme_preserving_other_lines() {
    let input = "# comment\n[appearance]\nfont_size = 14.0\ntheme = \"foundry\"\n[terminal]\nscrollback_lines = 1000\n";
    let updated = update_theme(input, "tokyo-night");
    assert!(updated.contains("# comment\n"));
    assert!(updated.contains("font_size = 14.0\n"));
    assert!(updated.contains("theme = \"tokyo-night\"\n"));
    assert!(updated.contains("scrollback_lines = 1000\n"));

    let missing = "[terminal]\nscrollback_lines = 500\n";
    let inserted = update_theme(missing, "kanagawa");
    assert!(inserted.ends_with("[appearance]\ntheme = \"kanagawa\"\n"));
    let parsed = Config::from_toml(&inserted).expect("updated config should parse");
    assert_eq!(parsed.theme_name, "kanagawa");
}

#[test]
fn writes_a_private_template_once() {
    let dir = std::env::temp_dir().join(format!("f-terminal-config-test-{}", std::process::id()));
    let path = dir.join("config.toml");
    let _ = fs::remove_dir_all(&dir);

    write_default_config(&path).expect("config template should be created");
    let text = fs::read_to_string(&path).expect("config template should be readable");
    assert!(text.contains("[terminal]"));
    assert!(Config::from_toml(&text).is_ok());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "config file should be private");
    }

    // The template is only created once; an existing file is preserved.
    assert!(write_default_config(&path).is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn parses_notifications_config_and_clamps_cooldown() {
    let text = r#"
[notifications]
enabled = false
only_when_unfocused = false
on_agent_attention = false
on_agent_done = false
on_agent_error = false
on_osc = false
on_bell = true
sound = false
request_attention = false
cooldown_ms = 999999
"#;
    let config = Config::from_toml(text).unwrap();
    assert!(!config.notifications.enabled);
    assert!(!config.notifications.only_when_unfocused);
    assert!(!config.notifications.on_agent_attention);
    assert!(!config.notifications.on_agent_done);
    assert!(!config.notifications.on_agent_error);
    assert!(!config.notifications.on_osc);
    assert!(config.notifications.on_bell);
    assert!(!config.notifications.sound);
    assert!(!config.notifications.request_attention);
    assert_eq!(config.notifications.cooldown_ms, 60_000);
}

#[test]
fn parses_shell_integration_flag() {
    assert!(Config::default().shell_integration);
    let parsed = Config::from_toml("[shell]\nintegration = false\n").unwrap();
    assert!(!parsed.shell_integration);
}

#[test]
fn parses_ide_and_lsp_configuration() {
    let text = r#"
[ide]
word_wrap = true
format_on_save = true
follow_agent = true
auto_reload_clean = false
watch_files = false
restore_session = false
tab_width = 2

[ide.formatters]
rust = ["rustfmt", "--edition", "2024"]

[ide.lsp]
enabled = true

[ide.lsp.servers.rust]
command = "rust-analyzer"
args = ["--log-file", "/tmp/ra.log"]
"#;
    let config = Config::from_toml(text).unwrap();
    assert!(config.ide.word_wrap);
    assert!(config.ide.format_on_save);
    assert!(config.ide.follow_agent);
    assert!(!config.ide.auto_reload_clean);
    assert!(!config.ide.watch_files);
    assert!(!config.ide.restore_session);
    assert_eq!(config.ide.tab_width, 2);
    assert_eq!(
        config.ide.formatters.get("rust").map(Vec::as_slice),
        Some(
            &[
                "rustfmt".to_owned(),
                "--edition".to_owned(),
                "2024".to_owned()
            ][..]
        )
    );
    assert!(config.ide.lsp.enabled);
    let ra = config.ide.lsp.servers.get("rust").expect("rust lsp server");
    assert_eq!(ra.command, "rust-analyzer");
    assert_eq!(ra.args, vec!["--log-file", "/tmp/ra.log"]);
}
